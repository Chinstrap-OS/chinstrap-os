//! Optional starter GGUF model pull and `chinstrap-llm.service` activation.
//!
//! Phase 4's `chinstrap-llm.service` runs RamaLama in router mode, automatically
//! serving locally pulled GGUF models over `127.0.0.1:8080`.

use std::process::Command;

/// Outcome of attempting optional local LLM setup.
#[derive(Debug, Clone)]
pub enum LlmSetupResult {
    Skipped(String),
    Configured {
        model: String,
        service_enabled: bool,
        message: String,
    },
    Failed(String),
}

/// Pull `model` via `ramalama` and enable `chinstrap-llm.service`.
pub fn setup_local_llm(model: &str) -> LlmSetupResult {
    if !command_exists("ramalama") {
        return LlmSetupResult::Skipped(
            "ramalama not found in PATH; skipped local GGUF pull and chinstrap-llm.service setup"
                .to_string(),
        );
    }

    match Command::new("ramalama").args(["pull", model]).status() {
        Ok(status) if status.success() => {}
        Ok(status) => {
            return LlmSetupResult::Failed(format!(
                "ramalama pull {model} exited with status {status}"
            ));
        }
        Err(err) => {
            return LlmSetupResult::Failed(format!("failed to run ramalama pull {model}: {err}"));
        }
    }

    let enable_now = Command::new("systemctl")
        .args(["--user", "enable", "--now", "chinstrap-llm.service"])
        .output();

    match enable_now {
        Ok(out) if out.status.success() => LlmSetupResult::Configured {
            model: model.to_string(),
            service_enabled: true,
            message: format!("pulled {model} and enabled/started chinstrap-llm.service"),
        },
        _ => {
            // Fall back to enabling without --now when no user systemd manager is active.
            match Command::new("systemctl")
                .args(["--user", "enable", "chinstrap-llm.service"])
                .output()
            {
                Ok(out) if out.status.success() => LlmSetupResult::Configured {
                    model: model.to_string(),
                    service_enabled: true,
                    message: format!(
                        "pulled {model} and enabled chinstrap-llm.service (will start on next login)"
                    ),
                },
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    LlmSetupResult::Configured {
                        model: model.to_string(),
                        service_enabled: false,
                        message: format!(
                            "pulled {model}, but could not enable chinstrap-llm.service: {stderr}"
                        ),
                    }
                }
                Err(err) => LlmSetupResult::Configured {
                    model: model.to_string(),
                    service_enabled: false,
                    message: format!("pulled {model}, but systemctl was unavailable: {err}"),
                },
            }
        }
    }
}

pub(crate) fn command_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
    })
}
