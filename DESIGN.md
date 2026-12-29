# DESIGN.md — chinstrap-os

## Brand Concept
Immutable Fedora base + sandbox-first agentic workflows on COSMIC Desktop.
Visual anchor: the chinstrap penguin's single structural strap — clean,
locked-down, high-contrast, never noisy neon.

## Color Tokens (Dark-First, Light Supported)

| Role | Dark Hex | Light Hex | Usage |
| --- | --- | --- | --- |
| Background (Basalt) | #11151B | #F6F8FA | Desktop base, docs canvas, terminal bg |
| Surface (Slate) | #19202A | #FFFFFF | Cards, panels, COSMIC header bars, drawers |
| Border / Strap | #2C3646 | #D0D7DE | Sandbox dividers, window borders, hairlines |
| Text Primary (Ice) | #EDF2F7 | #11151B | Headlines, body copy, primary icons |
| Text Muted (Mist) | #98A6B8 | #4D5B6E | Metadata, CLI flags, timestamps |
| Primary Accent (Fedora Sky) | #51A2DA | #1F6FA8 | Primary actions, active tiling window hint |
| Sandbox Verified (Glacier Mint) | #4FD1C5 | #0F766E | Isolated agent run, read-only root OK |
| Escalation / Prompt (Beacon Amber) | #F6AD55 | #B45309 | Permission request, host write approval |
| Blocked / Denied (Signal Coral) | #F56565 | #C53030 | Sandbox violation, blocked syscall/network |

## Typography
- Display & UI: Inter or Space Grotesk (600 semibold headers, 400 body, tight -0.02em display tracking)
- Mono (terminal, policy rules, hashes): JetBrains Mono (tabular numerals enabled)

## Layout & COSMIC Alignment
- Corner radii: Slightly rounded (8px cards/windows, 6px buttons, 999px status pills) to match COSMIC's neutral geometry.
- Density: Standard spacing on marketing/docs; compact 4px grid inside agent permission prompts and policy inspectors.
- Motion: Crisp 120–160ms ease-out state snaps (reflects atomic/immutable swaps; no bouncy springs).
- Voice: Calm, plain, verifiable. Name what is isolated, what has access, and how to roll back.
