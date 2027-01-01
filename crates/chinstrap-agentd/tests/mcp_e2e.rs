use anyhow::Result;
use async_trait::async_trait;
use chinstrap_agentd::approval::{ApprovalQueue, MockApprovalGate};
use chinstrap_agentd::backend::{
    CosmicBackend, DesktopBackend, TilingMode, ValidationResult, WindowInfo,
};
use chinstrap_agentd::config_tx::ConfigTxManager;
use chinstrap_agentd::control::{
    send_control_request, serve_control_socket, ControlRequest, ControlResponse, ControlState,
};
use chinstrap_agentd::mcp::bind_mcp_server;
use chinstrap_agentd::registry::{SandboxKind, SandboxRegistry};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

struct RecordingCosmicBackend {
    reloads: Arc<AtomicUsize>,
    tiling_modes: Arc<Mutex<Vec<TilingMode>>>,
    borders: Arc<Mutex<Vec<(String, String)>>>,
}

#[async_trait]
impl DesktopBackend for RecordingCosmicBackend {
    fn name(&self) -> &'static str {
        "cosmic"
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(vec![WindowInfo {
            id: "win-1".into(),
            app_id: "org.example.Terminal".into(),
            title: "Terminal".into(),
            workspace: Some("1".into()),
            focused: true,
        }])
    }

    async fn set_tiling_mode(&self, mode: TilingMode) -> Result<()> {
        self.tiling_modes.lock().unwrap().push(mode);
        Ok(())
    }

    async fn validate_config(&self, staged_path: &Path) -> Result<ValidationResult> {
        CosmicBackend.validate_config(staged_path).await
    }

    async fn reload(&self) -> Result<()> {
        self.reloads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn set_sandbox_border(&self, window_id: &str, color: &str) -> Result<()> {
        self.borders
            .lock()
            .unwrap()
            .push((window_id.to_string(), color.to_string()));
        Ok(())
    }
}

fn parse_mcp_json_response(body: &str, content_type: &str) -> Value {
    if content_type.contains("text/event-stream") {
        for line in body.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if !trimmed.is_empty() {
                    return serde_json::from_str(trimmed).unwrap_or_else(|e| {
                        panic!("failed to parse SSE JSON payload '{trimmed}': {e}")
                    });
                }
            }
        }
        panic!("no SSE data frame found in body: {body}");
    }
    serde_json::from_str(body)
        .unwrap_or_else(|e| panic!("failed to parse JSON response '{body}': {e}"))
}

async fn mcp_post(
    client: &reqwest::Client,
    url: &str,
    host_header: &str,
    token: Option<&str>,
    session_id: Option<&str>,
    payload: &Value,
) -> reqwest::Response {
    let mut req = client
        .post(url)
        .header(HOST, host_header)
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .json(payload);
    if let Some(tok) = token {
        req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(sid) = session_id {
        req = req
            .header("Mcp-Session-Id", sid)
            .header("MCP-Protocol-Version", "2025-03-26");
    }
    req.send().await.expect("HTTP request failed")
}

struct McpTestClient {
    client: reqwest::Client,
    url: String,
    host_header: String,
    token: String,
    session_id: String,
}

impl McpTestClient {
    async fn call_tool(&self, id: u64, tool_name: &str, arguments: Value) -> Value {
        let resp = mcp_post(
            &self.client,
            &self.url,
            &self.host_header,
            Some(&self.token),
            Some(&self.session_id),
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": arguments,
                }
            }),
        )
        .await;
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = resp.text().await.unwrap();
        let rpc = parse_mcp_json_response(&body, &ctype);
        assert!(
            rpc.get("error").is_none(),
            "unexpected JSON-RPC protocol error for {tool_name}: {rpc}"
        );
        rpc["result"].clone()
    }
}

