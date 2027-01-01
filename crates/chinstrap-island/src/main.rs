//! `chinstrap-island` — Cross-compositor Dynamic Island status & approval pill.

mod client;
mod render;
mod state;
mod wayland;

use anyhow::Result;
use clap::{Parser, ValueEnum};
use client::{
    poll_snapshot, resolve_control_socket_path, AgentdHealth, ApprovalInfo, IslandSnapshot,
    LlmStatus, MediaInfo, SandboxInfo,
};
use render::{render_island, LoadedFonts};
use state::{IslandMode, IslandState};
use std::path::PathBuf;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ThemeArg {
    Auto,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DemoState {
    Idle,
    Active,
    Approval,
    Offline,
}

#[derive(Debug, Parser)]
#[command(
    name = "chinstrap-island",
    version,
    about = "Cross-compositor Dynamic Island pill for Chinstrap OS (zwlr_layer_shell_v1)"
)]
struct Cli {
    /// Override path to chinstrap-agentd control.sock.
    #[arg(long, env = "CHINSTRAP_CONTROL_SOCKET")]
    control_socket: Option<PathBuf>,

    /// Polling interval in milliseconds.
    #[arg(long, default_value_t = 2000)]
    poll_ms: u64,

    /// Top anchor margin in pixels.
    #[arg(long, default_value_t = 6)]
    margin_top: i32,

    /// Exclusive zone in pixels (0 floats without pushing compositor bars).
    #[arg(long, default_value_t = 0)]
    exclusive_zone: i32,

    /// Color theme polarity (`auto` follows chinstrap-agentd / COSMIC mode).
    #[arg(long, value_enum, default_value_t = ThemeArg::Auto)]
    theme: ThemeArg,

    /// Convenience flag equivalent to `--theme light`.
    #[arg(long)]
    light: bool,

    /// Disable morph interpolation (instant state snaps).
    #[arg(long, env = "CHINSTRAP_REDUCED_MOTION")]
    reduced_motion: bool,

    /// Poll control.sock + LLM + MPRIS once, print JSON summary, render one headless frame, and exit.
    #[arg(long)]
    status_once: bool,

    /// Render a single frame to a PNG file (for CI / visual self-critique) and exit.
    #[arg(long)]
    dump_png: Option<PathBuf>,

    /// Deterministic snapshot used with `--dump-png`.
    #[arg(long, value_enum)]
    demo_state: Option<DemoState>,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let socket_path = cli
        .control_socket
        .unwrap_or_else(resolve_control_socket_path);
    let theme_override = if cli.light {
        Some(false)
    } else {
        match cli.theme {
            ThemeArg::Auto => None,
            ThemeArg::Dark => Some(true),
            ThemeArg::Light => Some(false),
        }
    };

    if let Some(png_path) = cli.dump_png {
        let snap = if let Some(demo) = cli.demo_state {
            build_demo_snapshot(demo, theme_override.unwrap_or(true))
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(poll_snapshot(&socket_path, theme_override))
        };
        let mut st = IslandState::new(snap, true);
        if matches!(
            cli.demo_state,
            Some(DemoState::Approval | DemoState::Offline)
        ) {
            st.set_mode(IslandMode::Expanded, std::time::Instant::now());
        }
        let fonts = LoadedFonts::load_system();
        let (pixmap, _layout) = render_island(&st, &fonts);
        if let Some(parent) = png_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        pixmap.save_png(&png_path)?;
        println!("Rendered {}", png_path.display());
        return Ok(());
    }

    if cli.status_once {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let snap = rt.block_on(poll_snapshot(&socket_path, theme_override));
        let st = IslandState::new(snap.clone(), true);
        let fonts = LoadedFonts::load_system();
        let (_pixmap, _layout) = render_island(&st, &fonts);
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(());
    }

    wayland::run_wayland_island(wayland::RunOptions {
        socket_path,
        poll_interval: Duration::from_millis(cli.poll_ms.max(250)),
        margin_top: cli.margin_top,
        exclusive_zone: cli.exclusive_zone,
        theme_override,
        reduced_motion: cli.reduced_motion,
    })
}

fn build_demo_snapshot(demo: DemoState, dark_theme: bool) -> IslandSnapshot {
    match demo {
        DemoState::Idle => IslandSnapshot {
            agentd: AgentdHealth::Online,
            sandboxes: Vec::new(),
            approvals: Vec::new(),
            llm: LlmStatus::Stopped,
            media: None,
            dark_theme,
        },
        DemoState::Active => IslandSnapshot {
            agentd: AgentdHealth::Online,
            sandboxes: vec![SandboxInfo {
                instance_id: "9a7c2e1f-4b3d-4c8e-9e11-001122334455".into(),
                kind: "agent".into(),
                app_id: None,
                image: "ghcr.io/chinstrap-os/agent-claude:latest".into(),
                workspace: Some(PathBuf::from("/home/dev/chinstrap-os")),
                egress_profile: Some("dev-default".into()),
                blocked_egress_count: 1,
            }],
            approvals: Vec::new(),
            llm: LlmStatus::Running,
            media: Some(MediaInfo {
                playing: true,
                title: "Antarctic Signal".into(),
                artist: "RamaLama Radio".into(),
            }),
            dark_theme,
        },
        DemoState::Approval => IslandSnapshot {
            agentd: AgentdHealth::Online,
            sandboxes: vec![SandboxInfo {
                instance_id: "9a7c2e1f-4b3d-4c8e-9e11-001122334455".into(),
                kind: "agent".into(),
                app_id: None,
                image: "ghcr.io/chinstrap-os/agent-claude:latest".into(),
                workspace: Some(PathBuf::from("/home/dev/chinstrap-os")),
                egress_profile: Some("dev-default".into()),
                blocked_egress_count: 2,
            }],
            approvals: vec![ApprovalInfo {
                request_id: "req-demo-1".into(),
                instance_id: "9a7c2e1f-4b3d-4c8e-9e11-001122334455".into(),
                image: "ghcr.io/chinstrap-os/agent-claude:latest".into(),
                target_file: "niri/config.kdl".into(),
                summary: "Increase tiling gap from 8px to 12px for readability".into(),
                unified_diff: "--- a/niri/config.kdl\n+++ b/niri/config.kdl\n@@ -17,3 +17,3 @@\n-    gaps 8\n+    gaps 12"
                    .into(),
            }],
            llm: LlmStatus::Running,
            media: Some(MediaInfo {
                playing: true,
                title: "Antarctic Signal".into(),
                artist: "RamaLama Radio".into(),
            }),
            dark_theme,
        },
        DemoState::Offline => IslandSnapshot {
            agentd: AgentdHealth::Offline("connection refused".into()),
            sandboxes: Vec::new(),
            approvals: Vec::new(),
            llm: LlmStatus::Stopped,
            media: None,
            dark_theme,
        },
    }
}
