# Chinstrap OS

An immutable, container- and microVM-first daily-driver developer Linux OS built on
**official Fedora 45 `bootc`**, **`libkrun`/`muvm`**, and an Omarchy-inspired
sandboxed AI agent control plane.

## Architecture

- **100% official Fedora 45 repositories** (`quay.io/fedora/fedora-bootc:45`) — zero third-party COPRs.
- **Three `bootc` targets** from a single multi-stage [`Containerfile`](Containerfile):
  - `cosmic` *(default)* — COSMIC desktop with built-in opt-in auto-tiling (`@cosmic-desktop-environment`, `cosmic-greeter`).
  - `cosmic-niri` — Layered on `cosmic`; adds Niri, `xwayland-satellite`, Waybar, Mako, Fuzzel, Swaybg/lock/idle, and `niri-portals.conf` (`default=gtk;gnome`).
  - `cosmic-sway` — Layered on `cosmic`; adds Sway, Waybar, Mako, Fuzzel, Swaybg/lock/idle, and `sway-portals.conf` (`default=gtk;wlr`).
- **Workspace crates (`crates/`)**:
  - `chinstrap-agentd`: User-session JSON-RPC / MCP control-plane daemon with `CosmicBackend` (RON validation), `NiriBackend` (`niri validate -c`), `SwayBackend` (`sway -C -c`), Git-backed `~/.config` snapshots, and an approval-gate hook for `desktop.propose_config_diff`. Includes a Phase 2 `AF_VSOCK` stub.
  - `chinstrap-run`: Launcher CLI for `crun-krun` agent microVMs (`/workspace:rw`, `/usr/share/chinstrap/skills:ro`, isolated networking, no host `$HOME`/`~/.ssh`/`~/.aws`) and hardware-tiered GUI sandboxes (`muvm` + `virtio-gpu` on AMD/Intel; rootless Podman + NVIDIA CDI fallback when `/dev/nvidia0` exists).
  - `cosmic-applet-chinstrap`: Phase 2 `libcosmic` panel applet stub.
- **Read-only agent skills**: Installed at `/usr/share/chinstrap/skills/`.

## Switching Variants (`bootc switch`)

```sh
# COSMIC (default)
sudo bootc switch ghcr.io/chinstrap-os/cosmic:latest

# COSMIC + Niri
sudo bootc switch ghcr.io/chinstrap-os/cosmic-niri:latest

# COSMIC + Sway
sudo bootc switch ghcr.io/chinstrap-os/cosmic-sway:latest
```

Reboot after switching to boot into the new deployment.

## Local Installer ISO & VM Testing (QEMU/KVM)

The default artifact produced by `.github/workflows/build-iso.yml` is a
credential-free **interactive `anaconda-iso`** installer (`config/iso-config.toml`
leaves user creation, language, keyboard, timezone, partitioning, and optional
LUKS encryption to the user at install time).

To test installing the ISO into a virtual disk with QEMU/KVM:

```sh
# 1. Create a blank target disk
qemu-img create -f qcow2 chinstrap.qcow2 40G

# 2. Boot the interactive Anaconda installer ISO
qemu-system-x86_64 \
  -enable-kvm \
  -cpu host \
  -m 8192 \
  -smp 4 \
  -bios /usr/share/edk2/ovmf/OVMF_CODE.fd \
  -device virtio-vga-gl -display gtk,gl=on \
  -drive file=chinstrap.qcow2,format=qcow2,if=virtio \
  -cdrom output/bootiso/install.iso \
  -boot d \
  -nic user,model=virtio-net-pci,hostfwd=tcp::2222-:22

# 3. After installation completes, boot from the installed disk (drop -cdrom/-boot d)
qemu-system-x86_64 \
  -enable-kvm \
  -cpu host \
  -m 8192 \
  -smp 4 \
  -bios /usr/share/edk2/ovmf/OVMF_CODE.fd \
  -device virtio-vga-gl -display gtk,gl=on \
  -drive file=chinstrap.qcow2,format=qcow2,if=virtio \
  -nic user,model=virtio-net-pci,hostfwd=tcp::2222-:22
```

For headless **direct `qcow2`** CI builds (`image_type: qcow2`), add an optional
`QCOW2_SSH_PUBKEY` repository secret in GitHub Actions so CI injects a `chinstrap`
(`wheel`) user at build time without storing credentials in git.

## Day-1 Verification Test

Once booted into Chinstrap OS, verify `libkrun` microVM execution with:

```sh
podman run --runtime=krun --rm alpine uname -r
```

And preview `chinstrap-run` invocations safely with `--dry-run`:

```sh
chinstrap-run agent --workspace "$PWD" --image ghcr.io/chinstrap-os/agent:latest --dry-run -- uname -r
chinstrap-run gui --app-id org.example.App --image ghcr.io/chinstrap-os/gui-sample:latest --dry-run
```

## Local Development

```sh
cargo check --workspace
cargo test --workspace
```
