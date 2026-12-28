use anyhow::Result;
use chinstrap_agentd::backend::detect_backend;
use chinstrap_agentd::rpc::{serve_unix_socket, RpcState};
use std::path::PathBuf;
use std::sync::Arc;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let backend: Arc<dyn chinstrap_agentd::backend::DesktopBackend> = Arc::from(detect_backend());
    let config_dir = resolve_config_dir();
    let socket_path = resolve_socket_path();

    info!(
        backend = backend.name(),
        config_dir = %config_dir.display(),
        socket = %socket_path.display(),
        "starting chinstrap-agentd"
    );

    let state = Arc::new(RpcState {
        backend,
        config_dir,
    });

    serve_unix_socket(&socket_path, state).await
}

fn resolve_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("CHINSTRAP_AGENTD_SOCKET") {
        return PathBuf::from(explicit);
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir).join("chinstrap-agentd.sock");
    }
    PathBuf::from("/tmp/chinstrap-agentd.sock")
}

fn resolve_config_dir() -> PathBuf {
    if let Ok(xdg_config) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg_config);
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config");
    }
    PathBuf::from(".config")
}
