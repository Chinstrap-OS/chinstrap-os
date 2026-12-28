# cosmic-applet-chinstrap

Phase 2 placeholder for the Chinstrap OS **COSMIC panel applet**, which will be
built with `libcosmic` to show:

- Active `crun-krun` AI agent microVMs and their CPU/RAM reservations
- Sandboxed GUI applications (and whether they run via `muvm` or NVIDIA CDI)
- Pending `desktop.propose_config_diff` approval-gate prompts from `chinstrap-agentd`

Currently ships as a minimal compilable binary stub so the Cargo workspace and
`Containerfile` stay green during Day-1 bring-up.
