# Chinstrap OS Overview

Chinstrap OS is an immutable, container- and microVM-first Fedora `bootc`
developer OS built strictly from official Fedora 45 repositories.

## Image Variants

- `cosmic` (default): COSMIC floating/dock desktop with built-in opt-in auto-tiling.
- `cosmic-niri`: COSMIC plus the Niri scrolling Wayland compositor (`niri-portals.conf`: `default=gtk;gnome`).
- `cosmic-sway`: COSMIC plus the Sway tiling Wayland compositor (`sway-portals.conf`: `default=gtk;wlr`).

## Sandbox Model

AI agents and CLI automation always run inside **rootless** `crun-krun`
(`libkrun`/KVM) microVMs with `passt` NAT networking (`--annotation krun.use_passt=1`
and `--network=pasta:--map-host-loopback,169.254.1.2` so `host.containers.internal`
reaches host loopback `127.0.0.1` without LAN exposure) via `chinstrap-run agent`:

- `/workspace` is mounted **read-write** (`:rw,Z`) — your active project directory only.
- `/usr/share/chinstrap/skills` is mounted **read-only** (`:ro`, no SELinux `lsetxattr` relabel on immutable `/usr`) — this directory.
- Host `$HOME`, `~/.ssh`, `~/.aws`, and `$XDG_RUNTIME_DIR` sockets are **never** mounted into agent microVMs.
- `chinstrap-run agent` refuses to run as UID 0.

GUI apps launched via `chinstrap-run gui` detect GPU hardware automatically:

- **AMD / Intel (primary)**: `muvm` + `virtio-gpu` microVM path.
- **NVIDIA (fallback)**: rootless Podman + NVIDIA CDI (`nvidia.com/gpu=all`) when `/dev/nvidia0` is present.

## Host-Authoritative MCP Control Plane

Host Unix domain sockets are **not** bind-mounted across the `libkrun` microVM
boundary. Instead, `chinstrap-agentd` exposes an `rmcp` **Streamable HTTP**
server authenticated by a per-sandbox 256-bit bearer token minted on the host.

### Environment Variables Injected Into Agent MicroVMs

- `CHINSTRAP_INSTANCE_ID` — UUIDv4 assigned by `chinstrap-run` (also derived authoritatively on the host from the bearer token; never spoofable via tool arguments).
- `CHINSTRAP_MCP_URL` — Guest-reachable Streamable HTTP MCP endpoint (e.g., `http://host.containers.internal:5200/mcp`).
- `CHINSTRAP_MCP_TOKEN` — Per-sandbox bearer token passed as `Authorization: Bearer $CHINSTRAP_MCP_TOKEN`.

### Available `rmcp` Tools

- `sandbox_info` — Returns the caller's host-verified `instance_id`, mounted `workspace`, `image`, and active desktop backend name.
- `desktop_get_active_backend` — Returns `"cosmic"`, `"niri"`, or `"sway"`.
- `desktop_list_windows` — Lists mapped windows visible to the active compositor.
- `desktop_set_tiling_mode` — Sets the active workspace tiling mode (`{ "mode": "floating" | "tiled" }`).
- `desktop_propose_config_diff` — Submits a unified diff against a config file under the active backend's `~/.config/<backend>/` prefix:

```json
{
  "target_file": "niri/config.kdl",
  "unified_diff": "--- a/niri/config.kdl\n+++ b/niri/config.kdl\n@@ -1,3 +1,3 @@\n...",
  "summary": "Adjust gap width to 12px"
}
```

### Safe Config Transaction Pipeline

Every `desktop_propose_config_diff` call executes:

1. **Path confinement**: Must be relative to `~/.config` and confined strictly to `cosmic/`, `niri/`, or `sway/` matching the active backend (rejects `..`, absolute paths, and escaping/dangling symlinks).
2. **Staging & validation**: Applies `unified_diff` to a temporary copy and runs backend syntax validation (`ron::from_str`, `niri validate -c`, or `sway -C -c`). Validation failures return immediately without prompting the user.
3. **Host approval gate**: Prompts the user via `zenity` (or falls back to the CLI queue: `chinstrap-agentd approvals list | approve <req_id> | deny <req_id>`), showing `instance_id`, `image`, `target_file`, `summary`, and the exact diff.
4. **Bare Git snapshot & atomic apply**: Snapshots `~/.config/{cosmic,niri,sway}` into `~/.local/share/chinstrap/config-history.git`, atomically replaces the target file (`write temp` + `rename`), commits with `instance_id` and `summary`, and reloads the compositor.
5. **Rollback**: The host user can revert changes at any time via `chinstrap-agentd rollback [--steps N]`.
