# Chinstrap OS — Multi-stage bootc Containerfile
#
# Targets:
#   - cosmic      (default): COSMIC desktop + built-in opt-in auto-tiling
#   - cosmic-niri          : COSMIC + Niri scrolling Wayland compositor
#   - cosmic-sway          : COSMIC + Sway tiling Wayland compositor
#
# Constraint: 100% official Fedora 45 repositories. No third-party COPRs.

# ------------------------------------------------------------------------------
# Stage 1: Build workspace Rust binaries against Fedora 45 toolchain / glibc
# ------------------------------------------------------------------------------
FROM registry.fedoraproject.org/fedora:45 AS rust-builder

RUN dnf -y install rust cargo git pkgconf-pkg-config wayland-devel libxkbcommon-devel \
    && dnf clean all \
    && rm -rf /var/cache/dnf

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY system_files/ ./system_files/

RUN cargo build --release --workspace

# ------------------------------------------------------------------------------
# Stage 2: Shared immutable core OS layer
# ------------------------------------------------------------------------------
FROM quay.io/fedora/fedora-bootc:45 AS core

RUN dnf -y install --setopt=install_weak_deps=False \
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
    && dnf clean all \
    && rm -rf /var/cache/dnf

# Install Chinstrap control-plane binaries
COPY --from=rust-builder /build/target/release/chinstrap-agentd /usr/bin/chinstrap-agentd
COPY --from=rust-builder /build/target/release/chinstrap-run /usr/bin/chinstrap-run

# Copy system configuration overlays, portal rules, skel configs, and RO skills
COPY system_files/ /

# Enable the user-level agent control-plane daemon globally for graphical sessions
RUN systemctl --global enable chinstrap-agentd.service

# ------------------------------------------------------------------------------
# Stage 3: COSMIC target (default floating/dock desktop with opt-in auto-tiling)
# ------------------------------------------------------------------------------
FROM core AS cosmic

# Install the native libcosmic panel applet for COSMIC-based targets
COPY --from=rust-builder /build/target/release/cosmic-applet-chinstrap /usr/bin/cosmic-applet-chinstrap

RUN dnf -y install \
        @cosmic-desktop-environment \
        cosmic-greeter \
    && dnf clean all \
    && rm -rf /var/cache/dnf

RUN systemctl enable cosmic-greeter.service \
    && systemctl set-default graphical.target

RUN bootc container lint

# ------------------------------------------------------------------------------
# Stage 4a: COSMIC + Niri target
# ------------------------------------------------------------------------------
FROM cosmic AS cosmic-niri

RUN dnf -y install --setopt=install_weak_deps=False \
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
    && rm -rf /var/cache/dnf

RUN bootc container lint

# ------------------------------------------------------------------------------
# Stage 4b: COSMIC + Sway target
# ------------------------------------------------------------------------------
FROM cosmic AS cosmic-sway

RUN dnf -y install --setopt=install_weak_deps=False \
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
    && rm -rf /var/cache/dnf

RUN bootc container lint
