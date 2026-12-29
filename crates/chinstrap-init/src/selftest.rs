//! Non-destructive 4-point first-boot self-test.

use crate::llm::command_exists;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);

/// Status reported for each self-test check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Warn,
    Skip,
    Fail,
}

impl CheckStatus {
    pub fn label(self) -> &'static str {
        match self {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Skip => "SKIP",
            CheckStatus::Fail => "FAIL",
        }
    }
}

/// Outcome of a single self-test check.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

/// Run all four non-destructive Chinstrap OS checks.
pub fn run_self_test() -> Vec<CheckResult> {
    let socket_path = resolve_agentd_socket_path();
    vec![
        check_agentd_socket(&socket_path),
        check_podman_krun(),
        check_wayland_security_context(),
        check_bootc_status(),
    ]
}

/// Resolve the `chinstrap-agentd` host-only control Unix socket path matching `chinstrap-agentd`.
pub fn resolve_agentd_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("CHINSTRAP_CONTROL_SOCKET") {
        return PathBuf::from(explicit);
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir)
            .join("chinstrap")
            .join("control.sock");
    }
    PathBuf::from("/tmp/chinstrap-control.sock")
}

/// 1. Check `chinstrap-agentd` control socket health via `{"op":"list_sandboxes"}`.
pub fn check_agentd_socket(socket_path: &Path) -> CheckResult {
    const NAME: &str = "chinstrap-agentd socket";

    if !socket_path.exists() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: format!("socket not found at {}", socket_path.display()),
        };
    }

    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(err) => {
            return CheckResult {
                name: NAME,
                status: CheckStatus::Fail,
                detail: format!("failed to connect to {}: {err}", socket_path.display()),
            };
        }
    };

    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));

    let req = r#"{"op":"list_sandboxes"}"#;
    if let Err(err) = writeln!(stream, "{req}").and_then(|_| stream.flush()) {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Fail,
            detail: format!("failed to send control probe: {err}"),
        };
    }

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if let Err(err) = reader.read_line(&mut line) {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Fail,
            detail: format!("failed to read control response: {err}"),
        };
    }

    let parsed: Value = match serde_json::from_str(&line) {
        Ok(v) => v,
        Err(err) => {
            return CheckResult {
                name: NAME,
                status: CheckStatus::Fail,
                detail: format!("invalid control JSON response: {err}"),
            };
        }
    };

    match parsed.get("status").and_then(Value::as_str) {
        Some("sandboxes") => {
            let count = parsed
                .get("sandboxes")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            CheckResult {
                name: NAME,
                status: CheckStatus::Pass,
                detail: format!("healthy ({count} active sandbox(es))"),
            }
        }
        Some("error") => {
            let message = parsed
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            CheckResult {
                name: NAME,
                status: CheckStatus::Fail,
                detail: format!("daemon returned error: {message}"),
            }
        }
        other => CheckResult {
            name: NAME,
            status: CheckStatus::Fail,
            detail: format!("unexpected control response status: {other:?}"),
        },
    }
}

