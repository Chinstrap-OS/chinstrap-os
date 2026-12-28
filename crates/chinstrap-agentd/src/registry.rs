//! Host-authoritative sandbox registry and cryptographic bearer token management.

use anyhow::{bail, Result};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Verified identity and metadata for an active microVM sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxContext {
    pub instance_id: String,
    pub workspace: PathBuf,
    pub image: String,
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
    pub fn register(
        &self,
        instance_id: String,
        workspace: PathBuf,
        image: String,
    ) -> Result<String> {
        if instance_id.trim().is_empty() {
            bail!("instance_id must not be empty");
        }

        let token = mint_bearer_token();
        let ctx = SandboxContext {
            instance_id: instance_id.clone(),
            workspace,
            image,
        };

        let mut inner = self
            .inner
            .write()
            .expect("sandbox registry lock poisoned");
        if let Some(old_token) = inner.token_by_instance.insert(instance_id, token.clone()) {
            inner.by_token.remove(&old_token);
        }
        inner.by_token.insert(token.clone(), ctx);

        Ok(token)
    }

    /// Revoke the token and remove the record for `instance_id`.
    ///
    /// Returns `true` if a sandbox was removed.
    pub fn unregister(&self, instance_id: &str) -> bool {
        let mut inner = self
            .inner
            .write()
            .expect("sandbox registry lock poisoned");
        if let Some(token) = inner.token_by_instance.remove(instance_id) {
            inner.by_token.remove(&token);
            true
        } else {
            false
        }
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
            .register("inst-1".into(), "/ws/a".into(), "img:1".into())
            .unwrap();
        let tok2 = reg
            .register("inst-2".into(), "/ws/b".into(), "img:2".into())
            .unwrap();

        assert_eq!(tok1.len(), 64);
        assert!(tok1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(tok1, tok2);

        let ctx1 = reg.lookup_by_token(&tok1).expect("tok1 should be valid");
        assert_eq!(ctx1.instance_id, "inst-1");
        assert_eq!(ctx1.workspace, PathBuf::from("/ws/a"));
        assert_eq!(ctx1.image, "img:1");

        assert!(reg.lookup_by_token("deadbeef").is_none());
        assert_eq!(reg.list().len(), 2);

        // Re-register rotates token and revokes old one.
        let tok1_new = reg
            .register("inst-1".into(), "/ws/a2".into(), "img:1b".into())
            .unwrap();
        assert_ne!(tok1, tok1_new);
        assert!(reg.lookup_by_token(&tok1).is_none());
        assert_eq!(
            reg.lookup_by_token(&tok1_new).unwrap().workspace,
            PathBuf::from("/ws/a2")
        );

        assert!(reg.unregister("inst-1"));
        assert!(!reg.unregister("inst-1"));
        assert!(reg.lookup_by_token(&tok1_new).is_none());
        assert_eq!(reg.list().len(), 1);
    }

    #[test]
    fn rejects_empty_instance_id() {
        let reg = SandboxRegistry::new();
        assert!(reg.register("   ".into(), "/ws".into(), "img".into()).is_err());
    }
}
