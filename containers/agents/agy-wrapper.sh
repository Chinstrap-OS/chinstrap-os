#!/usr/bin/env bash
# Chinstrap OS `agy` CLI launcher inside `ghcr.io/chinstrap-os/agent-agy`.
# Prefers `/opt/agy/bin/agy` if mounted/installed, otherwise delegates to `gemini` (@google/gemini-cli).
set -euo pipefail

case "${1:-}" in
    --version|-V)
        if [[ -x /opt/agy/bin/agy ]]; then
            exec /opt/agy/bin/agy --version
        fi
        echo "agy (chinstrap-os wrapper -> gemini $(gemini --version 2>/dev/null || echo unknown))"
        exit 0
        ;;
    --help|-h)
        if [[ -x /opt/agy/bin/agy ]]; then
            exec /opt/agy/bin/agy --help
        fi
        cat <<'EOF'
agy — Chinstrap OS sandboxed agent CLI wrapper

Delegates to `/opt/agy/bin/agy` when present, otherwise `gemini` (@google/gemini-cli).
Environment:
  CHINSTRAP_MCP_URL        Host-authoritative MCP endpoint
  CHINSTRAP_EGRESS_PROFILE Active egress policy (dev-default | offline | permissive)
  Skills directory:        /usr/share/chinstrap/skills (read-only)
EOF
        exit 0
        ;;
esac

if [[ -x /opt/agy/bin/agy ]]; then
    exec /opt/agy/bin/agy "$@"
fi

if [[ -d /usr/share/chinstrap/skills && -z "${GEMINI_SYSTEM_MD:-}" ]]; then
    export GEMINI_SKILLS_DIR="/usr/share/chinstrap/skills"
fi

exec gemini "$@"
