# Chinstrap OS

An immutable, container- and microVM-first daily-driver developer Linux OS built on
**official Fedora 45 `bootc`**, **`libkrun`/`muvm`**, and an Omarchy-inspired
sandboxed AI agent control plane.

## Architecture

- **100% official Fedora 45 repositories** (`quay.io/fedora/fedora-bootc:45`) for base targets — zero third-party COPRs. Only opt-in `-nvidia` targets pull pre-built `nvidia-open` kmods from `ghcr.io/ublue-os/akmods-nvidia-open` and `nvidia-container-toolkit` (without adding `nvidia-drm.modeset=1` to kernel args).
- **Five `bootc` targets** from a single multi-stage [`Containerfile`](Containerfile):
  - `cosmic` *(default)* — COSMIC desktop with built-in opt-in auto-tiling (`@cosmic-desktop-environment`, `cosmic-greeter`).
  - `cosmic-niri` — Layered on `cosmic`; adds Niri, `xwayland-satellite`, Waybar, Mako, Fuzzel, Swaybg/lock/idle, and `niri-portals.conf` (`default=gtk;gnome`).
  - `cosmic-sway` — Layered on `cosmic`; adds Sway, Waybar, Mako, Fuzzel, Swaybg/lock/idle, and `sway-portals.conf` (`default=gtk;wlr`).
  - `cosmic-nvidia` — Layered on `cosmic`; adds pre-built `nvidia-open` kmods, `nvidia-container-toolkit`, `chinstrap-nvidia-cdi.service`, and `chinstrap-enroll-mok`.
  - `cosmic-sway-nvidia` — Layered on `cosmic-sway`; adds the same pre-built `nvidia-open` kmod + CDI stack.
- **Workspace crates (`crates/`)**:
  - `chinstrap-agentd`: User-session JSON-RPC / MCP control-plane daemon with `CosmicBackend` (RON validation), `NiriBackend` (`niri validate -c`), `SwayBackend` (`sway -C -c`), unified light/dark theme polarity switching (`chinstrap-agentd theme <status|set|toggle>`) across COSMIC, Niri, Sway, Waybar, Mako, and Fuzzel using `DESIGN.md` tokens, Git-backed `~/.config` snapshots, and an approval-gate hook for `desktop.propose_config_diff`.
  - `chinstrap-init`: First-boot onboarding wizard initializing `~/.local/share/chinstrap/config-history.git`, configuring `~/.config/chinstrap/{agents,egress}.toml`, optionally pulling a starter GGUF model with `ramalama`, and running a non-destructive 4-point self-test (`--non-interactive` supported).
  - `chinstrap-island`: Lightweight cross-compositor Dynamic Island status and approval pill (`zwlr_layer_shell_v1`) anchored top-center across COSMIC, Niri, and Sway. Shows active `crun-krun` microVMs, local LLM status, egress profile, blocked counts, MPRIS media indicator, and interactive `desktop.propose_config_diff` approval-gate popovers (`Super+Shift+I` to toggle).
  - `chinstrap-pkg`: Unified package manager façade for immutable systems — routes GUI apps to Flatpak (Flathub + permission presets), dev runtimes/CLIs to user-space `mise` shims, mutable toolboxes to Distrobox or `crun-krun` microVMs, and OS upgrades to `bootc upgrade` / `bootc switch`, with declarative `packages.toml` / `packages.lock.toml` export & apply.
  - `chinstrap-run`: Launcher CLI for `crun-krun` agent microVMs (`/workspace:rw`, `/usr/share/chinstrap/skills:ro`, isolated networking, no host `$HOME`/`~/.ssh`/`~/.aws`) and hardware-tiered GUI sandboxes (`muvm` + `virtio-gpu` on AMD/Intel; rootless Podman + NVIDIA CDI fallback when `/dev/nvidia0` exists).
  - `cosmic-applet-chinstrap`: Phase 2 `libcosmic` panel applet stub.
