//! Host-owned approval gate for validated configuration change proposals.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::oneshot;
use tracing::{info, warn};

/// Metadata and unified diff displayed to the host user for approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub request_id: String,
    pub instance_id: String,
    pub image: String,
    pub target_file: String,
    pub summary: String,
    pub unified_diff: String,
}

/// Decision returned by a host-owned [`ApprovalGate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved,
    Denied { reason: Option<String> },
}

/// Abstraction for obtaining explicit host user approval before mutating `~/.config`.
#[async_trait]
pub trait ApprovalGate: Send + Sync {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision>;
}

struct PendingEntry {
    request: ApprovalRequest,
    responder: oneshot::Sender<ApprovalDecision>,
}

/// Thread-safe queue of pending config approval requests resolvable via CLI or panel applet.
#[derive(Clone, Default)]
pub struct ApprovalQueue {
    inner: Arc<Mutex<HashMap<String, PendingEntry>>>,
}

impl ApprovalQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, req: ApprovalRequest) -> oneshot::Receiver<ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        let id = req.request_id.clone();
        self.inner
            .lock()
            .expect("approval queue lock poisoned")
            .insert(
                id,
                PendingEntry {
                    request: req,
                    responder: tx,
                },
            );
        rx
    }

    pub fn list(&self) -> Vec<ApprovalRequest> {
        let mut items: Vec<ApprovalRequest> = self
            .inner
            .lock()
            .expect("approval queue lock poisoned")
            .values()
            .map(|entry| entry.request.clone())
            .collect();
        items.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        items
    }

    pub fn decide(&self, request_id: &str, decision: ApprovalDecision) -> bool {
        let entry = self
            .inner
            .lock()
            .expect("approval queue lock poisoned")
            .remove(request_id);
        if let Some(pending) = entry {
            pending.responder.send(decision).is_ok()
        } else {
            false
        }
    }

    pub fn remove(&self, request_id: &str) {
        self.inner
            .lock()
            .expect("approval queue lock poisoned")
            .remove(request_id);
    }
}

/// Host-side approval gate using `zenity` when a graphical session is available,
/// with automatic fallback to the CLI-inspectable [`ApprovalQueue`].
pub struct HostDialogGate {
    queue: ApprovalQueue,
    zenity_path: Option<PathBuf>,
}

impl HostDialogGate {
    pub fn new(queue: ApprovalQueue) -> Self {
        let zenity_path = find_executable("zenity");
        Self { queue, zenity_path }
    }

    pub fn format_prompt(req: &ApprovalRequest) -> String {
        format!(
            "Chinstrap OS — Configuration Change Proposal\n\
             ============================================\n\
             Request ID:  {}\n\
             Instance ID: {}\n\
             Image:       {}\n\
             Target File: ~/.config/{}\n\
             Summary:     {}\n\
             \n\
             Unified Diff:\n\
             --------------------------------------------\n\
             {}\n",
            req.request_id,
            req.instance_id,
            req.image,
            req.target_file,
            req.summary,
            req.unified_diff
        )
    }

    fn has_display() -> bool {
        let wayland = std::env::var("WAYLAND_DISPLAY")
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        let x11 = std::env::var("DISPLAY")
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        wayland || x11
    }
}

#[async_trait]
impl ApprovalGate for HostDialogGate {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision> {
        let mut rx = self.queue.enqueue(req.clone());
        let prompt_text = Self::format_prompt(&req);

