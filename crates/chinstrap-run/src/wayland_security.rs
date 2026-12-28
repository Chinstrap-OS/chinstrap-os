//! Restricted Wayland socket minting via `wp_security_context_v1`.
//!
//! Connects to the host Wayland display, binds `wp_security_context_manager_v1`,
//! creates a listening Unix socket at `$XDG_RUNTIME_DIR/chinstrap/wl-<instance_id>.sock`
//! (dir mode `0700`, socket mode `0600`) together with an `O_CLOEXEC` OS pipe,
//! registers the security context metadata, and waits for a Wayland roundtrip
//! before returning. Dropping [`RestrictedWaylandHandle`] closes the write end
//! of the pipe (triggering `POLLHUP` in the compositor so it tears down the
//! listener) and removes the socket file.

use anyhow::{bail, Context, Result};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use tracing::debug;
use wayland_client::globals::{registry_queue_init, BindError, GlobalListContents};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

/// Reverse-DNS sandbox engine identifier registered with the compositor.
pub const SANDBOX_ENGINE: &str = "org.chinstrap-os";

/// Identity metadata attached to a restricted Wayland security context.
#[derive(Debug, Clone)]
pub struct SecurityContextSpec {
    pub app_id: String,
    pub sandbox_engine: String,
    pub instance_id: String,
}

impl SecurityContextSpec {
    pub fn new(app_id: impl Into<String>, instance_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            sandbox_engine: SANDBOX_ENGINE.to_string(),
            instance_id: instance_id.into(),
        }
    }
}

/// Host-authoritative handle for a minted restricted Wayland socket.
///
/// Holding this value keeps the compositor's `wp_security_context_v1` listener
/// open. Dropping it closes `close_write_fd` first (signaling `POLLHUP` to the
/// compositor) and unlinks `socket_path`.
#[derive(Debug)]
pub struct RestrictedWaylandHandle {
    socket_path: PathBuf,
    close_write_fd: Option<OwnedFd>,
    cleanup_on_drop: bool,
}

impl RestrictedWaylandHandle {
    /// Filesystem path to the restricted Wayland Unix socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Construct a non-listening placeholder path for `--dry-run` output.
    pub fn placeholder_for_dry_run(runtime_dir: &Path, instance_id: &str) -> Self {
        Self {
            socket_path: restricted_socket_path(runtime_dir, instance_id),
            close_write_fd: None,
            cleanup_on_drop: false,
        }
    }

    #[cfg(test)]
    pub fn from_parts_for_test(socket_path: PathBuf, close_write_fd: OwnedFd) -> Self {
        Self {
            socket_path,
            close_write_fd: Some(close_write_fd),
            cleanup_on_drop: true,
        }
    }
}

impl Drop for RestrictedWaylandHandle {
    fn drop(&mut self) {
        // Close the write end of the close_fd pipe first so the compositor sees
        // POLLHUP immediately and stops accepting new sandbox connections.
        drop(self.close_write_fd.take());

        if self.cleanup_on_drop {
            if let Err(err) = std::fs::remove_file(&self.socket_path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    debug!(
                        socket = %self.socket_path.display(),
                        error = %err,
                        "failed to remove restricted Wayland socket on drop"
                    );
                }
            }
        }
    }
}

struct SecurityContextState;

impl Dispatch<WlRegistry, GlobalListContents> for SecurityContextState {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegistry,
        _event: <WlRegistry as wayland_client::Proxy>::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(SecurityContextState: ignore WpSecurityContextManagerV1);
delegate_noop!(SecurityContextState: ignore WpSecurityContextV1);

fn sanitize_instance_id(instance_id: &str) -> String {
    instance_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Compute `$XDG_RUNTIME_DIR/chinstrap/wl-<instance_id>.sock`.
pub fn restricted_socket_path(runtime_dir: &Path, instance_id: &str) -> PathBuf {
    runtime_dir
        .join("chinstrap")
        .join(format!("wl-{}.sock", sanitize_instance_id(instance_id)))
}

fn create_cloexec_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .context("failed to create close_fd pipe for wp_security_context_v1");
    }
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    Ok((read_fd, write_fd))
}

