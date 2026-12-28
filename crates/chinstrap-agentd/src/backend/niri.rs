//! Niri scrolling Wayland compositor backend (`niri validate -c`).

use super::{DesktopBackend, TilingMode, ValidationResult, WindowInfo};
use anyhow::Result;
use async_trait::async_trait;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tracing::{debug, info};

#[derive(Debug, Default)]
pub struct NiriBackend;

#[async_trait]
impl DesktopBackend for NiriBackend {
    fn name(&self) -> &'static str {
        "niri"
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        // TODO(phase-2): Query `niri msg --json windows`.
        debug!("Niri list_windows stub returning empty list");
        Ok(Vec::new())
    }

    async fn set_tiling_mode(&self, mode: TilingMode) -> Result<()> {
        info!(backend = "niri", ?mode, "set_tiling_mode requested (Phase 2 stub)");
        Ok(())
    }

    async fn validate_config(&self, path: &Path, content: &str) -> Result<ValidationResult> {
        let tmp_path = write_temp_config("niri", "kdl", content).await?;
        let output = Command::new("niri")
            .args(["validate", "-c"])
            .arg(&tmp_path)
            .output()
            .await;
        let _ = tokio::fs::remove_file(&tmp_path).await;

        match output {
            Ok(out) if out.status.success() => Ok(ValidationResult::ok()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let detail = if !stderr.is_empty() { stderr } else { stdout };
                Ok(ValidationResult::invalid(format!(
                    "niri validate failed for {}: {detail}",
                    path.display()
                )))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(ValidationResult::invalid(
                "niri binary not found in PATH; cannot validate KDL config",
            )),
            Err(err) => Err(err.into()),
        }
    }

    async fn reload(&self) -> Result<()> {
        info!(backend = "niri", "reload requested (niri auto-reloads on file write)");
        Ok(())
    }

    async fn set_sandbox_border(&self, window_id: &str, color: &str) -> Result<()> {
        info!(
            backend = "niri",
            window_id, color, "set_sandbox_border requested (Phase 2 stub)"
        );
        Ok(())
    }
}

async fn write_temp_config(prefix: &str, ext: &str, content: &str) -> Result<std::path::PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let filename = format!("chinstrap-validate-{prefix}-{}-{nanos}.{ext}", std::process::id());
    let tmp_path = std::env::temp_dir().join(filename);
    tokio::fs::write(&tmp_path, content).await?;
    Ok(tmp_path)
}
