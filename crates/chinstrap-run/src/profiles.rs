//! Named agent microVM profile loader (`~/.config/chinstrap/agents.toml`).

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use tracing::{info, warn};

/// Default system-wide agent profiles file inside the OS image.
pub const DEFAULT_SYSTEM_AGENTS_CONFIG: &str = "/usr/share/chinstrap/agents.default.toml";

/// Embedded fallback copy of `agents.default.toml`.
pub const EMBEDDED_DEFAULT_AGENTS_TOML: &str =
    include_str!("../../../system_files/usr/share/chinstrap/agents.default.toml");

/// Named profile specifying defaults for `chinstrap-run agent`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentProfile {
    pub image: String,
    #[serde(default)]
    pub cmd: Vec<String>,
    #[serde(default = "default_egress_profile")]
    pub egress_profile: String,
    #[serde(default = "default_cpus")]
    pub cpus: u8,
    #[serde(default = "default_ram_mib")]
    pub ram_mib: u32,
    #[serde(default)]
    pub local_llm: bool,
}

fn default_egress_profile() -> String {
    "dev-default".to_string()
}

fn default_cpus() -> u8 {
    4
}

fn default_ram_mib() -> u32 {
    4096
}

/// Collection of named agent profiles merged from system defaults and user overrides.
#[derive(Debug, Clone, Deserialize)]
pub struct AgentsConfig {
    pub profiles: HashMap<String, AgentProfile>,
}

impl AgentsConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        toml::from_str(raw).context("failed to parse agents profile TOML")
    }

    /// Load system/embedded defaults and overlay any profiles from `$XDG_CONFIG_HOME/chinstrap/agents.toml`.
    pub fn load(config_dir: Option<&Path>, system_path: &Path) -> Self {
        let mut config = if system_path.is_file() {
            match std::fs::read_to_string(system_path)
                .map_err(anyhow::Error::from)
                .and_then(|s| Self::from_toml_str(&s))
            {
                Ok(cfg) => cfg,
                Err(err) => {
                    warn!(
                        path = %system_path.display(),
                        error = %err,
                        "invalid system agents config; falling back to embedded defaults"
                    );
                    Self::from_toml_str(EMBEDDED_DEFAULT_AGENTS_TOML)
                        .expect("embedded agents.default.toml must be valid TOML")
                }
            }
        } else {
            Self::from_toml_str(EMBEDDED_DEFAULT_AGENTS_TOML)
                .expect("embedded agents.default.toml must be valid TOML")
        };

        if let Some(dir) = config_dir {
            let user_path = dir.join("chinstrap").join("agents.toml");
            if user_path.is_file() {
                match std::fs::read_to_string(&user_path)
                    .map_err(anyhow::Error::from)
                    .and_then(|s| Self::from_toml_str(&s))
                {
                    Ok(user_cfg) => {
                        info!(path = %user_path.display(), "merged user agent profiles");
                        for (name, profile) in user_cfg.profiles {
                            config.profiles.insert(name, profile);
                        }
                    }
                    Err(err) => {
                        warn!(
                            path = %user_path.display(),
                            error = %err,
                            "invalid user agents config; ignoring overrides"
                        );
                    }
                }
            }
        }

        config
    }

    pub fn get(&self, name: &str) -> Result<&AgentProfile> {
        self.profiles.get(name).ok_or_else(|| {
            let mut names: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
            names.sort_unstable();
            anyhow::anyhow!(
                "unknown agent profile '{name}' (available: {})",
                names.join(", ")
            )
        })
    }

    /// Resolve a profile name while checking for empty values.
    pub fn resolve_name<'a>(&'a self, name: &'a str) -> Result<&'a AgentProfile> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            bail!("--profile must not be empty");
        }
        self.get(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_agents_default_toml_defines_expected_profiles() {
        let cfg = AgentsConfig::from_toml_str(EMBEDDED_DEFAULT_AGENTS_TOML).unwrap();
        let default = cfg.get("default").unwrap();
        assert_eq!(default.egress_profile, "dev-default");
        assert!(!default.local_llm);
        assert_eq!(default.cpus, 4);
        assert_eq!(default.ram_mib, 4096);

        let claude = cfg.get("claude").unwrap();
        assert_eq!(claude.image, "ghcr.io/chinstrap-os/agent-claude:latest");
        assert_eq!(claude.cmd, vec!["claude"]);
        assert_eq!(claude.egress_profile, "dev-default");

        let codex = cfg.get("codex").unwrap();
        assert_eq!(codex.image, "ghcr.io/chinstrap-os/agent-codex:latest");
        assert_eq!(codex.cmd, vec!["codex"]);
        assert_eq!(codex.egress_profile, "dev-default");

        let agy = cfg.get("agy").unwrap();
        assert_eq!(agy.image, "ghcr.io/chinstrap-os/agent-agy:latest");
        assert_eq!(agy.cmd, vec!["agy"]);
        assert_eq!(agy.egress_profile, "dev-default");

        let opencode = cfg.get("opencode").unwrap();
        assert_eq!(opencode.image, "ghcr.io/chinstrap-os/agent-opencode:latest");
        assert_eq!(opencode.cmd, vec!["opencode"]);
        assert_eq!(opencode.egress_profile, "dev-default");

        let local = cfg.get("local").unwrap();
        assert_eq!(local.image, "ghcr.io/chinstrap-os/agent-base:latest");
        assert!(local.local_llm);
        assert_eq!(local.egress_profile, "offline");
    }

    #[test]
    fn user_config_overrides_and_adds_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let user_dir = tmp.path().join("chinstrap");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(
            user_dir.join("agents.toml"),
            r#"
[profiles.local]
image = "custom/local:v2"
cmd = ["aider"]
egress_profile = "offline"
cpus = 8
ram_mib = 8192
local_llm = true

[profiles.custom]
image = "custom/agent:latest"
egress_profile = "permissive"
"#,
        )
        .unwrap();

        let cfg = AgentsConfig::load(Some(tmp.path()), Path::new("/nonexistent/agents.toml"));
        assert_eq!(cfg.get("local").unwrap().image, "custom/local:v2");
        assert_eq!(cfg.get("local").unwrap().cpus, 8);
        assert_eq!(cfg.get("custom").unwrap().egress_profile, "permissive");
        // Built-in profiles remain available.
        assert!(cfg.get("claude").is_ok());
    }
}
