//! COSMIC desktop backend (default floating/dock desktop with opt-in auto-tiling).

use super::{DesktopBackend, TilingMode, ValidationResult, WindowInfo};
use anyhow::Result;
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
        info!(backend = "cosmic", ?mode, "set_tiling_mode requested (Phase 2 stub)");
        Ok(())
    }

    async fn validate_config(&self, path: &Path, content: &str) -> Result<ValidationResult> {
        match ron::from_str::<ron::Value>(content) {
            Ok(_) => Ok(ValidationResult::ok()),
            Err(err) => Ok(ValidationResult::invalid(format!(
                "Invalid RON syntax in {}: {err}",
                path.display()
            ))),
        }
    }

    async fn reload(&self) -> Result<()> {
        // COSMIC components watch `~/.config/cosmic/` for live file updates.
        info!(backend = "cosmic", "reload acknowledged (config watcher active)");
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

    #[tokio::test]
    async fn validates_ron_syntax() {
        let backend = CosmicBackend;
        let path = Path::new("cosmic/com.system76.CosmicComp/v1/autotile");

        let valid = backend
            .validate_config(path, "(enabled: true, gaps: (inner: 8, outer: 4))")
            .await
            .expect("validate_config should not fail unexpectedly");
        assert!(valid.valid);
        assert!(valid.diagnostics.is_empty());

        let invalid = backend
            .validate_config(path, "(enabled: true, gaps: [unclosed")
            .await
            .expect("validate_config should return invalid ValidationResult");
        assert!(!invalid.valid);
        assert!(!invalid.diagnostics.is_empty());
    }
}
