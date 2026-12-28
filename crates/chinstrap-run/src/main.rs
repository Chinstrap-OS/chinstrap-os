use anyhow::Result;
use chinstrap_run::agent::{
    build_agent_command, check_rootless, rewrite_mcp_url_for_guest, validate_workspace_path,
    SandboxLaunchEnv,
};
use chinstrap_run::cli::{AgentArgs, Cli, Commands};
use chinstrap_run::control_client::{
    default_control_socket_path, register_sandbox, unregister_sandbox,
};
use chinstrap_run::gui::{build_gui_command, resolve_gpu_backend, DEFAULT_NVIDIA_DEVICE};
use chinstrap_run::wayland_security::{mint_wayland_security_context, SecurityContextSpec};
use clap::Parser;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Agent(args) => run_agent(args).await,
        Commands::Gui(args) => {
            let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/run/user/1000"));
            let backend = resolve_gpu_backend(args.gpu, Path::new(DEFAULT_NVIDIA_DEVICE));
            let socket = mint_wayland_security_context(
                &SecurityContextSpec::new(&args.app_id),
                &runtime_dir,
            )?;
            info!(
                app_id = %args.app_id,
                ?backend,
                wayland_stub = socket.is_stub,
                "prepared GUI sandbox launch"
            );
            let spec = build_gui_command(&args, backend, &socket);
            if args.dry_run {
                println!("{spec}");
                return Ok(());
            }
            let code = spec.exec()?;
            std::process::exit(code);
        }
    }
}

async fn run_agent(args: AgentArgs) -> Result<()> {
    check_rootless()?;
    let euid = unsafe { libc::geteuid() };
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);

    validate_workspace_path(&args.workspace, home_dir.as_deref(), runtime_dir.as_deref())?;

    let instance_id = Uuid::new_v4().to_string();

    if args.dry_run {
        let placeholder_url = format!("http://{}:5200/mcp", args.mcp_host);
        let guest_mcp_url = rewrite_mcp_url_for_guest(&placeholder_url, &args.mcp_host)?;
        let env = SandboxLaunchEnv {
            instance_id,
            guest_mcp_url,
            bearer_token: "<minted-by-chinstrap-agentd>".into(),
        };
        let spec = build_agent_command(&args, home_dir.as_deref(), runtime_dir.as_deref(), euid, &env)?;
        println!("{spec}");
        return Ok(());
    }

    let control_socket = args
        .control_socket
        .clone()
        .unwrap_or_else(default_control_socket_path);

    let registered = register_sandbox(&control_socket, &instance_id, &args.workspace, &args.image).await?;
    info!(
        instance_id = %instance_id,
        mcp_url = %registered.mcp_url,
        "registered sandbox with chinstrap-agentd"
    );

    let run_result: Result<i32> = async {
        let guest_mcp_url = rewrite_mcp_url_for_guest(&registered.mcp_url, &args.mcp_host)?;
        let env = SandboxLaunchEnv {
            instance_id: instance_id.clone(),
            guest_mcp_url,
            bearer_token: registered.bearer_token.clone(),
        };
        let spec = build_agent_command(&args, home_dir.as_deref(), runtime_dir.as_deref(), euid, &env)?;

        let mut child = Command::new(&spec.program).args(&spec.args).spawn()?;
        let pid = child.id();

        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())?;

        let status = tokio::select! {
            wait_res = child.wait() => wait_res?,
            _ = tokio::signal::ctrl_c() => {
                if let Some(pid) = pid {
                    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                }
                child.wait().await?
            }
            _ = sigterm.recv() => {
                if let Some(pid) = pid {
                    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                }
                child.wait().await?
            }
        };

        Ok(status.code().unwrap_or(1))
    }
    .await;

    // Always unregister on exit, error, or signal interruption.
    if let Err(err) = unregister_sandbox(&control_socket, &instance_id).await {
        warn!(
            instance_id = %instance_id,
            error = %err,
            "failed to unregister sandbox from chinstrap-agentd"
        );
    }

    let code = run_result?;
    std::process::exit(code);
}
