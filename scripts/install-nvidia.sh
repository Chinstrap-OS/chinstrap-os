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

# 2. Collect pre-built kmod-nvidia RPMs
mapfile -d '' kmod_rpms < <(find "${AKMOD_DIR}/rpms" -type f -name 'kmod-nvidia*.rpm' -print0 2>/dev/null || true)
if [[ ${#kmod_rpms[@]} -eq 0 ]]; then
    echo "error: no kmod-nvidia*.rpm packages found under ${AKMOD_DIR}/rpms" >&2
    exit 1
fi

# 3. Align the base image kernel with the akmods kmod kernel if they drifted
akmod_kver=""
if [[ -f "${AKMOD_DIR}/rpms/kmods/nvidia-vars" ]]; then
    akmod_kver="$(sed -n 's/^KERNEL_VERSION=//p' "${AKMOD_DIR}/rpms/kmods/nvidia-vars" | head -n1 | sed 's/^"//; s/"$//; s/^'\''//; s/'\''$//')"
fi
if [[ -z "${akmod_kver}" ]]; then
    akmod_kver="$(rpm -qp --requires "${kmod_rpms[0]}" | awk '$1 == "kernel-uname-r" && $2 == "=" { print $3; exit }')"
fi
installed_kver="$(rpm -q --queryformat='%{EVR}.%{ARCH}' kernel-core)"
kernel_swapped=false

if [[ -n "${akmod_kver}" && "${installed_kver}" != "${akmod_kver}" ]]; then
    kernel_rpm_dir="${AKMOD_DIR}/kernel-rpms"
    if [[ ! -f "${kernel_rpm_dir}/kernel-core-${akmod_kver}.rpm" ]]; then
        echo "error: kernel mismatch (installed=${installed_kver}, akmod=${akmod_kver}) and missing ${kernel_rpm_dir}/kernel-core-${akmod_kver}.rpm" >&2
        exit 1
    fi

    kernel_rpms=()
    for pkg_name in kernel kernel-core kernel-modules kernel-modules-core; do
        rpm_path="${kernel_rpm_dir}/${pkg_name}-${akmod_kver}.rpm"
        if [[ ! -f "${rpm_path}" ]]; then
            echo "error: missing required kernel RPM: ${rpm_path}" >&2
            exit 1
        fi
        kernel_rpms+=("${rpm_path}")
    done
    if [[ -f "${kernel_rpm_dir}/kernel-modules-extra-${akmod_kver}.rpm" ]]; then
        kernel_rpms+=("${kernel_rpm_dir}/kernel-modules-extra-${akmod_kver}.rpm")
    fi

    echo "Aligning kernel from ${installed_kver} to ${akmod_kver}"
    installed_kernel_pkgs=()
    for pkg_name in kernel kernel-core kernel-modules kernel-modules-core kernel-modules-extra; do
        if rpm -q "${pkg_name}" >/dev/null 2>&1; then
            installed_kernel_pkgs+=("${pkg_name}")
        fi
    done
    if [[ ${#installed_kernel_pkgs[@]} -gt 0 ]]; then
        rpm --erase --nodeps "${installed_kernel_pkgs[@]}"
    fi
    rm -rf /usr/lib/modules

    shimmed_hooks=()
    restore_kernel_hooks() {
        for hook in "${shimmed_hooks[@]}"; do
            if [[ -f "${hook}.chinstrap-bak" ]]; then
                mv -f "${hook}.chinstrap-bak" "${hook}"
            fi
        done
        shimmed_hooks=()
    }
    trap restore_kernel_hooks EXIT

    for hook in \
        /usr/lib/kernel/install.d/05-rpmostree.install \
        /usr/lib/kernel/install.d/50-dracut.install; do
        if [[ -f "${hook}" ]]; then
            mv -f "${hook}" "${hook}.chinstrap-bak"
            printf '#!/bin/sh\nexit 0\n' > "${hook}"
            chmod 0755 "${hook}"
            shimmed_hooks+=("${hook}")
        fi
    done

    dnf -y install --setopt=install_weak_deps=False "${kernel_rpms[@]}"
    restore_kernel_hooks
    trap - EXIT
    kernel_swapped=true
fi

# 4. Install ublue-os-nvidia-addons RPM if supplied (provides disabled NVIDIA repo configs
# under /usr/share/dnf5/repos.d/ on Fedora 45+ or /etc/yum.repos.d/ on older releases)
shopt -s nullglob
addon_rpms=("${AKMOD_DIR}"/rpms/ublue-os/ublue-os-nvidia-addons*.rpm)
shopt -u nullglob
if [[ ${#addon_rpms[@]} -gt 0 ]]; then
    dnf -y install --setopt=install_weak_deps=False "${addon_rpms[@]}"
fi

# 5. Prefer bundled userspace NVIDIA RPMs matching kmod-nvidia (skipping .i686 multilib)
arch="$(rpm -E '%{_arch}')"
shopt -s nullglob
bundled_nvidia_rpms=(
    "${AKMOD_DIR}"/rpms/nvidia/*."${arch}".rpm
    "${AKMOD_DIR}"/rpms/nvidia/*.noarch.rpm
)
shopt -u nullglob
if [[ ${#bundled_nvidia_rpms[@]} -gt 0 ]]; then
    userspace_pkgs=("${bundled_nvidia_rpms[@]}")
else
    userspace_pkgs=(nvidia-driver nvidia-driver-cuda)
fi

# 6. Install kmods, userspace driver, container toolkit, and mokutil with transient repo enablement
dnf -y install --setopt=install_weak_deps=False \
    --enablerepo=fedora-nvidia \
    --enablerepo=nvidia-container-toolkit \
    --exclude=golang-github-nvidia-container-toolkit \
    "${kmod_rpms[@]}" \
    "${userspace_pkgs[@]}" \
    nvidia-container-toolkit \
    mokutil

kmod_version="$(rpm -q --queryformat='%{VERSION}' kmod-nvidia)"
driver_version="$(rpm -q --queryformat='%{VERSION}' nvidia-driver)"
if [[ "${kmod_version}" != "${driver_version}" ]]; then
    echo "error: kmod-nvidia version (${kmod_version}) does not match nvidia-driver version (${driver_version})" >&2
    exit 1
fi

# 7. Regenerate initramfs when the kernel was swapped to match the akmods build
if [[ "${kernel_swapped}" == true ]]; then
    depmod -a "${akmod_kver}"
    DRACUT_NO_XATTR=1 dracut --no-hostonly --kver "${akmod_kver}" --reproducible --add ostree -f "/lib/modules/${akmod_kver}/initramfs.img"
    chmod 0600 "/lib/modules/${akmod_kver}/initramfs.img"
fi

# 8. Clean build artifacts
dnf clean all
rm -rf "${AKMOD_DIR}" /var/cache/dnf /var/cache/libdnf5
