//! Desktop compositor backend abstraction and runtime detection.

pub mod cosmic;
pub mod niri;
pub mod sway;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use cosmic::CosmicBackend;
pub use niri::NiriBackend;
pub use sway::SwayBackend;

/// Summary of an open window returned by a desktop backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: String,
    pub app_id: String,
    pub title: String,
    pub workspace: Option<String>,
    pub focused: bool,
}

/// Supported tiling strategies across desktop backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TilingMode {
    Floating,
    AutoTiling,
    Scrolling,
}

/// Outcome of validating a compositor configuration document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationResult {
    pub valid: bool,
    pub diagnostics: Vec<String>,
}

impl ValidationResult {
    pub fn ok() -> Self {
        Self {
            valid: true,
            diagnostics: Vec::new(),
        }
    }

    pub fn invalid(diagnostic: impl Into<String>) -> Self {
        Self {
            valid: false,
            diagnostics: vec![diagnostic.into()],
        }
    }
}

/// Uniform async interface for COSMIC, Niri, and Sway desktop sessions.
#[async_trait]
pub trait DesktopBackend: Send + Sync {
    /// Canonical lowercase backend identifier (`"cosmic"`, `"niri"`, `"sway"`).
    fn name(&self) -> &'static str;

    /// List currently mapped windows visible to the active compositor.
    async fn list_windows(&self) -> Result<Vec<WindowInfo>>;

    /// Request a tiling mode change on the active workspace/session.
    async fn set_tiling_mode(&self, mode: TilingMode) -> Result<()>;

    /// Validate a candidate configuration file without applying it.
    async fn validate_config(&self, path: &Path, content: &str) -> Result<ValidationResult>;

    /// Reload compositor configuration after an approved change is applied.
    async fn reload(&self) -> Result<()>;

    /// Apply a visual sandbox border indicator around a window.
    async fn set_sandbox_border(&self, window_id: &str, color: &str) -> Result<()>;
}

/// Detect the active desktop backend from `$XDG_CURRENT_DESKTOP`.
///
/// Defaults to [`CosmicBackend`] when the variable is unset or unrecognized.
pub fn detect_backend() -> Box<dyn DesktopBackend> {
    let val = std::env::var("XDG_CURRENT_DESKTOP").ok();
    detect_backend_from_value(val.as_deref())
}

/// Pure helper that selects a backend from a colon-delimited `XDG_CURRENT_DESKTOP` value.
pub fn detect_backend_from_value(desktop: Option<&str>) -> Box<dyn DesktopBackend> {
    if let Some(raw) = desktop {
        for token in raw.split(':').map(|s| s.trim().to_ascii_lowercase()) {
            match token.as_str() {
                "niri" => return Box::new(NiriBackend::default()),
                "sway" => return Box::new(SwayBackend::default()),
                "cosmic" => return Box::new(CosmicBackend::default()),
                _ => continue,
            }
        }
    }

    Box::new(CosmicBackend::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_backend_handles_standard_and_composite_values() {
        assert_eq!(detect_backend_from_value(None).name(), "cosmic");
        assert_eq!(detect_backend_from_value(Some("")).name(), "cosmic");
        assert_eq!(detect_backend_from_value(Some("COSMIC")).name(), "cosmic");
        assert_eq!(detect_backend_from_value(Some("niri")).name(), "niri");
        assert_eq!(detect_backend_from_value(Some("Niri:GNOME")).name(), "niri");
        assert_eq!(
            detect_backend_from_value(Some("wlroots:sway")).name(),
            "sway"
        );
        assert_eq!(
            detect_backend_from_value(Some("unknown-desktop")).name(),
            "cosmic"
        );
    }
}
