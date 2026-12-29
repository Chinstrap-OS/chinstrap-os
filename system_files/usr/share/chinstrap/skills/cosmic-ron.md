# COSMIC Desktop Configuration (RON)

COSMIC stores user configuration under `~/.config/cosmic/` as individual
**RON (Rusty Object Notation)** files organized by component ID and version.

## Key Concepts

- Default Chinstrap mode is floating/dock desktop with COSMIC's built-in
  **opt-in auto-tiling** per workspace or output.
- Each config key is its own small file (for example, `v1/autotile` or
  `v1/gaps`) containing valid RON syntax.
- `CosmicBackend` in `chinstrap-agentd` validates proposed content with the
  `ron` Rust crate before recording any approval-gate proposal.

## RON Quick Reminders

- Strings use double quotes: `"cosmic-term"`.
- Booleans are lowercase: `true`, `false`.
- Tuples use parentheses: `(8, 8)`.
- Structs and enums match COSMIC's typed schema; trailing commas are allowed.
- Comments start with `//` or `/* ... */`.

## Submitting a Proposal

Call `desktop.propose_config_diff` via `chinstrap-agentd` with:

- `path`: relative path under `~/.config/` (e.g., `cosmic/com.system76.CosmicComp/v1/autotile`).
- `proposed_content`: complete valid RON document.
- `rationale`: concise explanation for the user approval prompt.

The daemon validates RON syntax, snapshots `~/.config` in Git, and awaits
explicit human approval.

## Agent Quick-Launch Shortcut (`Super+Shift+A`)

To bind `Super+Shift+A` to `/usr/bin/chinstrap-agent-launch` in COSMIC, add the
following entry to `~/.config/cosmic/com.system76.CosmicSettings.Shortcuts/v1/custom`:

```ron
{
    (
        modifiers: [
            Super,
            Shift,
        ],
        key: "A",
        description: Some("Launch Chinstrap Agent microVM"),
    ): Spawn("/usr/bin/chinstrap-agent-launch"),
}
```
