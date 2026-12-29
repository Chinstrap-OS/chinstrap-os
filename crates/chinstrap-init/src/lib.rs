//! Chinstrap OS first-boot onboarding library.

pub mod cli;
pub mod config;
pub mod history;
pub mod llm;
pub mod selftest;

use anyhow::{Context, Result};
use cli::{Cli, CodingAgent, EgressProfile};
use config::write_agent_and_egress_configs;
use history::init_config_history;
use llm::{setup_local_llm, LlmSetupResult};
use selftest::{run_self_test, CheckStatus};
use std::io::{BufRead, Write};
use std::path::PathBuf;

/// Resolved filesystem directories used during onboarding.
#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

/// Resolve home, XDG config, and XDG data directories from CLI overrides or environment.
pub fn resolve_paths(cli: &Cli) -> ResolvedPaths {
    resolve_paths_with_env(
        cli,
        std::env::var_os("HOME").map(PathBuf::from),
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    )
}

fn resolve_paths_with_env(
    cli: &Cli,
    env_home: Option<PathBuf>,
    env_xdg_config: Option<PathBuf>,
    env_xdg_data: Option<PathBuf>,
) -> ResolvedPaths {
    let explicit_home = cli.home_dir.is_some();
    let home_dir = cli
        .home_dir
        .clone()
        .or(env_home)
        .unwrap_or_else(|| PathBuf::from("."));

    // When --home-dir is explicitly supplied, ignore host XDG_* env vars so
    // callers and tests stay strictly confined to the requested home directory.
    let config_dir = cli
        .config_dir
        .clone()
        .or(if explicit_home { None } else { env_xdg_config })
        .unwrap_or_else(|| home_dir.join(".config"));

    let data_dir = cli
        .data_dir
        .clone()
        .or(if explicit_home { None } else { env_xdg_data })
        .unwrap_or_else(|| home_dir.join(".local/share"));

    ResolvedPaths {
        home_dir,
        config_dir,
        data_dir,
    }
}

/// Execute the onboarding flow using generic reader/writer streams for testability.
pub fn run<R: BufRead, W: Write>(cli: &Cli, input: &mut R, output: &mut W) -> Result<bool> {
    let paths = resolve_paths(cli);

    writeln!(output, "Chinstrap OS First-Boot Onboarding")?;
    writeln!(output, "==================================")?;

    // Step 1: Initialize bare Git config-history repository
    let history = init_config_history(&paths.config_dir, &paths.data_dir)
        .context("failed to initialize config-history.git")?;
    let tracked = if history.tracked_dirs.is_empty() {
        "none yet (empty baseline commit)".to_string()
    } else {
        history.tracked_dirs.join(", ")
    };
    writeln!(
        output,
        "[1/4] Config history: {} (commit {}, tracked: {})",
        history.repo_path.display(),
        &history.head_commit[..history.head_commit.len().min(8)],
        tracked
    )?;

    // Step 2: Select default coding agent & egress profile
    let (agent, egress, want_local_llm) = if cli.non_interactive {
        (
            cli.agent.unwrap_or(CodingAgent::Claude),
            cli.egress.unwrap_or(EgressProfile::DevDefault),
            cli.pull_local_llm,
        )
    } else {
        let agent = match cli.agent {
            Some(a) => a,
            None => prompt_choice(
                input,
                output,
                "Select default coding agent",
                &CodingAgent::ALL,
                CodingAgent::Claude,
                |a| a.as_str(),
            )?,
        };
        let egress = match cli.egress {
            Some(e) => e,
            None => prompt_choice(
                input,
                output,
                "Select default sandbox egress profile",
                &EgressProfile::ALL,
                EgressProfile::DevDefault,
                |e| e.as_str(),
            )?,
        };
        let want_llm = if cli.pull_local_llm {
            true
        } else {
            prompt_yes_no(
                input,
                output,
                &format!(
                    "Pull starter local GGUF model ({}) via ramalama and enable chinstrap-llm.service?",
                    cli.llm_model
                ),
                false,
            )?
        };
        (agent, egress, want_llm)
    };

    let written = write_agent_and_egress_configs(&paths.config_dir, agent, egress)?;
    writeln!(
        output,
        "[2/4] Wrote {} (agent={}) and {} (egress={})",
        written.agents_path.display(),
        agent.as_str(),
        written.egress_path.display(),
        egress.as_str()
    )?;

    // Step 3: Optional local GGUF model pull & service enablement
    if want_local_llm {
        match setup_local_llm(&cli.llm_model) {
            LlmSetupResult::Configured { message, .. } => {
                writeln!(output, "[3/4] Local LLM: {message}")?;
            }
            LlmSetupResult::Skipped(msg) => {
                writeln!(output, "[3/4] Local LLM skipped: {msg}")?;
            }
            LlmSetupResult::Failed(err) => {
                writeln!(output, "[3/4] Local LLM warning: {err}")?;
            }
        }
    } else {
        writeln!(output, "[3/4] Local LLM: skipped (not selected)")?;
    }

    // Step 4: Non-destructive 4-point self-test
    let mut strict_ok = true;
    if cli.skip_self_test {
        writeln!(output, "[4/4] Self-test: skipped (--skip-self-test)")?;
    } else {
        writeln!(output, "[4/4] Running 4-point non-destructive self-test:")?;
        for check in run_self_test() {
            writeln!(
                output,
                "  - [{}] {}: {}",
                check.status.label(),
                check.name,
                check.detail
            )?;
            if matches!(check.status, CheckStatus::Warn | CheckStatus::Fail) {
                strict_ok = false;
            }
        }
    }

    Ok(strict_ok)
}

