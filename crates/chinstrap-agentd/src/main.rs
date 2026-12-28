use anyhow::{bail, Context, Result};
use chinstrap_agentd::approval::{ApprovalQueue, HostDialogGate};
use chinstrap_agentd::backend::{detect_backend, DesktopBackend};
use chinstrap_agentd::config_tx::ConfigTxManager;
use chinstrap_agentd::control::{
    send_control_request, serve_control_socket, ControlRequest, ControlResponse, ControlState,
};
use chinstrap_agentd::mcp::bind_mcp_server;
use chinstrap_agentd::registry::SandboxRegistry;
use chinstrap_agentd::status::{format_human_status, format_waybar_offline, format_waybar_status};
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "chinstrap-agentd",
    about = "Chinstrap OS desktop and sandboxed agent MCP control-plane daemon"
)]
struct Cli {
    /// Host-only control socket path.
    #[arg(long, global = true, env = "CHINSTRAP_CONTROL_SOCKET")]
    control_socket: Option<PathBuf>,

    /// Loopback TCP bind address for the rmcp Streamable HTTP server.
    #[arg(long, global = true, env = "CHINSTRAP_MCP_BIND", default_value = "127.0.0.1:5200")]
    mcp_bind: SocketAddr,

    /// Configuration root directory (defaults to $XDG_CONFIG_HOME or ~/.config).
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,

