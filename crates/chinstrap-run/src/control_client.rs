//! Client for the host-only `chinstrap-agentd` control Unix socket.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Credentials and endpoint returned by `register_sandbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredSandbox {
    pub mcp_url: String,
    pub bearer_token: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest<'a> {
    RegisterSandbox {
        instance_id: &'a str,
        workspace: &'a Path,
        image: &'a str,
    },
    UnregisterSandbox {
        instance_id: &'a str,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ControlResponse {
    Registered {
        mcp_url: String,
        bearer_token: String,
    },
    Unregistered {
        removed: bool,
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
    instance_id: &str,
    workspace: &Path,
    image: &str,
) -> Result<RegisteredSandbox> {
    let resp = send_request(
        socket_path,
        &ControlRequest::RegisterSandbox {
            instance_id,
            workspace,
            image,
        },
    )
    .await?;

    match resp {
        ControlResponse::Registered {
            mcp_url,
            bearer_token,
        } => Ok(RegisteredSandbox {
            mcp_url,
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
    async fn register_and_unregister_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for idx in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let req_line = lines.next_line().await.unwrap().unwrap();
                let val: serde_json::Value = serde_json::from_str(&req_line).unwrap();
                let reply = if idx == 0 {
                    assert_eq!(val["op"], "register_sandbox");
                    serde_json::json!({
                        "status": "registered",
                        "mcp_url": "http://127.0.0.1:5200/mcp",
                        "bearer_token": "abc123"
                    })
                } else {
                    assert_eq!(val["op"], "unregister_sandbox");
                    serde_json::json!({
                        "status": "unregistered",
                        "removed": true
                    })
                };
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
                writer.flush().await.unwrap();
            }
        });

        let reg = register_sandbox(&sock, "uuid-1", Path::new("/ws"), "img:latest")
            .await
            .unwrap();
        assert_eq!(reg.mcp_url, "http://127.0.0.1:5200/mcp");
        assert_eq!(reg.bearer_token, "abc123");

        let removed = unregister_sandbox(&sock, "uuid-1").await.unwrap();
        assert!(removed);

        server.await.unwrap();
    }
}
