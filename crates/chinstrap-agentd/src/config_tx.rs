//! Transactional `~/.config` updates with strict path confinement, pre-flight
//! staging/validation, host-owned approval, bare Git snapshots, and rollback.

use crate::approval::{ApprovalDecision, ApprovalGate, ApprovalRequest};
use crate::backend::DesktopBackend;
use crate::registry::SandboxContext;
use crate::theme::{plan_polarity_updates, ThemePolarity, ThemeSwitchResult};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::info;
use uuid::Uuid;

/// Configuration subtrees managed under `$XDG_CONFIG_HOME` / `~/.config`.
pub const MANAGED_SUBDIRS: &[&str] = &["cosmic", "niri", "sway"];

/// Extended config subtrees snapshotted into bare Git history and theme polarity switches.
/// Path confinement for `desktop_propose_config_diff` stays strictly restricted to [`MANAGED_SUBDIRS`].
pub const MANAGED_SNAPSHOT_SUBDIRS: &[&str] =
    &["cosmic", "niri", "sway", "waybar", "mako", "fuzzel"];

/// Typed error separating tool-level rejections from internal daemon failures.
#[derive(Debug)]
pub enum ConfigTxError {
    PathViolation(String),
    DiffError(String),
    ValidationFailed(String),
    ApprovalDenied(Option<String>),
    Internal(anyhow::Error),
}

impl std::fmt::Display for ConfigTxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PathViolation(msg) => write!(f, "path violation: {msg}"),
            Self::DiffError(msg) => write!(f, "failed to apply unified diff: {msg}"),
            Self::ValidationFailed(msg) => write!(f, "config validation failed: {msg}"),
            Self::ApprovalDenied(Some(reason)) => {
                write!(f, "configuration change denied by host: {reason}")
            }
            Self::ApprovalDenied(None) => write!(f, "configuration change denied by host"),
            Self::Internal(err) => write!(f, "internal config transaction error: {err}"),
        }
    }
}

impl std::error::Error for ConfigTxError {}

impl From<anyhow::Error> for ConfigTxError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

/// Validated, confined path under `~/.config/<backend>/`.
#[derive(Debug, Clone)]
pub struct ConfinedPath {
    pub relative_path: PathBuf,
    pub target_path: PathBuf,
    pub allowed_root: PathBuf,
}

/// Result returned when an approved config proposal is committed and reloaded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyResult {
    pub request_id: String,
    pub status: String,
    pub target_file: String,
    pub pre_commit: Option<String>,
    pub commit_sha: String,
    pub reloaded: bool,
}

/// Result returned by [`ConfigTxManager::rollback`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackResult {
    pub target_commit: String,
    pub new_head: String,
    pub steps: usize,
}

