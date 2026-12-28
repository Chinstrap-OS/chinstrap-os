//! Host-only JSON-over-Unix-socket control RPC (`$XDG_RUNTIME_DIR/chinstrap/control.sock`).

use crate::approval::{ApprovalDecision, ApprovalQueue, ApprovalRequest};
use crate::registry::{SandboxContext, SandboxRegistry};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// Shared state backing the host control socket.
pub struct ControlState {
    pub registry: SandboxRegistry,
    pub approval_queue: ApprovalQueue,
    pub mcp_url: String,
}

/// Requests accepted over the host-only control Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    RegisterSandbox {
        instance_id: String,
        workspace: PathBuf,
        image: String,
    },
    UnregisterSandbox {
        instance_id: String,
    },
    ListSandboxes,
    ListApprovals,
    DecideApproval {
        request_id: String,
        approved: bool,
        #[serde(default)]
        reason: Option<String>,
    },
}

/// Responses emitted over the host-only control Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ControlResponse {
    Registered {
        mcp_url: String,
        bearer_token: String,
    },
    Unregistered {
        removed: bool,
    },
    Sandboxes {
        sandboxes: Vec<SandboxContext>,
    },
    Approvals {
        pending: Vec<ApprovalRequest>,
    },
    ApprovalDecided {
        request_id: String,
        decided: bool,
    },
    Error {
        message: String,
    },
}

/// Dispatch a single control socket RPC request.
pub fn handle_control_request(state: &ControlState, req: ControlRequest) -> ControlResponse {
    match req {
        ControlRequest::RegisterSandbox {
            instance_id,
            workspace,
            image,
        } => match state.registry.register(instance_id, workspace, image) {
            Ok(bearer_token) => ControlResponse::Registered {
                mcp_url: state.mcp_url.clone(),
                bearer_token,
            },
            Err(err) => ControlResponse::Error {
                message: err.to_string(),
            },
        },
        ControlRequest::UnregisterSandbox { instance_id } => {
            let removed = state.registry.unregister(&instance_id);
            ControlResponse::Unregistered { removed }
        }
        ControlRequest::ListSandboxes => ControlResponse::Sandboxes {
            sandboxes: state.registry.list(),
        },
        ControlRequest::ListApprovals => ControlResponse::Approvals {
            pending: state.approval_queue.list(),
        },
        ControlRequest::DecideApproval {
            request_id,
            approved,
            reason,
        } => {
            let decision = if approved {
                ApprovalDecision::Approved
            } else {
                ApprovalDecision::Denied { reason }
            };
            let decided = state.approval_queue.decide(&request_id, decision);
            ControlResponse::ApprovalDecided {
                request_id,
                decided,
            }
        }
    }
}

/// Bind and serve the host-only control socket with `0700` parent directory and `0600` socket mode.
pub async fn serve_control_socket(
    socket_path: &Path,
    state: Arc<ControlState>,
    ct: CancellationToken,
) -> Result<()> {
    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to chmod socket dir {}", parent.display()))?;
    }
    if socket_path.exists() {
        tokio::fs::remove_file(socket_path).await?;
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("failed to bind control socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to chmod control socket {}", socket_path.display()))?;

    info!(socket = %socket_path.display(), "host control socket listening");

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let conn_state = Arc::clone(&state);
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(stream, conn_state).await {
                                warn!(error = %err, "control socket client ended with error");
                            }
                        });
                    }
                    Err(err) => {
                        error!(error = %err, "failed to accept control socket connection");
                    }
                }
            }
            () = ct.cancelled() => {
                info!("shutting down host control socket");
                let _ = tokio::fs::remove_file(socket_path).await;
                break;
            }
        }
    }

    Ok(())
}

async fn handle_connection(stream: UnixStream, state: Arc<ControlState>) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<ControlRequest>(&line) {
            Ok(req) => handle_control_request(&state, req),
            Err(err) => ControlResponse::Error {
                message: format!("invalid control request: {err}"),
            },
        };
        let encoded = serde_json::to_string(&response)?;
        writer.write_all(encoded.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
    }

    Ok(())
}

/// Send a single request to the host control socket and parse the response.
pub async fn send_control_request(
    socket_path: &Path,
    req: &ControlRequest,
) -> Result<ControlResponse> {
    let stream = UnixStream::connect(socket_path)
        .await
        .with_context(|| format!("failed to connect to control socket {}", socket_path.display()))?;
    let (reader, mut writer) = stream.into_split();
    let encoded = serde_json::to_string(req)?;
    writer.write_all(encoded.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;

    let mut lines = BufReader::new(reader).lines();
    let line = lines
        .next_line()
        .await?
        .context("control socket closed before returning a response")?;
    let resp: ControlResponse =
        serde_json::from_str(&line).context("failed to parse control socket response")?;
    Ok(resp)
}
