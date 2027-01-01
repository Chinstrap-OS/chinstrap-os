//! CLI definitions for `chinstrap-pkg`.

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Unified package management facade for immutable Chinstrap OS systems.
#[derive(Debug, Parser)]
#[command(
    name = "chinstrap-pkg",
    version,
    about = "Unified package manager facade for Chinstrap OS (Flatpak, mise, Distrobox/microVM toolboxes, bootc)"
)]
pub struct Cli {
    /// Print planned commands without executing them.
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Override configuration root directory (defaults to $XDG_CONFIG_HOME or ~/.config).
    #[arg(long, global = true, env = "CHINSTRAP_CONFIG_DIR")]
    pub config_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Install GUI apps (Flatpak), dev runtimes/CLIs (mise), or toolboxes (Distrobox/microVM).
    Install(InstallArgs),
    /// Update Flatpaks, mise tools, Distrobox toolboxes, and/or the base bootc OS image.
    Update(UpdateArgs),
    /// Search Flatpak and/or mise registries.
    Search(SearchArgs),
    /// Verify immutable /usr boundaries and package backend readiness.
    Doctor(DoctorArgs),
    /// Switch the base bootc OS image (delegates cleanly to `bootc switch`).
    Switch(SwitchArgs),
    /// Manage mutable Distrobox or isolated crun-krun microVM developer toolboxes.
    Toolbox(ToolboxArgs),
    /// Export installed packages into a declarative manifest and pinned lockfile.
    Export(ExportArgs),
    /// Apply a declarative manifest or lockfile idempotently.
    Apply(ApplyArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InstallBackend {
    /// Auto-detect backend from package specifier (reverse-DNS -> flatpak, toolbox:* -> distrobox, otherwise mise).
    Auto,
    /// Desktop GUI apps via Flatpak (Flathub).
    Flatpak,
    /// User-space developer runtimes & CLIs via mise shims.
    Mise,
    /// Mutable container dev toolbox via Distrobox.
    Distrobox,
    /// Isolated crun-krun microVM dev toolbox via chinstrap-run.
    Microvm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlatpakPreset {
    /// No host/home filesystem, no X11, no session-bus, Wayland only.
    Strict,
    /// No host filesystem, no X11, Wayland enabled (default).
    Standard,
    /// Standard plus read-write access to xdg-documents for dev workflows.
    Devel,
}

impl FlatpakPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Standard => "standard",
            Self::Devel => "devel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlatpakScope {
    User,
    System,
}

impl FlatpakScope {
    pub fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }
}

#[derive(Debug, Clone, Parser)]
pub struct InstallArgs {
    /// Package specifiers (e.g., org.mozilla.firefox, node@22, cargo:ripgrep, toolbox:dev).
    pub packages: Vec<String>,

    /// Target backend (defaults to auto-detection).
    #[arg(long, value_enum, default_value_t = InstallBackend::Auto)]
    pub backend: InstallBackend,

    /// Flatpak sandbox permission preset.
    #[arg(long, value_enum, default_value_t = FlatpakPreset::Standard)]
    pub preset: FlatpakPreset,

    /// Flatpak installation scope (user avoids root and keeps /usr untouched).
    #[arg(long, value_enum, default_value_t = FlatpakScope::User)]
    pub scope: FlatpakScope,

    /// Flatpak remote name.
    #[arg(long, default_value = "flathub")]
    pub remote: String,

    /// Install mise tools into the current project's .mise.toml instead of global config.
    #[arg(long)]
    pub project: bool,

    /// Apply packages from a declarative TOML manifest file instead of positional args.
    #[arg(long)]
    pub from_manifest: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateTarget {
    All,
    Flatpak,
    Mise,
    Toolbox,
    Os,
}

#[derive(Debug, Clone, Parser)]
pub struct UpdateArgs {
    /// Limit update to a single tier.
    #[arg(long, value_enum, default_value_t = UpdateTarget::All)]
    pub only: UpdateTarget,

    /// Check for OS updates without applying (`bootc upgrade --check`).
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SearchBackend {
    All,
    Flatpak,
    Mise,
}

#[derive(Debug, Clone, Parser)]
pub struct SearchArgs {
    /// Search query string.
    pub query: String,

    /// Backends to search.
    #[arg(long, value_enum, default_value_t = SearchBackend::All)]
    pub backend: SearchBackend,
}

#[derive(Debug, Clone, Parser)]
pub struct DoctorArgs {
    /// Emit machine-readable JSON diagnostics.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Parser)]
pub struct SwitchArgs {
    /// Target OCI bootc image reference (e.g., ghcr.io/chinstrap-os/cosmic-niri:latest).
    pub image_ref: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolboxEngine {
    Distrobox,
    Microvm,
}

#[derive(Debug, Clone, Parser)]
pub struct ToolboxArgs {
    #[command(subcommand)]
    pub action: ToolboxAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ToolboxAction {
    /// Create a Distrobox container or launch a microVM dev toolbox.
    Create {
        /// Toolbox name.
        name: String,
        /// Engine to use (distrobox or microvm).
        #[arg(long, value_enum, default_value_t = ToolboxEngine::Distrobox)]
        engine: ToolboxEngine,
        /// OCI image for Distrobox or microVM.
        #[arg(long, default_value = "registry.fedoraproject.org/fedora-toolbox:45")]
        image: String,
        /// Workspace directory mounted into microVM toolboxes.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Agent profile name when using `--engine microvm`.
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Enter an existing Distrobox toolbox or launch an interactive microVM shell.
    Enter {
        /// Toolbox name (or profile name for microVM).
        name: String,
        /// Engine to use.
        #[arg(long, value_enum, default_value_t = ToolboxEngine::Distrobox)]
        engine: ToolboxEngine,
        /// Workspace directory mounted into microVM toolboxes.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// List Distrobox toolboxes.
    List,
    /// Remove a Distrobox toolbox.
    Rm {
        /// Toolbox name.
        name: String,
    },
}

#[derive(Debug, Clone, Parser)]
pub struct ExportArgs {
    /// Output path for declarative manifest (defaults to ~/.config/chinstrap/packages.toml).
    #[arg(long)]
    pub output: Option<PathBuf>,

    /// Output path for pinned lockfile (defaults to ~/.config/chinstrap/packages.lock.toml).
    #[arg(long)]
    pub lockfile: Option<PathBuf>,
}

#[derive(Debug, Clone, Parser)]
pub struct ApplyArgs {
    /// Path to declarative manifest (defaults to ~/.config/chinstrap/packages.toml).
    #[arg(long)]
    pub manifest: Option<PathBuf>,

    /// Optional lockfile path to prefer exact pinned versions where supported.
    #[arg(long)]
    pub lockfile: Option<PathBuf>,
}