/// Validate that `target_file` is strictly confined to `<config_dir>/<backend_name>/`.
///
/// Rejects absolute paths, `..` traversal, wrong backend prefixes, symlinks
/// resolving outside `<config_dir>/<backend_name>/`, dangling symlinks, and
/// targets that point to directories.
pub fn confine_config_path(
    config_dir: &Path,
    backend_name: &str,
    target_file: &str,
) -> Result<ConfinedPath, ConfigTxError> {
    if !MANAGED_SUBDIRS.contains(&backend_name) {
        return Err(ConfigTxError::PathViolation(format!(
            "unsupported backend config namespace '{backend_name}'"
        )));
    }
    if target_file.trim().is_empty() {
        return Err(ConfigTxError::PathViolation(
            "target_file must not be empty".into(),
        ));
    }
    if target_file.contains('\0') {
        return Err(ConfigTxError::PathViolation(
            "target_file must not contain NUL bytes".into(),
        ));
    }

    let rel = Path::new(target_file);
    if rel.is_absolute() {
        return Err(ConfigTxError::PathViolation(format!(
            "target_file '{target_file}' must be relative to ~/.config"
        )));
    }

    let mut segments = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(seg) => segments.push(seg.to_os_string()),
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(ConfigTxError::PathViolation(format!(
                    "target_file '{target_file}' must not contain '..' traversal"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ConfigTxError::PathViolation(format!(
                    "target_file '{target_file}' must be relative to ~/.config"
                )));
            }
        }
    }

    if segments.len() < 2 {
        return Err(ConfigTxError::PathViolation(format!(
            "target_file '{target_file}' must name a file inside '{backend_name}/'"
        )));
    }

    let first = segments[0].to_string_lossy();
    if first != backend_name {
        return Err(ConfigTxError::PathViolation(format!(
            "target_file '{target_file}' must start with active backend prefix '{backend_name}/'"
        )));
    }

    std::fs::create_dir_all(config_dir).map_err(|err| {
        ConfigTxError::Internal(anyhow::anyhow!(
            "failed to ensure config dir {}: {err}",
            config_dir.display()
        ))
    })?;
    let canonical_config_dir = config_dir.canonicalize().map_err(|err| {
        ConfigTxError::Internal(anyhow::anyhow!(
            "failed to canonicalize config dir {}: {err}",
            config_dir.display()
        ))
    })?;

    let allowed_root = canonical_config_dir.join(backend_name);
    let canonical_allowed_root = match std::fs::symlink_metadata(&allowed_root) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let resolved = allowed_root.canonicalize().map_err(|_| {
                ConfigTxError::PathViolation(format!(
                    "backend directory '{}' is a dangling symlink",
                    allowed_root.display()
                ))
            })?;
            if !resolved.starts_with(&canonical_config_dir) {
                return Err(ConfigTxError::PathViolation(format!(
                    "backend directory '{backend_name}/' resolves outside ~/.config"
                )));
            }
            resolved
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(ConfigTxError::PathViolation(format!(
                "backend path '{backend_name}' exists and is not a directory"
            )));
        }
        Ok(_) => allowed_root.clone(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => allowed_root.clone(),
        Err(err) => {
            return Err(ConfigTxError::Internal(anyhow::anyhow!(
                "failed to stat {}: {err}",
                allowed_root.display()
            )));
        }
    };

    let mut current = canonical_config_dir.clone();
    current.push(&segments[0]);

    for (idx, seg) in segments[1..].iter().enumerate() {
        let is_last = idx + 1 == segments.len() - 1;
        current.push(seg);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = current.canonicalize().map_err(|_| {
                        ConfigTxError::PathViolation(format!(
                            "symlink '{}' does not exist or escapes '{backend_name}/'",
                            current.display()
                        ))
                    })?;
                    if !resolved.starts_with(&canonical_allowed_root) {
                        return Err(ConfigTxError::PathViolation(format!(
                            "symlink in '{target_file}' resolves outside '{backend_name}/'"
                        )));
                    }
                    if is_last && resolved.is_dir() {
                        return Err(ConfigTxError::PathViolation(format!(
                            "target_file '{target_file}' points to a directory"
                        )));
                    }
                } else if is_last && meta.is_dir() {
                    return Err(ConfigTxError::PathViolation(format!(
                        "target_file '{target_file}' points to a directory"
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Remaining path components do not exist yet. All existing ancestors
                // are verified to stay within canonical_allowed_root and '..' was rejected.
                break;
            }
            Err(err) => {
                return Err(ConfigTxError::Internal(anyhow::anyhow!(
                    "failed to stat {}: {err}",
                    current.display()
                )));
            }
        }
    }

    let relative_path: PathBuf = segments.iter().collect();
    let target_path = canonical_config_dir.join(&relative_path);

    Ok(ConfinedPath {
        relative_path,
        target_path,
        allowed_root: canonical_allowed_root,
    })
}

/// Manages transactional config edits and the separate bare Git history repository.
pub struct ConfigTxManager {
    config_dir: PathBuf,
    history_git_dir: PathBuf,
    tx_lock: Mutex<()>,
}

