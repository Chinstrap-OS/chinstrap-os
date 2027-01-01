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
- `CHINSTRAP_PROFILE` — Active agent profile name (`default`, `claude`, `opencode`, `local`, or custom).
- `CHINSTRAP_EGRESS_PROFILE` — Active host-enforced egress allowlist profile (`dev-default`, `offline`, `permissive`, or custom).
- `CHINSTRAP_MCP_URL` — Guest-reachable Streamable HTTP MCP endpoint (e.g., `http://host.containers.internal:5200/mcp`).
- `CHINSTRAP_MCP_TOKEN` — Per-sandbox bearer token passed as `Authorization: Bearer $CHINSTRAP_MCP_TOKEN`.
- `CHINSTRAP_LLM_BASE_URL` — Guest-reachable authenticated local LLM gateway URL (e.g., `http://host.containers.internal:5200/llm/v1`).
- `OPENAI_BASE_URL` / `OPENAI_API_KEY` — Injected when `--local-llm` or a profile with `local_llm = true` (such as `local`) is active, pointing at `CHINSTRAP_LLM_BASE_URL` with the sandbox bearer token.
- `HTTP_PROXY` / `HTTPS_PROXY` (`http_proxy` / `https_proxy`) — Authenticated URL for `chinstrap-agentd`'s host-enforced HTTP/CONNECT egress proxy (`http://chinstrap:<token>@host.containers.internal:5201`).
- `NO_PROXY` (`no_proxy`) — `localhost,127.0.0.1,host.containers.internal` so MCP and local LLM calls bypass the egress proxy.

## Local LLM Gateway (RamaLama Router Mode)

Chinstrap OS ships `ramalama` from official Fedora 45 repositories together
with the user unit `chinstrap-llm.service` (`ramalama serve --webui off --host 127.0.0.1 --port 8080`).
It is **not** force-enabled by default; enable it after pulling a model:

```bash
ramalama pull qwen2.5-coder:7b
systemctl --user enable --now chinstrap-llm.service
```

Sandboxed microVMs never talk to port `8080` directly. All calls flow through
`chinstrap-agentd`'s `/llm/v1/*` reverse proxy, validated by the same
per-sandbox bearer token used for `/mcp`. If `chinstrap-llm.service` is stopped,
`/llm/v1/*` returns `503 Service Unavailable`.

## Egress Allowlist Proxy & Agent Profiles

Host-side egress filtering is enforced by `chinstrap-agentd` using
`~/.config/chinstrap/egress.toml` (falling back to
`/usr/share/chinstrap/egress.default.toml`):

- `dev-default`: allows `github.com`, `*.github.com`, `*.githubusercontent.com`, `crates.io`, `static.crates.io`, `index.crates.io`, `pypi.org`, `files.pythonhosted.org`, `registry.npmjs.org`, `api.anthropic.com`, `api.openai.com`, and `generativelanguage.googleapis.com`.
- `offline`: denies all external hosts (MCP and local LLM gateway remain reachable).
- `permissive`: allows public internet hosts while blocking RFC1918, loopback, link-local, ULA, and IPv4-mapped IPv6 SSRF targets.

Blocked requests are logged via `tracing` and counted per sandbox in
`chinstrap-agentd status` (human and Waybar JSON), `cosmic-applet-chinstrap`,
and `chinstrap-island` (cross-compositor `zwlr_layer_shell_v1` top-center pill,
toggled with **`Super+Shift+I`** / `pkill -USR1 chinstrap-island`).

Named agent profiles live in `~/.config/chinstrap/agents.toml` (falling back to
`/usr/share/chinstrap/agents.default.toml`): `default`, `claude`, `codex`,
`agy`, `opencode`, and `local`. Launch via `chinstrap-run agent --profile <name> --workspace <dir>`
(supports `--egress <profile>`, `--offline`, `--local-llm`, and `--workspace-ro`)
or press **`Super+Shift+A`** (`/usr/bin/chinstrap-agent-launch`).

## Crash-to-Agent Triage

`chinstrap-agentd` monitors `systemd-coredump` events via `journalctl`
(`MESSAGE_ID=fc2e22bc6ee647b6b90729ab34a250b1`), ignoring self-crashes from
`chinstrap-agentd`. For each crash it creates a mode-`0700` staging directory
`$XDG_RUNTIME_DIR/chinstrap/crashes/<crash_id>/` containing sanitized
`crash-summary.json` and `coredump-info.txt` (truncated to 256 KiB and scrubbed
of `COREDUMP_ENVIRON` and common secret keys), then sends a desktop notification
with an **Investigate with Agent** action. Triggering it calls `triage_crash` on
`control.sock` (or run `chinstrap-agentd triage <crash_id>`) and launches an
ephemeral microVM with the staged bundle mounted **read-only** at `/workspace`
and `/usr/share/chinstrap/skills/crash-triage.md` available for guidance.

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
