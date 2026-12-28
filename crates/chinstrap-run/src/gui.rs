//! Hardware-tiered GUI sandbox dispatch (`muvm` primary vs. NVIDIA CDI fallback).

use crate::agent::{ensure_rootless, validate_workspace_path, CommandSpec};
use crate::cli::{GpuMode, GuiArgs};
use anyhow::{bail, Result};
use std::path::Path;

/// Default NVIDIA device node checked for hardware fallback detection.
pub const DEFAULT_NVIDIA_DEVICE: &str = "/dev/nvidia0";

/// Deterministic accent colors assigned to GUI sandboxes when `--border-color` is omitted.
const DEFAULT_BORDER_PALETTE: &[&str] = &[
    "#7fc8ff",
    "#94e2d5",
    "#f9e2af",
    "#fab387",
    "#cba6f7",
    "#a6e3a1",
];

/// Selected GPU execution tier for sandboxed GUI applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuBackend {
    /// AMD / Intel primary path: `muvm` microVM with `virtio-gpu`.
    AmdIntel,
    /// NVIDIA fallback path: rootless Podman with NVIDIA Container Device Interface.
    Nvidia,
}

/// Detect the GPU backend using the host's `/dev/nvidia0` node.
pub fn detect_gpu_backend() -> GpuBackend {
    detect_gpu_backend_at(Path::new(DEFAULT_NVIDIA_DEVICE))
}

/// Testable helper selecting [`GpuBackend::Nvidia`] when `nvidia_device` exists.
pub fn detect_gpu_backend_at(nvidia_device: &Path) -> GpuBackend {
    if nvidia_device.exists() {
        GpuBackend::Nvidia
    } else {
        GpuBackend::AmdIntel
    }
}

/// Resolve the effective backend given the user's `--backend` override.
pub fn resolve_gpu_backend(mode: GpuMode, nvidia_device: &Path) -> GpuBackend {
    match mode {
        GpuMode::Auto => detect_gpu_backend_at(nvidia_device),
        GpuMode::Muvm => GpuBackend::AmdIntel,
        GpuMode::NvidiaPodman => GpuBackend::Nvidia,
    }
}

/// Resolve and validate the sandbox border color (explicit `#RRGGBB`/`#RRGGBBAA`
/// or a deterministic palette accent derived from `app_id`).
pub fn resolve_border_color(app_id: &str, explicit: Option<&str>) -> Result<String> {
    if let Some(color) = explicit {
        let Some(hex) = color.strip_prefix('#') else {
            bail!("invalid --border-color '{color}': expected #RRGGBB or #RRGGBBAA");
        };
        if !((hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())) {
            bail!("invalid --border-color '{color}': expected #RRGGBB or #RRGGBBAA");
        }
        return Ok(color.to_string());
    }

    // FNV-1a 64-bit hash for a deterministic per-app accent color.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in app_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let idx = (hash as usize) % DEFAULT_BORDER_PALETTE.len();
    Ok(DEFAULT_BORDER_PALETTE[idx].to_string())
}

