//! Host-only JSON-over-Unix-socket control RPC (`$XDG_RUNTIME_DIR/chinstrap/control.sock`).

use crate::approval::{ApprovalDecision, ApprovalQueue, ApprovalRequest};
use crate::backend::DesktopBackend;
use crate::config_tx::ConfigTxManager;
use crate::crash_watcher::launch_crash_triage;
use crate::registry::{SandboxContext, SandboxKind, SandboxRegistration, SandboxRegistry};
use crate::theme::{detect_polarity, ThemePolarity, ThemeSwitchResult};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// Shared state backing the host control socket.
pub struct ControlState {
    pub backend: Arc<dyn DesktopBackend>,
    pub config_tx: Option<Arc<ConfigTxManager>>,
    pub registry: SandboxRegistry,
    pub approval_queue: ApprovalQueue,
    pub mcp_url: String,
    pub llm_base_url: String,
    pub egress_proxy_url: Option<String>,
    pub crashes_dir: PathBuf,
    pub triage_profile: String,
}

/// Requests accepted over the host-only control Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    RegisterSandbox {
        instance_id: String,
        #[serde(default)]
        kind: SandboxKind,
        #[serde(default)]
        app_id: Option<String>,
        #[serde(default)]
        workspace: Option<PathBuf>,
        image: String,
        #[serde(default)]
        container_name: Option<String>,
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        egress_profile: Option<String>,
    },
    UnregisterSandbox {
        instance_id: String,
    },
    KillSandbox {
        instance_id: String,
    },
    TriageCrash {
        crash_id: String,
    },
    SetSandboxBorder {
        app_id: String,
        hex_color: String,
    },
    ListSandboxes,
    ListApprovals,
    DecideApproval {
        request_id: String,
        approved: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    GetThemePolarity,
    SetThemePolarity {
        polarity: ThemePolarity,
    },
}

/// Responses emitted over the host-only control Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ControlResponse {
    Registered {
        mcp_url: String,
        llm_base_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        egress_proxy_url: Option<String>,
        bearer_token: String,
    },
    Unregistered {
        removed: bool,
    },
    Killed {
        killed: bool,
    },
    TriageStarted {
        crash_id: String,
        crash_dir: PathBuf,
    },
    BorderSet {
        app_id: String,
        hex_color: String,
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
    ThemePolarity {
        polarity: ThemePolarity,
    },
    ThemeSwitched {
        result: ThemeSwitchResult,
    },
    Error {
        message: String,
    },
}

/// Validate that a border color is `#RRGGBB` or `#RRGGBBAA`.
pub fn is_valid_hex_color(color: &str) -> bool {
    let Some(hex) = color.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Dispatch a single control socket RPC request.
pub async fn handle_control_request(state: &ControlState, req: ControlRequest) -> ControlResponse {
    match req {
        ControlRequest::RegisterSandbox {
            instance_id,
            kind,
            app_id,
            workspace,
            image,
            container_name,
            pid,
            egress_profile,
        } => match state.registry.register(SandboxRegistration {
            instance_id,
            kind,
            app_id,
            image,
            workspace,
            container_name,
            pid,
            egress_profile,
        }) {
            Ok(bearer_token) => ControlResponse::Registered {
                mcp_url: state.mcp_url.clone(),
                llm_base_url: state.llm_base_url.clone(),
                egress_proxy_url: state.egress_proxy_url.clone(),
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
        ControlRequest::KillSandbox { instance_id } => {
            let Some(ctx) = state.registry.take(&instance_id) else {
                return ControlResponse::Killed { killed: false };
            };
            info!(
                instance_id = %ctx.instance_id,
                kind = %ctx.kind,
                container = ?ctx.container_name,
                pid = ?ctx.pid,
                "revoked sandbox token; terminating workload"
            );
            terminate_sandbox(&ctx).await;
            ControlResponse::Killed { killed: true }
        }
        ControlRequest::TriageCrash { crash_id } => {
            match launch_crash_triage(&state.crashes_dir, &crash_id, &state.triage_profile).await {
                Ok(crash_dir) => ControlResponse::TriageStarted {
                    crash_id,
                    crash_dir,
                },
                Err(err) => ControlResponse::Error {
                    message: format!("triage_crash failed: {err}"),
                },
            }
        }
        ControlRequest::SetSandboxBorder { app_id, hex_color } => {
            if app_id.trim().is_empty() {
                return ControlResponse::Error {
                    message: "app_id must not be empty".into(),
                };
            }
            if !is_valid_hex_color(&hex_color) {
                return ControlResponse::Error {
                    message: format!(
                        "invalid hex color '{hex_color}': expected #RRGGBB or #RRGGBBAA"
                    ),
                };
            }
            match state.backend.set_sandbox_border(&app_id, &hex_color).await {
                Ok(()) => ControlResponse::BorderSet { app_id, hex_color },
                Err(err) => ControlResponse::Error {
                    message: format!("set_sandbox_border failed: {err}"),
                },
            }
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
        ControlRequest::GetThemePolarity => {
            let polarity = state
                .config_tx
                .as_ref()
                .map(|tx| detect_polarity(tx.config_dir()))
                .unwrap_or(ThemePolarity::Dark);
            ControlResponse::ThemePolarity { polarity }
        }
        ControlRequest::SetThemePolarity { polarity } => {
            let Some(tx) = state.config_tx.as_ref() else {
                return ControlResponse::Error {
                    message: "config transaction manager unavailable".into(),
                };
            };
            match tx
                .set_theme_polarity(state.backend.as_ref(), polarity)
                .await
            {
                Ok(result) => ControlResponse::ThemeSwitched { result },
                Err(err) => ControlResponse::Error {
                    message: format!("set_theme_polarity failed: {err}"),
                },
            }
        }
    }
}

async fn terminate_sandbox(ctx: &SandboxContext) {
    let mut container_killed = false;
    if let Some(name) = ctx.container_name.as_deref() {
        match Command::new("podman").args(["kill", name]).output().await {
            Ok(out) if out.status.success() => {
                container_killed = true;
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                warn!(
                    instance_id = %ctx.instance_id,
                    container = name,
                    status = %out.status,
                    stderr = %stderr.trim(),
                    "podman kill did not succeed; falling back to tracked PID"
                );
            }
            Err(err) => {
                warn!(
                    instance_id = %ctx.instance_id,
                    container = name,
                    error = %err,
                    "failed to spawn podman kill; falling back to tracked PID"
                );
            }
        }
    }

    if !container_killed {
        if let Some(pid) = ctx.pid {
            // Refuse to signal PID 0, init (PID 1), or ourselves.
            if pid > 1 && pid != std::process::id() {
                let target = pid as libc::pid_t;
                unsafe { libc::kill(target, libc::SIGTERM) };
                for _ in 0..5 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if unsafe { libc::kill(target, 0) } != 0 {
                        return;
                    }
                }
                unsafe { libc::kill(target, libc::SIGKILL) };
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
            Ok(req) => handle_control_request(&state, req).await,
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
    let stream = UnixStream::connect(socket_path).await.with_context(|| {
        format!(
            "failed to connect to control socket {}",
            socket_path.display()
        )
    })?;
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
