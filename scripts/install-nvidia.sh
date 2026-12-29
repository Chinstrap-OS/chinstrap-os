#!/usr/bin/env bash
# Install pre-built nvidia-open kmods, MOK certificate(s), and nvidia-container-toolkit
# inside opt-in Chinstrap OS -nvidia bootc image stages.
#
# Note: Intentionally does NOT add nvidia-drm.modeset=1 to kernel args.
set -euo pipefail

AKMOD_DIR="${1:-/tmp/akmods-nvidia}"
CERT_DEST="/etc/pki/akmods/certs"

if [[ ! -d "${AKMOD_DIR}" ]]; then
    echo "error: akmods directory not found: ${AKMOD_DIR}" >&2
    exit 1
fi

# 1. Copy public MOK signing certificate(s) for Secure Boot enrollment helper
mkdir -p "${CERT_DEST}"
while IFS= read -r -d '' cert_file; do
    cp -f "${cert_file}" "${CERT_DEST}/"
done < <(find "${AKMOD_DIR}" -type f -name '*.der' -print0)

# 2. Install ublue-os-nvidia-addons RPM if supplied (provides NVIDIA repo configs)
shopt -s nullglob
addon_rpms=("${AKMOD_DIR}"/rpms/ublue-os/ublue-os-nvidia-addons*.rpm)
shopt -u nullglob
if [[ ${#addon_rpms[@]} -gt 0 ]]; then
    dnf -y install --setopt=install_weak_deps=False "${addon_rpms[@]}"
fi

# 3. Temporarily enable third-party NVIDIA repos dropped by ublue-os-nvidia-addons
toggled_repos=()
for repo_file in \
    /etc/yum.repos.d/negativo17-fedora-nvidia.repo \
    /etc/yum.repos.d/nvidia-container-toolkit.repo; do
    if [[ -f "${repo_file}" ]] && grep -q '^enabled=0' "${repo_file}"; then
        sed -i 's/^enabled=0/enabled=1/g' "${repo_file}"
        toggled_repos+=("${repo_file}")
    fi
done

restore_repos() {
    for repo_file in "${toggled_repos[@]}"; do
        if [[ -f "${repo_file}" ]]; then
            sed -i 's/^enabled=1/enabled=0/g' "${repo_file}"
        fi
    done
}
trap restore_repos EXIT

# 4. Collect pre-built kmod-nvidia RPMs
mapfile -d '' kmod_rpms < <(find "${AKMOD_DIR}/rpms" -type f -name 'kmod-nvidia*.rpm' -print0 2>/dev/null || true)
if [[ ${#kmod_rpms[@]} -eq 0 ]]; then
    echo "error: no kmod-nvidia*.rpm packages found under ${AKMOD_DIR}/rpms" >&2
    exit 1
fi

# 5. Install kmods, userspace driver, container toolkit, and mokutil
dnf -y install --setopt=install_weak_deps=False \
    "${kmod_rpms[@]}" \
    nvidia-driver \
    nvidia-driver-cuda \
    nvidia-container-toolkit \
    mokutil

# 6. Restore repo disabled state and clean build artifacts
restore_repos
trap - EXIT

dnf clean all
rm -rf "${AKMOD_DIR}" /var/cache/dnf
