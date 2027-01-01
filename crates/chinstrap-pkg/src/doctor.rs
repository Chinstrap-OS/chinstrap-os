//! Non-destructive health checks for `chinstrap-pkg doctor`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Overall status of a single doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

/// One diagnostic check result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckItem {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Full `chinstrap-pkg doctor` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub usr_read_only: bool,
    pub checks: Vec<CheckItem>,
}

impl DoctorReport {
    /// Render a human-readable diagnostic summary.
    pub fn format_human(&self) -> String {
        let mut out = String::from("Chinstrap OS Package Manager Doctor\n");
        out.push_str("===================================\n");
        for item in &self.checks {
            let tag = match item.status {
                CheckStatus::Pass => "[PASS]",
                CheckStatus::Warn => "[WARN]",
                CheckStatus::Fail => "[FAIL]",
            };
            out.push_str(&format!("{tag} {:<20} {}\n", item.name, item.detail));
        }
        out
    }
}

/// Inspect `/proc/mounts` text to determine whether `/usr` is mounted read-only (`ro`).
pub fn is_usr_mounted_ro(proc_mounts: &str) -> bool {
    for line in proc_mounts.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 4 && fields[1] == "/usr" {
            return fields[3].split(',').any(|opt| opt == "ro");
        }
    }
    false
}

/// Run non-destructive checks across all package tiers without mutating the system.
pub fn run_doctor(home_dir: Option<&Path>) -> DoctorReport {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let usr_ro = is_usr_mounted_ro(&mounts);

    let mut checks = Vec::new();
    checks.push(CheckItem {
        name: "usr-immutability".into(),
        status: if usr_ro {
            CheckStatus::Pass
        } else {
            CheckStatus::Warn
        },
        detail: if usr_ro {
            "/usr is mounted read-only (immutable bootc/composefs boundary verified)".into()
        } else {
            "/usr is writable (expected on mutable dev hosts; bootc deployments mount /usr ro)"
                .into()
        },
    });

    checks.push(check_binary(
        "bootc",
        "OS image upgrades (`bootc upgrade` / `bootc switch`)",
    ));
    checks.push(check_flatpak());
    checks.push(check_mise(home_dir));
    checks.push(check_binary("distrobox", "Mutable container dev toolboxes"));
    checks.push(check_binary(
        "podman",
        "Rootless container & microVM runtime",
    ));
    checks.push(check_binary(
        "chinstrap-run",
        "Isolated crun-krun microVM toolboxes",
    ));

    DoctorReport {
        usr_read_only: usr_ro,
        checks,
    }
}

fn check_binary(name: &str, role: &str) -> CheckItem {
    match find_in_path(name) {
        Some(path) => CheckItem {
            name: name.to_string(),
            status: CheckStatus::Pass,
            detail: format!("found at {} ({role})", path.display()),
        },
        None => CheckItem {
            name: name.to_string(),
            status: CheckStatus::Warn,
            detail: format!("not found in PATH ({role})"),
        },
    }
}

fn check_flatpak() -> CheckItem {
    let Some(path) = find_in_path("flatpak") else {
        return CheckItem {
            name: "flatpak".into(),
            status: CheckStatus::Warn,
            detail: "flatpak not found in PATH (GUI app tier unavailable)".into(),
        };
    };

    let remotes = Command::new(&path)
        .args(["remotes", "--user", "--columns=name"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let has_flathub = remotes.lines().any(|l| l.trim() == "flathub");
    if has_flathub {
        CheckItem {
            name: "flatpak".into(),
            status: CheckStatus::Pass,
            detail: format!(
                "found at {} with user `flathub` remote configured",
                path.display()
            ),
        }
    } else {
        CheckItem {
            name: "flatpak".into(),
            status: CheckStatus::Pass,
            detail: format!(
                "found at {} (user `flathub` remote will be added automatically on first install)",
                path.display()
            ),
        }
    }
}

fn check_mise(home_dir: Option<&Path>) -> CheckItem {
    let local_bin = home_dir.map(|h| h.join(".local/bin/mise"));
    let found = local_bin
        .as_deref()
        .filter(|p| p.is_file())
        .map(Path::to_path_buf)
        .or_else(|| find_in_path("mise"));

    let path_var = std::env::var("PATH").unwrap_or_default();
    let has_shims = path_var.contains("mise/shims");

    match (found, has_shims) {
        (Some(bin), true) => CheckItem {
            name: "mise".into(),
            status: CheckStatus::Pass,
            detail: format!("found at {} with shims on PATH", bin.display()),
        },
        (Some(bin), false) => CheckItem {
            name: "mise".into(),
            status: CheckStatus::Warn,
            detail: format!(
                "found at {} but ~/.local/share/mise/shims is not in PATH (source /etc/profile.d/chinstrap-mise.sh)",
                bin.display()
            ),
        },
        (None, _) => CheckItem {
            name: "mise".into(),
            status: CheckStatus::Warn,
            detail: "mise not installed in ~/.local/bin/mise (install user-space via https://mise.jdx.dev without mutating /usr)".into(),
        },
    }
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_read_only_usr_mount() {
        let ro_mounts = "overlay / overlay rw,relatime 0 0\n\
                         composefs /usr overlay ro,relatime,lowerdir=/sysroot 0 0\n";
        assert!(is_usr_mounted_ro(ro_mounts));

        let rw_mounts = "/dev/nvme0n1p3 / btrfs rw,relatime 0 0\n\
                         /dev/nvme0n1p3 /usr btrfs rw,relatime 0 0\n";
        assert!(!is_usr_mounted_ro(rw_mounts));
    }

    #[test]
    fn doctor_serializes_clean_json_and_human_output() {
        let report = run_doctor(None);
        assert!(report.checks.iter().any(|c| c.name == "usr-immutability"));
        assert!(report.checks.iter().any(|c| c.name == "flatpak"));
        assert!(report.checks.iter().any(|c| c.name == "mise"));
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("usr-immutability"));
        let human = report.format_human();
        assert!(human.contains("Chinstrap OS Package Manager Doctor"));
    }
}
