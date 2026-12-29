# Chinstrap OS — Agent & Contributor Guide (`AGENTS.md`)

Chinstrap OS is an immutable, container- and microVM-first daily-driver developer
Linux OS built on **official Fedora 45 `bootc`** (`quay.io/fedora/fedora-bootc:45`),
**`crun-krun` (`libkrun`/KVM)**, **`muvm`**, and a host-authoritative Rust control plane.

---

## 1. Non-Negotiable Architectural & Security Invariants

1. **100% Official Fedora 45 Repositories:**
   - Never add or enable third-party COPRs in `Containerfile`.
   - Every OS package (`podman`, `crun-krun`, `muvm`, `passt`, `ramalama`, `zenity`, `libnotify`, `@cosmic-desktop-environment`, `niri`, `sway`, etc.) must come from Fedora 45's official repositories.
2. **Host-Authoritative Security Boundary:**
   - Agent workloads always run **rootless** (`chinstrap-run` refuses UID 0) inside `crun-krun` microVMs with `passt` NAT (`--annotation krun.use_passt=1`, `--network=pasta:--map-host-loopback,169.254.1.2`).
   - **Never** mount host `/`, `$HOME`, `~/.ssh`, `~/.aws`, `/var/log/journal`, raw coredumps, or `$XDG_RUNTIME_DIR` sockets into agent microVMs.
   - The sole exception under `$XDG_RUNTIME_DIR` is a direct child crash-triage bundle `$XDG_RUNTIME_DIR/chinstrap/crashes/<crash_id>` when `--workspace-ro` is explicitly set (mounted `:ro,Z`, scrubbed of `COREDUMP_ENVIRON`/secrets, truncated to 256 KiB).
   - `/usr/share/chinstrap/skills` is mounted `:ro` **without** `,Z` (immutable `/usr` on composefs/OSTree rejects `lsetxattr` with `EROFS`).
3. **Per-Sandbox Authenticated Control Plane:**
   - `chinstrap-agentd` exposes:
     - Host-only control socket: `$XDG_RUNTIME_DIR/chinstrap/control.sock` (`0700` dir, `0600` socket) for `register_sandbox`, `unregister_sandbox`, `kill_sandbox`, `triage_crash`, `set_sandbox_border`, `list_sandboxes`, `list_approvals`, and `decide_approval`.
     - Loopback HTTP server (`127.0.0.1:5200`, `CHINSTRAP_MCP_BIND`): serves `/mcp` (`rmcp` 3 Streamable HTTP) and `/llm/v1/*` (authenticated reverse proxy to local RamaLama `127.0.0.1:8080`, stripping `Authorization` before forwarding) behind the same per-sandbox 256-bit `Authorization: Bearer <token>` middleware.
     - Loopback HTTP/CONNECT egress proxy (`127.0.0.1:5201`, `CHINSTRAP_EGRESS_BIND`): requires `Proxy-Authorization` (`Basic` or `Bearer`), enforces named egress profiles (`dev-default`, `offline`, `permissive`), blocks RFC1918/loopback/link-local/ULA/IPv4-mapped IPv6 SSRF on resolved IPs before dialing, logs blocks, and increments `blocked_egress_count`.
4. **Approval-Gated Config Transactions:**
   - Desktop config edits via `desktop_propose_config_diff` must pass path confinement (`~/.config/{cosmic,niri,sway}/`), staging, syntax validation (`ron`, `niri validate -c`, `sway -C -c`), host user approval (`zenity` or `chinstrap-agentd approvals`), bare Git snapshot/commit (`~/.local/share/chinstrap/config-history.git`), atomic replace, and compositor reload.
5. **Visual & UI Design System (`DESIGN.md`):**
   - Whenever creating or modifying any visual elements (COSMIC panel applet, Waybar styles, window border accents, approval dialogs, docs, diagrams, icons, or web/marketing assets), read and follow `DESIGN.md` for brand concept, dark/light color tokens, typography, COSMIC layout/motion alignment, and UI voice.

---

## 2. Repository Map