/// 2. Check `podman --runtime=krun` kernel/runtime readiness without pulling images.
pub fn check_podman_krun() -> CheckResult {
    const NAME: &str = "podman --runtime=krun";

    if !command_exists("podman") {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: "podman not found in PATH".to_string(),
        };
    }

    let has_crun_krun = Path::new("/usr/bin/crun-krun").exists() || command_exists("crun-krun");
    let has_kvm = Path::new("/dev/kvm").exists();

    if !has_crun_krun {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: "crun-krun runtime binary not found".to_string(),
        };
    }

    if !has_kvm {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: "/dev/kvm not present (hardware virtualization unavailable)".to_string(),
        };
    }

    let info_ok = Command::new("podman")
        .args(["info", "--format", "{{.Host.OCIRuntime.Name}}"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !info_ok {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: "podman info failed; check rootless subuid/subgid configuration".to_string(),
        };
    }

    let alpine_exists = Command::new("podman")
        .args(["image", "exists", "alpine"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if alpine_exists {
        match Command::new("podman")
            .args([
                "run",
                "--runtime=krun",
                "--rm",
                "--network=none",
                "alpine",
                "uname",
                "-r",
            ])
            .output()
        {
            Ok(out) if out.status.success() => {
                let kernel = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return CheckResult {
                    name: NAME,
                    status: CheckStatus::Pass,
                    detail: format!("microVM booted (kernel {kernel})"),
                };
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return CheckResult {
                    name: NAME,
                    status: CheckStatus::Warn,
                    detail: format!("krun kernel probe failed: {stderr}"),
                };
            }
            Err(err) => {
                return CheckResult {
                    name: NAME,
                    status: CheckStatus::Warn,
                    detail: format!("failed to invoke podman --runtime=krun: {err}"),
                };
            }
        }
    }

    CheckResult {
        name: NAME,
        status: CheckStatus::Pass,
        detail:
            "crun-krun and /dev/kvm present (no local 'alpine' image cached for live boot probe)"
                .to_string(),
    }
}

/// 3. Check whether the active Wayland compositor advertises `wp_security_context_v1`.
pub fn check_wayland_security_context() -> CheckResult {
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").ok();
    check_wayland_security_context_env(wayland_display.as_deref(), runtime_dir.as_deref())
}

pub fn check_wayland_security_context_env(
    wayland_display: Option<&str>,
    runtime_dir: Option<&str>,
) -> CheckResult {
    const NAME: &str = "wp_security_context_v1";

    let Some(display) = wayland_display.filter(|s| !s.is_empty()) else {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Skip,
            detail: "not running inside a Wayland session (WAYLAND_DISPLAY unset)".to_string(),
        };
    };

    let socket_path = if Path::new(display).is_absolute() {
        PathBuf::from(display)
    } else if let Some(rt) = runtime_dir.filter(|s| !s.is_empty()) {
        Path::new(rt).join(display)
    } else {
        PathBuf::from(display)
    };

    match probe_wayland_global(&socket_path, "wp_security_context_manager_v1") {
        Ok(true) => CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: "compositor advertises wp_security_context_manager_v1".to_string(),
        },
        Ok(false) => CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: "compositor does not advertise wp_security_context_manager_v1".to_string(),
        },
        Err(socket_err) => {
            if command_exists("wayland-info") {
                if let Ok(out) = Command::new("wayland-info").output() {
                    if out.status.success() {
                        let text = String::from_utf8_lossy(&out.stdout);
                        return if text.contains("wp_security_context_manager_v1") {
                            CheckResult {
                                name: NAME,
                                status: CheckStatus::Pass,
                                detail: "compositor advertises wp_security_context_manager_v1 (via wayland-info)".to_string(),
                            }
                        } else {
                            CheckResult {
                                name: NAME,
                                status: CheckStatus::Warn,
                                detail: "wp_security_context_manager_v1 not listed by wayland-info"
                                    .to_string(),
                            }
                        };
                    }
                }
            }
            CheckResult {
                name: NAME,
                status: CheckStatus::Warn,
                detail: format!(
                    "could not probe Wayland socket {}: {socket_err}",
                    socket_path.display()
                ),
            }
        }
    }
}

/// Minimal pure-Rust Wayland wire-protocol probe (`wl_display.get_registry` + `wl_display.sync`).
pub fn probe_wayland_global(socket_path: &Path, target_interface: &str) -> std::io::Result<bool> {
    const WL_DISPLAY_ID: u32 = 1;
    const WL_REGISTRY_ID: u32 = 2;
    const WL_CALLBACK_ID: u32 = 3;

    const WL_DISPLAY_SYNC_OPCODE: u32 = 0;
    const WL_DISPLAY_GET_REGISTRY_OPCODE: u32 = 1;

    const WL_DISPLAY_ERROR_EVENT: u16 = 0;
    const WL_REGISTRY_GLOBAL_EVENT: u16 = 0;
    const WL_CALLBACK_DONE_EVENT: u16 = 0;

    let mut stream = UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;

    let mut req = Vec::with_capacity(24);
    // wl_display.get_registry(new_id = 2)
    req.extend_from_slice(&WL_DISPLAY_ID.to_ne_bytes());
    req.extend_from_slice(&((12u32 << 16) | WL_DISPLAY_GET_REGISTRY_OPCODE).to_ne_bytes());
    req.extend_from_slice(&WL_REGISTRY_ID.to_ne_bytes());
    // wl_display.sync(new_id = 3)
    req.extend_from_slice(&WL_DISPLAY_ID.to_ne_bytes());
    req.extend_from_slice(&((12u32 << 16) | WL_DISPLAY_SYNC_OPCODE).to_ne_bytes());
    req.extend_from_slice(&WL_CALLBACK_ID.to_ne_bytes());

    stream.write_all(&req)?;
    stream.flush()?;

    let mut found = false;
    let mut header = [0u8; 8];

    loop {
        stream.read_exact(&mut header)?;
        let object_id = u32::from_ne_bytes(header[0..4].try_into().unwrap());
        let size_and_opcode = u32::from_ne_bytes(header[4..8].try_into().unwrap());
        let msg_size = (size_and_opcode >> 16) as usize;
        let opcode = (size_and_opcode & 0xffff) as u16;

        if msg_size < 8 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid Wayland message size",
            ));
        }

        let payload_len = msg_size - 8;
        let mut payload = vec![0u8; payload_len];
        if payload_len > 0 {
            stream.read_exact(&mut payload)?;
        }

        if object_id == WL_REGISTRY_ID && opcode == WL_REGISTRY_GLOBAL_EVENT {
            if let Some(iface) = parse_registry_global_interface(&payload) {
                if iface == target_interface {
                    found = true;
                }
            }
        } else if object_id == WL_CALLBACK_ID && opcode == WL_CALLBACK_DONE_EVENT {
            return Ok(found);
        } else if object_id == WL_DISPLAY_ID && opcode == WL_DISPLAY_ERROR_EVENT {
            return Err(std::io::Error::other(
                "compositor returned wl_display.error",
            ));
        }
    }
}

