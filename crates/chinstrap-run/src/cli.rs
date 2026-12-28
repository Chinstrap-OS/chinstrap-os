//! CLI definitions for `chinstrap-run`.

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "chinstrap-run",
    about = "Run AI agents in crun-krun microVMs and GUI apps in hardware-tiered sandboxes"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Launch an isolated AI agent or CLI workload in a `crun-krun` microVM.
    Agent(AgentArgs),
    /// Launch a sandboxed GUI app via `muvm` (AMD/Intel) or rootless Podman + NVIDIA CDI.
    Gui(GuiArgs),
}

#[derive(Debug, Clone, Parser)]
pub struct AgentArgs {
    /// Host workspace directory mounted read-write at `/workspace`.
    #[arg(long)]
    pub workspace: PathBuf,

    /// Container image to boot inside the microVM.
    #[arg(long)]
    pub image: String,

    /// Virtual CPUs exposed to the microVM via `krun.cpus`.
    #[arg(long, default_value_t = 4)]
    pub cpus: u8,

    /// Memory allocation in MiB exposed to the microVM via `krun.ram_mib`.
    #[arg(long, default_value_t = 4096)]
    pub ram_mib: u32,

    /// Hostname or IP the guest uses to reach the host MCP HTTP endpoint over `passt`.
    #[arg(
        long,
        env = "CHINSTRAP_MCP_HOST",
        default_value = "host.containers.internal"
    )]
    pub mcp_host: String,

    /// Override the host-only `chinstrap-agentd` control socket path.
    #[arg(long, env = "CHINSTRAP_CONTROL_SOCKET")]
    pub control_socket: Option<PathBuf>,

    /// Print the generated command instead of executing it.
    #[arg(long)]
    pub dry_run: bool,

    /// Command and arguments executed inside the microVM.
    #[arg(last = true)]
    pub cmd: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GpuMode {
    /// Auto-detect `/dev/nvidia0` (NVIDIA CDI fallback vs. AMD/Intel `muvm`).
    Auto,
    /// Force `muvm` + `virtio-gpu` path.
    Muvm,
    /// Force rootless Podman + NVIDIA CDI path.
    #[value(name = "nvidia-podman", alias = "nvidia")]
    NvidiaPodman,
}

#[derive(Debug, Clone, Parser)]
pub struct GuiArgs {
    /// Reverse-DNS application identifier used for Wayland security context metadata.
    #[arg(long)]
    pub app_id: String,

    /// Container image containing the GUI application.
    #[arg(long)]
    pub image: String,

    /// Optional host workspace directory mounted read-write at `/workspace`.
    #[arg(long)]
    pub workspace: Option<PathBuf>,

    /// Optional hex accent color (`#RRGGBB` or `#RRGGBBAA`) for the sandbox window border.
    #[arg(long)]
    pub border_color: Option<String>,

    /// GPU dispatch override (`auto`, `muvm`, or `nvidia-podman`).
    #[arg(long, alias = "gpu", value_enum, default_value_t = GpuMode::Auto)]
    pub backend: GpuMode,

    /// Override the host-only `chinstrap-agentd` control socket path.
    #[arg(long, env = "CHINSTRAP_CONTROL_SOCKET")]
    pub control_socket: Option<PathBuf>,

    /// Print the generated command instead of executing it.
    #[arg(long)]
    pub dry_run: bool,

    /// Optional command override executed inside the GUI sandbox.
    #[arg(last = true)]
    pub cmd: Vec<String>,
}
