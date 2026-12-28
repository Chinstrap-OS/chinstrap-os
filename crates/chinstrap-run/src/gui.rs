//! Hardware-tiered GUI sandbox dispatch (`muvm` primary vs. NVIDIA CDI fallback).

use crate::agent::CommandSpec;
use crate::cli::{GpuMode, GuiArgs};
use crate::wayland_security::MintedWaylandSocket;
use std::path::Path;

/// Default NVIDIA device node checked for hardware fallback detection.
pub const DEFAULT_NVIDIA_DEVICE: &str = "/dev/nvidia0";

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

/// Resolve the effective backend given the user's `--gpu` override.
pub fn resolve_gpu_backend(mode: GpuMode, nvidia_device: &Path) -> GpuBackend {
    match mode {
        GpuMode::Auto => detect_gpu_backend_at(nvidia_device),
        GpuMode::Muvm => GpuBackend::AmdIntel,
        GpuMode::Nvidia => GpuBackend::Nvidia,
    }
}

/// Build the sandboxed GUI launch command for the resolved GPU tier.
pub fn build_gui_command(
    opts: &GuiArgs,
    backend: GpuBackend,
    socket: &MintedWaylandSocket,
) -> CommandSpec {
    let wayland_mount = format!(
        "{}:/run/user/1000/{}:rw",
        socket.socket_path.display(),
        socket.display_name
    );

    match backend {
        GpuBackend::AmdIntel => {
            // AMD/Intel primary path: boot inside `muvm` with virtio-gpu acceleration.
            let mut args = vec![
                "--".to_string(),
                "podman".to_string(),
                "run".to_string(),
                "--rm".to_string(),
                "--security-opt=no-new-privileges".to_string(),
                "--label".to_string(),
                format!("org.chinstrap.app_id={}", opts.app_id),
                "-e".to_string(),
                "XDG_RUNTIME_DIR=/run/user/1000".to_string(),
                "-e".to_string(),
                format!("WAYLAND_DISPLAY={}", socket.display_name),
                "-v".to_string(),
                wayland_mount,
                opts.image.clone(),
            ];
            args.extend(opts.cmd.iter().cloned());
            CommandSpec {
                program: "muvm".to_string(),
                args,
            }
        }
        GpuBackend::Nvidia => {
            // NVIDIA fallback path: rootless Podman + NVIDIA CDI (no host $HOME mounted).
            let mut args = vec![
                "run".to_string(),
                "--rm".to_string(),
                "--device".to_string(),
                "nvidia.com/gpu=all".to_string(),
                "--security-opt=label=disable".to_string(),
                "--security-opt=no-new-privileges".to_string(),
                "--label".to_string(),
                format!("org.chinstrap.app_id={}", opts.app_id),
                "-e".to_string(),
                "XDG_RUNTIME_DIR=/run/user/1000".to_string(),
                "-e".to_string(),
                format!("WAYLAND_DISPLAY={}", socket.display_name),
                "-v".to_string(),
                wayland_mount,
                opts.image.clone(),
            ];
            args.extend(opts.cmd.iter().cloned());
            CommandSpec {
                program: "podman".to_string(),
                args,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland_security::{mint_wayland_security_context, SecurityContextSpec};

    #[test]
    fn detects_gpu_backend_from_device_node() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nvidia0");
        assert_eq!(detect_gpu_backend_at(&missing), GpuBackend::AmdIntel);

        std::fs::write(&missing, b"").unwrap();
        assert_eq!(detect_gpu_backend_at(&missing), GpuBackend::Nvidia);
    }

    #[test]
    fn builds_muvm_and_nvidia_gui_commands() {
        let opts = GuiArgs {
            app_id: "org.example.Editor".into(),
            image: "ghcr.io/chinstrap-os/gui-sample:latest".into(),
            gpu: GpuMode::Auto,
            dry_run: true,
            cmd: vec!["editor".into()],
        };
        let socket = mint_wayland_security_context(
            &SecurityContextSpec::new(&opts.app_id),
            Path::new("/run/user/1000"),
        )
        .unwrap();

        let amd_cmd = build_gui_command(&opts, GpuBackend::AmdIntel, &socket);
        assert_eq!(amd_cmd.program, "muvm");
        assert!(amd_cmd.args.contains(&"podman".to_string()));
        assert!(amd_cmd
            .args
            .contains(&format!("WAYLAND_DISPLAY={}", socket.display_name)));

        let nv_cmd = build_gui_command(&opts, GpuBackend::Nvidia, &socket);
        assert_eq!(nv_cmd.program, "podman");
        assert!(nv_cmd.args.contains(&"nvidia.com/gpu=all".to_string()));
        assert!(nv_cmd.args.contains(&"--security-opt=label=disable".to_string()));
    }
}