impl ConfigTxManager {
    pub fn new(config_dir: PathBuf, history_git_dir: PathBuf) -> Self {
        Self {
            config_dir,
            history_git_dir,
            tx_lock: Mutex::new(()),
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn history_git_dir(&self) -> &Path {
        &self.history_git_dir
    }

    /// Execute the full validation -> approval -> snapshot -> atomic apply -> commit -> reload pipeline.
    pub async fn propose_and_apply(
        &self,
        backend: &dyn DesktopBackend,
        approval_gate: &dyn ApprovalGate,
        sandbox: &SandboxContext,
        target_file: &str,
        unified_diff: &str,
        summary: &str,
    ) -> Result<ApplyResult, ConfigTxError> {
        // 1. Strict path confinement against active backend prefix.
        let confined = confine_config_path(&self.config_dir, backend.name(), target_file)?;
        let normalized_rel = confined.relative_path.to_string_lossy().to_string();

        // 2. Read live file (if missing, patch against empty string) and apply diff to staged temp file.
        let existing = match tokio::fs::read_to_string(&confined.target_path).await {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(ConfigTxError::Internal(anyhow::anyhow!(
                    "failed to read {}: {err}",
                    confined.target_path.display()
                )));
            }
        };

        let patch = diffy::Patch::from_str(unified_diff)
            .map_err(|err| ConfigTxError::DiffError(err.to_string()))?;
        let patched = diffy::apply(&existing, &patch)
            .map_err(|err| ConfigTxError::DiffError(err.to_string()))?;

        let suffix = match backend.name() {
            "cosmic" => ".ron",
            "niri" => ".kdl",
            "sway" => ".conf",
            _ => ".cfg",
        };
        let mut staged = tempfile::Builder::new()
            .prefix("chinstrap-stage-")
            .suffix(suffix)
            .tempfile()
            .map_err(|err| {
                ConfigTxError::Internal(anyhow::anyhow!("failed to create staging file: {err}"))
            })?;
        staged
            .write_all(patched.as_bytes())
            .and_then(|()| staged.flush())
            .map_err(|err| {
                ConfigTxError::Internal(anyhow::anyhow!("failed to write staging file: {err}"))
            })?;

        // 3. Validate staged file with backend parser before prompting user.
        let validation = backend.validate_config(staged.path()).await?;
        if !validation.valid {
            return Err(ConfigTxError::ValidationFailed(
                validation.diagnostics.join("\n"),
            ));
        }

        // 4. Host-owned approval gate.
        let request_id = Uuid::new_v4().to_string();
        let approval_req = ApprovalRequest {
            request_id: request_id.clone(),
            instance_id: sandbox.instance_id.clone(),
            image: sandbox.image.clone(),
            target_file: normalized_rel.clone(),
            summary: summary.to_string(),
            unified_diff: unified_diff.to_string(),
        };

        match approval_gate.request_approval(approval_req).await? {
            ApprovalDecision::Approved => {}
            ApprovalDecision::Denied { reason } => {
                return Err(ConfigTxError::ApprovalDenied(reason));
            }
        }

        // 5. Serialize Git snapshot, atomic replace, commit, and reload.
        let _guard = self.tx_lock.lock().await;
        // Re-verify confinement inside the lock to narrow any TOCTOU window.
        let confined = confine_config_path(&self.config_dir, backend.name(), target_file)?;

        self.ensure_repo_initialized().await?;
        self.stage_managed_subtrees().await?;

        let pre_commit = if self.is_managed_tree_dirty().await? {
            let msg = format!("chinstrap-agentd: pre-apply snapshot before {normalized_rel}");
            self.run_git_history(&["commit", "-m", &msg]).await?;
            self.rev_parse_head().await?
        } else {
            self.rev_parse_head().await?
        };

        // Atomically replace the target file in place.
        atomic_write_file(&confined.target_path, patched.as_bytes()).await?;

        self.stage_managed_subtrees().await?;
        let commit_sha = if self.is_managed_tree_dirty().await? {
            let commit_msg = format!(
                "chinstrap-agentd({}): {summary}\n\nTarget: {normalized_rel}\nInstance: {}\nImage: {}",
                sandbox.instance_id, sandbox.instance_id, sandbox.image
            );
            self.run_git_history(&["commit", "-m", &commit_msg]).await?;
            self.rev_parse_head()
                .await?
                .unwrap_or_else(|| "UNKNOWN".into())
        } else {
            pre_commit.clone().unwrap_or_else(|| "EMPTY_REPO".into())
        };

        info!(
            request_id = %request_id,
            instance_id = %sandbox.instance_id,
            target = %normalized_rel,
            commit = %commit_sha,
            "approved config change applied and committed"
        );

        backend.reload().await?;

        Ok(ApplyResult {
            request_id,
            status: "applied".into(),
            target_file: normalized_rel,
            pre_commit,
            commit_sha,
            reloaded: true,
        })
    }

    /// Restore managed config subtrees (`cosmic/`, `niri/`, `sway/`) from `HEAD~{steps}`
    /// and trigger `backend.reload()`.
    pub async fn rollback(
        &self,
        backend: &dyn DesktopBackend,
        steps: usize,
    ) -> Result<RollbackResult> {
        if steps == 0 {
            bail!("rollback --steps must be at least 1");
        }

        let _guard = self.tx_lock.lock().await;
        if !self.history_git_dir.exists() {
            bail!(
                "no config history repository found at {}",
                self.history_git_dir.display()
            );
        }

        let rev_spec = format!("HEAD~{steps}");
        let target_commit = self
            .run_git_history(&["rev-parse", "--verify", &rev_spec])
            .await
            .with_context(|| format!("cannot resolve rollback target {rev_spec}"))?
            .trim()
            .to_string();

        // Remove files added in managed subtrees between target_commit and HEAD.
        let added_files = self
            .run_git_history(&[
                "diff",
                "--name-only",
                "--diff-filter=A",
                &target_commit,
                "HEAD",
                "--",
                "cosmic",
                "niri",
                "sway",
                "waybar",
                "mako",
                "fuzzel",
            ])
            .await?;
        for rel in added_files.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let full = self.config_dir.join(rel);
            if full.exists() || std::fs::symlink_metadata(&full).is_ok() {
                let _ = tokio::fs::remove_file(&full).await;
            }
        }

        for sub in MANAGED_SNAPSHOT_SUBDIRS {
            let present = self
                .run_git_history(&["ls-tree", "--name-only", &target_commit, "--", sub])
                .await?;
            if !present.trim().is_empty() {
                self.run_git_history(&["checkout", &target_commit, "--", sub])
                    .await?;
            }
        }

        self.stage_managed_subtrees().await?;
        let new_head = if self.is_managed_tree_dirty().await? {
            let short = &target_commit[..target_commit.len().min(12)];
            let msg = format!("chinstrap-agentd: rollback {steps} step(s) to {short}");
            self.run_git_history(&["commit", "-m", &msg]).await?;
            self.rev_parse_head()
                .await?
                .unwrap_or_else(|| target_commit.clone())
        } else {
            self.rev_parse_head()
                .await?
                .unwrap_or_else(|| target_commit.clone())
        };

        backend.reload().await?;

        Ok(RollbackResult {
            target_commit,
            new_head,
            steps,
        })
    }

