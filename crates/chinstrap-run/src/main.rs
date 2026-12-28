use anyhow::Result;
use chinstrap_run::agent::build_agent_command;
use chinstrap_run::cli::{Cli, Commands};
use chinstrap_run::gui::{build_gui_command, resolve_gpu_backend, DEFAULT_NVIDIA_DEVICE};
use chinstrap_run::wayland_security::{mint_wayland_security_context, SecurityContextSpec};
use clap::Parser;
use std::path::{Path, PathBuf};
use tracing::info;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    let (spec, dry_run) = match cli.command {
        Commands::Agent(args) => {
            let home_dir = std::env::var_os("HOME").map(PathBuf::from);
            let spec = build_agent_command(&args, home_dir.as_deref())?;
            (spec, args.dry_run)
        }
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
            (spec, args.dry_run)
        }
    };

    if dry_run {
        println!("{spec}");
        return Ok(());
    }

    let code = spec.exec()?;
    std::process::exit(code);
}
