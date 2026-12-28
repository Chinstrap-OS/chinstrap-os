//! Git-backed snapshots of `~/.config` before approval-gated config proposals.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::process::Command;

/// Result of snapshotting the user's configuration directory in Git.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotResult {
    pub commit_sha: String,
    pub created_commit: bool,
}

/// Ensure `config_dir` is a Git repository and commit any pending changes.
pub async fn snapshot_config_dir(config_dir: &Path, reason: &str) -> Result<SnapshotResult> {
    tokio::fs::create_dir_all(config_dir)
        .await
        .with_context(|| format!("failed to ensure config dir {}", config_dir.display()))?;

    let git_dir = config_dir.join(".git");
    if !git_dir.exists() {
        run_git(config_dir, &["init"]).await?;
    }

    run_git(config_dir, &["add", "-A"]).await?;

    let status = run_git(config_dir, &["status", "--porcelain"]).await?;
    let created_commit = if !status.trim().is_empty() {
        let message = format!("chinstrap-agentd snapshot: {reason}");
        run_git(
            config_dir,
            &[
                "-c",
                "user.name=chinstrap-agentd",
                "-c",
                "user.email=agentd@chinstrap-os.local",
                "commit",
                "-m",
                &message,
            ],
        )
        .await?;
        true
    } else {
        false
    };

    let sha_output = run_git(config_dir, &["rev-parse", "HEAD"]).await;
    let commit_sha = match sha_output {
        Ok(sha) => sha.trim().to_string(),
        Err(_) => "EMPTY_REPO".to_string(),
    };

    Ok(SnapshotResult {
        commit_sha,
        created_commit,
    })
}

async fn run_git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .await
        .with_context(|| format!("failed to run git {:?}", args))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("git {:?} exited with {}: {stderr}", args, output.status);
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
