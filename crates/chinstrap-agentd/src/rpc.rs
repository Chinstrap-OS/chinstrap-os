//! JSON-RPC 2.0 / MCP handler and Unix domain socket server.

use crate::backend::DesktopBackend;
use crate::snapshot::snapshot_config_dir;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tracing::{error, info, warn};

static NEXT_PROPOSAL_ID: AtomicU64 = AtomicU64::new(1);

/// Shared daemon state injected into each RPC connection.
pub struct RpcState {
    pub backend: Arc<dyn DesktopBackend>,
    pub config_dir: PathBuf,
}

/// Incoming JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct RpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Outgoing JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ProposeConfigDiffParams {
    path: String,
    proposed_content: String,
    #[serde(default)]
    rationale: Option<String>,
}

/// Dispatch a single JSON-RPC / MCP request.
pub async fn handle_request(state: &RpcState, req: RpcRequest) -> RpcResponse {
    match req.method.as_str() {
        "desktop.get_active_backend" => RpcResponse::ok(
            req.id,
            json!({
                "backend": state.backend.name(),
            }),
        ),
        "desktop.list_windows" => match state.backend.list_windows().await {
            Ok(windows) => RpcResponse::ok(
                req.id,
                json!({
                    "backend": state.backend.name(),
                    "windows": windows,
                }),
            ),
            Err(err) => RpcResponse::err(req.id, -32000, format!("list_windows failed: {err}"), None),
        },
        "desktop.propose_config_diff" => handle_propose_config_diff(state, req.id, req.params).await,
        "initialize" => RpcResponse::ok(
            req.id,
            json!({
                "protocolVersion": "2024-11-05",
                "serverInfo": {
                    "name": "chinstrap-agentd",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "tools": {}
                }
            }),
        ),
        "tools/list" => RpcResponse::ok(
            req.id,
            json!({
                "tools": [
                    {
                        "name": "desktop.get_active_backend",
                        "description": "Return the active desktop backend (cosmic, niri, or sway)."
                    },
                    {
                        "name": "desktop.list_windows",
                        "description": "List mapped windows visible to the active compositor."
                    },
                    {
                        "name": "desktop.propose_config_diff",
                        "description": "Validate a proposed config, snapshot ~/.config in Git, and log an approval-gate hook."
                    }
                ]
            }),
        ),
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if name == "tools/call" || name.is_empty() {
                return RpcResponse::err(req.id, -32602, "missing tool name in tools/call", None);
            }
            Box::pin(handle_request(
                state,
                RpcRequest {
                    jsonrpc: req.jsonrpc,
                    id: req.id,
                    method: name,
                    params: arguments,
                },
            ))
            .await
        }
        other => RpcResponse::err(req.id, -32601, format!("method not found: {other}"), None),
    }
}

async fn handle_propose_config_diff(state: &RpcState, id: Value, params: Value) -> RpcResponse {
    let parsed: ProposeConfigDiffParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(err) => {
            return RpcResponse::err(id, -32602, format!("invalid params: {err}"), None);
        }
    };

    let rel_path = Path::new(&parsed.path);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return RpcResponse::err(
            id,
            -32602,
            "path must be relative to ~/.config without '..' traversal",
            None,
        );
    }

    let target_path = state.config_dir.join(rel_path);
    let validation = match state
        .backend
        .validate_config(rel_path, &parsed.proposed_content)
        .await
    {
        Ok(v) => v,
        Err(err) => {
            return RpcResponse::err(id, -32001, format!("validation error: {err}"), None);
        }
    };

    if !validation.valid {
        return RpcResponse::err(
            id,
            -32002,
            "proposed configuration failed syntax validation",
            Some(json!({ "diagnostics": validation.diagnostics })),
        );
    }

    let reason = parsed
        .rationale
        .as_deref()
        .unwrap_or("before desktop.propose_config_diff");
    let snapshot = match snapshot_config_dir(&state.config_dir, reason).await {
        Ok(s) => s,
        Err(err) => {
            return RpcResponse::err(id, -32003, format!("git snapshot failed: {err}"), None);
        }
    };

    let existing = tokio::fs::read_to_string(&target_path)
        .await
        .unwrap_or_default();
    let diff_summary = summarize_line_diff(&existing, &parsed.proposed_content);
    let proposal_id = format!(
        "prop-{}",
        NEXT_PROPOSAL_ID.fetch_add(1, Ordering::Relaxed)
    );

    // Approval-gate hook: never mutate live user configs without explicit approval.
    info!(
        hook = "APPROVAL_GATE",
        proposal_id = %proposal_id,
        backend = state.backend.name(),
        target = %target_path.display(),
        snapshot_commit = %snapshot.commit_sha,
        rationale = %parsed.rationale.as_deref().unwrap_or("(none)"),
        added_lines = diff_summary.added_lines,
        removed_lines = diff_summary.removed_lines,
        "Validated config diff staged for explicit user approval"
    );

    RpcResponse::ok(
        id,
        json!({
            "proposal_id": proposal_id,
            "status": "pending_approval",
            "applied": false,
            "backend": state.backend.name(),
            "target_path": target_path.to_string_lossy(),
            "snapshot": snapshot,
            "diff_summary": diff_summary,
        }),
    )
}

