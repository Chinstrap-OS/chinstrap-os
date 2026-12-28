//! Stub for minting restricted Wayland sockets via `wp_security_context_v1`.
//!
//! TODO(phase-2): Connect to the compositor's `WAYLAND_DISPLAY`, bind the
//! `wp_security_context_manager_v1` global, create a `wp_security_context_v1`
//! listener fd with `set_sandbox_engine("org.chinstrap.sandbox")`,
//! `set_app_id(spec.app_id)`, and `set_instance_id(spec.instance_id)`, then
//! `commit()` and hand the restricted socket exclusively to the sandbox.

use anyhow::Result;
use std::path::{Path, PathBuf};
use tracing::debug;

/// Identity metadata attached to a restricted Wayland security context.
#[derive(Debug, Clone)]
pub struct SecurityContextSpec {
    pub app_id: String,
    pub sandbox_engine: String,
    pub instance_id: String,
}

impl SecurityContextSpec {
    pub fn new(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            sandbox_engine: "org.chinstrap.run".to_string(),
            instance_id: format!("pid-{}", std::process::id()),
        }
    }
}

/// Handle representing a Wayland socket minted for a sandboxed GUI app.
#[derive(Debug, Clone)]
pub struct MintedWaylandSocket {
    pub socket_path: PathBuf,
    pub display_name: String,
    pub is_stub: bool,
}

/// Mint a placeholder restricted Wayland socket path for the Day-1 prototype.
pub fn mint_wayland_security_context(
    spec: &SecurityContextSpec,
    runtime_dir: &Path,
) -> Result<MintedWaylandSocket> {
    let sanitized_id: String = spec
        .app_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' })
        .collect();
    let display_name = format!("wayland-chinstrap-{sanitized_id}");
    let socket_path = runtime_dir.join(&display_name);

    debug!(
        app_id = %spec.app_id,
        engine = %spec.sandbox_engine,
        instance = %spec.instance_id,
        socket = %socket_path.display(),
        "minted stub Wayland security context socket (TODO: wp_security_context_v1)"
    );

    Ok(MintedWaylandSocket {
        socket_path,
        display_name,
        is_stub: true,
    })
}
