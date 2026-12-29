use anyhow::Result;
use chinstrap_run::agent::{
    build_agent_command, check_rootless, rewrite_mcp_url_for_guest, validate_workspace_path,
    validate_workspace_path_with_mode, CommandSpec, ResolvedAgentArgs, SandboxLaunchEnv,
};
use chinstrap_run::cli::{AgentArgs, Cli, Commands, GuiArgs};
use chinstrap_run::control_client::{
    default_control_socket_path, register_sandbox, set_sandbox_border, unregister_sandbox,
    RegisterSandboxParams, SandboxKind,
};
use chinstrap_run::gui::{
    build_gui_command, resolve_border_color, resolve_gpu_backend, DEFAULT_NVIDIA_DEVICE,
};
use chinstrap_run::profiles::{AgentsConfig, DEFAULT_SYSTEM_AGENTS_CONFIG};
use chinstrap_run::wayland_security::{
    mint_wayland_security_context, RestrictedWaylandHandle, SecurityContextSpec,
};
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
        Commands::Gui(args) => run_gui(args).await,
    }
}

async fn run_agent(args: AgentArgs) -> Result<()> {
    check_rootless()?;
    let euid = unsafe { libc::geteuid() };
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir.as_ref().map(|h| h.join(".config")));

    let agents_cfg = AgentsConfig::load(
        config_dir.as_deref(),
        Path::new(DEFAULT_SYSTEM_AGENTS_CONFIG),
    );
    let profile = agents_cfg.resolve_name(&args.profile)?;
    let resolved = ResolvedAgentArgs::resolve(&args, profile);

    validate_workspace_path_with_mode(
        &resolved.workspace,
        home_dir.as_deref(),
        runtime_dir.as_deref(),
        resolved.workspace_ro,
    )?;

    let instance_id = Uuid::new_v4().to_string();
    let container_name = format!("chinstrap-agent-{instance_id}");

    if args.dry_run {
        let placeholder_mcp = format!("http://{}:5200/mcp", args.mcp_host);
        let placeholder_llm = format!("http://{}:5200/llm/v1", args.mcp_host);
        let placeholder_proxy = format!("http://{}:5201", args.mcp_host);
        let guest_mcp_url = rewrite_mcp_url_for_guest(&placeholder_mcp, &args.mcp_host)?;
        let guest_llm_base_url = Some(rewrite_mcp_url_for_guest(&placeholder_llm, &args.mcp_host)?);
        let guest_egress_proxy_url = Some(rewrite_mcp_url_for_guest(
            &placeholder_proxy,
            &args.mcp_host,
        )?);
        let env = SandboxLaunchEnv {
            instance_id,
            guest_mcp_url,
            guest_llm_base_url,
            guest_egress_proxy_url,
            bearer_token: "<minted-by-chinstrap-agentd>".into(),
            local_llm: resolved.local_llm,
        };
        let spec = build_agent_command(
            &resolved,
            home_dir.as_deref(),
            runtime_dir.as_deref(),
            euid,
            &env,
        )?;
        println!("{spec}");
        return Ok(());
    }

    let control_socket = args
        .control_socket
        .clone()
        .unwrap_or_else(default_control_socket_path);

    let registered = register_sandbox(
        &control_socket,
        &RegisterSandboxParams {
            instance_id: &instance_id,
            kind: SandboxKind::Agent,
            app_id: None,
            workspace: Some(&resolved.workspace),
            image: &resolved.image,
            container_name: Some(&container_name),
            pid: Some(std::process::id()),
            egress_profile: Some(&resolved.egress_profile),
        },
    )
    .await?;
    info!(
        instance_id = %instance_id,
        profile = %resolved.profile_name,
        egress_profile = %resolved.egress_profile,
        container = %container_name,
        mcp_url = %registered.mcp_url,
        llm_base_url = ?registered.llm_base_url,
        egress_proxy_url = ?registered.egress_proxy_url,
        "registered agent sandbox with chinstrap-agentd"
    );

    let run_result: Result<i32> = async {
        let guest_mcp_url = rewrite_mcp_url_for_guest(&registered.mcp_url, &args.mcp_host)?;
        let guest_llm_base_url = registered
            .llm_base_url
            .as_deref()
            .map(|u| rewrite_mcp_url_for_guest(u, &args.mcp_host))
            .transpose()?;
        let guest_egress_proxy_url = registered
            .egress_proxy_url
            .as_deref()
            .map(|u| rewrite_mcp_url_for_guest(u, &args.mcp_host))
            .transpose()?;
        let env = SandboxLaunchEnv {
            instance_id: instance_id.clone(),
            guest_mcp_url,
            guest_llm_base_url,
            guest_egress_proxy_url,
            bearer_token: registered.bearer_token.clone(),
            local_llm: resolved.local_llm,
        };
        let spec = build_agent_command(
            &resolved,
            home_dir.as_deref(),
            runtime_dir.as_deref(),
            euid,
            &env,
        )?;
        spawn_and_wait(&spec).await
    }
    .await;

    // Always unregister on exit, error, or signal interruption.
    if let Err(err) = unregister_sandbox(&control_socket, &instance_id).await {
        warn!(
            instance_id = %instance_id,
            error = %err,
            "failed to unregister agent sandbox from chinstrap-agentd"
        );
    }

    let code = run_result?;
    std::process::exit(code);
}

