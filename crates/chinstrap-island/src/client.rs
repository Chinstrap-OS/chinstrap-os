//! Async client for `chinstrap-agentd` control socket, `chinstrap-llm.service`
//! health probe, and MPRIS media indicator over session D-Bus.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

const SOCKET_TIMEOUT: Duration = Duration::from_millis(500);
const LLM_TCP_TIMEOUT: Duration = Duration::from_millis(120);

/// Active sandbox summary reported by `chinstrap-agentd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Pending `desktop.propose_config_diff` approval request reported by `chinstrap-agentd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalInfo {
    pub request_id: String,
    pub instance_id: String,
    #[serde(default)]
    pub image: String,
    pub target_file: String,
    pub summary: String,
    #[serde(default)]
    pub unified_diff: String,
}

/// Reachability state of `chinstrap-agentd` control socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum AgentdHealth {
    Online,
    Offline(String),
}

/// Status of the local RamaLama router service (`chinstrap-llm.service`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmStatus {
    Running,
    Stopped,
    Unknown,
}

/// Compact MPRIS media indicator (zero panel duplication).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub playing: bool,
    pub title: String,
    #[serde(default)]
    pub artist: String,
}

/// Complete telemetry snapshot rendered by `chinstrap-island`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IslandSnapshot {
    pub agentd: AgentdHealth,
    pub sandboxes: Vec<SandboxInfo>,
    pub approvals: Vec<ApprovalInfo>,
    pub llm: LlmStatus,
    pub media: Option<MediaInfo>,
    pub dark_theme: bool,
}

impl Default for IslandSnapshot {
    fn default() -> Self {
        Self {
            agentd: AgentdHealth::Offline("starting".into()),
            sandboxes: Vec::new(),
            approvals: Vec::new(),
            llm: LlmStatus::Unknown,
            media: None,
            dark_theme: true,
        }
    }
}

impl IslandSnapshot {
    /// Summarize the active egress profile across running sandboxes.
    pub fn primary_egress_profile(&self) -> &str {
        if self
            .sandboxes
            .iter()
            .any(|s| s.egress_profile.as_deref() == Some("offline"))
        {
            return "offline";
        }
        if let Some(prof) = self
            .sandboxes
            .iter()
            .find_map(|s| s.egress_profile.as_deref())
        {
            return prof;
        }
        "dev-default"
    }

    /// Total blocked egress requests across all active sandboxes.
    pub fn total_blocked_egress(&self) -> u64 {
        self.sandboxes.iter().map(|s| s.blocked_egress_count).sum()
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest<'a> {
    ListSandboxes,
    ListApprovals,
    GetThemePolarity,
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
    ThemePolarity {
        polarity: String,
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

/// Resolve the host control Unix socket path.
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

/// Poll `chinstrap-agentd`, `chinstrap-llm.service`, and optional MPRIS player state.
pub async fn poll_snapshot(socket_path: &Path, theme_override: Option<bool>) -> IslandSnapshot {
    let mut snapshot = match poll_agentd(socket_path).await {
        Ok((sandboxes, approvals, daemon_dark)) => IslandSnapshot {
            agentd: AgentdHealth::Online,
            sandboxes,
            approvals,
            llm: LlmStatus::Unknown,
            media: None,
            dark_theme: theme_override.unwrap_or(daemon_dark),
        },
        Err(err) => IslandSnapshot {
            agentd: AgentdHealth::Offline(err.to_string()),
            sandboxes: Vec::new(),
            approvals: Vec::new(),
            llm: LlmStatus::Unknown,
            media: None,
            dark_theme: theme_override.unwrap_or_else(detect_local_dark_theme),
        },
    };

    snapshot.llm = probe_llm_status().await;
    snapshot.media = probe_mpris_media().await;
    snapshot
}

async fn poll_agentd(socket_path: &Path) -> Result<(Vec<SandboxInfo>, Vec<ApprovalInfo>, bool)> {
    let sandboxes = match send_request(socket_path, &ControlRequest::ListSandboxes).await? {
        ControlResponse::Sandboxes { sandboxes } => sandboxes,
        ControlResponse::Error { message } => bail!("list_sandboxes: {message}"),
        other => bail!("unexpected list_sandboxes response: {other:?}"),
    };

    let approvals = match send_request(socket_path, &ControlRequest::ListApprovals).await? {
        ControlResponse::Approvals { pending } => pending,
        ControlResponse::Error { message } => bail!("list_approvals: {message}"),
        other => bail!("unexpected list_approvals response: {other:?}"),
    };

    let dark = match send_request(socket_path, &ControlRequest::GetThemePolarity).await {
        Ok(ControlResponse::ThemePolarity { polarity }) => !polarity.eq_ignore_ascii_case("light"),
        _ => detect_local_dark_theme(),
    };

    Ok((sandboxes, approvals, dark))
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
                Some("denied via chinstrap-island")
            },
        },
    )
    .await?
    {
        ControlResponse::ApprovalDecided { decided, .. } => Ok(decided),
        ControlResponse::Error { message } => bail!("decide_approval: {message}"),
        other => bail!("unexpected decide_approval response: {other:?}"),
    }
}

/// Terminate an active sandbox via `kill_sandbox`.
pub async fn kill_sandbox(socket_path: &Path, instance_id: &str) -> Result<bool> {
    match send_request(socket_path, &ControlRequest::KillSandbox { instance_id }).await? {
        ControlResponse::Killed { killed } => Ok(killed),
        ControlResponse::Error { message } => bail!("kill_sandbox: {message}"),
        other => bail!("unexpected kill_sandbox response: {other:?}"),
    }
}

