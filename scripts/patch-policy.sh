#!/usr/bin/env bash
# Merge the Chinstrap OS sigstoreSigned trust policy into /etc/containers/policy.json
# without clobbering Fedora's existing defaults or local containers-storage rules.
#
# On Fedora 45 (containers-common >= 0.70), the vendor default policy lives at
# /usr/share/containers/policy.json and /etc/containers/policy.json may not exist yet.
set -euo pipefail

POLICY_PATH="${1:-/etc/containers/policy.json}"
FALLBACK_SRC="${2:-/usr/share/containers/policy.json}"

if ! command -v jq >/dev/null 2>&1; then
    echo "error: jq is required to patch ${POLICY_PATH}" >&2
    exit 1
fi

policy_dir="$(dirname "${POLICY_PATH}")"
mkdir -p "${policy_dir}"

tmp_file="$(mktemp "${policy_dir}/.policy.json.XXXXXX")"
trap 'rm -f "${tmp_file}"' EXIT

if [[ -f "${POLICY_PATH}" ]]; then
    src_file="${POLICY_PATH}"
    echo "Patching existing ${POLICY_PATH}"
elif [[ -f "${FALLBACK_SRC}" ]]; then
    src_file="${FALLBACK_SRC}"
    echo "Seeding ${POLICY_PATH} from ${FALLBACK_SRC}"
else
    src_file=""
    echo "No existing policy found at ${POLICY_PATH} or ${FALLBACK_SRC}; initializing defaults"
fi

jq_filter='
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
'

if [[ -n "${src_file}" ]]; then
    jq "${jq_filter}" "${src_file}" > "${tmp_file}"
else
    printf '{"default":[{"type":"insecureAcceptAnything"}],"transports":{}}\n' | jq "${jq_filter}" > "${tmp_file}"
fi

jq empty "${tmp_file}"
chmod 0644 "${tmp_file}"
mv "${tmp_file}" "${POLICY_PATH}"
trap - EXIT

echo "Updated ${POLICY_PATH} with sigstoreSigned policy for ghcr.io/chinstrap-os"
