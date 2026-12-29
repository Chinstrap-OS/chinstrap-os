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
    /// Named agent profile from `~/.config/chinstrap/agents.toml` (defaults to `default`).
    #[arg(long, default_value = "default")]
    pub profile: String,

    /// Host workspace directory mounted at `/workspace` (`:rw,Z` or `:ro,Z` with `--workspace-ro`).
    #[arg(long)]
    pub workspace: PathBuf,

    /// Mount `/workspace` read-only (`:ro,Z`). Required for crash-triage bundles.
    #[arg(long)]
    pub workspace_ro: bool,

    /// Container image override (defaults to the selected profile's `image`).
    #[arg(long)]
    pub image: Option<String>,

    /// Virtual CPUs override exposed to the microVM via `krun.cpus`.
    #[arg(long)]
    pub cpus: Option<u8>,

    /// Memory allocation override in MiB exposed to the microVM via `krun.ram_mib`.
    #[arg(long)]
    pub ram_mib: Option<u32>,

    /// Egress policy profile override (`dev-default`, `offline`, `permissive`, or custom).
    #[arg(long)]
    pub egress: Option<String>,

    /// Shorthand for `--egress offline` (denies all external network egress).
    #[arg(long)]
    pub offline: bool,

    /// Expose `OPENAI_BASE_URL` and `OPENAI_API_KEY` pointing at the local RamaLama gateway.
    #[arg(long)]
    pub local_llm: bool,

    /// Hostname or IP the guest uses to reach host `chinstrap-agentd` endpoints over `passt`.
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

    /// Command and arguments override executed inside the microVM.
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
