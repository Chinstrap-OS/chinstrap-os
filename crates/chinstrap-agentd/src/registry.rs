//! Host-authoritative sandbox registry and cryptographic bearer token management.

use anyhow::{bail, Result};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Classification of a managed Chinstrap OS sandbox workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SandboxKind {
    #[default]
    Agent,
    Gui,
}

impl fmt::Display for SandboxKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SandboxKind::Agent => f.write_str("agent"),
            SandboxKind::Gui => f.write_str("gui"),
        }
    }
}

/// Verified identity and metadata for an active agent or GUI sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxContext {
    pub instance_id: String,
    #[serde(default)]
    pub kind: SandboxKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    #[serde(default)]
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_profile: Option<String>,
    #[serde(default)]
    pub blocked_egress_count: u64,
}

/// Registration metadata provided by `chinstrap-run` over `control.sock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRegistration {
    pub instance_id: String,
    pub kind: SandboxKind,
    pub app_id: Option<String>,
    pub image: String,
    pub workspace: Option<PathBuf>,
    pub container_name: Option<String>,
    pub pid: Option<u32>,
    pub egress_profile: Option<String>,
}

#[derive(Default)]
struct RegistryInner {
    by_token: HashMap<String, SandboxContext>,
    token_by_instance: HashMap<String, String>,
}

/// Thread-safe in-memory registry mapping 256-bit bearer tokens to active sandboxes.
#[derive(Clone, Default)]
pub struct SandboxRegistry {
    inner: Arc<RwLock<RegistryInner>>,
}

impl SandboxRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a sandbox and mint a fresh 256-bit cryptographic random bearer token.
    ///
    /// Re-registering an existing `instance_id` revokes its previous token.
    pub fn register(&self, reg: SandboxRegistration) -> Result<String> {
        if reg.instance_id.trim().is_empty() {
            bail!("instance_id must not be empty");
        }

        let token = mint_bearer_token();
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let ctx = SandboxContext {
            instance_id: reg.instance_id.clone(),
            kind: reg.kind,
            app_id: reg.app_id,
            image: reg.image,
            workspace: reg.workspace,
            started_at,
            container_name: reg.container_name,
            pid: reg.pid,
            egress_profile: reg.egress_profile,
            blocked_egress_count: 0,
        };

        let mut inner = self
            .inner
            .write()
            .expect("sandbox registry lock poisoned");
        if let Some(old_token) = inner
            .token_by_instance
            .insert(reg.instance_id, token.clone())
        {
            inner.by_token.remove(&old_token);
        }
        inner.by_token.insert(token.clone(), ctx);

        Ok(token)
    }

    /// Atomically revoke the token, remove the record for `instance_id`, and return it.
    pub fn take(&self, instance_id: &str) -> Option<SandboxContext> {
        let mut inner = self
            .inner
            .write()
            .expect("sandbox registry lock poisoned");
        let token = inner.token_by_instance.remove(instance_id)?;
        inner.by_token.remove(&token)
    }

    /// Revoke the token and remove the record for `instance_id`.
    ///
    /// Returns `true` if a sandbox was removed.
    pub fn unregister(&self, instance_id: &str) -> bool {
        self.take(instance_id).is_some()
    }

    /// Validate a bearer token using constant-time byte comparison.
    pub fn lookup_by_token(&self, candidate: &str) -> Option<SandboxContext> {
        let inner = self
            .inner
            .read()
            .expect("sandbox registry lock poisoned");
        let candidate_bytes = candidate.as_bytes();
        let mut matched: Option<SandboxContext> = None;

        // Scan all entries to avoid leaking existence/position via early return.
        for (stored_token, ctx) in &inner.by_token {
            if ct_eq(stored_token.as_bytes(), candidate_bytes) {
                matched = Some(ctx.clone());
            }
        }

        matched
    }

    /// Increment the blocked egress counter for `instance_id` and return the new total.
    pub fn record_blocked_egress(&self, instance_id: &str) -> u64 {
        let mut inner = self
            .inner
            .write()
            .expect("sandbox registry lock poisoned");
        let Some(token) = inner.token_by_instance.get(instance_id).cloned() else {
            return 0;
        };
        if let Some(ctx) = inner.by_token.get_mut(&token) {
            ctx.blocked_egress_count = ctx.blocked_egress_count.saturating_add(1);
            ctx.blocked_egress_count
        } else {
            0
        }
    }

    /// Return all active sandboxes sorted by `instance_id`.
    pub fn list(&self) -> Vec<SandboxContext> {
        let inner = self
            .inner
            .read()
            .expect("sandbox registry lock poisoned");
        let mut out: Vec<SandboxContext> = inner.by_token.values().cloned().collect();
        out.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        out
    }
}