    /// Bare Git history directory for config snapshots (defaults to ~/.local/share/chinstrap/config-history.git).
    #[arg(long, global = true)]
    history_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the dual-listener control-plane daemon (default when no subcommand is given).
    Serve,
    /// Roll back managed desktop configs (`cosmic/`, `niri/`, `sway/`) and reload the compositor.
    Rollback {
        /// Number of Git commits to roll back from HEAD.
        #[arg(long, default_value_t = 1)]
        steps: usize,
    },
    /// Inspect and resolve queued configuration change approvals.
    Approvals {
        #[command(subcommand)]
        action: ApprovalAction,
    },
    /// Inspect active registered agent and GUI sandboxes.
    Sandboxes {
        #[command(subcommand)]
        action: SandboxAction,
    },
    /// Show active sandboxes and pending approvals (human table or Waybar JSON).
    Status {
        /// Output single-line JSON for Waybar custom modules.
        #[arg(long)]
        waybar: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ApprovalAction {
    /// List pending approval requests.
    List,
    /// Approve and apply a pending request by ID.
    Approve { request_id: String },
    /// Deny a pending request by ID.
    Deny {
        request_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum SandboxAction {
    /// List active registered sandboxes.
    List,
    /// Revoke token and terminate a running sandbox by instance ID.
    Kill { instance_id: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let control_socket = cli
        .control_socket
        .unwrap_or_else(resolve_control_socket_path);
    let config_dir = cli.config_dir.unwrap_or_else(resolve_config_dir);
    let history_dir = cli.history_dir.unwrap_or_else(resolve_history_dir);

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Serve => {
            run_daemon(control_socket, cli.mcp_bind, config_dir, history_dir).await
        }
        Commands::Rollback { steps } => {
            let backend = detect_backend();
            let tx = ConfigTxManager::new(config_dir, history_dir);
            let result = tx.rollback(backend.as_ref(), steps).await?;
            println!(
                "Rolled back {} step(s) to {} (new HEAD: {})",
                result.steps, result.target_commit, result.new_head
            );
            Ok(())
        }
        Commands::Approvals { action } => handle_approvals_cli(&control_socket, action).await,
        Commands::Sandboxes { action } => handle_sandboxes_cli(&control_socket, action).await,
        Commands::Status { waybar } => handle_status_cli(&control_socket, waybar).await,
    }
}

async fn run_daemon(
    control_socket: PathBuf,
    mcp_bind: SocketAddr,
    config_dir: PathBuf,
    history_dir: PathBuf,
) -> Result<()> {
    let backend: Arc<dyn DesktopBackend> = Arc::from(detect_backend());
    let registry = SandboxRegistry::new();
    let approval_queue = ApprovalQueue::new();
    let approval_gate = Arc::new(HostDialogGate::new(approval_queue.clone()));
    let config_tx = Arc::new(ConfigTxManager::new(config_dir.clone(), history_dir.clone()));

    let extra_allowed_hosts: Vec<String> = std::env::var("CHINSTRAP_MCP_ALLOWED_HOSTS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let ct = CancellationToken::new();
    let (actual_addr, mcp_fut) = bind_mcp_server(
        mcp_bind,
        registry.clone(),
        Arc::clone(&backend),
        Arc::clone(&config_tx),
        approval_gate,
        extra_allowed_hosts,
        ct.clone(),
    )
    .await
    .with_context(|| format!("failed to bind MCP HTTP server on {mcp_bind}"))?;

    let mcp_url = format!("http://{actual_addr}/mcp");
    let control_state = Arc::new(ControlState {
        backend: Arc::clone(&backend),
        registry,
        approval_queue,
        mcp_url: mcp_url.clone(),
    });

    info!(
        backend = backend.name(),
        config_dir = %config_dir.display(),
        history_dir = %history_dir.display(),
        control_socket = %control_socket.display(),
        mcp_url = %mcp_url,
        "starting chinstrap-agentd"
    );

    let signal_ct = ct.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        info!("shutdown signal received");
        signal_ct.cancel();
    });

    let control_fut = serve_control_socket(&control_socket, control_state, ct);
    tokio::try_join!(control_fut, mcp_fut)?;
    Ok(())
}

async fn handle_approvals_cli(socket_path: &Path, action: ApprovalAction) -> Result<()> {
    match action {
        ApprovalAction::List => {
            let resp = send_control_request(socket_path, &ControlRequest::ListApprovals).await?;
            match resp {
                ControlResponse::Approvals { pending } => {
                    if pending.is_empty() {
                        println!("No pending config approvals.");
                    } else {
                        for req in pending {
                            println!(
                                "Request ID:  {}\nInstance ID: {}\nImage:       {}\nTarget File: ~/.config/{}\nSummary:     {}\nDiff:\n{}\n---",
                                req.request_id,
                                req.instance_id,
                                req.image,
                                req.target_file,
                                req.summary,
                                req.unified_diff
                            );
                        }
                    }
                    Ok(())
                }
                ControlResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected control response: {other:?}"),
            }
        }
        ApprovalAction::Approve { request_id } => {
            let resp = send_control_request(
                socket_path,
                &ControlRequest::DecideApproval {
                    request_id: request_id.clone(),
                    approved: true,
                    reason: None,
                },
            )
            .await?;
            match resp {
                ControlResponse::ApprovalDecided { decided: true, .. } => {
                    println!("Approved request {request_id}");
                    Ok(())
                }
                ControlResponse::ApprovalDecided { decided: false, .. } => {
                    bail!("no pending approval found for request_id '{request_id}'")
                }
                ControlResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected control response: {other:?}"),
            }
        }
        ApprovalAction::Deny { request_id, reason } => {
            let resp = send_control_request(
                socket_path,
                &ControlRequest::DecideApproval {
                    request_id: request_id.clone(),
                    approved: false,
                    reason,
                },
            )
            .await?;
            match resp {
                ControlResponse::ApprovalDecided { decided: true, .. } => {
                    println!("Denied request {request_id}");
                    Ok(())
                }
                ControlResponse::ApprovalDecided { decided: false, .. } => {
                    bail!("no pending approval found for request_id '{request_id}'")
                }
                ControlResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected control response: {other:?}"),
            }
        }
    }
}

async fn handle_sandboxes_cli(socket_path: &Path, action: SandboxAction) -> Result<()> {
    match action {
        SandboxAction::List => {
            let resp = send_control_request(socket_path, &ControlRequest::ListSandboxes).await?;
            match resp {
                ControlResponse::Sandboxes { sandboxes } => {
                    if sandboxes.is_empty() {
                        println!("No active sandboxes.");
                    } else {
                        for sb in sandboxes {
                            let ws = sb
                                .workspace
                                .as_deref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "-".to_string());
                            let container = sb.container_name.as_deref().unwrap_or("-");
                            let pid = sb
                                .pid
                                .map(|p| p.to_string())
                                .unwrap_or_else(|| "-".to_string());
                            println!(
                                "{}\t{}\t{}\t{}\t{}\t{}",
                                sb.instance_id, sb.kind, ws, sb.image, container, pid
                            );
                        }
                    }
                    Ok(())
                }
                ControlResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected control response: {other:?}"),
            }
        }
        SandboxAction::Kill { instance_id } => {
            let resp = send_control_request(
                socket_path,
                &ControlRequest::KillSandbox {
                    instance_id: instance_id.clone(),
                },
            )
            .await?;
            match resp {
                ControlResponse::Killed { killed: true } => {
                    println!("Killed sandbox {instance_id}");
                    Ok(())
                }
                ControlResponse::Killed { killed: false } => {
                    bail!("no active sandbox found for instance_id '{instance_id}'")
                }
                ControlResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected control response: {other:?}"),
            }
        }
    }
}

async fn handle_status_cli(socket_path: &Path, waybar: bool) -> Result<()> {
    let query = async {
        let sb_resp = send_control_request(socket_path, &ControlRequest::ListSandboxes).await?;
        let sandboxes = match sb_resp {
            ControlResponse::Sandboxes { sandboxes } => sandboxes,
            ControlResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected list_sandboxes response: {other:?}"),
        };

        let ap_resp = send_control_request(socket_path, &ControlRequest::ListApprovals).await?;
        let approvals = match ap_resp {
            ControlResponse::Approvals { pending } => pending,
            ControlResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected list_approvals response: {other:?}"),
        };

        Ok((sandboxes, approvals))
    }
    .await;

    match query {
        Ok((sandboxes, approvals)) => {
            if waybar {
                let output = format_waybar_status(&sandboxes, &approvals);
                println!("{}", serde_json::to_string(&output)?);
            } else {
                print!("{}", format_human_status(&sandboxes, &approvals));
            }
            Ok(())
        }
        Err(err) if waybar => {
            let output = format_waybar_offline(&err.to_string());
            println!("{}", serde_json::to_string(&output)?);
            Ok(())
        }
        Err(err) => Err(err),
    }
}

async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut sigterm = signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }
}

fn resolve_control_socket_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir)
            .join("chinstrap")
            .join("control.sock");
    }
    PathBuf::from("/tmp/chinstrap-control.sock")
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

fn resolve_history_dir() -> PathBuf {
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
        return PathBuf::from(xdg_data)
            .join("chinstrap")
            .join("config-history.git");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("chinstrap")
            .join("config-history.git");
    }
    PathBuf::from(".local/share/chinstrap/config-history.git")
}