fn prompt_choice<R, W, T, F>(
    input: &mut R,
    output: &mut W,
    label: &str,
    options: &[T],
    default: T,
    display: F,
) -> Result<T>
where
    R: BufRead,
    W: Write,
    T: Copy + PartialEq,
    F: Fn(T) -> &'static str,
{
    writeln!(output, "\n{label}:")?;
    for (idx, opt) in options.iter().enumerate() {
        let marker = if *opt == default { " (default)" } else { "" };
        writeln!(output, "  {}) {}{}", idx + 1, display(*opt), marker)?;
    }

    loop {
        write!(output, "Choice [1-{}]: ", options.len())?;
        output.flush()?;
        let mut line = String::new();
        let bytes = input.read_line(&mut line)?;
        if bytes == 0 {
            return Ok(default);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(default);
        }
        if let Ok(num) = trimmed.parse::<usize>() {
            if num >= 1 && num <= options.len() {
                return Ok(options[num - 1]);
            }
        }
        if let Some(found) = options
            .iter()
            .copied()
            .find(|opt| display(*opt).eq_ignore_ascii_case(trimmed))
        {
            return Ok(found);
        }
        writeln!(
            output,
            "Invalid selection '{trimmed}'. Enter a number from 1 to {} or a name.",
            options.len()
        )?;
    }
}