- **`DESIGN.md`** — Visual design guidelines (brand concept, dark/light color tokens, typography, COSMIC layout/motion alignment, and UI voice) to follow for any visual elements.
- **`Containerfile`** — Multi-stage `bootc` image definition:
  - `rust-builder`: builds all workspace binaries in release mode (`fedora:45`). **Important:** must `COPY system_files/ ./system_files/` alongside `crates/` because `egress_proxy.rs` and `profiles.rs` embed default TOMLs via `include_str!`.
  - `core`: shared immutable Fedora 45 `bootc` base, installs runtime packages (including `ramalama` and `libnotify`), binaries, `system_files/`, and globally enables `chinstrap-agentd.service` (does **not** force-enable `chinstrap-llm.service`).
  - `cosmic` *(default)*, `cosmic-niri`, `cosmic-sway`: desktop targets ending with `RUN bootc container lint`.
- **`crates/chinstrap-agentd/`** — Control-plane daemon:
  - `backend/` (`cosmic.rs`, `niri.rs`, `sway.rs`): compositor detection, window listing, tiling mode, border accent, config validation, and reload.
  - `mcp.rs`: `rmcp` 3 Streamable HTTP `/mcp` router + `bearer_auth_middleware` (also nests `/llm/v1`).
  - `llm_proxy.rs`: streaming SSE reverse proxy from `/llm/v1/*` to `CHINSTRAP_UPSTREAM_LLM_URL` (`http://127.0.0.1:8080`), returning `503` JSON if RamaLama is stopped.
  - `egress_proxy.rs`: async HTTP/CONNECT allowlist proxy + DNS-resolved SSRF defense.
  - `crash_watcher.rs`: `journalctl` `systemd-coredump` listener (`MESSAGE_ID=fc2e22bc6ee647b6b90729ab34a250b1`), self-crash filter, `coredumpctl info` scrubber/truncator, D-Bus/`notify-send` actionable notifications, and read-only forensic sandbox launcher.
  - `config_tx.rs`, `approval.rs`, `control.rs`, `registry.rs`, `status.rs`: config transactions, approval queue, `control.sock` RPC, token registry, and human/Waybar status formatters.
- **`crates/chinstrap-run/`** — Sandbox launcher (`agent` microVMs and `gui` tiered sandboxes):
  - `cli.rs`, `profiles.rs`, `agent.rs`, `gui.rs`, `wayland_security.rs`, `control_client.rs`.
- **`crates/cosmic-applet-chinstrap/`** — Native `libcosmic` COSMIC panel applet (`app.rs`, `client.rs`).
- **`system_files/`** — Filesystem overlay copied onto `/` in `core`:
  - `usr/bin/chinstrap-agent-launch` (`0755`): `Super+Shift+A` cross-compositor terminal/zenity launcher.
  - `usr/lib/systemd/user/{chinstrap-agentd.service,chinstrap-llm.service}`.
  - `usr/share/chinstrap/{agents.default.toml,egress.default.toml}` and read-only skills in `usr/share/chinstrap/skills/` (`os-overview.md`, `crash-triage.md`, `cosmic-ron.md`, `niri-kdl.md`, `sway-config.md`).
  - `etc/skel/.config/{niri/config.kdl,sway/config,waybar/*}` and `etc/containers/containers.conf`.

---

## 3. Host Build, Lint & Test Commands

### Fedora Host Prerequisites
`cosmic-applet-chinstrap` (`libcosmic` / `smithay-client-toolkit`) requires Wayland and xkbcommon pkg-config headers on the host:

```bash
sudo dnf install -y rust cargo git pkgconf-pkg-config wayland-devel libxkbcommon-devel
```

### Standard Verification Suite
```bash
# Run all unit & integration tests across all 3 crates
cargo test --workspace

# Strict clippy check across all targets (tests, bins, libs)
cargo clippy --workspace --all-targets -- -D warnings

# Validate shell scripts and systemd units
bash -n system_files/usr/bin/chinstrap-agent-launch
systemd-analyze verify system_files/usr/lib/systemd/user/chinstrap-llm.service || true

# Verify no third-party COPRs were added to Containerfile
grep -in copr Containerfile
```

---

## 4. Building `bootc` Images & End-to-End VM Testing

### 4.1 Build the Local `bootc` Container Image
Build any target (`cosmic`, `cosmic-niri`, or `cosmic-sway`) rootlessly with Podman (includes `bootc container lint`):

```bash
podman build --target cosmic -t localhost/chinstrap-os/cosmic:dev .
```

### 4.2 Fast Iterative VM Testing (Rootless Podman + Local Registry + `bootc switch`)

When you already have a Chinstrap `qcow2` disk (for example in `output/qcow2-phase3/` or from `bootc-image-builder`) with SSH access (`chinstrap` user + `~/.ssh/chinstrap_ed25519`), you can upgrade and test new builds without root on the host:

