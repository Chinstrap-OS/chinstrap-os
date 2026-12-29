//! CLI definitions for `chinstrap-init`.

use clap::{Parser, ValueEnum};
use std::path::PathBuf;

/// Default starter local GGUF model pulled when the user opts into `ramalama`.
pub const DEFAULT_LLM_MODEL: &str = "ollama://qwen2.5-coder:7b";

/// Supported default coding agent profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CodingAgent {
    Claude,
    Codex,
    Agy,
    Opencode,
    Local,
}

impl CodingAgent {
    pub const ALL: [CodingAgent; 5] = [
        CodingAgent::Claude,
        CodingAgent::Codex,
        CodingAgent::Agy,
        CodingAgent::Opencode,
        CodingAgent::Local,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CodingAgent::Claude => "claude",
            CodingAgent::Codex => "codex",
            CodingAgent::Agy => "agy",
            CodingAgent::Opencode => "opencode",
            CodingAgent::Local => "local",
        }
    }
}

/// Supported sandbox egress profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EgressProfile {
    DevDefault,
    Offline,
}

impl EgressProfile {
    pub const ALL: [EgressProfile; 2] = [EgressProfile::DevDefault, EgressProfile::Offline];

    pub fn as_str(self) -> &'static str {
        match self {
            EgressProfile::DevDefault => "dev-default",
            EgressProfile::Offline => "offline",
        }
    }
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "chinstrap-init",
    about = "First-boot onboarding wizard and 4-point self-test for Chinstrap OS"
)]
pub struct Cli {
    /// Run without interactive prompts, using provided flags or defaults.
    #[arg(long)]
    pub non_interactive: bool,

    /// Default coding agent to write into `~/.config/chinstrap/agents.toml`.
    #[arg(long, value_enum)]
    pub agent: Option<CodingAgent>,

    /// Default egress profile to write into `~/.config/chinstrap/egress.toml`.
    #[arg(long, value_enum)]
    pub egress: Option<EgressProfile>,

    /// Pull a starter local GGUF model via `ramalama` and enable `chinstrap-llm.service`.
    #[arg(long)]
    pub pull_local_llm: bool,

    /// Model URI passed to `ramalama pull` and saved in `llm.env`.
    #[arg(long, default_value = DEFAULT_LLM_MODEL)]
    pub llm_model: String,

    /// Skip the 4-point non-destructive self-test.
    #[arg(long)]
    pub skip_self_test: bool,

    /// Exit non-zero if any self-test check reports a warning or failure.
    #[arg(long)]
    pub strict_self_test: bool,

    /// Override home directory (used for testing).
    #[arg(long, hide = true)]
    pub home_dir: Option<PathBuf>,

    /// Override XDG config directory (used for testing).
    #[arg(long, hide = true)]
    pub config_dir: Option<PathBuf>,

    /// Override XDG data directory (used for testing).
    #[arg(long, hide = true)]
    pub data_dir: Option<PathBuf>,
}