fn parse_registry_global_interface(payload: &[u8]) -> Option<&str> {
    if payload.len() < 8 {
        return None;
    }
    let str_len = u32::from_ne_bytes(payload[4..8].try_into().ok()?) as usize;
    if str_len == 0 || payload.len() < 8 + str_len {
        return None;
    }
    let bytes = &payload[8..8 + str_len - 1];
    std::str::from_utf8(bytes).ok()
}

/// 4. Check `bootc status` without mutating system state.
pub fn check_bootc_status() -> CheckResult {
    const NAME: &str = "bootc status";

    if !command_exists("bootc") {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: "bootc not found in PATH".to_string(),
        };
    }

    match Command::new("bootc").args(["status", "--json"]).output() {
        Ok(out) if out.status.success() => {
            if let Ok(json) = serde_json::from_slice::<Value>(&out.stdout) {
                if let Some(image) = json
                    .pointer("/status/booted/image/image/image")
                    .and_then(Value::as_str)
                {
                    return CheckResult {
                        name: NAME,
                        status: CheckStatus::Pass,
                        detail: format!("booted image: {image}"),
                    };
                }
            }
            CheckResult {
                name: NAME,
                status: CheckStatus::Pass,
                detail: "bootc status succeeded".to_string(),
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            CheckResult {
                name: NAME,
                status: CheckStatus::Warn,
                detail: if stderr.is_empty() {
                    format!("bootc status exited with {}", out.status)
                } else {
                    format!("bootc status unavailable: {stderr}")
                },
            }
        }
        Err(err) => CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: format!("failed to run bootc status: {err}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn agentd_socket_check_passes_and_warns_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("chinstrap-agentd.sock");

        let missing = check_agentd_socket(&sock);
        assert_eq!(missing.status, CheckStatus::Warn);

        let listener = UnixListener::bind(&sock).unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("list_sandboxes"));
            writeln!(stream, r#"{{"status":"sandboxes","sandboxes":[]}}"#).unwrap();
        });

        let res = check_agentd_socket(&sock);
        handle.join().unwrap();
        assert_eq!(res.status, CheckStatus::Pass);
        assert!(res.detail.contains("0 active sandbox(es)"));
    }

    fn encode_global_event(name: u32, iface: &str, version: u32) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.to_ne_bytes());
        let with_nul = iface.len() + 1;
        payload.extend_from_slice(&(with_nul as u32).to_ne_bytes());
        payload.extend_from_slice(iface.as_bytes());
        payload.push(0);
        while !payload.len().is_multiple_of(4) {
            payload.push(0);
        }
        payload.extend_from_slice(&version.to_ne_bytes());

        let msg_size = (8 + payload.len()) as u32;
        let mut msg = Vec::with_capacity(msg_size as usize);
        msg.extend_from_slice(&2u32.to_ne_bytes()); // wl_registry = 2
        msg.extend_from_slice(&(msg_size << 16).to_ne_bytes()); // opcode = 0
        msg.extend_from_slice(&payload);
        msg
    }

    fn encode_callback_done() -> Vec<u8> {
        let mut msg = Vec::with_capacity(12);
        msg.extend_from_slice(&3u32.to_ne_bytes()); // wl_callback = 3
        msg.extend_from_slice(&(12u32 << 16).to_ne_bytes()); // opcode = 0
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg
    }

    #[test]
    fn wayland_probe_detects_present_and_absent_security_context() {
        let skip = check_wayland_security_context_env(None, None);
        assert_eq!(skip.status, CheckStatus::Skip);

        for expect_present in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("wayland-0");
            let listener = UnixListener::bind(&sock).unwrap();

            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 24];
                stream.read_exact(&mut req).unwrap();
                stream
                    .write_all(&encode_global_event(1, "wl_compositor", 6))
                    .unwrap();
                if expect_present {
                    stream
                        .write_all(&encode_global_event(2, "wp_security_context_manager_v1", 1))
                        .unwrap();
                }
                stream.write_all(&encode_callback_done()).unwrap();
            });

            let res = check_wayland_security_context_env(
                Some("wayland-0"),
                Some(dir.path().to_str().unwrap()),
            );
            handle.join().unwrap();

            if expect_present {
                assert_eq!(res.status, CheckStatus::Pass);
            } else {
                assert_eq!(res.status, CheckStatus::Warn);
            }
        }
    }
}
