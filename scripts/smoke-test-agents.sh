#!/usr/bin/env bash
# Smoke-test Chinstrap OS pre-wired agent container images under `podman --runtime=krun`
# (or fallback default runtime on unprivileged CI runners when --auto-runtime is passed).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
SKILLS_DIR="${REPO_ROOT}/system_files/usr/share/chinstrap/skills"

MODE="auto"
IMAGE_PREFIX="localhost/chinstrap-os"
TARGETS=()

usage() {
    cat <<'EOF'
Usage: smoke-test-agents.sh [--require-krun | --auto-runtime] [--prefix PREFIX] [target ...]

Targets default to: agent-base agent-claude agent-codex agent-agy agent-opencode
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --require-krun)
            MODE="krun"
            shift
            ;;
        --auto-runtime)
            MODE="auto"
            shift
            ;;
        --prefix)
            IMAGE_PREFIX="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            TARGETS+=("$1")
            shift
            ;;
    esac
done

if [[ ${#TARGETS[@]} -eq 0 ]]; then
    TARGETS=(agent-base agent-claude agent-codex agent-agy agent-opencode)
fi

RUNTIME_ARGS=()
if [[ -r /dev/kvm && -w /dev/kvm ]] && (command -v krun >/dev/null 2>&1 || command -v crun-krun >/dev/null 2>&1); then
    RUNTIME_ARGS=(--runtime=krun)
    echo "Using microVM runtime: --runtime=krun"
elif [[ "${MODE}" == "krun" ]]; then
    echo "error: --require-krun specified, but /dev/kvm or krun runtime is unavailable" >&2
    exit 1
else
    echo "Notice: /dev/kvm or krun unavailable on this runner; falling back to default podman runtime"
fi

TMP_WS="$(mktemp -d)"
trap 'rm -rf "${TMP_WS}"' EXIT
chmod 0777 "${TMP_WS}"

for target in "${TARGETS[@]}"; do
    image="${IMAGE_PREFIX}/${target}:smoke"
    echo "==> Smoke testing ${target} (${image})"

    case "${target}" in
        agent-base)     version_cmd="uname -r && git --version && rg --version | head -n1" ;;
        agent-claude)   version_cmd="claude --version" ;;
        agent-codex)    version_cmd="codex --version" ;;
        agent-agy)      version_cmd="agy --version && gemini --version" ;;
        agent-opencode) version_cmd="opencode --version" ;;
        *)
            echo "error: unknown target '${target}'" >&2
            exit 1
            ;;
    esac

    # Mount ONLY /workspace:rw,Z and /usr/share/chinstrap/skills:ro (no $HOME, ~/.ssh, or sockets).
    podman run --rm "${RUNTIME_ARGS[@]}" \
        --security-opt=no-new-privileges \
        -v "${TMP_WS}:/workspace:rw,Z" \
        -v "${SKILLS_DIR}:/usr/share/chinstrap/skills:ro" \
        -e CHINSTRAP_INSTANCE_ID="smoke-${target}" \
        -e CHINSTRAP_PROFILE="${target#agent-}" \
        -e CHINSTRAP_EGRESS_PROFILE="dev-default" \
        -e CHINSTRAP_MCP_URL="http://host.containers.internal:5200/mcp" \
        -e CHINSTRAP_MCP_TOKEN="smoke-test-token-do-not-leak" \
        "${image}" sh -lc "
            set -eu
            test \"\$(id -u)\" -eq 1000
            touch /workspace/.rw-check && rm -f /workspace/.rw-check
            if touch /usr/share/chinstrap/skills/.ro-check 2>/dev/null; then
                echo 'FAIL: /usr/share/chinstrap/skills is writable!' >&2
                exit 1
            fi
            test -f \"\$HOME/.claude.json\"
            test -f \"\$HOME/.config/opencode/opencode.json\"
            test -f \"\$HOME/.config/agy/mcp.json\"
            test -f \"\$HOME/.codex/config.toml\"
            if grep -rq 'smoke-test-token-do-not-leak' /workspace 2>/dev/null; then
                echo 'FAIL: bearer token leaked into /workspace!' >&2
                exit 1
            fi
            ${version_cmd}
            echo 'OK: ${target}'
        "
done

echo "All ${#TARGETS[@]} agent image smoke test(s) passed."
