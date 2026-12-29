//! Async client for `chinstrap-agentd`'s host control Unix socket.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Active sandbox summary received from `control.sock`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SandboxInfo {
    pub instance_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub app_id: Option<String>,
    pub image: String,
    #[serde(default)]
    pub workspace: Option<PathBuf>,
    #[serde(default)]
    pub egress_profile: Option<String>,
    #[serde(default)]
    pub blocked_egress_count: u64,
}

/// Pending config approval summary received from `control.sock`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ApprovalInfo {
    pub request_id: String,
    pub instance_id: String,
    pub target_file: String,
    pub summary: String,
}

/// Combined state snapshot polled from `chinstrap-agentd`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlSnapshot {
    pub sandboxes: Vec<SandboxInfo>,
    pub approvals: Vec<ApprovalInfo>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest<'a> {
    ListSandboxes,
    ListApprovals,
    KillSandbox {
        instance_id: &'a str,
    },
    DecideApproval {
        request_id: &'a str,
        approved: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'a str>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ControlResponse {
    Sandboxes {
        sandboxes: Vec<SandboxInfo>,
    },
    Approvals {
        pending: Vec<ApprovalInfo>,
    },
    Killed {
        killed: bool,
    },
    ApprovalDecided {
        #[allow(dead_code)]
        request_id: String,
        decided: bool,
    },
    Error {
        message: String,
    },
}

/// Resolve the control socket path from `CHINSTRAP_CONTROL_SOCKET`, `XDG_RUNTIME_DIR`, or `/tmp`.
pub fn resolve_control_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("CHINSTRAP_CONTROL_SOCKET") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir)
            .join("chinstrap")
            .join("control.sock");
    }
    PathBuf::from("/tmp/chinstrap-control.sock")
}

/// Query active sandboxes and pending approvals from `control.sock`.
pub async fn poll_status(socket_path: &Path) -> Result<ControlSnapshot> {
    let sandboxes = match send_request(socket_path, &ControlRequest::ListSandboxes).await? {
        ControlResponse::Sandboxes { sandboxes } => sandboxes,
        ControlResponse::Error { message } => bail!("list_sandboxes failed: {message}"),
        other => bail!("unexpected list_sandboxes response: {other:?}"),
    };

    let approvals = match send_request(socket_path, &ControlRequest::ListApprovals).await? {
        ControlResponse::Approvals { pending } => pending,
        ControlResponse::Error { message } => bail!("list_approvals failed: {message}"),
        other => bail!("unexpected list_approvals response: {other:?}"),
    };

    Ok(ControlSnapshot {
        sandboxes,
        approvals,
    })
}

/// Terminate an active sandbox via `kill_sandbox`.
pub async fn kill_sandbox(socket_path: &Path, instance_id: &str) -> Result<bool> {
    match send_request(socket_path, &ControlRequest::KillSandbox { instance_id }).await? {
        ControlResponse::Killed { killed } => Ok(killed),
        ControlResponse::Error { message } => bail!("kill_sandbox failed: {message}"),
        other => bail!("unexpected kill_sandbox response: {other:?}"),
    }
}

/// Approve or deny a pending configuration change proposal.
pub async fn decide_approval(socket_path: &Path, request_id: &str, approved: bool) -> Result<bool> {
    match send_request(
        socket_path,
        &ControlRequest::DecideApproval {
            request_id,
            approved,
            reason: if approved {
                None
            } else {
                Some("denied via COSMIC panel applet")
            },
        },
    )
    .await?
    {
        ControlResponse::ApprovalDecided { decided, .. } => Ok(decided),
        ControlResponse::Error { message } => bail!("decide_approval failed: {message}"),
        other => bail!("unexpected decide_approval response: {other:?}"),
    }
}

async fn send_request(socket_path: &Path, req: &ControlRequest<'_>) -> Result<ControlResponse> {
    let stream = UnixStream::connect(socket_path).await.with_context(|| {
        format!(
            "chinstrap-agentd offline ({})",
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
        .context("control socket closed without responding")?;
    serde_json::from_str(&line).context("failed to decode control socket response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn poll_kill_and_decide_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for idx in 0..4 {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let line = lines.next_line().await.unwrap().unwrap();
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let reply = match idx {
                    0 => {
                        assert_eq!(req["op"], "list_sandboxes");
                        serde_json::json!({
                            "status": "sandboxes",
                            "sandboxes": [{
                                "instance_id": "12345678-abcd-ef01-2345-678901234567",
                                "kind": "gui",
                                "app_id": "org.example.Editor",
                                "image": "ghcr.io/chinstrap-os/editor:latest",
                                "workspace": "/home/dev/proj"
                            }]
                        })
                    }
                    1 => {
                        assert_eq!(req["op"], "list_approvals");
                        serde_json::json!({
                            "status": "approvals",
                            "pending": [{
                                "request_id": "req-7",
                                "instance_id": "12345678-abcd-ef01-2345-678901234567",
                                "target_file": "niri/config.kdl",
                                "summary": "Set gaps to 10"
                            }]
                        })
                    }
                    2 => {
                        assert_eq!(req["op"], "kill_sandbox");
                        assert_eq!(req["instance_id"], "12345678-abcd-ef01-2345-678901234567");
                        serde_json::json!({
                            "status": "killed",
                            "killed": true
                        })
                    }
                    _ => {
                        assert_eq!(req["op"], "decide_approval");
                        assert_eq!(req["request_id"], "req-7");
                        assert_eq!(req["approved"], true);
                        serde_json::json!({
                            "status": "approval_decided",
                            "request_id": "req-7",
                            "decided": true
                        })
                    }
                };
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
                writer.flush().await.unwrap();
            }
        });

        let snap = poll_status(&sock).await.unwrap();
        assert_eq!(snap.sandboxes.len(), 1);
        assert_eq!(snap.sandboxes[0].kind, "gui");
        assert_eq!(snap.approvals.len(), 1);
        assert_eq!(snap.approvals[0].target_file, "niri/config.kdl");

        assert!(kill_sandbox(&sock, "12345678-abcd-ef01-2345-678901234567")
            .await
            .unwrap());
        assert!(decide_approval(&sock, "req-7", true).await.unwrap());

        server.await.unwrap();
    }

    #[tokio::test]
    async fn offline_socket_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.sock");
        let err = poll_status(&missing).await.unwrap_err();
        assert!(err.to_string().contains("chinstrap-agentd offline"));
    }
}