1. **Verify host nested KVM is enabled** (required so `crun-krun` microVMs boot inside the QEMU VM):
   ```bash
   cat /sys/module/kvm_*/parameters/nested   # expect: 1
   ```
2. **Start a temporary local OCI registry and push the newly built image:**
   ```bash
   podman rm -f chinstrap-test-registry 2>/dev/null || true
   podman run -d --rm --name chinstrap-test-registry -p 127.0.0.1:5050:5000 docker.io/library/registry:2
   podman push --tls-verify=false localhost/chinstrap-os/cosmic:dev localhost:5050/chinstrap-os/cosmic:dev
   ```
3. **Clone a base `qcow2` disk instantaneously on Btrfs/XFS (`--reflink=auto`)** (store outside tracked git paths, e.g. `output/qcow2-dev/` which is gitignored):
   ```bash
   mkdir -p output/qcow2-dev
   cp --reflink=auto /path/to/base/disk.qcow2 output/qcow2-dev/disk.qcow2
   cp /path/to/base/OVMF_VARS.fd output/qcow2-dev/OVMF_VARS.fd
   ```
4. **Boot QEMU headless with nested KVM, UEFI pflash, serial log, and SSH port forward (`127.0.0.1:2224 -> 22`):**
   ```bash
   qemu-system-x86_64 \
     -enable-kvm \
     -cpu host \
     -m 8192 \
     -smp 4 \
     -display none \
     -serial file:output/qcow2-dev/serial.log \
     -drive if=pflash,format=raw,readonly=on,file=/usr/share/edk2/ovmf/OVMF_CODE.fd \
     -drive if=pflash,format=raw,file=output/qcow2-dev/OVMF_VARS.fd \
     -drive file=output/qcow2-dev/disk.qcow2,format=qcow2,if=virtio \
     -nic user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:2224-:22 \
     -daemonize \
     -pidfile output/qcow2-dev/qemu.pid
   ```
   *(For interactive GUI testing, replace `-display none` with `-device virtio-vga-gl -display gtk,gl=on`.)*
5. **Switch the VM to the new image via `bootc switch`:**
   Inside the VM over SSH (`ssh -i ~/.ssh/chinstrap_ed25519 -p 2224 chinstrap@127.0.0.1`):
   ```bash
   sudo tee /etc/containers/registries.conf.d/99-local-test.conf >/dev/null <<'EOF'
   [[registry]]
   location = "10.0.2.2:5050"
   insecure = true
   EOF
   sudo bootc switch --transport registry 10.0.2.2:5050/chinstrap-os/cosmic:dev
   ```
   > **Gotcha on `bootc-image-builder` `qcow2` disks:** Images originally provisioned via `org.osbuild.users` may not carry the `chinstrap` user into the staged deployment's `/etc/{passwd,shadow,group,subuid,subgid,sudoers.d}` on the first `bootc switch`. Before rebooting, check `sudo grep chinstrap "$NEW_DIR/etc/passwd"` where `NEW_DIR=$(sudo ls -dt /ostree/deploy/default/deploy/*.0 | head -n 1)`. If missing, remount `/sysroot` read-write (`sudo mount -o remount,rw /sysroot`), copy `chinstrap`'s lines from `/etc/{passwd,shadow,group,subuid,subgid}`, `/etc/sudoers.d/chinstrap`, and `/etc/containers/registries.conf.d/99-local-test.conf` into `$NEW_DIR/etc/`, run `sync`, and then `sudo systemctl reboot`.
6. **Verify the new deployment is booted:**
   ```bash
   ssh -i ~/.ssh/chinstrap_ed25519 -p 2224 chinstrap@127.0.0.1 'sudo bootc status'
   ```

### 4.3 Building a Fresh `qcow2` or `anaconda-iso` from Scratch
For clean disk/ISO artifacts, use `osbuild/bootc-image-builder` (see `.github/workflows/build-iso.yml` and `config/iso-config.toml`):
- **Interactive installer ISO:** `types: anaconda-iso` with `config/iso-config.toml` (no hardcoded credentials).
- **Headless dev `qcow2`:** pass a TOML config defining `[[customizations.user]]` with `name = "chinstrap"`, `groups = ["wheel"]`, and your SSH public key, then boot with QEMU as shown in `README.md`.

### 4.4 Live Smoke-Test Checklist Inside the Booted VM

