# Sway Compositor Configuration

When running the `cosmic-sway` variant, Sway reads its configuration from
`~/.config/sway/config`.

## Portal Isolation

Chinstrap ships `/usr/share/xdg-desktop-portal/sway-portals.conf` with
`default=gtk;wlr` so Sway's portals never conflict with COSMIC.

## Common Directives

- Variables: `set $mod Mod4`, `set $term cosmic-term`, `set $menu fuzzel`.
- Appearance: `gaps inner`, `gaps outer`, `default_border pixel 2`, `client.focused`.
- Autostart: `exec waybar`, `exec mako`, `exec swayidle ...`.
- Keybindings: `bindsym $mod+<key> <command>`.
- Reload: `swaymsg reload` (or `$mod+Shift+c`).

## Validation & Proposal Workflow

Check syntax without starting a compositor:

```sh
sway -C -c ~/.config/sway/config
```

From a sandboxed agent, submit the full proposed file to `chinstrap-agentd` via
`desktop.propose_config_diff`:

- `path`: `sway/config`
- `proposed_content`: complete Sway configuration file
- `rationale`: summary of the requested change

`SwayBackend` runs `sway -C -c` on a temporary file, snapshots `~/.config` in
Git, and records an approval-gate proposal for explicit user approval.
