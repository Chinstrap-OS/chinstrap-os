#!/usr/bin/env bash
# Merge the Chinstrap OS sigstoreSigned trust policy into /etc/containers/policy.json
# without clobbering Fedora's existing defaults or local containers-storage rules.
set -euo pipefail

POLICY_PATH="${1:-/etc/containers/policy.json}"

if ! command -v jq >/dev/null 2>&1; then
    echo "error: jq is required to patch ${POLICY_PATH}" >&2
    exit 1
fi

if [[ ! -f "${POLICY_PATH}" ]]; then
    echo "error: policy file not found: ${POLICY_PATH}" >&2
    exit 1
fi

policy_dir="$(dirname "${POLICY_PATH}")"
tmp_file="$(mktemp "${policy_dir}/.policy.json.XXXXXX")"
trap 'rm -f "${tmp_file}"' EXIT

jq '
  .transports = (.transports // {})
  | .transports.docker = (.transports.docker // {})
  | .transports.docker["ghcr.io/chinstrap-os"] = [
      {
        "type": "sigstoreSigned",
        "keyPath": "/etc/pki/containers/chinstrap-os.pub",
        "signedIdentity": {
          "type": "matchRepository"
        }
      }
    ]
' "${POLICY_PATH}" > "${tmp_file}"

jq empty "${tmp_file}"
chmod 0644 "${tmp_file}"
mv "${tmp_file}" "${POLICY_PATH}"
trap - EXIT

echo "Updated ${POLICY_PATH} with sigstoreSigned policy for ghcr.io/chinstrap-os"