fn mint_bearer_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_lookup_rotate_and_unregister() {
        let reg = SandboxRegistry::new();

        let tok1 = reg
            .register(SandboxRegistration {
                instance_id: "inst-1".into(),
                kind: SandboxKind::Agent,
                app_id: None,
                workspace: Some("/ws/a".into()),
                image: "img:1".into(),
                container_name: Some("chinstrap-agent-inst-1".into()),
                pid: Some(4242),
                egress_profile: Some("dev-default".into()),
            })
            .unwrap();
        let tok2 = reg
            .register(SandboxRegistration {
                instance_id: "inst-2".into(),
                kind: SandboxKind::Gui,
                app_id: Some("org.example.Editor".into()),
                workspace: None,
                image: "img:2".into(),
                container_name: Some("chinstrap-gui-inst-2".into()),
                pid: Some(4343),
                egress_profile: None,
            })
            .unwrap();

        assert_eq!(tok1.len(), 64);
        assert!(tok1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(tok1, tok2);

        let ctx1 = reg.lookup_by_token(&tok1).expect("tok1 should be valid");
        assert_eq!(ctx1.instance_id, "inst-1");
        assert_eq!(ctx1.kind, SandboxKind::Agent);
        assert_eq!(ctx1.workspace, Some(PathBuf::from("/ws/a")));
        assert_eq!(ctx1.image, "img:1");
        assert_eq!(ctx1.container_name.as_deref(), Some("chinstrap-agent-inst-1"));
        assert_eq!(ctx1.pid, Some(4242));
        assert!(ctx1.started_at > 0);

        let ctx2 = reg.lookup_by_token(&tok2).expect("tok2 should be valid");
        assert_eq!(ctx2.kind, SandboxKind::Gui);
        assert_eq!(ctx2.app_id.as_deref(), Some("org.example.Editor"));
        assert_eq!(ctx2.workspace, None);

        assert!(reg.lookup_by_token("deadbeef").is_none());
        assert_eq!(reg.list().len(), 2);

        // Re-register rotates token and revokes old one.
        let tok1_new = reg
            .register(SandboxRegistration {
                instance_id: "inst-1".into(),
                kind: SandboxKind::Agent,
                app_id: None,
                workspace: Some("/ws/a2".into()),
                image: "img:1b".into(),
                container_name: None,
                pid: None,
                egress_profile: Some("offline".into()),
            })
            .unwrap();
        assert_ne!(tok1, tok1_new);
        assert!(reg.lookup_by_token(&tok1).is_none());
        assert_eq!(
            reg.lookup_by_token(&tok1_new).unwrap().workspace,
            Some(PathBuf::from("/ws/a2"))
        );
        assert_eq!(reg.record_blocked_egress("inst-1"), 1);
        assert_eq!(reg.lookup_by_token(&tok1_new).unwrap().blocked_egress_count, 1);

        let taken = reg.take("inst-1").expect("inst-1 should be taken");
        assert_eq!(taken.instance_id, "inst-1");
        assert!(reg.take("inst-1").is_none());
        assert!(!reg.unregister("inst-1"));
        assert!(reg.lookup_by_token(&tok1_new).is_none());
        assert_eq!(reg.list().len(), 1);
    }

    #[test]
    fn rejects_empty_instance_id() {
        let reg = SandboxRegistry::new();
        assert!(reg
            .register(SandboxRegistration {
                instance_id: "   ".into(),
                kind: SandboxKind::Agent,
                app_id: None,
                workspace: Some("/ws".into()),
                image: "img".into(),
                container_name: None,
                pid: None,
                egress_profile: None,
            })
            .is_err());
    }
}
