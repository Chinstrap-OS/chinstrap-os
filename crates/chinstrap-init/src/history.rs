//! Bare Git repository initializer for `~/.local/share/chinstrap/config-history.git`.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Config subdirectories tracked by the baseline snapshot commit.
pub const TRACKED_CONFIG_SUBDIRS: [&str; 6] =
    ["cosmic", "niri", "sway", "waybar", "mako", "fuzzel"];

/// Summary returned after initializing the config history bare repo.
#[derive(Debug, Clone)]
pub struct HistoryInitResult {
    pub repo_path: PathBuf,
    pub tracked_dirs: Vec<String>,
    pub created_commit: bool,
    pub initialized_repo: bool,
    pub head_commit: String,
}

/// Initialize `<data_dir>/chinstrap/config-history.git` and create a clean baseline commit
/// of `<config_dir>/{cosmic,niri,sway}` (or an empty baseline commit if none exist yet).
pub fn init_config_history(config_dir: &Path, data_dir: &Path) -> Result<HistoryInitResult> {
    let repo_path = data_dir.join("chinstrap").join("config-history.git");
    let parent = repo_path
        .parent()
        .context("config-history.git path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create {}", parent.display()))?;
    std::fs::create_dir_all(config_dir)
        .with_context(|| format!("failed to create {}", config_dir.display()))?;

    let initialized_repo = if !repo_path.join("HEAD").exists() {
        run_git(
            None,
            &[
                "init",
                "--bare",
                repo_path
                    .to_str()
                    .context("non-UTF-8 config-history.git path")?,
            ],
        )?;
        true
    } else {
        false
    };

    run_git(
        Some((&repo_path, config_dir)),
        &["config", "status.showUntrackedFiles", "no"],
    )?;

    let mut tracked_dirs = Vec::new();
    for subdir in TRACKED_CONFIG_SUBDIRS {
        let candidate = config_dir.join(subdir);
        if candidate.exists() {
            run_git(Some((&repo_path, config_dir)), &["add", "--", subdir])?;
            tracked_dirs.push(subdir.to_string());
        }
    }

    let has_staged = !run_git(
        Some((&repo_path, config_dir)),
        &["diff", "--cached", "--name-only"],
    )?
    .trim()
    .is_empty();

    let has_head = git_has_head(&repo_path);

    let created_commit = if has_staged {
        run_git(
            Some((&repo_path, config_dir)),
            &[
                "-c",
                "user.name=chinstrap-init",
                "-c",
                "user.email=init@chinstrap-os.local",
                "commit",
                "-m",
                "chinstrap-init: baseline desktop config snapshot",
            ],
        )?;
        true
    } else if !has_head {
        run_git(
            Some((&repo_path, config_dir)),
            &[
                "-c",
                "user.name=chinstrap-init",
                "-c",
                "user.email=init@chinstrap-os.local",
                "commit",
                "--allow-empty",
                "-m",
                "chinstrap-init: initial empty baseline snapshot",
            ],
        )?;
        true
    } else {
        false
    };

    let head_commit = run_git(Some((&repo_path, config_dir)), &["rev-parse", "HEAD"])?
        .trim()
        .to_string();

    Ok(HistoryInitResult {
        repo_path,
        tracked_dirs,
        created_commit,
        initialized_repo,
        head_commit,
    })
}

fn git_has_head(repo_path: &Path) -> bool {
    Command::new("git")
        .arg("--git-dir")
        .arg(repo_path)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn run_git(dirs: Option<(&Path, &Path)>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    if let Some((git_dir, work_tree)) = dirs {
        cmd.arg("--git-dir")
            .arg(git_dir)
            .arg("--work-tree")
            .arg(work_tree);
    }
    cmd.args(args);

    let output = cmd
        .output()
        .with_context(|| format!("failed to run git {:?}", args))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("git {:?} exited with {}: {stderr}", args, output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_bare_repo_tracks_only_desktop_dirs_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".config");
        let data_dir = dir.path().join(".local/share");

        std::fs::create_dir_all(config_dir.join("cosmic")).unwrap();
        std::fs::write(config_dir.join("cosmic/theme.ron"), "(dark: true)\n").unwrap();
        std::fs::create_dir_all(config_dir.join("niri")).unwrap();
        std::fs::write(config_dir.join("niri/config.kdl"), "input {}\n").unwrap();
        std::fs::write(config_dir.join("secret.txt"), "do not track\n").unwrap();

        let first = init_config_history(&config_dir, &data_dir).unwrap();
        assert!(first.initialized_repo);
        assert!(first.created_commit);
        assert_eq!(first.tracked_dirs, vec!["cosmic", "niri"]);
        assert_eq!(
            first.repo_path,
            data_dir.join("chinstrap/config-history.git")
        );

        let files = run_git(
            Some((&first.repo_path, &config_dir)),
            &["ls-tree", "-r", "--name-only", "HEAD"],
        )
        .unwrap();
        assert!(files.contains("cosmic/theme.ron"));
        assert!(files.contains("niri/config.kdl"));
        assert!(!files.contains("secret.txt"));

        let second = init_config_history(&config_dir, &data_dir).unwrap();
        assert!(!second.initialized_repo);
        assert!(!second.created_commit);
        assert_eq!(first.head_commit, second.head_commit);
    }

    #[test]
    fn creates_empty_baseline_when_no_desktop_configs_exist() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".config");
        let data_dir = dir.path().join(".local/share");

        let res = init_config_history(&config_dir, &data_dir).unwrap();
        assert!(res.initialized_repo);
        assert!(res.created_commit);
        assert!(res.tracked_dirs.is_empty());
        assert!(!res.head_commit.is_empty());
    }
}
