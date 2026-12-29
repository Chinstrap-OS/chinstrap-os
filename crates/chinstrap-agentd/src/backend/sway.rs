//! Sway tiling Wayland compositor backend (`sway -C -c`).

use super::{DesktopBackend, TilingMode, ValidationResult, WindowInfo};
use anyhow::Result;
use async_trait::async_trait;
use std::io::ErrorKind;
use std::path::Path;
use tokio::process::Command;
use tracing::{debug, info};

#[derive(Debug, Default)]
pub struct SwayBackend;

#[async_trait]
impl DesktopBackend for SwayBackend {
    fn name(&self) -> &'static str {
        "sway"
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        // TODO(phase-2): Query `swaymsg -t get_tree`.
        debug!("Sway list_windows stub returning empty list");
        Ok(Vec::new())
    }

    async fn set_tiling_mode(&self, mode: TilingMode) -> Result<()> {
        info!(
            backend = "sway",
            ?mode,
            "set_tiling_mode requested (Phase 2 stub)"
        );
        Ok(())
    }

    async fn validate_config(&self, staged_path: &Path) -> Result<ValidationResult> {
        let output = Command::new("sway")
            .args(["-C", "-c"])
            .arg(staged_path)
            .output()
            .await;

        match output {
            Ok(out) if out.status.success() => Ok(ValidationResult::ok()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let detail = if !stderr.is_empty() { stderr } else { stdout };
                Ok(ValidationResult::invalid(format!(
                    "sway -C failed for {}: {detail}",
                    staged_path.display()
                )))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(ValidationResult::invalid(
                "sway binary not found in PATH; cannot validate Sway config",
            )),
            Err(err) => Err(err.into()),
        }
    }

    async fn reload(&self) -> Result<()> {
        info!(
            backend = "sway",
            "reload requested (TODO: invoke `swaymsg reload`)"
        );
        Ok(())
    }

    async fn set_sandbox_border(&self, window_id: &str, color: &str) -> Result<()> {
        info!(
            backend = "sway",
            window_id, color, "set_sandbox_border requested (Phase 2 stub)"
        );
        Ok(())
    }
}