#[derive(Debug, Clone, Serialize)]
struct DiffSummary {
    existing_lines: usize,
    proposed_lines: usize,
    added_lines: usize,
    removed_lines: usize,
}

fn summarize_line_diff(existing: &str, proposed: &str) -> DiffSummary {
    let old_lines: Vec<&str> = existing.lines().collect();
    let new_lines: Vec<&str> = proposed.lines().collect();

    let mut common_prefix = 0usize;
    while common_prefix < old_lines.len()
        && common_prefix < new_lines.len()
        && old_lines[common_prefix] == new_lines[common_prefix]
    {
        common_prefix += 1;
    }

    let mut common_suffix = 0usize;
    while common_suffix < old_lines.len() - common_prefix
        && common_suffix < new_lines.len() - common_prefix
        && old_lines[old_lines.len() - 1 - common_suffix]
            == new_lines[new_lines.len() - 1 - common_suffix]
    {
        common_suffix += 1;
    }

    DiffSummary {
        existing_lines: old_lines.len(),
        proposed_lines: new_lines.len(),
        removed_lines: old_lines.len() - common_prefix - common_suffix,
        added_lines: new_lines.len() - common_prefix - common_suffix,
    }
}

/// Bind a Unix domain socket and serve newline-delimited JSON-RPC connections.
pub async fn serve_unix_socket(socket_path: &Path, state: Arc<RpcState>) -> Result<()> {
    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if socket_path.exists() {
        tokio::fs::remove_file(socket_path).await?;
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("failed to bind Unix socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to chmod socket {}", socket_path.display()))?;

    info!(socket = %socket_path.display(), backend = state.backend.name(), "chinstrap-agentd listening");

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let conn_state = Arc::clone(&state);
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(stream, conn_state).await {
                                warn!(error = %err, "RPC client connection ended with error");
                            }
                        });
                    }
                    Err(err) => {
                        error!(error = %err, "failed to accept Unix socket connection");
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("received shutdown signal, removing socket");
                let _ = tokio::fs::remove_file(socket_path).await;
                break;
            }
        }
    }

    Ok(())
}

async fn handle_connection(stream: UnixStream, state: Arc<RpcState>) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<RpcRequest>(&line) {
            Ok(req) => handle_request(&state, req).await,
            Err(err) => RpcResponse::err(Value::Null, -32700, format!("parse error: {err}"), None),
        };
        let encoded = serde_json::to_string(&response)?;
        writer.write_all(encoded.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::CosmicBackend;

    #[tokio::test]
    async fn get_active_backend_returns_cosmic() {
        let dir = tempfile::tempdir().unwrap();
        let state = RpcState {
            backend: Arc::new(CosmicBackend),
            config_dir: dir.path().to_path_buf(),
        };

        let resp = handle_request(
            &state,
            RpcRequest {
                jsonrpc: Some("2.0".into()),
                id: json!(1),
                method: "desktop.get_active_backend".into(),
                params: json!({}),
            },
        )
        .await;

        assert!(resp.error.is_none());
        assert_eq!(resp.result.unwrap()["backend"], "cosmic");
    }

    #[tokio::test]
    async fn propose_config_diff_validates_and_snapshots_without_mutating() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("cosmic/com.system76.CosmicComp/v1/autotile");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "(enabled: false)\n").unwrap();

        let state = RpcState {
            backend: Arc::new(CosmicBackend),
            config_dir: dir.path().to_path_buf(),
        };

        let ok_resp = handle_request(
            &state,
            RpcRequest {
                jsonrpc: Some("2.0".into()),
                id: json!(2),
                method: "desktop.propose_config_diff".into(),
                params: json!({
                    "path": "cosmic/com.system76.CosmicComp/v1/autotile",
                    "proposed_content": "(enabled: true)\n",
                    "rationale": "Enable opt-in auto-tiling"
                }),
            },
        )
        .await;
        assert!(ok_resp.error.is_none(), "expected ok response: {ok_resp:?}");
        let result = ok_resp.result.unwrap();
        assert_eq!(result["status"], "pending_approval");
        assert_eq!(result["applied"], false);
        assert!(dir.path().join(".git").exists(), "expected git snapshot repo");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "(enabled: false)\n",
            "live config must not be overwritten before approval"
        );

        let bad_resp = handle_request(
            &state,
            RpcRequest {
                jsonrpc: Some("2.0".into()),
                id: json!(3),
                method: "desktop.propose_config_diff".into(),
                params: json!({
                    "path": "cosmic/com.system76.CosmicComp/v1/autotile",
                    "proposed_content": "(enabled: [broken"
                }),
            },
        )
        .await;
        assert!(bad_resp.error.is_some());
        assert_eq!(bad_resp.error.unwrap().code, -32002);
    }

    #[test]
    fn default_niri_skel_config_is_valid_kdl() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let kdl_path = manifest_dir.join("../../system_files/etc/skel/.config/niri/config.kdl");
        let content = std::fs::read_to_string(&kdl_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", kdl_path.display()));
        content
            .parse::<kdl::KdlDocument>()
            .unwrap_or_else(|e| panic!("invalid KDL in {}: {e}", kdl_path.display()));
    }
}
