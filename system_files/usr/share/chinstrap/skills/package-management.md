# Chinstrap OS Package Management (`chinstrap-pkg`)

Chinstrap OS is an immutable Fedora 45 `bootc` system. **Never** attempt to run
`dnf`, `rpm`, or `rpm-ostree` to mutate `/usr`. Instead, use `chinstrap-pkg` to
manage software across four clean layers:

1. **Desktop GUI Apps (Flatpak / Flathub):**
   - Installed per-user (`--user`) with sandbox permission presets (`strict`, `standard`, `devel`).
   - Example: `chinstrap-pkg install org.mozilla.firefox --preset strict`
2. **Developer Runtimes & CLIs (`mise` shims in user-space):**
   - Managed declaratively per-project (`.mise.toml` via `--project`) or globally (`~/.config/mise/config.toml`).
   - `/etc/profile.d/chinstrap-mise.sh` automatically prepends `~/.local/share/mise/shims` and `~/.local/bin` to `PATH`.
   - Example: `chinstrap-pkg install node@22 python@3.13 cargo:ripgrep`
3. **Mutable Dev Toolboxes (Distrobox & `crun-krun` MicroVMs):**
   - Use Distrobox for mutable Fedora/Ubuntu/Arch dev environments (`chinstrap-pkg toolbox create dev`) or `--engine microvm` to delegate to `chinstrap-run agent` for hardware-isolated KVM sandboxes.
4. **Base OS Updates (`bootc`):**
   - `chinstrap-pkg update --only os` delegates to `sudo bootc upgrade`.
   - `chinstrap-pkg switch ghcr.io/chinstrap-os/cosmic-niri:latest` delegates to `sudo bootc switch`.

## Declarative Manifests & Lockfiles

- Export your current setup: `chinstrap-pkg export` (writes `~/.config/chinstrap/packages.toml` and `packages.lock.toml`).
- Reproduce on another machine: `chinstrap-pkg apply --manifest ~/.config/chinstrap/packages.toml`.
- Verify `/usr` immutability and backend health: `chinstrap-pkg doctor`.
