//! Authenticated reverse proxy exposing local RamaLama router mode at `/llm/v1/*`.
//!
//! Intended to be nested inside `chinstrap-agentd`'s Axum server behind the same
//! per-sandbox `Authorization: Bearer <token>` middleware used for `/mcp`.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::json;
use std::time::Duration;
use tracing::warn;

/// Default local RamaLama router-mode upstream base URL.
pub const DEFAULT_UPSTREAM_LLM_URL: &str = "http://127.0.0.1:8080";

#[derive(Clone)]
struct LlmProxyState {
    client: reqwest::Client,
    upstream_base_url: String,
}

/// Build an Axum sub-router that forwards all requests to `{upstream_base_url}/v1/*`.
///
/// Nest this router under `/llm/v1` (do not use Axum 0.7 `/*path` wildcard syntax).
pub fn build_llm_proxy_router(upstream_base_url: String) -> Router {
    let client = reqwest::Client::builder()
        // Never allow host HTTP(S)_PROXY env vars to hijack loopback forwarding to RamaLama.
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("failed to construct reqwest LLM proxy client");

    let state = LlmProxyState {
        client,
        upstream_base_url: upstream_base_url.trim_end_matches('/').to_string(),
    };

    Router::new()
        .fallback(proxy_llm_request)
        .with_state(state)
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
    )
}

async fn proxy_llm_request(State(state): State<LlmProxyState>, req: Request) -> Response {
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let upstream_url = if path_and_query == "/" || path_and_query.is_empty() {
        format!("{}/v1", state.upstream_base_url)
    } else if path_and_query.starts_with('/') {
        format!("{}/v1{path_and_query}", state.upstream_base_url)
    } else {
        format!("{}/v1/{path_and_query}", state.upstream_base_url)
    };

    let method = req.method().clone();
    let incoming_headers = req.headers().clone();
    let body_stream = req.into_body().into_data_stream();

    let mut upstream_req = state
        .client
        .request(method, &upstream_url)
        .body(reqwest::Body::wrap_stream(body_stream));

    for (name, value) in &incoming_headers {
        // Strip hop-by-hop headers, Host, and Chinstrap's sandbox bearer token.
        if is_hop_by_hop(name) || name == header::HOST || name == header::AUTHORIZATION {
            continue;
        }
        upstream_req = upstream_req.header(name, value);
    }

    let upstream_resp = match upstream_req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            warn!(
                upstream = %upstream_url,
                error = %err,
                "failed to reach local RamaLama upstream"
            );
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": {
                        "message": "Local LLM gateway unavailable. Ensure chinstrap-llm.service is running (systemctl --user enable --now chinstrap-llm.service).",
                        "type": "service_unavailable",
                        "upstream": upstream_url
                    }
                })),
            )
                .into_response();
        }
    };

    let status = upstream_resp.status();
    let mut response_builder = Response::builder().status(status);
    for (name, value) in upstream_resp.headers() {
        if is_hop_by_hop(name) || name == header::CONTENT_LENGTH {
            continue;
        }
        response_builder = response_builder.header(name, value);
    }

    let stream = upstream_resp.bytes_stream();
    response_builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|err| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": {
                        "message": format!("failed to construct proxied LLM response: {err}"),
                        "type": "bad_gateway"
                    }
                })),
            )
                .into_response()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::CONTENT_TYPE;
    use axum::routing::{get, post};
    use bytes::Bytes;
    use futures_util::stream;
    use std::convert::Infallible;
    use tokio::net::TcpListener;

    async fn spawn_mock_upstream() -> String {
        let app = Router::new()
            .route(
                "/v1/models",
                get(|req: Request| async move {
                    // Verify Chinstrap's Authorization header was stripped.
                    let had_auth = req.headers().contains_key(header::AUTHORIZATION);
                    Json(json!({
                        "data": [{"id": "qwen2.5-coder:7b"}],
                        "received_auth": had_auth,
                        "query": req.uri().query(),
                    }))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(|| async move {
                    let chunks = vec![
                        Ok::<Bytes, Infallible>(Bytes::from("data: {\"chunk\":1}\n\n")),
                        Ok::<Bytes, Infallible>(Bytes::from("data: {\"chunk\":2}\n\n")),
                        Ok::<Bytes, Infallible>(Bytes::from("data: [DONE]\n\n")),
                    ];
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(stream::iter(chunks)))
                        .unwrap()
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn forwards_requests_strips_auth_and_streams_sse() {
        let upstream = spawn_mock_upstream().await;
        let proxy_app = Router::new().nest("/llm/v1", build_llm_proxy_router(upstream));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, proxy_app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .get(format!("http://{proxy_addr}/llm/v1/models?foo=bar"))
            .bearer_auth("sandbox-secret-token")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["data"][0]["id"], "qwen2.5-coder:7b");
        assert_eq!(body["received_auth"], false);
        assert_eq!(body["query"], "foo=bar");

        let sse_resp = client
            .post(format!("http://{proxy_addr}/llm/v1/chat/completions"))
            .json(&json!({"model": "qwen2.5-coder:7b", "stream": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_resp.status(), StatusCode::OK);
        assert!(sse_resp
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("text/event-stream"));
        let text = sse_resp.text().await.unwrap();
        assert!(text.contains("data: {\"chunk\":1}"));
        assert!(text.contains("data: [DONE]"));
    }

    #[tokio::test]
    async fn returns_503_when_upstream_unavailable() {
        // Bind and immediately drop a port so connections are refused deterministically.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = listener.local_addr().unwrap();
        drop(listener);

        let proxy_app = Router::new().nest(
            "/llm/v1",
            build_llm_proxy_router(format!("http://{closed_addr}")),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, proxy_app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .get(format!("http://{proxy_addr}/llm/v1/models"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("chinstrap-llm.service"));
    }
}
