//! Client for the host-only `chinstrap-agentd` control Unix socket.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Sandbox classification sent to `chinstrap-agentd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxKind {
    Agent,
    Gui,
}

/// Registration payload sent to `chinstrap-agentd`.
#[derive(Debug, Clone)]
pub struct RegisterSandboxParams<'a> {
    pub instance_id: &'a str,
    pub kind: SandboxKind,
    pub app_id: Option<&'a str>,
    pub workspace: Option<&'a Path>,
    pub image: &'a str,
    pub container_name: Option<&'a str>,
    pub pid: Option<u32>,
    pub egress_profile: Option<&'a str>,
}

/// Credentials and endpoints returned by `register_sandbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredSandbox {
    pub mcp_url: String,
    pub llm_base_url: Option<String>,
    pub egress_proxy_url: Option<String>,
    pub bearer_token: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest<'a> {
    RegisterSandbox {
        instance_id: &'a str,
        kind: SandboxKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        app_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        workspace: Option<&'a Path>,
        image: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        container_name: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        egress_profile: Option<&'a str>,
    },
    UnregisterSandbox {
        instance_id: &'a str,
    },
    SetSandboxBorder {
        app_id: &'a str,
        hex_color: &'a str,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ControlResponse {
    Registered {
        mcp_url: String,
        #[serde(default)]
        llm_base_url: Option<String>,
        #[serde(default)]
        egress_proxy_url: Option<String>,
        bearer_token: String,
    },
    Unregistered {
        removed: bool,
    },
    BorderSet {
        #[allow(dead_code)]
        app_id: String,
        #[allow(dead_code)]
        hex_color: String,
    },
    Error {
        message: String,
    },
}

/// Resolve the default host control socket path (`$XDG_RUNTIME_DIR/chinstrap/control.sock`).
pub fn default_control_socket_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir)
            .join("chinstrap")
            .join("control.sock");
    }
    PathBuf::from("/tmp/chinstrap-control.sock")
}

/// Register a sandbox with `chinstrap-agentd` and obtain its MCP URL and bearer token.
pub async fn register_sandbox(
    socket_path: &Path,
    params: &RegisterSandboxParams<'_>,
) -> Result<RegisteredSandbox> {
    let resp = send_request(
        socket_path,
        &ControlRequest::RegisterSandbox {
            instance_id: params.instance_id,
            kind: params.kind,
            app_id: params.app_id,
            workspace: params.workspace,
            image: params.image,
            container_name: params.container_name,
            pid: params.pid,
            egress_profile: params.egress_profile,
        },
    )
    .await?;

    match resp {
        ControlResponse::Registered {
            mcp_url,
            llm_base_url,
            egress_proxy_url,
            bearer_token,
        } => Ok(RegisteredSandbox {
            mcp_url,
            llm_base_url,
            egress_proxy_url,
            bearer_token,
        }),
        ControlResponse::Error { message } => bail!("register_sandbox failed: {message}"),
        other => bail!("unexpected control socket response: {other:?}"),
    }
}

/// Revoke a sandbox's bearer token and remove it from `chinstrap-agentd`.
pub async fn unregister_sandbox(socket_path: &Path, instance_id: &str) -> Result<bool> {
    let resp = send_request(
        socket_path,
        &ControlRequest::UnregisterSandbox { instance_id },
    )
    .await?;

    match resp {
        ControlResponse::Unregistered { removed } => Ok(removed),
        ControlResponse::Error { message } => bail!("unregister_sandbox failed: {message}"),
        other => bail!("unexpected control socket response: {other:?}"),
    }
}

/// Ask the active desktop backend to apply a border accent color to a sandboxed app.
pub async fn set_sandbox_border(socket_path: &Path, app_id: &str, hex_color: &str) -> Result<()> {
    let resp = send_request(
        socket_path,
        &ControlRequest::SetSandboxBorder { app_id, hex_color },
    )
    .await?;

    match resp {
        ControlResponse::BorderSet { .. } => Ok(()),
        ControlResponse::Error { message } => bail!("set_sandbox_border failed: {message}"),
        other => bail!("unexpected control socket response: {other:?}"),
    }
}

async fn send_request(socket_path: &Path, req: &ControlRequest<'_>) -> Result<ControlResponse> {
    let stream = UnixStream::connect(socket_path).await.with_context(|| {
        format!(
            "failed to connect to chinstrap-agentd control socket at {}",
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
    async fn register_border_and_unregister_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for idx in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let req_line = lines.next_line().await.unwrap().unwrap();
                let val: serde_json::Value = serde_json::from_str(&req_line).unwrap();
                let reply = match idx {
                    0 => {
                        assert_eq!(val["op"], "register_sandbox");
                        assert_eq!(val["kind"], "gui");
                        assert_eq!(val["app_id"], "org.example.Editor");
                        assert_eq!(val["container_name"], "chinstrap-gui-uuid-1");
                        assert_eq!(val["pid"], 1234);
                        serde_json::json!({
                            "status": "registered",
                            "mcp_url": "http://127.0.0.1:5200/mcp",
                            "llm_base_url": "http://127.0.0.1:5200/llm/v1",
                            "egress_proxy_url": "http://127.0.0.1:5201",
                            "bearer_token": "abc123"
                        })
                    }
                    1 => {
                        assert_eq!(val["op"], "set_sandbox_border");
                        assert_eq!(val["app_id"], "org.example.Editor");
                        assert_eq!(val["hex_color"], "#7fc8ff");
                        serde_json::json!({
                            "status": "border_set",
                            "app_id": "org.example.Editor",
                            "hex_color": "#7fc8ff"
                        })
                    }
                    _ => {
                        assert_eq!(val["op"], "unregister_sandbox");
                        serde_json::json!({
                            "status": "unregistered",
                            "removed": true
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

        let reg = register_sandbox(
            &sock,
            &RegisterSandboxParams {
                instance_id: "uuid-1",
                kind: SandboxKind::Gui,
                app_id: Some("org.example.Editor"),
                workspace: Some(Path::new("/ws")),
                image: "img:latest",
                container_name: Some("chinstrap-gui-uuid-1"),
                pid: Some(1234),
                egress_profile: Some("dev-default"),
            },
        )
        .await
        .unwrap();
        assert_eq!(reg.mcp_url, "http://127.0.0.1:5200/mcp");
        assert_eq!(
            reg.llm_base_url.as_deref(),
            Some("http://127.0.0.1:5200/llm/v1")
        );
        assert_eq!(
            reg.egress_proxy_url.as_deref(),
            Some("http://127.0.0.1:5201")
        );
        assert_eq!(reg.bearer_token, "abc123");

        set_sandbox_border(&sock, "org.example.Editor", "#7fc8ff")
            .await
            .unwrap();

        let removed = unregister_sandbox(&sock, "uuid-1").await.unwrap();
        assert!(removed);

        server.await.unwrap();
    }
}