async fn send_request(socket_path: &Path, req: &ControlRequest<'_>) -> Result<ControlResponse> {
    let op = async {
        let stream = UnixStream::connect(socket_path)
            .await
            .with_context(|| format!("control socket unavailable ({})", socket_path.display()))?;
        let (reader, mut writer) = stream.into_split();
        let encoded = serde_json::to_string(req)?;
        writer.write_all(encoded.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;

        let mut lines = BufReader::new(reader).lines();
        let line = lines
            .next_line()
            .await?
            .context("control socket closed before reply")?;
        serde_json::from_str(&line).context("invalid control socket response")
    };

    timeout(SOCKET_TIMEOUT, op)
        .await
        .context("control socket timed out")?
}

async fn probe_llm_status() -> LlmStatus {
    // Primary: query user systemd manager over D-Bus without spawning subprocesses.
    if let Ok(Ok(session)) = timeout(Duration::from_millis(200), zbus::Connection::session()).await
    {
        if let Ok(proxy) = zbus::Proxy::new(
            &session,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
        .await
        {
            if let Ok(unit_path) = proxy
                .call::<_, _, zbus::zvariant::OwnedObjectPath>(
                    "GetUnit",
                    &("chinstrap-llm.service",),
                )
                .await
            {
                if let Ok(unit_proxy) = zbus::Proxy::new(
                    &session,
                    "org.freedesktop.systemd1",
                    unit_path.as_str(),
                    "org.freedesktop.systemd1.Unit",
                )
                .await
                {
                    if let Ok(state) = unit_proxy.get_property::<String>("ActiveState").await {
                        return if state == "active" {
                            LlmStatus::Running
                        } else {
                            LlmStatus::Stopped
                        };
                    }
                }
            }
        }
    }

    // Fallback: quick non-blocking TCP connect probe to local RamaLama router port.
    let addr: SocketAddr = "127.0.0.1:8080".parse().expect("valid static loopback");
    if TcpStream::connect_timeout(&addr, LLM_TCP_TIMEOUT).is_ok() {
        LlmStatus::Running
    } else {
        LlmStatus::Stopped
    }
}

async fn probe_mpris_media() -> Option<MediaInfo> {
    let conn = timeout(Duration::from_millis(180), zbus::Connection::session())
        .await
        .ok()?
        .ok()?;
    let dbus = zbus::fdo::DBusProxy::new(&conn).await.ok()?;
    let names = dbus.list_names().await.ok()?;

    for name in names {
        let s = name.as_str();
        if !s.starts_with("org.mpris.MediaPlayer2.") {
            continue;
        }
        let Ok(player) = zbus::Proxy::new(
            &conn,
            s,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        )
        .await
        else {
            continue;
        };

        let status = player
            .get_property::<String>("PlaybackStatus")
            .await
            .unwrap_or_default();
        if status != "Playing" && status != "Paused" {
            continue;
        }

        let meta = player
            .get_property::<std::collections::HashMap<String, zbus::zvariant::OwnedValue>>(
                "Metadata",
            )
            .await
            .ok();

        let title = meta
            .as_ref()
            .and_then(|m| m.get("xesam:title"))
            .and_then(|v| String::try_from(v.clone()).ok())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| {
                s.strip_prefix("org.mpris.MediaPlayer2.")
                    .unwrap_or("Media")
                    .to_string()
            });

        let artist = meta
            .as_ref()
            .and_then(|m| m.get("xesam:artist"))
            .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
            .map(|list| list.join(", "))
            .unwrap_or_default();

        return Some(MediaInfo {
            playing: status == "Playing",
            title,
            artist,
        });
    }

    None
}

fn detect_local_dark_theme() -> bool {
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    if let Some(root) = config_root {
        let is_dark_path = root.join("cosmic/com.system76.CosmicTheme.Mode/v1/is_dark");
        if let Ok(raw) = std::fs::read_to_string(is_dark_path) {
            return !raw.trim().eq_ignore_ascii_case("false");
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn offline_socket_returns_graceful_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.sock");
        let snap = poll_snapshot(&missing, Some(true)).await;
        assert!(matches!(snap.agentd, AgentdHealth::Offline(_)));
        assert!(snap.sandboxes.is_empty());
        assert!(snap.approvals.is_empty());
    }

    #[tokio::test]
    async fn polls_sandboxes_approvals_and_theme_over_unix_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for idx in 0..3 {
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
                                "kind": "agent",
                                "image": "ghcr.io/chinstrap-os/agent-claude:latest",
                                "workspace": "/home/dev/chinstrap-os",
                                "egress_profile": "dev-default",
                                "blocked_egress_count": 2
                            }]
                        })
                    }
                    1 => {
                        assert_eq!(req["op"], "list_approvals");
                        serde_json::json!({
                            "status": "approvals",
                            "pending": [{
                                "request_id": "req-9",
                                "instance_id": "12345678-abcd-ef01-2345-678901234567",
                                "image": "ghcr.io/chinstrap-os/agent-claude:latest",
                                "target_file": "niri/config.kdl",
                                "summary": "Set layout gaps to 12px",
                                "unified_diff": "--- a/niri/config.kdl\n+++ b/niri/config.kdl\n-    gaps 8\n+    gaps 12\n"
                            }]
                        })
                    }
                    _ => {
                        assert_eq!(req["op"], "get_theme_polarity");
                        serde_json::json!({
                            "status": "theme_polarity",
                            "polarity": "light"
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

        let (sandboxes, approvals, dark) = poll_agentd(&sock).await.unwrap();
        assert_eq!(sandboxes.len(), 1);
        assert_eq!(sandboxes[0].blocked_egress_count, 2);
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].target_file, "niri/config.kdl");
        assert!(!dark);
        server.await.unwrap();
    }
}