    /// Atomically switch unified desktop light/dark theme polarity across COSMIC, Niri, Sway,
    /// Waybar, Mako, and Fuzzel with Git snapshots and compositor reload.
    pub async fn set_theme_polarity(
        &self,
        backend: &dyn DesktopBackend,
        polarity: ThemePolarity,
    ) -> Result<ThemeSwitchResult> {
        let updates = plan_polarity_updates(&self.config_dir, polarity)?;

        let _guard = self.tx_lock.lock().await;
        self.ensure_repo_initialized().await?;
        self.stage_managed_subtrees().await?;

        let pre_commit = if self.is_managed_tree_dirty().await? {
            let msg = format!(
                "chinstrap-agentd: pre-theme snapshot before {}",
                polarity.as_str()
            );
            self.run_git_history(&["commit", "-m", &msg]).await?;
            self.rev_parse_head().await?
        } else {
            self.rev_parse_head().await?
        };

        let mut updated_files = Vec::new();
        for (rel, content) in updates {
            let full_path = self.config_dir.join(&rel);
            atomic_write_file(&full_path, content.as_bytes()).await?;
            updated_files.push(rel);
        }

        self.stage_managed_subtrees().await?;
        let commit_sha = if self.is_managed_tree_dirty().await? {
            let msg = format!(
                "chinstrap-agentd: switch desktop theme polarity to {}",
                polarity.as_str()
            );
            self.run_git_history(&["commit", "-m", &msg]).await?;
            self.rev_parse_head()
                .await?
                .unwrap_or_else(|| "UNKNOWN".into())
        } else {
            pre_commit.clone().unwrap_or_else(|| "EMPTY_REPO".into())
        };

        backend.reload().await?;

        Ok(ThemeSwitchResult {
            polarity,
            updated_files,
            pre_commit,
            commit_sha,
            reloaded: true,
        })
    }