fn prompt_yes_no<R: BufRead, W: Write>(
    input: &mut R,
    output: &mut W,
    question: &str,
    default: bool,
) -> Result<bool> {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        write!(output, "\n{question} {hint}: ")?;
        output.flush()?;
        let mut line = String::new();
        let bytes = input.read_line(&mut line)?;
        if bytes == 0 {
            return Ok(default);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            other => writeln!(output, "Please answer 'y' or 'n' (got '{other}').")?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::io::Cursor;

    #[test]
    fn non_interactive_end_to_end_creates_history_and_configs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let config = home.join(".config");
        let data = home.join(".local/share");
        std::fs::create_dir_all(config.join("sway")).unwrap();
        std::fs::write(config.join("sway/config"), "set $mod Mod4\n").unwrap();

        let cli = Cli::parse_from([
            "chinstrap-init",
            "--non-interactive",
            "--agent",
            "opencode",
            "--egress",
            "offline",
            "--skip-self-test",
            "--home-dir",
            home.to_str().unwrap(),
            "--config-dir",
            config.to_str().unwrap(),
            "--data-dir",
            data.to_str().unwrap(),
        ]);

        let mut input = Cursor::new(Vec::<u8>::new());
        let mut output = Vec::<u8>::new();
        let ok = run(&cli, &mut input, &mut output).unwrap();
        assert!(ok);

        assert!(data.join("chinstrap/config-history.git/HEAD").exists());
        let agents_raw = std::fs::read_to_string(config.join("chinstrap/agents.toml")).unwrap();
        let agents_doc: toml::Value = toml::from_str(&agents_raw).unwrap();
        let default_profile = agents_doc["profiles"]["default"].as_table().unwrap();
        assert_eq!(
            default_profile["image"].as_str(),
            Some("ghcr.io/chinstrap-os/agent-opencode:latest")
        );
        assert_eq!(default_profile["egress_profile"].as_str(), Some("offline"));
        let egress_raw = std::fs::read_to_string(config.join("chinstrap/egress.toml")).unwrap();
        let egress_doc: toml::Value = toml::from_str(&egress_raw).unwrap();
        assert_eq!(
            egress_doc["profiles"]["offline"]["mode"].as_str(),
            Some("deny_all")
        );

        let printed = String::from_utf8(output).unwrap();
        assert!(printed.contains("[1/4] Config history:"));
        assert!(printed.contains("[2/4] Wrote"));
        assert!(printed.contains("[3/4] Local LLM: skipped"));
        assert!(printed.contains("[4/4] Self-test: skipped"));
    }

    #[test]
    fn interactive_prompts_accept_numeric_and_yes_no_input() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let cli = Cli::parse_from([
            "chinstrap-init",
            "--skip-self-test",
            "--home-dir",
            home.to_str().unwrap(),
        ]);

        let mut input = Cursor::new(b"2\n2\nn\n".to_vec());
        let mut output = Vec::<u8>::new();
        run(&cli, &mut input, &mut output).unwrap();

        let agents_raw =
            std::fs::read_to_string(home.join(".config/chinstrap/agents.toml")).unwrap();
        let agents_doc: toml::Value = toml::from_str(&agents_raw).unwrap();
        let default_profile = agents_doc["profiles"]["default"].as_table().unwrap();
        assert_eq!(
            default_profile["image"].as_str(),
            Some("ghcr.io/chinstrap-os/agent-codex:latest")
        );
        assert_eq!(default_profile["egress_profile"].as_str(), Some("offline"));
        let egress_raw =
            std::fs::read_to_string(home.join(".config/chinstrap/egress.toml")).unwrap();
        assert!(egress_raw.contains("Selected default egress profile: offline"));
    }

    #[test]
    fn explicit_home_dir_ignores_host_xdg_env_vars() {
        let cli = Cli::parse_from(["chinstrap-init", "--home-dir", "/tmp/test-home"]);
        let resolved = resolve_paths_with_env(
            &cli,
            Some(PathBuf::from("/home/runner")),
            Some(PathBuf::from("/home/runner/.config")),
            Some(PathBuf::from("/home/runner/.local/share")),
        );
        assert_eq!(resolved.home_dir, PathBuf::from("/tmp/test-home"));
        assert_eq!(resolved.config_dir, PathBuf::from("/tmp/test-home/.config"));
        assert_eq!(
            resolved.data_dir,
            PathBuf::from("/tmp/test-home/.local/share")
        );

        let cli_no_home = Cli::parse_from(["chinstrap-init"]);
        let resolved_xdg = resolve_paths_with_env(
            &cli_no_home,
            Some(PathBuf::from("/home/runner")),
            Some(PathBuf::from("/custom/config")),
            Some(PathBuf::from("/custom/data")),
        );
        assert_eq!(resolved_xdg.config_dir, PathBuf::from("/custom/config"));
        assert_eq!(resolved_xdg.data_dir, PathBuf::from("/custom/data"));
    }
}
