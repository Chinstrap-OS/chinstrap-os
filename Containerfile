# Chinstrap OS — Multi-stage bootc Containerfile
#
# Targets:
#   - cosmic             (default): COSMIC desktop + built-in opt-in auto-tiling
#   - cosmic-niri                 : COSMIC + Niri scrolling Wayland compositor
#   - cosmic-sway                 : COSMIC + Sway tiling Wayland compositor
#   - cosmic-nvidia               : COSMIC + pre-built nvidia-open kmods + CDI
#   - cosmic-sway-nvidia          : COSMIC + Sway + pre-built nvidia-open kmods + CDI
#
# Constraint:
#   Base targets (`cosmic`, `cosmic-niri`, `cosmic-sway`) use 100% official
#   Fedora 45 repositories (no third-party COPRs). Only the opt-in `-nvidia`
#   stages pull pre-built `nvidia-open` kmods from `ghcr.io/ublue-os/akmods-nvidia-open`
#   and `nvidia-container-toolkit`. Do NOT add `nvidia-drm.modeset=1` to kernel args.

ARG NVIDIA_AKMOD_TAG=main-45

# ------------------------------------------------------------------------------
# Stage 1: Build workspace Rust binaries against Fedora 45 toolchain / glibc
# ------------------------------------------------------------------------------
FROM registry.fedoraproject.org/fedora:45 AS rust-builder

RUN dnf -y install --setopt=timeout=30 --setopt=minrate=100000 --setopt=retries=5 --setopt=max_parallel_downloads=10 rust cargo git pkgconf-pkg-config wayland-devel libxkbcommon-devel \
    && dnf clean all \
    && rm -rf /var/cache/dnf /var/cache/libdnf5

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY system_files/ ./system_files/

RUN cargo build --release --workspace

# ------------------------------------------------------------------------------
# Stage 2: Shared immutable core OS layer
# ------------------------------------------------------------------------------
FROM quay.io/fedora/fedora-bootc:45 AS core

RUN dnf -y install --setopt=install_weak_deps=False --setopt=timeout=30 --setopt=minrate=100000 --setopt=retries=5 --setopt=max_parallel_downloads=10 \
        podman \
        crun \
        crun-krun \
        muvm \
        passt \
        pipewire \
        wireplumber \
        NetworkManager-wifi \
        bluez \
        mesa-dri-drivers \
        mesa-vulkan-drivers \
        wl-clipboard \
        git \
        jq \
        zenity \
        libnotify \
        ramalama \
        flatpak \
        distrobox \
    && dnf clean all \
    && rm -rf /var/cache/dnf /var/cache/libdnf5

# Install Chinstrap control-plane binaries
COPY --from=rust-builder /build/target/release/chinstrap-agentd /usr/bin/chinstrap-agentd
COPY --from=rust-builder /build/target/release/chinstrap-init /usr/bin/chinstrap-init
COPY --from=rust-builder /build/target/release/chinstrap-island /usr/bin/chinstrap-island
COPY --from=rust-builder /build/target/release/chinstrap-pkg /usr/bin/chinstrap-pkg
COPY --from=rust-builder /build/target/release/chinstrap-run /usr/bin/chinstrap-run

# Copy system configuration overlays, portal rules, skel configs, and RO skills
COPY system_files/ /

# Merge sigstoreSigned trust policy for ghcr.io/chinstrap-os without clobbering Fedora defaults
COPY scripts/patch-policy.sh /tmp/patch-policy.sh
RUN chmod +x /tmp/patch-policy.sh \
    && /tmp/patch-policy.sh /etc/containers/policy.json \
    && rm -f /tmp/patch-policy.sh

# Enable the user-level agent control-plane daemon and Dynamic Island pill for graphical sessions
RUN systemctl --global enable chinstrap-agentd.service chinstrap-island.service

# ------------------------------------------------------------------------------
# Stage 3: COSMIC target (default floating/dock desktop with opt-in auto-tiling)
# ------------------------------------------------------------------------------
FROM core AS cosmic