/// Mint a real restricted Wayland socket using `wp_security_context_v1`.
///
/// Fails with a clear diagnostic error if the compositor cannot be reached or
/// does not advertise `wp_security_context_manager_v1`.
pub fn mint_wayland_security_context(
    spec: &SecurityContextSpec,
    runtime_dir: &Path,
) -> Result<RestrictedWaylandHandle> {
    if spec.app_id.trim().is_empty() {
        bail!("--app-id must not be empty");
    }
    if spec.instance_id.trim().is_empty() {
        bail!("instance_id must not be empty");
    }

    let conn = Connection::connect_to_env().context(
        "failed to connect to host Wayland display (check WAYLAND_DISPLAY and XDG_RUNTIME_DIR)",
    )?;
    let (globals, mut event_queue) = registry_queue_init::<SecurityContextState>(&conn)
        .context("failed to query Wayland globals from host compositor")?;
    let qh = event_queue.handle();

    let manager: WpSecurityContextManagerV1 = match globals.bind(&qh, 1..=1, ()) {
        Ok(m) => m,
        Err(BindError::NotPresent) => bail!(
            "active Wayland compositor does not advertise wp_security_context_manager_v1; \
             restricted GUI sandboxing requires a compositor with wp_security_context_v1 support \
             (COSMIC, Niri, Sway >= 1.9)"
        ),
        Err(BindError::UnsupportedVersion) => bail!(
            "active Wayland compositor advertises an unsupported version of wp_security_context_manager_v1"
        ),
    };

    let chinstrap_dir = runtime_dir.join("chinstrap");
    std::fs::create_dir_all(&chinstrap_dir).with_context(|| {
        format!(
            "failed to create Chinstrap runtime directory {}",
            chinstrap_dir.display()
        )
    })?;
    std::fs::set_permissions(&chinstrap_dir, std::fs::Permissions::from_mode(0o700)).with_context(
        || {
            format!(
                "failed to chmod 0700 on Chinstrap runtime directory {}",
                chinstrap_dir.display()
            )
        },
    )?;

    let socket_path = restricted_socket_path(runtime_dir, &spec.instance_id);
    if socket_path.exists() {
        std::fs::remove_file(&socket_path).with_context(|| {
            format!(
                "failed to remove stale restricted Wayland socket {}",
                socket_path.display()
            )
        })?;
    }

    let listener = UnixListener::bind(&socket_path).with_context(|| {
        format!(
            "failed to bind restricted Wayland socket {}",
            socket_path.display()
        )
    })?;
    if let Err(err) = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
    {
        let _ = std::fs::remove_file(&socket_path);
        return Err(err).with_context(|| {
            format!(
                "failed to chmod 0600 on restricted Wayland socket {}",
                socket_path.display()
            )
        });
    }

    let (close_read_fd, close_write_fd) = match create_cloexec_pipe() {
        Ok(fds) => fds,
        Err(err) => {
            let _ = std::fs::remove_file(&socket_path);
            return Err(err);
        }
    };

    let security_ctx = manager.create_listener(listener.as_fd(), close_read_fd.as_fd(), &qh, ());
    security_ctx.set_sandbox_engine(spec.sandbox_engine.clone());
    security_ctx.set_app_id(spec.app_id.clone());
    security_ctx.set_instance_id(spec.instance_id.clone());
    security_ctx.commit();

    let mut state = SecurityContextState;
    if let Err(err) = event_queue.roundtrip(&mut state) {
        let _ = std::fs::remove_file(&socket_path);
        return Err(err).context(
            "Wayland roundtrip failed while committing wp_security_context_v1 listener",
        );
    }

    // The compositor holds its own duplicated copies of listen_fd and close_read_fd.
    security_ctx.destroy();
    manager.destroy();
    let _ = conn.flush();

    debug!(
        app_id = %spec.app_id,
        engine = %spec.sandbox_engine,
        instance = %spec.instance_id,
        socket = %socket_path.display(),
        "minted restricted wp_security_context_v1 Wayland socket"
    );

    Ok(RestrictedWaylandHandle {
        socket_path,
        close_write_fd: Some(close_write_fd),
        cleanup_on_drop: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn restricted_socket_path_uses_chinstrap_dir_and_instance_id() {
        let path = restricted_socket_path(Path::new("/run/user/1000"), "abc-123/456");
        assert_eq!(
            path,
            PathBuf::from("/run/user/1000/chinstrap/wl-abc-123_456.sock")
        );
    }

    #[test]
    fn handle_drop_closes_pipe_and_removes_socket_file() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("wl-test.sock");
        std::fs::write(&sock_path, b"").unwrap();
        assert!(sock_path.exists());

        let (read_fd, write_fd) = create_cloexec_pipe().unwrap();
        let mut reader = std::fs::File::from(read_fd);

        let handle = RestrictedWaylandHandle::from_parts_for_test(sock_path.clone(), write_fd);
        assert_eq!(handle.socket_path(), sock_path.as_path());
        drop(handle);

        assert!(!sock_path.exists(), "socket file should be removed on drop");
        let mut buf = [0u8; 1];
        let n = reader
            .read(&mut buf)
            .expect("reading closed pipe should return EOF");
        assert_eq!(n, 0, "close_read_fd should observe EOF when handle drops");
    }
}
