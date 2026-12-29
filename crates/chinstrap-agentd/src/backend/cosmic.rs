//! COSMIC desktop backend (default floating/dock desktop with opt-in auto-tiling).

use super::{DesktopBackend, TilingMode, ValidationResult, WindowInfo};
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::path::Path;
use tracing::{debug, info};

#[derive(Debug, Default)]
pub struct CosmicBackend;

#[async_trait]
impl DesktopBackend for CosmicBackend {
    fn name(&self) -> &'static str {
        "cosmic"
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        // TODO(phase-2): Query cosmic-comp foreign toplevel Wayland protocol.
        debug!("COSMIC list_windows stub returning empty list");
        Ok(Vec::new())
    }

    async fn set_tiling_mode(&self, mode: TilingMode) -> Result<()> {
        info!(
            backend = "cosmic",
            ?mode,
            "set_tiling_mode requested (Phase 2 stub)"
        );
        Ok(())
    }

    async fn validate_config(&self, staged_path: &Path) -> Result<ValidationResult> {
        let content = tokio::fs::read_to_string(staged_path)
            .await
            .with_context(|| format!("failed to read staged RON file {}", staged_path.display()))?;
        match ron::from_str::<ron::Value>(&content) {
            Ok(_) => Ok(ValidationResult::ok()),
            Err(err) => Ok(ValidationResult::invalid(format!(
                "Invalid RON syntax: {err}"
            ))),
        }
    }

    async fn reload(&self) -> Result<()> {
        // COSMIC components watch `~/.config/cosmic/` for live file updates.
        info!(
            backend = "cosmic",
            "reload acknowledged (config watcher active)"
        );
        Ok(())
    }

    async fn set_sandbox_border(&self, window_id: &str, color: &str) -> Result<()> {
        info!(
            backend = "cosmic",
            window_id, color, "set_sandbox_border requested (Phase 2 stub)"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[tokio::test]
    async fn validates_ron_syntax() {
        let backend = CosmicBackend;

        let mut valid_file = tempfile::NamedTempFile::new().unwrap();
        write!(valid_file, "(enabled: true, gaps: (inner: 8, outer: 4))").unwrap();
        let valid = backend
            .validate_config(valid_file.path())
            .await
            .expect("validate_config should not fail unexpectedly");
        assert!(valid.valid);
        assert!(valid.diagnostics.is_empty());

        let mut invalid_file = tempfile::NamedTempFile::new().unwrap();
        write!(invalid_file, "(enabled: true, gaps: [unclosed").unwrap();
        let invalid = backend
            .validate_config(invalid_file.path())
            .await
            .expect("validate_config should return invalid ValidationResult");
        assert!(!invalid.valid);
        assert!(!invalid.diagnostics.is_empty());
    }
}
