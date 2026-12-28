//! TODO(phase-2): `AF_VSOCK` transport for guest-to-host agent communication.
//!
//! Day-1 prototype listens exclusively on a host Unix domain socket. Once
//! `libkrun` vsock bridge plumbing is enabled in `chinstrap-run agent`, this
//! module will bind a `VsockListener` (e.g., via `tokio-vsock`) so microVM
//! agents can call `desktop.get_active_backend`, `desktop.list_windows`, and
//! `desktop.propose_config_diff` without any host filesystem socket bind mount.

use anyhow::{bail, Result};
use std::sync::Arc;

use crate::rpc::RpcState;

/// Default vsock port reserved for host `chinstrap-agentd` RPC.
pub const DEFAULT_VSOCK_PORT: u32 = 5200;

/// Configuration for the future `AF_VSOCK` RPC listener.
#[derive(Debug, Clone)]
pub struct VsockTransportConfig {
    /// Host CID (`VMADDR_CID_HOST = 2`) or `VMADDR_CID_ANY` when listening.
    pub cid: u32,
    /// Listening vsock port.
    pub port: u32,
}

impl Default for VsockTransportConfig {
    fn default() -> Self {
        Self {
            cid: 2,
            port: DEFAULT_VSOCK_PORT,
        }
    }
}

/// Placeholder entrypoint for Phase 2 `AF_VSOCK` serving.
pub async fn serve_vsock(_config: VsockTransportConfig, _state: Arc<RpcState>) -> Result<()> {
    bail!("AF_VSOCK transport is not implemented in Day-1 prototype (TODO: integrate tokio-vsock)")
}
