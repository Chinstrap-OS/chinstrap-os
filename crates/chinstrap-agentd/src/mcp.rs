//! Sandbox-facing `rmcp` 3 Streamable HTTP MCP server with bearer token auth.

use crate::approval::ApprovalGate;
use crate::backend::{DesktopBackend, TilingMode};
use crate::config_tx::{ConfigTxError, ConfigTxManager};
use crate::llm_proxy::build_llm_proxy_router;
use crate::registry::{SandboxContext, SandboxRegistry};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{tool, tool_handler, tool_router, ErrorData, RoleServer, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Default `Host` header allowlist covering loopback and `passt` guest-to-host routes.
pub const DEFAULT_ALLOWED_HOSTS: &[&str] = &[
    "localhost",
    "127.0.0.1",
    "::1",
    "host.containers.internal",
    "169.254.1.2",
    "10.0.2.2",
];

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetTilingModeParams {
    /// Target tiling mode: `"floating"` or `"tiled"`.
    pub mode: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProposeConfigDiffParams {
    /// Config file path relative to `~/.config`, confined to the active backend prefix (`cosmic/`, `niri/`, or `sway/`).
    pub target_file: String,
    /// Standard unified diff (`--- a/...`, `+++ b/...`, `@@ ... @@`) applied to a temporary staged copy.
    pub unified_diff: String,
    /// Human-readable summary shown in the host approval dialog and recorded in the Git commit message.
    pub summary: String,
}

/// `rmcp` 3 tool server exposing host-authoritative sandbox and desktop control tools.
#[derive(Clone)]
pub struct ChinstrapMcpServer {
    backend: Arc<dyn DesktopBackend>,
    config_tx: Arc<ConfigTxManager>,
    approval_gate: Arc<dyn ApprovalGate>,
    tool_router: ToolRouter<Self>,
}

impl ChinstrapMcpServer {
    pub fn new(
        backend: Arc<dyn DesktopBackend>,
        config_tx: Arc<ConfigTxManager>,
        approval_gate: Arc<dyn ApprovalGate>,
    ) -> Self {
        Self {
            backend,
            config_tx,
            approval_gate,
            tool_router: Self::tool_router(),
        }
    }
}

fn extract_sandbox_context(ctx: &RequestContext<RoleServer>) -> Result<SandboxContext, ErrorData> {
    let parts = ctx
        .extensions
        .get::<http::request::Parts>()
        .ok_or_else(|| ErrorData::internal_error("missing HTTP request parts", None))?;
    parts
        .extensions
        .get::<SandboxContext>()
        .cloned()
        .ok_or_else(|| ErrorData::internal_error("missing verified sandbox context", None))
}

#[tool_router]
impl ChinstrapMcpServer {
    #[tool(
        description = "Return the caller's host-verified instance_id, mounted workspace path, image, and active desktop backend name."
    )]
    async fn sandbox_info(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let sandbox = extract_sandbox_context(&ctx)?;
        let payload = json!({
            "instance_id": sandbox.instance_id,
            "workspace": sandbox.workspace,
            "image": sandbox.image,
            "backend": self.backend.name(),
        });
        Ok(CallToolResult::success(vec![ContentBlock::json(payload)?]))
    }

    #[tool(
        description = "Return the active Chinstrap OS desktop backend ('cosmic', 'niri', or 'sway')."
    )]
    async fn desktop_get_active_backend(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let _sandbox = extract_sandbox_context(&ctx)?;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            self.backend.name(),
        )]))
    }

    #[tool(description = "List currently mapped windows visible to the active compositor.")]
    async fn desktop_list_windows(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let _sandbox = extract_sandbox_context(&ctx)?;
        match self.backend.list_windows().await {
            Ok(windows) => {
                let payload = json!({
                    "backend": self.backend.name(),
                    "windows": windows,
                });
                Ok(CallToolResult::success(vec![ContentBlock::json(payload)?]))
            }
            Err(err) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "failed to list windows: {err}"
            ))])),
        }
    }

    #[tool(description = "Set the active workspace tiling mode ('floating' or 'tiled').")]
    async fn desktop_set_tiling_mode(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SetTilingModeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let _sandbox = extract_sandbox_context(&ctx)?;
        let target_mode = match params.mode.trim().to_ascii_lowercase().as_str() {
            "floating" => TilingMode::Floating,
            "tiled" => {
                if self.backend.name() == "niri" {
                    TilingMode::Scrolling
                } else {
                    TilingMode::AutoTiling
                }
            }
            other => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "invalid tiling mode '{other}': expected 'floating' or 'tiled'"
                ))]));
            }
        };

        match self.backend.set_tiling_mode(target_mode).await {
            Ok(()) => Ok(CallToolResult::success(vec![ContentBlock::json(json!({
                "backend": self.backend.name(),
                "mode": params.mode.trim().to_ascii_lowercase(),
                "applied_strategy": target_mode,
            }))?])),
            Err(err) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "failed to set tiling mode: {err}"
            ))])),
        }
    }

    #[tool(
        description = "Propose a unified diff against a config file under the active backend's ~/.config prefix. Runs strict path confinement, temporary staging, syntax validation, host user approval, bare Git snapshot/commit, atomic replace, and compositor reload."
    )]
    async fn desktop_propose_config_diff(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ProposeConfigDiffParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let sandbox = extract_sandbox_context(&ctx)?;
        match self
            .config_tx
            .propose_and_apply(
                self.backend.as_ref(),
                self.approval_gate.as_ref(),
                &sandbox,
                &params.target_file,
                &params.unified_diff,
                &params.summary,
            )
            .await
        {
            Ok(applied) => Ok(CallToolResult::success(vec![ContentBlock::json(applied)?])),
            Err(
                err @ (ConfigTxError::PathViolation(_)
                | ConfigTxError::DiffError(_)
                | ConfigTxError::ValidationFailed(_)
                | ConfigTxError::ApprovalDenied(_)),
            ) => Ok(CallToolResult::error(vec![ContentBlock::text(
                err.to_string(),
            )])),
            Err(ConfigTxError::Internal(err)) => {
                Err(ErrorData::internal_error(err.to_string(), None))
            }
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ChinstrapMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Chinstrap OS host-authoritative desktop control plane. Caller identity is derived strictly from the registered Authorization bearer token.",
        )
    }
}