async fn run_gui(args: GuiArgs) -> Result<()> {
    check_rootless()?;
    let euid = unsafe { libc::geteuid() };
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/user/1000"));

    if let Some(workspace) = args.workspace.as_deref() {
        validate_workspace_path(workspace, home_dir.as_deref(), Some(&runtime_dir))?;
    }

    let border_color = resolve_border_color(&args.app_id, args.border_color.as_deref())?;
    let instance_id = Uuid::new_v4().to_string();
    let container_name = format!("chinstrap-gui-{instance_id}");
    let backend = resolve_gpu_backend(args.backend, Path::new(DEFAULT_NVIDIA_DEVICE));

    if args.dry_run {
        let placeholder =
            RestrictedWaylandHandle::placeholder_for_dry_run(&runtime_dir, &instance_id);
        let spec = build_gui_command(
            &args,
            backend,
            placeholder.socket_path(),
            &instance_id,
            home_dir.as_deref(),
            Some(&runtime_dir),
            euid,
        )?;
        println!("{spec}");
        return Ok(());
    }

    let wayland_handle = mint_wayland_security_context(
        &SecurityContextSpec::new(&args.app_id, &instance_id),
        &runtime_dir,
    )?;

    let control_socket = args
        .control_socket
        .clone()
        .unwrap_or_else(default_control_socket_path);

    if let Err(err) = register_sandbox(
        &control_socket,
        &RegisterSandboxParams {
            instance_id: &instance_id,
            kind: SandboxKind::Gui,
            app_id: Some(&args.app_id),
            workspace: args.workspace.as_deref(),
            image: &args.image,
            container_name: Some(&container_name),
            pid: Some(std::process::id()),
            egress_profile: None,
        },
    )
    .await
    {
        drop(wayland_handle);
        return Err(err);
    }

    info!(
        instance_id = %instance_id,
        app_id = %args.app_id,
        container = %container_name,
        ?backend,
        border_color = %border_color,
        socket = %wayland_handle.socket_path().display(),
        "registered GUI sandbox with chinstrap-agentd"
    );

    if let Err(err) = set_sandbox_border(&control_socket, &args.app_id, &border_color).await {
        warn!(
            app_id = %args.app_id,
            border_color = %border_color,
            error = %err,
            "failed to apply sandbox border color (continuing)"
        );
    }

    let run_result: Result<i32> = async {
        let spec = build_gui_command(
            &args,
            backend,
            wayland_handle.socket_path(),
            &instance_id,
            home_dir.as_deref(),
            Some(&runtime_dir),
            euid,
        )?;
        spawn_and_wait(&spec).await
    }
    .await;

    // Always unregister and drop the Wayland handle BEFORE calling process::exit
    // so close_write_fd closes (triggering compositor teardown) and the socket is unlinked.
    if let Err(err) = unregister_sandbox(&control_socket, &instance_id).await {
        warn!(
            instance_id = %instance_id,
            error = %err,
            "failed to unregister GUI sandbox from chinstrap-agentd"
        );
    }
    drop(wayland_handle);

    let code = run_result?;
    std::process::exit(code);
}

async fn spawn_and_wait(spec: &CommandSpec) -> Result<i32> {
    let mut child = Command::new(&spec.program)
        .args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .spawn()?;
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