# Install the native libcosmic panel applet for COSMIC-based targets
COPY --from=rust-builder /build/target/release/cosmic-applet-chinstrap /usr/bin/cosmic-applet-chinstrap

RUN dnf -y install --setopt=timeout=30 --setopt=minrate=100000 --setopt=retries=5 --setopt=max_parallel_downloads=10 \
        @cosmic-desktop-environment \
        cosmic-greeter \
        cosmic-icon-theme \
        adwaita-icon-theme \
        rsms-inter-fonts \
        jetbrains-mono-fonts \
        google-noto-sans-fonts \
    && dnf clean all \
    && rm -rf /var/cache/dnf /var/cache/libdnf5

RUN systemctl enable cosmic-greeter.service \
    && systemctl set-default graphical.target

RUN bootc container lint

# ------------------------------------------------------------------------------
# Stage 4a: COSMIC + Niri target
# ------------------------------------------------------------------------------
FROM cosmic AS cosmic-niri

RUN dnf -y install --setopt=install_weak_deps=False --setopt=timeout=30 --setopt=minrate=100000 --setopt=retries=5 --setopt=max_parallel_downloads=10 \
        niri \
        xwayland-satellite \
        xdg-desktop-portal-gnome \
        xdg-desktop-portal-gtk \
        waybar \
        mako \
        fuzzel \
        swaybg \
        swaylock \
        swayidle \
    && dnf clean all \
    && rm -rf /var/cache/dnf /var/cache/libdnf5

RUN niri validate -c /etc/skel/.config/niri/config.kdl \
    && bootc container lint

# ------------------------------------------------------------------------------
# Stage 4b: COSMIC + Sway target
# ------------------------------------------------------------------------------
FROM cosmic AS cosmic-sway

RUN dnf -y install --setopt=install_weak_deps=False --setopt=timeout=30 --setopt=minrate=100000 --setopt=retries=5 --setopt=max_parallel_downloads=10 \
        sway \
        xdg-desktop-portal-wlr \
        xdg-desktop-portal-gtk \
        waybar \
        mako \
        fuzzel \
        swaybg \
        swaylock \
        swayidle \
    && dnf clean all \
    && rm -rf /var/cache/dnf /var/cache/libdnf5

RUN bootc container lint

# ------------------------------------------------------------------------------
# Stage 5a: Opt-in pre-built NVIDIA open kernel modules (declared after base
# targets so `podman build --target cosmic|cosmic-niri|cosmic-sway` never pulls it)
# ------------------------------------------------------------------------------
FROM ghcr.io/ublue-os/akmods-nvidia-open:${NVIDIA_AKMOD_TAG} AS akmods-nvidia

# ------------------------------------------------------------------------------
# Stage 5b: COSMIC + NVIDIA open kmods & Container Device Interface (CDI)
# ------------------------------------------------------------------------------
FROM cosmic AS cosmic-nvidia

COPY --from=akmods-nvidia / /tmp/akmods-nvidia/
COPY scripts/install-nvidia.sh /tmp/install-nvidia.sh
RUN chmod +x /tmp/install-nvidia.sh \
    && /tmp/install-nvidia.sh /tmp/akmods-nvidia \
    && rm -f /tmp/install-nvidia.sh \
    && systemctl enable chinstrap-nvidia-cdi.service

RUN bootc container lint

# ------------------------------------------------------------------------------
# Stage 5c: COSMIC + Sway + NVIDIA open kmods & Container Device Interface (CDI)
# ------------------------------------------------------------------------------
FROM cosmic-sway AS cosmic-sway-nvidia

COPY --from=akmods-nvidia / /tmp/akmods-nvidia/
COPY scripts/install-nvidia.sh /tmp/install-nvidia.sh
RUN chmod +x /tmp/install-nvidia.sh \
    && /tmp/install-nvidia.sh /tmp/akmods-nvidia \
    && rm -f /tmp/install-nvidia.sh \
    && systemctl enable chinstrap-nvidia-cdi.service

RUN bootc container lint