When testing over headless SSH (no graphical session), enable linger and start the user daemon first:
```bash
sudo loginctl enable-linger chinstrap
systemctl --user start chinstrap-agentd.service
systemctl --user is-active chinstrap-agentd.service
chinstrap-agentd status && chinstrap-agentd status --waybar
```

Build a tiny test microVM image inside the VM's rootless Podman:
```bash
podman build -t localhost/agent-test:latest - <<'EOF'
FROM docker.io/library/alpine:latest
RUN apk add --no-cache curl jq
EOF
mkdir -p /tmp/test-ws
```

1. **Nested `crun-krun` + Egress Allowlist + SSRF + Live Status (use `ssh -tt` for PTY):**
   ```bash
   chinstrap-run agent --profile default --image localhost/agent-test:latest --workspace /tmp/test-ws -- sh -lc '
     uname -r
     curl -sS -o /dev/null -w "github=%{http_code}\n" https://github.com
     curl -sS -i https://example.com 2>&1 | grep -m1 -E "HTTP/|403"
     curl -sS -x "$HTTP_PROXY" -o /dev/null -w "lan_ssrf=%{http_code}\n" http://10.0.2.2:5050/v2/
   '
   ```
2. **Offline Mode + MCP Reachability via `NO_PROXY`:**
   ```bash
   chinstrap-run agent --profile default --offline --image localhost/agent-test:latest --workspace /tmp/test-ws -- sh -lc '
     curl -sS -i https://github.com 2>&1 | grep -m1 -E "HTTP/|403"
     curl -sS -o /dev/null -w "mcp=%{http_code}\n" -X POST \
       -H "Authorization: Bearer $CHINSTRAP_MCP_TOKEN" \
       -H "Accept: application/json, text/event-stream" \
       -H "Content-Type: application/json" \
       -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{},\"clientInfo\":{\"name\":\"smoke\",\"version\":\"0.1\"}}}" \
       "$CHINSTRAP_MCP_URL"
   '
   ```
3. **Local LLM Gateway (`/llm/v1/*` 401 / 503 / RamaLama Router Mode):**
   ```bash
   # With chinstrap-llm.service stopped: expect 401 unauthenticated and 503 authenticated
   chinstrap-run agent --profile local --image localhost/agent-test:latest --workspace /tmp/test-ws -- sh -lc '
     curl -sS -o /dev/null -w "unauth=%{http_code}\n" "$CHINSTRAP_LLM_BASE_URL/models"
     curl -sS -w " auth_503=%{http_code}\n" -H "Authorization: Bearer $OPENAI_API_KEY" "$OPENAI_BASE_URL/models"
   '
   # With a pulled GGUF model:
   ramalama pull qwen2.5-coder:7b
   systemctl --user enable --now chinstrap-llm.service
   ```
4. **Crash Watcher (`systemd-coredump`) & Read-Only Forensic Triage:**
   ```bash
   OPENAI_API_KEY=sk-test-secret python3 -c 'import os, signal; os.kill(os.getpid(), signal.SIGSEGV)' || true
   sleep 2
   CRASH_ID=$(ls -t "$XDG_RUNTIME_DIR/chinstrap/crashes/" | head -n 1)
   CRASH_DIR="$XDG_RUNTIME_DIR/chinstrap/crashes/$CRASH_ID"
   stat -c "%a %n" "$CRASH_DIR" "$CRASH_DIR/crash-summary.json" "$CRASH_DIR/coredump-info.txt"
   ! grep -q "sk-test-secret" "$CRASH_DIR/coredump-info.txt"
   # Must fail without --workspace-ro:
   ! chinstrap-run agent --image localhost/agent-test:latest --workspace "$CRASH_DIR" --dry-run
   # Must succeed read-only with --workspace-ro:
   chinstrap-run agent --image localhost/agent-test:latest --workspace "$CRASH_DIR" --workspace-ro -- sh -lc \
     'cat /workspace/crash-summary.json && ! touch /workspace/nope 2>/dev/null && echo RO_OK'
   chinstrap-agentd triage "$CRASH_ID"
   ```

### 4.5 Teardown
Always shut down the VM and temporary registry after testing:
```bash
ssh -i ~/.ssh/chinstrap_ed25519 -p 2224 chinstrap@127.0.0.1 'sudo poweroff' || true
podman rm -f chinstrap-test-registry 2>/dev/null || true
```
