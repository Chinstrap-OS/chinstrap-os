# Chinstrap OS Overview

Chinstrap OS is an immutable, container- and microVM-first Fedora `bootc`
developer OS built strictly from official Fedora 45 repositories.

## Image Variants

- `cosmic` (default): COSMIC floating/dock desktop with built-in opt-in auto-tiling.
- `cosmic-niri`: COSMIC plus the Niri scrolling Wayland compositor (`niri-portals.conf`: `default=gtk;gnome`).
- `cosmic-sway`: COSMIC plus the Sway tiling Wayland compositor (`sway-portals.conf`: `default=gtk;wlr`).

## Sandbox Model

AI agents and CLI automation always run inside `crun-krun` (`libkrun`/KVM) microVMs
via `chinstrap-run agent`:

- `/workspace` is mounted **read-write** (your active project directory only).
- `/usr/share/chinstrap/skills` is mounted **read-only** (this directory).
- Host `$HOME`, `~/.ssh`, and `~/.aws` are **never** mounted into agent microVMs.
- Networking defaults to isolated (`--network=none`).

GUI apps launched via `chinstrap-run gui` detect GPU hardware automatically:

- **AMD / Intel (primary)**: `muvm` + `virtio-gpu` microVM path.
- **NVIDIA (fallback)**: rootless Podman + NVIDIA CDI (`nvidia.com/gpu=all`) when `/dev/nvidia0` is present.

## Proposing Desktop Configuration Changes

Never edit host `~/.config` directly from a sandboxed agent. Instead, submit a
validated proposal to `chinstrap-agentd` over its JSON-RPC / MCP socket using
`desktop.propose_config_diff`:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "desktop.propose_config_diff",
  "params": {
    "path": "niri/config.kdl",
    "proposed_content": "...full validated config...",
    "rationale": "Adjust gap width to 12px"
  }
}
```

`chinstrap-agentd` validates syntax using the active backend, snapshots
`~/.config` in Git, and logs an approval-gate hook so the user can review and
apply the diff explicitly.