- **Read-only agent skills**: Installed at `/usr/share/chinstrap/skills/`.
- **Pre-wired agent container images (`containers/agents/`)**: Reproducible, non-root (`UID 1000`), Cosign-signed Fedora 45 microVM images published to GHCR: `agent-base`, `agent-claude`, `agent-codex`, `agent-agy`, and `agent-opencode`. Smoke test locally with `./scripts/smoke-test-agents.sh --require-krun`.

## Switching Variants (`bootc switch`)

```sh
# COSMIC (default)
sudo bootc switch ghcr.io/chinstrap-os/cosmic:latest

# COSMIC + Niri
sudo bootc switch ghcr.io/chinstrap-os/cosmic-niri:latest

# COSMIC + Sway
sudo bootc switch ghcr.io/chinstrap-os/cosmic-sway:latest

# COSMIC + NVIDIA open kmods & CDI
sudo bootc switch ghcr.io/chinstrap-os/cosmic-nvidia:latest

# COSMIC + Sway + NVIDIA open kmods & CDI
sudo bootc switch ghcr.io/chinstrap-os/cosmic-sway-nvidia:latest
```

Reboot after switching to boot into the new deployment.

On Secure Boot systems running `-nvidia` variants, enroll the pre-built `akmods-nvidia-open` MOK certificate after booting into the image:

```sh
chinstrap-enroll-mok
```

Then reboot and complete the blue MokManager prompt (`Enroll MOK -> Continue -> Yes -> enter password -> Reboot`).

## First-Boot Onboarding (`chinstrap-init`)

Run the onboarding wizard once after first login:

```sh
chinstrap-init
```

It will:
1. Initialize `~/.local/share/chinstrap/config-history.git` with a clean baseline commit of `~/.config/{cosmic,niri,sway}`.
2. Write your default coding agent (`claude`, `codex`, `agy`, `opencode`, `local`) and egress profile (`dev-default` or `offline`) to `~/.config/chinstrap/{agents,egress}.toml`.
3. Optionally pull a starter local GGUF model via `ramalama pull` and enable `chinstrap-llm.service`.
4. Run a non-destructive 4-point self-test (`chinstrap-agentd` socket, `podman --runtime=krun`, `wp_security_context_v1`, and `bootc status`).

For automated testing or scripted provisioning:

```sh
chinstrap-init --non-interactive --agent claude --egress dev-default
```

## Image Signing & Verification (Cosign)

CI signs pushed image digests on GHCR using legacy Sigstore attachment flags (`--new-bundle-format=false --use-signing-config=false --registry-referrers-mode=legacy`) so `containers/image` (`bootc upgrade`) reliably discovers `.sig` attachments. Signature verification is scoped exclusively to `ghcr.io/chinstrap-os` in `/etc/containers/policy.json`, leaving local `containers-storage` dev builds unaffected.

`system_files/etc/pki/containers/chinstrap-os.pub` ships as a placeholder until you generate your real signing key pair:

```sh
# 1. Generate Cosign key pair locally (creates cosign.key and cosign.pub)
cosign generate-key-pair

# 2. Replace the placeholder public key in the repo
cp cosign.pub system_files/etc/pki/containers/chinstrap-os.pub

# 3. Upload cosign.key to GitHub Actions secrets (Settings -> Secrets -> Actions)
gh secret set COSIGN_PRIVATE_KEY --repo Chinstrap-OS/chinstrap-os < cosign.key
# Optional, if you set a passphrase during key generation:
gh secret set COSIGN_PASSWORD --repo Chinstrap-OS/chinstrap-os
```

If `COSIGN_PRIVATE_KEY` is not yet set, `.github/workflows/build-images.yml` skips signing gracefully with a notice. Never commit `cosign.key` to git.

## Seeding Phase 6 Roadmap Issues

After reviewing `.github/ISSUE_TEMPLATE/` and `scripts/seed-roadmap-issues.sh`, seed labels and Phase 6 roadmap issues idempotently with:

```sh
# Preview actions first
./scripts/seed-roadmap-issues.sh --dry-run

# Create labels and issues on GitHub
./scripts/seed-roadmap-issues.sh
```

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
