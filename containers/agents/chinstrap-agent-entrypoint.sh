#!/usr/bin/env bash
# Ephemeral control-plane & egress bootstrap entrypoint for Chinstrap OS agent microVMs.
# Runs as non-root `agent` (UID 1000) with /workspace:rw and /usr/share/chinstrap/skills:ro.
# Never writes bearer tokens or secrets into /workspace.
set -euo pipefail

AGENT_HOME="${HOME:-/home/agent}"
EGRESS_PROFILE="${CHINSTRAP_EGRESS_PROFILE:-dev-default}"

# Respect offline egress mode explicitly when no local LLM gateway is configured.
if [[ "${EGRESS_PROFILE}" == "offline" && -z "${CHINSTRAP_LLM_BASE_URL:-}" && -z "${OPENAI_BASE_URL:-}" ]]; then
    echo "[chinstrap-agent] notice: running in offline egress profile without CHINSTRAP_LLM_BASE_URL" >&2
fi

# Materialize ephemeral per-container MCP client configuration under $HOME (never /workspace).
if [[ -n "${CHINSTRAP_MCP_URL:-}" && -n "${CHINSTRAP_MCP_TOKEN:-}" ]]; then
    mkdir -p "${AGENT_HOME}/.config/opencode" "${AGENT_HOME}/.config/agy" "${AGENT_HOME}/.codex"
    umask 077

    # Claude Code MCP config
    if command -v jq >/dev/null 2>&1; then
        jq -n \
            --arg url "${CHINSTRAP_MCP_URL}" \
            --arg token "${CHINSTRAP_MCP_TOKEN}" \
            '{
                mcpServers: {
                    chinstrap: {
                        type: "http",
                        url: $url,
                        headers: {
                            Authorization: ("Bearer " + $token)
                        }
                    }
                }
            }' > "${AGENT_HOME}/.claude.json"

        # OpenCode MCP config
        jq -n \
            --arg url "${CHINSTRAP_MCP_URL}" \
            --arg token "${CHINSTRAP_MCP_TOKEN}" \
            '{
                "$schema": "https://opencode.ai/config.json",
                mcp: {
                    chinstrap: {
                        type: "remote",
                        url: $url,
                        headers: {
                            Authorization: ("Bearer " + $token)
                        }
                    }
                }
            }' > "${AGENT_HOME}/.config/opencode/opencode.json"

        # Antigravity / Gemini CLI MCP config
        jq -n \
            --arg url "${CHINSTRAP_MCP_URL}" \
            --arg token "${CHINSTRAP_MCP_TOKEN}" \
            '{
                mcpServers: {
                    chinstrap: {
                        url: $url,
                        headers: {
                            Authorization: ("Bearer " + $token)
                        }
                    }
                }
            }' > "${AGENT_HOME}/.config/agy/mcp.json"
    fi

    # Codex TOML config (no secrets persisted outside ephemeral container $HOME)
    cat > "${AGENT_HOME}/.codex/config.toml" <<EOF
[mcp_servers.chinstrap]
url = "${CHINSTRAP_MCP_URL}"
bearer_token_env_var = "CHINSTRAP_MCP_TOKEN"
EOF
fi

exec "$@"
