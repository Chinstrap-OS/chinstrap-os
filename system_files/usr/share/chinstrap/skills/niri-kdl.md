# Niri Compositor Configuration (KDL)

When running the `cosmic-niri` variant, Niri reads its configuration from
`~/.config/niri/config.kdl` using **KDL v1** syntax.

## Portal Isolation

Chinstrap ships `/usr/share/xdg-desktop-portal/niri-portals.conf` with
`default=gtk;gnome` so Niri's portals never conflict with COSMIC.

## Key Sections

- `input { ... }`: keyboard layout, touchpad tap/scroll settings.
- `layout { ... }`: `gaps`, `preset-column-widths`, `default-column-width`, `focus-ring`.
- `spawn-at-startup`: background utilities (`waybar`, `mako`, `swaybg`, `swayidle`).
- `binds { ... }`: keybindings (`Mod+Return`, `Mod+D`, `Mod+Q`, column/workspace moves).

## Validation & Proposal Workflow

Always validate complete KDL files before applying:

```sh
niri validate -c ~/.config/niri/config.kdl
```

From a sandboxed agent, submit the full proposed file to `chinstrap-agentd` via
`desktop.propose_config_diff`:

- `path`: `niri/config.kdl`
- `proposed_content`: complete KDL v1 document
- `rationale`: summary of the requested change

`NiriBackend` runs `niri validate -c` on a temporary file, snapshots `~/.config`
in Git, and records an approval-gate proposal without modifying your live config.