    async fn ensure_repo_initialized(&self) -> Result<()> {
        if !self.history_git_dir.exists() {
            if let Some(parent) = self.history_git_dir.parent() {
                tokio::fs::create_dir_all(parent).await.with_context(|| {
                    format!("failed to create history parent dir {}", parent.display())
                })?;
            }
            let output = Command::new("git")
                .args(["init", "--bare"])
                .arg(&self.history_git_dir)
                .output()
                .await
                .with_context(|| {
                    format!(
                        "failed to initialize bare git repo {}",
                        self.history_git_dir.display()
                    )
                })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!("git init --bare failed: {}", stderr.trim());
            }
            self.run_git_history(&["config", "status.showUntrackedFiles", "no"])
                .await?;
        }
        Ok(())
    }

    async fn stage_managed_subtrees(&self) -> Result<()> {
        for sub in MANAGED_SNAPSHOT_SUBDIRS {
            let tracked = self
                .run_git_history(&["ls-files", "--", sub])
                .await
                .unwrap_or_default();
            if self.config_dir.join(sub).exists() || !tracked.trim().is_empty() {
                self.run_git_history(&["add", "-A", "--", sub]).await?;
            }
        }
        Ok(())
    }

    async fn is_managed_tree_dirty(&self) -> Result<bool> {
        let status = self
            .run_git_history(&[
                "status",
                "--porcelain",
                "--",
                "cosmic",
                "niri",
                "sway",
                "waybar",
                "mako",
                "fuzzel",
            ])
            .await?;
        Ok(!status.trim().is_empty())
    }

    async fn rev_parse_head(&self) -> Result<Option<String>> {
        let output = self
            .git_command(&["rev-parse", "--verify", "HEAD"])
            .output()
            .await?;
        if output.status.success() {
            Ok(Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            ))
        } else {
            Ok(None)
        }
    }

    fn git_command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg(format!("--git-dir={}", self.history_git_dir.display()))
            .arg(format!("--work-tree={}", self.config_dir.display()))
            .args([
                "-c",
                "user.name=chinstrap-agentd",
                "-c",
                "user.email=agentd@chinstrap-os.local",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args);
        cmd
    }

    async fn run_git_history(&self, args: &[&str]) -> Result<String> {
        let output = self
            .git_command(args)
            .output()
            .await
            .with_context(|| format!("failed to run git {:?}", args))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            bail!("git {:?} exited with {}: {detail}", args, output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

async fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target
        .parent()
        .context("target config path has no parent directory")?;
    tokio::fs::create_dir_all(parent)
        .await
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let existing_perms = std::fs::metadata(target).ok().map(|m| m.permissions());

    let parent_buf = parent.to_path_buf();
    let target_buf = target.to_path_buf();
    let data = bytes.to_vec();

    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(&parent_buf)
            .with_context(|| format!("failed to create temp file in {}", parent_buf.display()))?;
        tmp.write_all(&data)?;
        tmp.as_file().sync_all()?;
        if let Some(perms) = existing_perms {
            std::fs::set_permissions(tmp.path(), perms)?;
        }
        tmp.persist(&target_buf).map_err(|err| {
            anyhow::anyhow!(
                "failed to atomically rename temp file to {}: {}",
                target_buf.display(),
                err.error
            )
        })?;
        Ok(())
    })
    .await
    .context("atomic write task panicked")??;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::MockApprovalGate;
    use crate::backend::{CosmicBackend, TilingMode, ValidationResult, WindowInfo};
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct CountingCosmicBackend {
        reloads: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl DesktopBackend for CountingCosmicBackend {
        fn name(&self) -> &'static str {
            "cosmic"
        }
        async fn list_windows(&self) -> Result<Vec<WindowInfo>> {
            Ok(Vec::new())
        }
        async fn set_tiling_mode(&self, _mode: TilingMode) -> Result<()> {
            Ok(())
        }
        async fn validate_config(&self, staged_path: &Path) -> Result<ValidationResult> {
            CosmicBackend.validate_config(staged_path).await
        }
        async fn reload(&self) -> Result<()> {
            self.reloads.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn set_sandbox_border(&self, _window_id: &str, _color: &str) -> Result<()> {
            Ok(())
        }
    }

    fn test_sandbox() -> SandboxContext {
        SandboxContext {
            instance_id: "inst-test-001".into(),
            kind: crate::registry::SandboxKind::Agent,
            app_id: None,
            workspace: Some("/workspace".into()),
            image: "ghcr.io/chinstrap-os/agent:latest".into(),
            started_at: 0,
            container_name: None,
            pid: None,
            egress_profile: None,
            blocked_egress_count: 0,
        }
    }

    #[test]
    fn confines_paths_and_rejects_traversal_and_symlink_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(cfg.join("cosmic/sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret.ron");
        std::fs::write(&secret, "(secret: true)\n").unwrap();

        // Valid relative path.
        assert!(confine_config_path(&cfg, "cosmic", "cosmic/sub/ok.ron").is_ok());

        // Traversal & absolute & wrong backend prefix.
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "cosmic/../escape.ron"),
            Err(ConfigTxError::PathViolation(_))
        ));
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "/etc/passwd"),
            Err(ConfigTxError::PathViolation(_))
        ));
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "niri/config.kdl"),
            Err(ConfigTxError::PathViolation(_))
        ));
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "cosmic"),
            Err(ConfigTxError::PathViolation(_))
        ));

        // File symlink escape.
        let file_link = cfg.join("cosmic/evil.ron");
        std::os::unix::fs::symlink(&secret, &file_link).unwrap();
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "cosmic/evil.ron"),
            Err(ConfigTxError::PathViolation(_))
        ));

        // Directory symlink escape.
        let dir_link = cfg.join("cosmic/escape_dir");
        std::os::unix::fs::symlink(&outside, &dir_link).unwrap();
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "cosmic/escape_dir/new.ron"),
            Err(ConfigTxError::PathViolation(_))
        ));

        // Dangling symlink.
        let dangling = cfg.join("cosmic/dangling.ron");
        std::os::unix::fs::symlink(outside.join("missing.ron"), &dangling).unwrap();
        assert!(matches!(
            confine_config_path(&cfg, "cosmic", "cosmic/dangling.ron"),
            Err(ConfigTxError::PathViolation(_))
        ));
    }

    #[tokio::test]
    async fn validation_failure_skips_approval_and_leaves_live_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        let git = dir.path().join("history.git");
        let target = cfg.join("cosmic/com.system76.CosmicComp/v1/autotile");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "(enabled: false)\n").unwrap();

        let tx = ConfigTxManager::new(cfg, git);
        let gate = MockApprovalGate::approve_all();
        let reloads = Arc::new(AtomicUsize::new(0));
        let backend = CountingCosmicBackend {
            reloads: Arc::clone(&reloads),
        };

        let bad_diff = "\
--- a/cosmic/com.system76.CosmicComp/v1/autotile
+++ b/cosmic/com.system76.CosmicComp/v1/autotile
@@ -1 +1 @@
-(enabled: false)
+(enabled: [broken
";
        let res = tx
            .propose_and_apply(
                &backend,
                &gate,
                &test_sandbox(),
                "cosmic/com.system76.CosmicComp/v1/autotile",
                bad_diff,
                "broken edit",
            )
            .await;

        assert!(matches!(res, Err(ConfigTxError::ValidationFailed(_))));
        assert!(
            gate.recorded_requests().is_empty(),
            "approval gate must not be prompted when validation fails"
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "(enabled: false)\n"
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn denied_approval_leaves_live_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        let git = dir.path().join("history.git");
        let target = cfg.join("cosmic/autotile.ron");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "(enabled: false)\n").unwrap();

        let tx = ConfigTxManager::new(cfg, git);
        let gate = MockApprovalGate::deny_all("user declined");
        let reloads = Arc::new(AtomicUsize::new(0));
        let backend = CountingCosmicBackend {
            reloads: Arc::clone(&reloads),
        };

        let diff = "\
--- a/cosmic/autotile.ron
+++ b/cosmic/autotile.ron
@@ -1 +1 @@
-(enabled: false)
+(enabled: true)
";
        let res = tx
            .propose_and_apply(
                &backend,
                &gate,
                &test_sandbox(),
                "cosmic/autotile.ron",
                diff,
                "enable autotile",
            )
            .await;

        assert!(matches!(res, Err(ConfigTxError::ApprovalDenied(_))));
        assert_eq!(gate.recorded_requests().len(), 1);
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "(enabled: false)\n"
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn approve_apply_commit_and_rollback_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        let git = dir.path().join("history.git");
        let target = cfg.join("cosmic/autotile.ron");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "(enabled: false)\n").unwrap();
        // Ensure unrelated ~/.config file is untouched and untracked.
        let unrelated = cfg.join("unrelated.txt");
        std::fs::write(&unrelated, "leave me alone\n").unwrap();

        let tx = ConfigTxManager::new(cfg.clone(), git.clone());
        let gate = MockApprovalGate::approve_all();
        let reloads = Arc::new(AtomicUsize::new(0));
        let backend = CountingCosmicBackend {
            reloads: Arc::clone(&reloads),
        };

        let diff = "\
--- a/cosmic/autotile.ron
+++ b/cosmic/autotile.ron
@@ -1 +1 @@
-(enabled: false)
+(enabled: true)
";
        let applied = tx
            .propose_and_apply(
                &backend,
                &gate,
                &test_sandbox(),
                "cosmic/autotile.ron",
                diff,
                "Enable opt-in auto-tiling",
            )
            .await
            .expect("approved valid diff should apply");

        assert_eq!(applied.status, "applied");
        assert!(applied.reloaded);
        assert!(applied.pre_commit.is_some());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "(enabled: true)\n"
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 1);
        assert!(!cfg.join(".git").exists(), "must use separate bare git dir");
        assert!(git.exists());

        // Check commit message includes instance_id and summary.
        let log_out = std::process::Command::new("git")
            .arg(format!("--git-dir={}", git.display()))
            .args(["log", "-1", "--pretty=%B"])
            .output()
            .unwrap();
        let msg = String::from_utf8_lossy(&log_out.stdout);
        assert!(
            msg.contains("inst-test-001"),
            "missing instance_id in: {msg}"
        );
        assert!(
            msg.contains("Enable opt-in auto-tiling"),
            "missing summary in: {msg}"
        );

        // Rollback 1 step restores original content and triggers reload.
        let rolled = tx
            .rollback(&backend, 1)
            .await
            .expect("rollback should succeed");
        assert_eq!(rolled.steps, 1);
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "(enabled: false)\n"
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 2);
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "leave me alone\n"
        );
    }

    #[test]
    fn default_niri_skel_config_is_valid_kdl() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let kdl_path = manifest_dir.join("../../system_files/etc/skel/.config/niri/config.kdl");
        let content = std::fs::read_to_string(&kdl_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", kdl_path.display()));
        content
            .parse::<kdl::KdlDocument>()
            .unwrap_or_else(|e| panic!("invalid KDL in {}: {e}", kdl_path.display()));
    }
}