        if let Some(zenity) = &self.zenity_path {
            if Self::has_display() {
                match Command::new(zenity)
                    .args([
                        "--text-info",
                        "--title=Chinstrap OS: Approve Config Change",
                        "--ok-label=Approve & Apply",
                        "--cancel-label=Deny",
                        "--width=760",
                        "--height=540",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                {
                    Ok(mut child) => {
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(prompt_text.as_bytes()).await;
                            let _ = stdin.shutdown().await;
                        }

                        tokio::select! {
                            status_res = child.wait() => {
                                match status_res {
                                    Ok(status) if status.success() => {
                                        self.queue.remove(&req.request_id);
                                        return Ok(ApprovalDecision::Approved);
                                    }
                                    Ok(status) if status.code() == Some(1) => {
                                        self.queue.remove(&req.request_id);
                                        return Ok(ApprovalDecision::Denied {
                                            reason: Some("denied via host dialog".into()),
                                        });
                                    }
                                    Ok(status) => {
                                        warn!(
                                            request_id = %req.request_id,
                                            ?status,
                                            "zenity exited unexpectedly; falling back to CLI approval queue"
                                        );
                                    }
                                    Err(err) => {
                                        warn!(
                                            request_id = %req.request_id,
                                            error = %err,
                                            "failed waiting on zenity; falling back to CLI approval queue"
                                        );
                                    }
                                }
                            }
                            cli_res = &mut rx => {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                return Ok(cli_res.unwrap_or(ApprovalDecision::Denied {
                                    reason: Some("approval channel closed".into()),
                                }));
                            }
                        }
                    }
                    Err(err) => {
                        warn!(
                            request_id = %req.request_id,
                            error = %err,
                            "failed to spawn zenity; falling back to CLI approval queue"
                        );
                    }
                }
            }
        }

        info!(
            request_id = %req.request_id,
            instance_id = %req.instance_id,
            image = %req.image,
            target_file = %req.target_file,
            summary = %req.summary,
            "Pending config approval queued. Inspect/resolve with: \
             chinstrap-agentd approvals list | approve {0} | deny {0}",
            req.request_id
        );

        Ok(rx.await.unwrap_or(ApprovalDecision::Denied {
            reason: Some("approval channel closed".into()),
        }))
    }
}

/// Deterministic mock [`ApprovalGate`] for automated tests.
#[derive(Clone)]
pub struct MockApprovalGate {
    decision: ApprovalDecision,
    recorded: Arc<Mutex<Vec<ApprovalRequest>>>,
}

impl MockApprovalGate {
    pub fn approve_all() -> Self {
        Self {
            decision: ApprovalDecision::Approved,
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn deny_all(reason: impl Into<String>) -> Self {
        Self {
            decision: ApprovalDecision::Denied {
                reason: Some(reason.into()),
            },
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn recorded_requests(&self) -> Vec<ApprovalRequest> {
        self.recorded
            .lock()
            .expect("mock approval gate lock poisoned")
            .clone()
    }
}

#[async_trait]
impl ApprovalGate for MockApprovalGate {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision> {
        self.recorded
            .lock()
            .expect("mock approval gate lock poisoned")
            .push(req);
        Ok(self.decision.clone())
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(id: &str) -> ApprovalRequest {
        ApprovalRequest {
            request_id: id.into(),
            instance_id: "inst-abc".into(),
            image: "ghcr.io/chinstrap-os/agent:latest".into(),
            target_file: "cosmic/test.ron".into(),
            summary: "enable autotile".into(),
            unified_diff: "--- a/cosmic/test.ron\n+++ b/cosmic/test.ron\n@@ -1 +1 @@\n-(enabled: false)\n+(enabled: true)\n".into(),
        }
    }

    #[tokio::test]
    async fn queue_enqueues_lists_approves_and_denies() {
        let queue = ApprovalQueue::new();
        let rx_approve = queue.enqueue(sample_req("req-1"));
        let rx_deny = queue.enqueue(sample_req("req-2"));

        let pending = queue.list();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].request_id, "req-1");
        assert_eq!(pending[1].request_id, "req-2");

        assert!(queue.decide("req-1", ApprovalDecision::Approved));
        assert!(!queue.decide("req-1", ApprovalDecision::Approved));
        assert_eq!(rx_approve.await.unwrap(), ApprovalDecision::Approved);

        assert!(queue.decide(
            "req-2",
            ApprovalDecision::Denied {
                reason: Some("nope".into())
            }
        ));
        assert_eq!(
            rx_deny.await.unwrap(),
            ApprovalDecision::Denied {
                reason: Some("nope".into())
            }
        );
        assert!(queue.list().is_empty());
    }
}
