use anyhow::Result;
use chinstrap_pkg::cli::{Cli, Commands};
use chinstrap_pkg::doctor::run_doctor;
use chinstrap_pkg::manifest::{
    export_snapshot, load_lockfile, load_manifest, plan_apply_manifest, write_toml_file,
    LiveStateInspector,
};
use chinstrap_pkg::routing::{plan_install, plan_search, plan_switch, plan_toolbox, plan_update};
use clap::Parser;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let config_dir = cli
        .config_dir
        .clone()
        .unwrap_or_else(|| resolve_config_dir(home_dir.as_deref()));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let euid = unsafe { libc::geteuid() };

    match cli.command {
        Commands::Install(args) => {
            if let Some(manifest_path) = args.from_manifest.as_deref() {
                let manifest = load_manifest(manifest_path)?;
                let plan = plan_apply_manifest(&manifest, None, home_dir.as_deref());
                plan.run(cli.dry_run)?;
            } else {
                let plan = plan_install(&args, home_dir.as_deref(), &cwd)?;
                plan.run(cli.dry_run)?;
            }
        }
        Commands::Update(args) => {
            let plan = plan_update(&args, euid, home_dir.as_deref());
            plan.run(cli.dry_run)?;
        }
        Commands::Search(args) => {
            let plan = plan_search(&args, home_dir.as_deref())?;
            plan.run(cli.dry_run)?;
        }
        Commands::Doctor(args) => {
            let report = run_doctor(home_dir.as_deref());
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.format_human());
            }
        }
        Commands::Switch(args) => {
            let plan = plan_switch(&args, euid)?;
            plan.run(cli.dry_run)?;
        }
        Commands::Toolbox(args) => {
            let plan = plan_toolbox(&args.action, &cwd)?;
            plan.run(cli.dry_run)?;
        }
        Commands::Export(args) => {
            let manifest_path = args
                .output
                .unwrap_or_else(|| config_dir.join("chinstrap").join("packages.toml"));
            let lock_path = args
                .lockfile
                .unwrap_or_else(|| config_dir.join("chinstrap").join("packages.lock.toml"));
            let inspector = LiveStateInspector {
                home_dir: home_dir.clone(),
            };
            let (manifest, lockfile) = export_snapshot(&inspector);
            if cli.dry_run {
                println!(
                    "[dry-run] Would write manifest to {}",
                    manifest_path.display()
                );
                println!("{}", toml::to_string_pretty(&manifest)?);
                println!("[dry-run] Would write lockfile to {}", lock_path.display());
                println!("{}", toml::to_string_pretty(&lockfile)?);
            } else {
                write_toml_file(&manifest_path, &manifest)?;
                write_toml_file(&lock_path, &lockfile)?;
                println!(
                    "Exported manifest to {} and lockfile to {}",
                    manifest_path.display(),
                    lock_path.display()
                );
            }
        }
        Commands::Apply(args) => {
            let manifest_path = args
                .manifest
                .unwrap_or_else(|| config_dir.join("chinstrap").join("packages.toml"));
            let manifest = load_manifest(&manifest_path)?;
            let lockfile = match args.lockfile {
                Some(path) => Some(load_lockfile(&path)?),
                None => {
                    let default_lock = config_dir.join("chinstrap").join("packages.lock.toml");
                    if default_lock.is_file() {
                        Some(load_lockfile(&default_lock)?)
                    } else {
                        None
                    }
                }
            };
            let plan = plan_apply_manifest(&manifest, lockfile.as_ref(), home_dir.as_deref());
            plan.run(cli.dry_run)?;
        }
    }

    Ok(())
}

fn resolve_config_dir(home_dir: Option<&std::path::Path>) -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg);
        }
    }
    if let Some(home) = home_dir {
        return home.join(".config");
    }
    PathBuf::from(".config")
}