#[tokio::test]
async fn end_to_end_control_socket_rmcp_auth_diff_snapshot_rollback_and_revoke() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path().join("config");
    let history_dir = tmp.path().join("history.git");
    let control_sock = tmp.path().join("run").join("control.sock");
    let outside_dir = tmp.path().join("outside");

    let target_file = config_dir.join("cosmic/com.system76.CosmicComp/v1/autotile");
    std::fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    std::fs::write(&target_file, "(enabled: false)\n").unwrap();

    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_secret = outside_dir.join("secret.ron");
    std::fs::write(&outside_secret, "(secret: true)\n").unwrap();
    let symlink_escape = config_dir.join("cosmic/escape.ron");
    std::os::unix::fs::symlink(&outside_secret, &symlink_escape).unwrap();

    let reloads = Arc::new(AtomicUsize::new(0));
    let tiling_modes = Arc::new(Mutex::new(Vec::new()));
    let borders = Arc::new(Mutex::new(Vec::new()));
    let backend: Arc<dyn DesktopBackend> = Arc::new(RecordingCosmicBackend {
        reloads: Arc::clone(&reloads),
        tiling_modes: Arc::clone(&tiling_modes),
        borders: Arc::clone(&borders),
    });

    let registry = SandboxRegistry::new();
    let approval_queue = ApprovalQueue::new();
    let approval_gate = Arc::new(MockApprovalGate::approve_all());
    let approval_gate_trait: Arc<dyn chinstrap_agentd::approval::ApprovalGate> =
        approval_gate.clone();
    let config_tx = Arc::new(ConfigTxManager::new(
        config_dir.clone(),
        history_dir.clone(),
    ));

    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    let upstream_app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(|| async { axum::Json(json!({"data": [{"id": "mock-local"}]})) }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream_app).await;
    });
    let upstream_llm_url = format!("http://{upstream_addr}");

    let ct = CancellationToken::new();
    let (addr, mcp_fut) = bind_mcp_server(
        "127.0.0.1:0".parse().unwrap(),
        registry.clone(),
        Arc::clone(&backend),
        Arc::clone(&config_tx),
        approval_gate_trait,
        vec![],
        upstream_llm_url,
        ct.clone(),
    )
    .await
    .unwrap();
    let mcp_url = format!("http://{addr}/mcp");
    let llm_base_url = format!("http://{addr}/llm/v1");
    let guest_host_header = format!("host.containers.internal:{}", addr.port());

    let control_state = Arc::new(ControlState {
        backend: Arc::clone(&backend),
        config_tx: Some(Arc::clone(&config_tx)),
        registry,
        approval_queue,
        mcp_url: mcp_url.clone(),
        llm_base_url: llm_base_url.clone(),
        egress_proxy_url: Some("http://127.0.0.1:5201".into()),
        crashes_dir: tmp.path().join("crashes"),
        triage_profile: "default".into(),
    });
    let control_sock_srv = control_sock.clone();
    let control_ct = ct.clone();
    let control_task = tokio::spawn(async move {
        serve_control_socket(&control_sock_srv, control_state, control_ct).await
    });
    let mcp_task = tokio::spawn(mcp_fut);

    // Wait briefly for control socket to bind.
    for _ in 0..50 {
        if control_sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(control_sock.exists(), "control socket failed to bind");

    // 1. Register sandbox over control socket.
    let reg_resp = send_control_request(
        &control_sock,
        &ControlRequest::RegisterSandbox {
            instance_id: "sandbox-e2e-42".into(),
            kind: SandboxKind::Agent,
            app_id: None,
            workspace: Some("/home/dev/project".into()),
            image: "ghcr.io/chinstrap-os/agent:e2e".into(),
            container_name: Some("chinstrap-agent-sandbox-e2e-42".into()),
            pid: Some(99999),
            egress_profile: Some("dev-default".into()),
        },
    )
    .await
    .unwrap();
    let bearer_token = match reg_resp {
        ControlResponse::Registered {
            mcp_url: url,
            llm_base_url: llm_url,
            egress_proxy_url,
            bearer_token,
        } => {
            assert_eq!(url, mcp_url);
            assert_eq!(llm_url, llm_base_url);
            assert_eq!(egress_proxy_url.as_deref(), Some("http://127.0.0.1:5201"));
            assert_eq!(bearer_token.len(), 64);
            bearer_token
        }
        other => panic!("unexpected register response: {other:?}"),
    };

    // Verify list_sandboxes reports the active sandbox.
    match send_control_request(&control_sock, &ControlRequest::ListSandboxes)
        .await
        .unwrap()
    {
        ControlResponse::Sandboxes { sandboxes } => {
            assert_eq!(sandboxes.len(), 1);
            assert_eq!(sandboxes[0].instance_id, "sandbox-e2e-42");
        }
        other => panic!("unexpected list_sandboxes response: {other:?}"),
    }

    let client = reqwest::Client::new();
    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "e2e-client", "version": "0.1.0" }
        }
    });

    // 2. Reject missing & invalid bearer tokens with 401.
    let unauth = mcp_post(
        &client,
        &mcp_url,
        &guest_host_header,
        None,
        None,
        &init_payload,
    )
    .await;
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    let bad_tok = mcp_post(
        &client,
        &mcp_url,
        &guest_host_header,
        Some("wrong-token"),
        None,
        &init_payload,
    )
    .await;
    assert_eq!(bad_tok.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Verify /llm/v1/* enforces the exact same bearer-token auth middleware.
    let no_proxy_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let llm_unauth = no_proxy_client
        .get(format!("{llm_base_url}/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(llm_unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    let llm_bad = no_proxy_client
        .get(format!("{llm_base_url}/models"))
        .bearer_auth("wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(llm_bad.status(), reqwest::StatusCode::UNAUTHORIZED);

    let llm_ok = no_proxy_client
        .get(format!("{llm_base_url}/models"))
        .bearer_auth(&bearer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(llm_ok.status(), reqwest::StatusCode::OK);
    let llm_body: Value = llm_ok.json().await.unwrap();
    assert_eq!(llm_body["data"][0]["id"], "mock-local");

    // 3. Valid token + host.containers.internal Host header succeeds with 200.
    let init_resp = mcp_post(
        &client,
        &mcp_url,
        &guest_host_header,
        Some(&bearer_token),
        None,
        &init_payload,
    )
    .await;
    assert_eq!(init_resp.status(), reqwest::StatusCode::OK);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .expect("missing mcp-session-id header")
        .to_str()
        .unwrap()
        .to_string();

    let notif_resp = mcp_post(
        &client,
        &mcp_url,
        &guest_host_header,
        Some(&bearer_token),
        Some(&session_id),
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;
    assert!(notif_resp.status().is_success());

    let mcp = McpTestClient {
        client: client.clone(),
        url: mcp_url.clone(),
        host_header: guest_host_header.clone(),
        token: bearer_token.clone(),
        session_id: session_id.clone(),
    };

    // 4. Verify sandbox_info derives identity strictly from token.
    let info_res = mcp
        .call_tool(2, "sandbox_info", json!({ "instance_id": "spoofed-id" }))
        .await;
    assert_eq!(info_res["isError"], false);
    let info_json: Value =
        serde_json::from_str(info_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info_json["instance_id"], "sandbox-e2e-42");
    assert_eq!(info_json["workspace"], "/home/dev/project");
    assert_eq!(info_json["backend"], "cosmic");

    // desktop_get_active_backend
    let backend_res = mcp
        .call_tool(3, "desktop_get_active_backend", json!({}))
        .await;
    assert_eq!(backend_res["isError"], false);
    assert_eq!(backend_res["content"][0]["text"], "cosmic");

    // desktop_list_windows
    let windows_res = mcp.call_tool(4, "desktop_list_windows", json!({})).await;
    assert_eq!(windows_res["isError"], false);
    let windows_json: Value =
        serde_json::from_str(windows_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(windows_json["windows"][0]["app_id"], "org.example.Terminal");

    // desktop_set_tiling_mode valid & invalid
    let tile_ok = mcp
        .call_tool(5, "desktop_set_tiling_mode", json!({ "mode": "tiled" }))
        .await;
    assert_eq!(tile_ok["isError"], false);
    assert_eq!(*tiling_modes.lock().unwrap(), vec![TilingMode::AutoTiling]);

    let tile_bad = mcp
        .call_tool(6, "desktop_set_tiling_mode", json!({ "mode": "mosaic" }))
        .await;
    assert_eq!(tile_bad["isError"], true);

    // 5a. Path traversal rejected.
    let trav = mcp
        .call_tool(
            7,
            "desktop_propose_config_diff",
            json!({
                "target_file": "cosmic/../../escape.ron",
                "unified_diff": "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n",
                "summary": "traversal attempt"
            }),
        )
        .await;
    assert_eq!(trav["isError"], true);

    // 5b. Symlink escape rejected.
    let sym = mcp
        .call_tool(
            8,
            "desktop_propose_config_diff",
            json!({
                "target_file": "cosmic/escape.ron",
                "unified_diff": "--- a/cosmic/escape.ron\n+++ b/cosmic/escape.ron\n@@ -1 +1 @@\n-(secret: true)\n+(secret: false)\n",
                "summary": "symlink escape attempt"
            }),
        )
        .await;
    assert_eq!(sym["isError"], true);
    assert_eq!(
        std::fs::read_to_string(&outside_secret).unwrap(),
        "(secret: true)\n"
    );

    // 5c. Invalid syntax rejected without invoking approval gate.
    let bad_ron = mcp
        .call_tool(
            9,
            "desktop_propose_config_diff",
            json!({
                "target_file": "cosmic/com.system76.CosmicComp/v1/autotile",
                "unified_diff": "--- a/cosmic/com.system76.CosmicComp/v1/autotile\n+++ b/cosmic/com.system76.CosmicComp/v1/autotile\n@@ -1 +1 @@\n-(enabled: false)\n+(enabled: [bad\n",
                "summary": "bad syntax"
            }),
        )
        .await;
    assert_eq!(bad_ron["isError"], true);
    assert!(approval_gate.recorded_requests().is_empty());

    // 5d. Valid diff approved, snapshotted, applied, committed, reloaded.
    let ok_diff = mcp
        .call_tool(
            10,
            "desktop_propose_config_diff",
            json!({
                "target_file": "cosmic/com.system76.CosmicComp/v1/autotile",
                "unified_diff": "--- a/cosmic/com.system76.CosmicComp/v1/autotile\n+++ b/cosmic/com.system76.CosmicComp/v1/autotile\n@@ -1 +1 @@\n-(enabled: false)\n+(enabled: true)\n",
                "summary": "Enable COSMIC autotiling"
            }),
        )
        .await;
    assert_eq!(ok_diff["isError"], false, "unexpected error: {ok_diff}");
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        "(enabled: true)\n"
    );
    assert_eq!(reloads.load(Ordering::SeqCst), 1);

    let recorded = approval_gate.recorded_requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].instance_id, "sandbox-e2e-42");
    assert_eq!(recorded[0].image, "ghcr.io/chinstrap-os/agent:e2e");

    // 6. Rollback restores previous state and reloads again.
    let rolled = config_tx.rollback(backend.as_ref(), 1).await.unwrap();
    assert_eq!(rolled.steps, 1);
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        "(enabled: false)\n"
    );
    assert_eq!(reloads.load(Ordering::SeqCst), 2);

    // 7. Unregister revokes token immediately.
    match send_control_request(
        &control_sock,
        &ControlRequest::UnregisterSandbox {
            instance_id: "sandbox-e2e-42".into(),
        },
    )
    .await
    .unwrap()
    {
        ControlResponse::Unregistered { removed: true } => {}
        other => panic!("unexpected unregister response: {other:?}"),
    }

    let revoked = mcp_post(
        &client,
        &mcp_url,
        &guest_host_header,
        Some(&bearer_token),
        Some(&session_id),
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "sandbox_info", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(revoked.status(), reqwest::StatusCode::UNAUTHORIZED);

    let llm_revoked = no_proxy_client
        .get(format!("{llm_base_url}/models"))
        .bearer_auth(&bearer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(llm_revoked.status(), reqwest::StatusCode::UNAUTHORIZED);

    ct.cancel();
    let _ = control_task.await;
    let _ = mcp_task.await;
}

#[tokio::test]
async fn kill_sandbox_revokes_token_and_set_border_delegates() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path().join("config");
    let history_dir = tmp.path().join("history.git");
    let control_sock = tmp.path().join("run").join("control.sock");
    std::fs::create_dir_all(&config_dir).unwrap();

    let borders = Arc::new(Mutex::new(Vec::new()));
    let backend: Arc<dyn DesktopBackend> = Arc::new(RecordingCosmicBackend {
        reloads: Arc::new(AtomicUsize::new(0)),
        tiling_modes: Arc::new(Mutex::new(Vec::new())),
        borders: Arc::clone(&borders),
    });

    let registry = SandboxRegistry::new();
    let approval_queue = ApprovalQueue::new();
    let approval_gate: Arc<dyn chinstrap_agentd::approval::ApprovalGate> =
        Arc::new(MockApprovalGate::approve_all());
    let config_tx = Arc::new(ConfigTxManager::new(config_dir, history_dir));

    let ct = CancellationToken::new();
    let (addr, mcp_fut) = bind_mcp_server(
        "127.0.0.1:0".parse().unwrap(),
        registry.clone(),
        Arc::clone(&backend),
        config_tx,
        approval_gate,
        vec![],
        "http://127.0.0.1:1".into(),
        ct.clone(),
    )
    .await
    .unwrap();
    let mcp_url = format!("http://{addr}/mcp");
    let llm_base_url = format!("http://{addr}/llm/v1");
    let host_header = format!("127.0.0.1:{}", addr.port());

    let control_state = Arc::new(ControlState {
        backend,
        config_tx: None,
        registry,
        approval_queue,
        mcp_url: mcp_url.clone(),
        llm_base_url,
        egress_proxy_url: None,
        crashes_dir: tmp.path().join("crashes"),
        triage_profile: "default".into(),
    });
    let control_sock_srv = control_sock.clone();
    let control_ct = ct.clone();
    let control_task = tokio::spawn(async move {
        serve_control_socket(&control_sock_srv, control_state, control_ct).await
    });
    let mcp_task = tokio::spawn(mcp_fut);

    for _ in 0..50 {
        if control_sock.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(control_sock.exists());

    // Register a GUI sandbox without a real container or live PID.
    let bearer_token = match send_control_request(
        &control_sock,
        &ControlRequest::RegisterSandbox {
            instance_id: "gui-kill-test".into(),
            kind: SandboxKind::Gui,
            app_id: Some("org.example.Browser".into()),
            workspace: None,
            image: "ghcr.io/chinstrap-os/browser:latest".into(),
            container_name: None,
            pid: None,
            egress_profile: None,
        },
    )
    .await
    .unwrap()
    {
        ControlResponse::Registered { bearer_token, .. } => bearer_token,
        other => panic!("unexpected register response: {other:?}"),
    };

    // set_sandbox_border validates color and delegates to backend.
    match send_control_request(
        &control_sock,
        &ControlRequest::SetSandboxBorder {
            app_id: "org.example.Browser".into(),
            hex_color: "#ff5500".into(),
        },
    )
    .await
    .unwrap()
    {
        ControlResponse::BorderSet { app_id, hex_color } => {
            assert_eq!(app_id, "org.example.Browser");
            assert_eq!(hex_color, "#ff5500");
        }
        other => panic!("unexpected border response: {other:?}"),
    }
    assert_eq!(
        *borders.lock().unwrap(),
        vec![("org.example.Browser".to_string(), "#ff5500".to_string())]
    );

    match send_control_request(
        &control_sock,
        &ControlRequest::SetSandboxBorder {
            app_id: "org.example.Browser".into(),
            hex_color: "not-a-color".into(),
        },
    )
    .await
    .unwrap()
    {
        ControlResponse::Error { .. } => {}
        other => panic!("expected error for invalid hex color, got {other:?}"),
    }

    // Token initially succeeds on /mcp initialize.
    let client = reqwest::Client::new();
    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "kill-test", "version": "0.1" }
        }
    });
    let init_resp = mcp_post(
        &client,
        &mcp_url,
        &host_header,
        Some(&bearer_token),
        None,
        &init_payload,
    )
    .await;
    assert_eq!(init_resp.status(), reqwest::StatusCode::OK);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // kill_sandbox returns killed: true and removes sandbox from list_sandboxes.
    match send_control_request(
        &control_sock,
        &ControlRequest::KillSandbox {
            instance_id: "gui-kill-test".into(),
        },
    )
    .await
    .unwrap()
    {
        ControlResponse::Killed { killed: true } => {}
        other => panic!("unexpected kill_sandbox response: {other:?}"),
    }

    // Killing again reports killed: false.
    match send_control_request(
        &control_sock,
        &ControlRequest::KillSandbox {
            instance_id: "gui-kill-test".into(),
        },
    )
    .await
    .unwrap()
    {
        ControlResponse::Killed { killed: false } => {}
        other => panic!("unexpected second kill_sandbox response: {other:?}"),
    }

    match send_control_request(&control_sock, &ControlRequest::ListSandboxes)
        .await
        .unwrap()
    {
        ControlResponse::Sandboxes { sandboxes } => assert!(sandboxes.is_empty()),
        other => panic!("unexpected list_sandboxes response: {other:?}"),
    }

    // Revoked token now returns 401 Unauthorized on /mcp.
    let after_kill = mcp_post(
        &client,
        &mcp_url,
        &host_header,
        Some(&bearer_token),
        Some(&session_id),
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "sandbox_info", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(after_kill.status(), reqwest::StatusCode::UNAUTHORIZED);

    ct.cancel();
    let _ = control_task.await;
    let _ = mcp_task.await;
}