async fn bearer_auth_middleware(
    State(registry): State<SandboxRegistry>,
    mut req: Request,
    next: Next,
) -> Response {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|val| val.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let Some(token) = token else {
        return unauthorized_response("missing or malformed Authorization Bearer header");
    };

    let Some(sandbox_ctx) = registry.lookup_by_token(token) else {
        return unauthorized_response("invalid or revoked bearer token");
    };

    req.extensions_mut().insert(sandbox_ctx);
    next.run(req).await
}

fn unauthorized_response(message: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            "Bearer realm=\"chinstrap-agentd\"",
        )],
        Json(json!({ "error": message })),
    )
        .into_response()
}

/// Build the Axum router serving `/mcp` and `/llm/v1/*` behind bearer-token authentication.
pub fn build_mcp_router(
    registry: SandboxRegistry,
    backend: Arc<dyn DesktopBackend>,
    config_tx: Arc<ConfigTxManager>,
    approval_gate: Arc<dyn ApprovalGate>,
    extra_allowed_hosts: Vec<String>,
    upstream_llm_url: String,
    ct: CancellationToken,
) -> Router {
    let mut allowed_hosts: Vec<String> = DEFAULT_ALLOWED_HOSTS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for host in extra_allowed_hosts {
        if !host.trim().is_empty() && !allowed_hosts.iter().any(|h| h == &host) {
            allowed_hosts.push(host);
        }
    }

    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(allowed_hosts)
        .with_cancellation_token(ct);

    let session_manager = Arc::new(LocalSessionManager::default());
    let server_template = ChinstrapMcpServer::new(backend, config_tx, approval_gate);

    let service: StreamableHttpService<ChinstrapMcpServer, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(server_template.clone()), session_manager, config);

    Router::new()
        .route_service("/mcp", service)
        .nest("/llm/v1", build_llm_proxy_router(upstream_llm_url))
        .layer(middleware::from_fn_with_state(
            registry,
            bearer_auth_middleware,
        ))
}

/// Bind the TCP listener on `bind_addr` and return the actual bound address plus the server future.
#[allow(clippy::too_many_arguments)]
pub async fn bind_mcp_server(
    bind_addr: SocketAddr,
    registry: SandboxRegistry,
    backend: Arc<dyn DesktopBackend>,
    config_tx: Arc<ConfigTxManager>,
    approval_gate: Arc<dyn ApprovalGate>,
    extra_allowed_hosts: Vec<String>,
    upstream_llm_url: String,
    ct: CancellationToken,
) -> anyhow::Result<(
    SocketAddr,
    impl std::future::Future<Output = anyhow::Result<()>> + Send,
)> {
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let router = build_mcp_router(
        registry,
        backend,
        config_tx,
        approval_gate,
        extra_allowed_hosts,
        upstream_llm_url,
        ct.clone(),
    );

    let serve_fut = async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                ct.cancelled_owned().await;
            })
            .await?;
        Ok(())
    };

    Ok((local_addr, serve_fut))
}