/// Build the sandboxed GUI launch command for the resolved GPU tier.
///
/// Refuses UID 0 and validates any optional `--workspace` mount so host
/// `$HOME`, `~/.ssh`, `~/.aws`, `/`, and `$XDG_RUNTIME_DIR` are never exposed.
pub fn build_gui_command(
    opts: &GuiArgs,
    backend: GpuBackend,
    socket_path: &Path,
    instance_id: &str,
    home_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
    euid: u32,
) -> Result<CommandSpec> {
    ensure_rootless(euid)?;

    if let Some(workspace) = opts.workspace.as_deref() {
        validate_workspace_path(workspace, home_dir, runtime_dir)?;
    }

    let container_name = format!("chinstrap-gui-{instance_id}");

    match backend {
        GpuBackend::AmdIntel => {
            // AMD/Intel primary path: pass the restricted Wayland socket via
            // WAYLAND_DISPLAY in the child environment so `muvm`/`libkrun`
            // forwards only that restricted listener instead of the host display.
            let mut args = vec![
                "--".to_string(),
                "podman".to_string(),
                "run".to_string(),
                "--rm".to_string(),
                "--name".to_string(),
                container_name,
                "--security-opt=no-new-privileges".to_string(),
                "--label".to_string(),
                format!("org.chinstrap.app_id={}", opts.app_id),
                "--label".to_string(),
                format!("org.chinstrap.instance_id={instance_id}"),
            ];
            if let Some(workspace) = opts.workspace.as_deref() {
                args.push("-v".to_string());
                args.push(format!("{}:/workspace:rw,Z", workspace.display()));
                args.push("-w".to_string());
                args.push("/workspace".to_string());
            }
            args.push(opts.image.clone());
            args.extend(opts.cmd.iter().cloned());

            Ok(CommandSpec {
                program: "muvm".to_string(),
                args,
                env: vec![(
                    "WAYLAND_DISPLAY".to_string(),
                    socket_path.to_string_lossy().into_owned(),
                )],
            })
        }
        GpuBackend::Nvidia => {
            // NVIDIA fallback path: rootless Podman + NVIDIA CDI mounting only
            // the restricted Wayland socket (never host $HOME or XDG_RUNTIME_DIR).
            let wayland_mount = format!("{}:/run/user/1000/wayland-0:rw", socket_path.display());
            let mut args = vec![
                "run".to_string(),
                "--rm".to_string(),
                "--name".to_string(),
                container_name,
                "--device".to_string(),
                "nvidia.com/gpu=all".to_string(),
                "--security-opt=no-new-privileges".to_string(),
                "--label".to_string(),
                format!("org.chinstrap.app_id={}", opts.app_id),
                "--label".to_string(),
                format!("org.chinstrap.instance_id={instance_id}"),
                "-v".to_string(),
                wayland_mount,
                "-e".to_string(),
                "XDG_RUNTIME_DIR=/run/user/1000".to_string(),
                "-e".to_string(),
                "WAYLAND_DISPLAY=wayland-0".to_string(),
            ];
            if let Some(workspace) = opts.workspace.as_deref() {
                args.push("-v".to_string());
                args.push(format!("{}:/workspace:rw,Z", workspace.display()));
                args.push("-w".to_string());
                args.push("/workspace".to_string());
            }
            args.push(opts.image.clone());
            args.extend(opts.cmd.iter().cloned());

            Ok(CommandSpec {
                program: "podman".to_string(),
                args,
                env: Vec::new(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_args(workspace: Option<PathBuf>) -> GuiArgs {
        GuiArgs {
            app_id: "org.example.Editor".into(),
            image: "ghcr.io/chinstrap-os/gui-sample:latest".into(),
            workspace,
            border_color: None,
            backend: GpuMode::Auto,
            control_socket: None,
            dry_run: true,
            cmd: vec!["editor".into()],
        }
    }

    #[test]
    fn detects_gpu_backend_from_device_node() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nvidia0");
        assert_eq!(detect_gpu_backend_at(&missing), GpuBackend::AmdIntel);

        std::fs::write(&missing, b"").unwrap();
        assert_eq!(detect_gpu_backend_at(&missing), GpuBackend::Nvidia);
    }

    #[test]
    fn builds_muvm_amd_intel_gui_command_with_restricted_socket() {
        let opts = sample_args(Some(PathBuf::from("/home/dev/project")));
        let sock = Path::new("/run/user/1000/chinstrap/wl-inst-42.sock");
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");

        let cmd = build_gui_command(
            &opts,
            GpuBackend::AmdIntel,
            sock,
            "inst-42",
            Some(home),
            Some(rt),
            1000,
        )
        .unwrap();

        assert_eq!(cmd.program, "muvm");
        assert_eq!(
            cmd.env,
            vec![(
                "WAYLAND_DISPLAY".to_string(),
                "/run/user/1000/chinstrap/wl-inst-42.sock".to_string()
            )]
        );
        assert!(cmd.args.contains(&"podman".to_string()));
        assert!(cmd.args.contains(&"chinstrap-gui-inst-42".to_string()));
        assert!(cmd
            .args
            .contains(&"/home/dev/project:/workspace:rw,Z".to_string()));
        assert!(!cmd
            .args
            .iter()
            .any(|a| a == "/home/dev" || a.contains(".ssh") || a.contains(".aws")));
        assert!(!cmd
            .args
            .iter()
            .any(|a| a.starts_with("/run/user/1000:/run/user/1000")));
        assert_eq!(cmd.args.last().map(String::as_str), Some("editor"));
    }

    #[test]
    fn builds_nvidia_podman_gui_command_with_cdi_and_restricted_socket() {
        let opts = sample_args(Some(PathBuf::from("/home/dev/project")));
        let sock = Path::new("/run/user/1000/chinstrap/wl-inst-99.sock");
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");

        let cmd = build_gui_command(
            &opts,
            GpuBackend::Nvidia,
            sock,
            "inst-99",
            Some(home),
            Some(rt),
            1000,
        )
        .unwrap();

        assert_eq!(cmd.program, "podman");
        assert!(cmd.env.is_empty());
        assert!(cmd.args.contains(&"chinstrap-gui-inst-99".to_string()));
        assert!(cmd.args.contains(&"nvidia.com/gpu=all".to_string()));
        assert!(cmd.args.contains(
            &"/run/user/1000/chinstrap/wl-inst-99.sock:/run/user/1000/wayland-0:rw".to_string()
        ));
        assert!(cmd
            .args
            .contains(&"XDG_RUNTIME_DIR=/run/user/1000".to_string()));
        assert!(cmd.args.contains(&"WAYLAND_DISPLAY=wayland-0".to_string()));
        assert!(cmd
            .args
            .contains(&"/home/dev/project:/workspace:rw,Z".to_string()));
        assert!(!cmd
            .args
            .iter()
            .any(|a| a.contains(".ssh") || a.contains(".aws")));
        assert!(!cmd
            .args
            .iter()
            .any(|a| a.starts_with("/home/dev:") || a.starts_with("/run/user/1000:")));
    }

    #[test]
    fn rejects_root_uid_and_dangerous_workspace_mounts() {
        let sock = Path::new("/run/user/1000/chinstrap/wl-x.sock");
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");

        assert!(build_gui_command(
            &sample_args(None),
            GpuBackend::AmdIntel,
            sock,
            "x",
            Some(home),
            Some(rt),
            0,
        )
        .is_err());

        for bad in [
            "/home/dev",
            "/home/dev/.ssh",
            "/home/dev/.aws",
            "/run/user/1000",
            "/",
        ] {
            let res = build_gui_command(
                &sample_args(Some(PathBuf::from(bad))),
                GpuBackend::Nvidia,
                sock,
                "x",
                Some(home),
                Some(rt),
                1000,
            );
            assert!(res.is_err(), "expected {bad} to be rejected");
        }
    }

    #[test]
    fn resolves_and_validates_border_colors() {
        let c1 = resolve_border_color("org.example.App", None).unwrap();
        let c2 = resolve_border_color("org.example.App", None).unwrap();
        assert_eq!(c1, c2);
        assert!(c1.starts_with('#'));

        assert_eq!(
            resolve_border_color("org.example.App", Some("#ff00aa")).unwrap(),
            "#ff00aa"
        );
        assert_eq!(
            resolve_border_color("org.example.App", Some("#ff00aa88")).unwrap(),
            "#ff00aa88"
        );
        assert!(resolve_border_color("org.example.App", Some("red")).is_err());
        assert!(resolve_border_color("org.example.App", Some("#12345")).is_err());
    }
}
