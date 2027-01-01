//! Declarative package manifest (`packages.toml`) and pinned lockfile (`packages.lock.toml`).

use crate::cli::{FlatpakPreset, FlatpakScope, ToolboxEngine};
use crate::routing::{
    plan_flatpak_install, plan_mise_install, CommandPlan, CommandSpec, DEFAULT_TOOLBOX_IMAGE,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Declarative Chinstrap OS package manifest (`~/.config/chinstrap/packages.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    #[serde(default)]
    pub os: OsSection,
    #[serde(default)]
    pub flatpaks: Vec<FlatpakEntry>,
    #[serde(default)]
    pub mise: MiseSection,
    #[serde(default)]
    pub toolboxes: Vec<ToolboxEntry>,
}

/// Base `bootc` OS image metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub booted_digest: Option<String>,
}

/// Declarative Flatpak desktop GUI app entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlatpakEntry {
    pub app_id: String,
    #[serde(default = "default_flathub")]
    pub remote: String,
    #[serde(default = "default_user_scope")]
    pub scope: FlatpakScope,
    #[serde(default = "default_standard_preset")]
    pub preset: FlatpakPreset,
}

/// Declarative `mise` global runtime & CLI tool entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiseSection {
    #[serde(default)]
    pub tools: BTreeMap<String, String>,
}

/// Declarative Distrobox or `crun-krun` microVM developer toolbox entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolboxEntry {
    pub name: String,
    #[serde(default = "default_distrobox_engine")]
    pub engine: ToolboxEngine,
    #[serde(default = "default_toolbox_image")]
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// Reproducible lockfile (`~/.config/chinstrap/packages.lock.toml`) recording exact digests/versions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageLockfile {
    pub schema_version: u32,
    #[serde(default)]
    pub os: OsSection,
    #[serde(default)]
    pub flatpaks: Vec<LockedFlatpak>,
    #[serde(default)]
    pub mise_tools: BTreeMap<String, String>,
    #[serde(default)]
    pub toolboxes: Vec<ToolboxEntry>,
}

/// Locked Flatpak application entry including its OSTree commit hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedFlatpak {
    pub app_id: String,
    pub remote: String,
    pub scope: FlatpakScope,
    pub preset: FlatpakPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

fn default_flathub() -> String {
    "flathub".to_string()
}

fn default_user_scope() -> FlatpakScope {
    FlatpakScope::User
}

fn default_standard_preset() -> FlatpakPreset {
    FlatpakPreset::Standard
}

fn default_distrobox_engine() -> ToolboxEngine {
    ToolboxEngine::Distrobox
}

fn default_toolbox_image() -> String {
    DEFAULT_TOOLBOX_IMAGE.to_string()
}

/// Abstraction for probing installed system state (mockable in tests).
pub trait StateInspector {
    fn list_flatpaks(&self) -> Vec<LockedFlatpak>;
    fn list_mise_tools(&self) -> BTreeMap<String, String>;
    fn list_distroboxes(&self) -> Vec<ToolboxEntry>;
    fn bootc_os_info(&self) -> OsSection;
}

/// Live host state inspector reading Flatpak, `mise`, Distrobox, and `bootc` without mutating `/usr`.
#[derive(Debug, Default)]
pub struct LiveStateInspector {
    pub home_dir: Option<PathBuf>,
}

impl StateInspector for LiveStateInspector {
    fn list_flatpaks(&self) -> Vec<LockedFlatpak> {
        let Ok(out) = Command::new("flatpak")
            .args([
                "list",
                "--user",
                "--app",
                "--columns=application,origin,commit",
            ])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        parse_flatpak_list(&String::from_utf8_lossy(&out.stdout))
    }

    fn list_mise_tools(&self) -> BTreeMap<String, String> {
        let mise_bin = crate::routing::resolve_mise_program(self.home_dir.as_deref());
        let Ok(out) = Command::new(mise_bin)
            .args(["ls", "--global", "--json"])
            .output()
        else {
            return BTreeMap::new();
        };
        if !out.status.success() {
            return BTreeMap::new();
        }
        parse_mise_ls_json(&String::from_utf8_lossy(&out.stdout))
    }

    fn list_distroboxes(&self) -> Vec<ToolboxEntry> {
        let Ok(out) = Command::new("distrobox")
            .args(["list", "--no-color"])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        parse_distrobox_list(&String::from_utf8_lossy(&out.stdout))
    }

    fn bootc_os_info(&self) -> OsSection {
        let Ok(out) = Command::new("bootc").args(["status", "--json"]).output() else {
            return OsSection::default();
        };
        if !out.status.success() {
            return OsSection::default();
        }
        parse_bootc_status_json(&String::from_utf8_lossy(&out.stdout))
    }
}

/// Parse `flatpak list --user --app --columns=application,origin,commit` tab-separated output.
pub fn parse_flatpak_list(stdout: &str) -> Vec<LockedFlatpak> {
    let mut apps = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').map(str::trim).collect();
        if cols.is_empty() || cols[0].is_empty() {
            continue;
        }
        let app_id = cols[0].to_string();
        let remote = cols
            .get(1)
            .filter(|s| !s.is_empty())
            .copied()
            .unwrap_or("flathub")
            .to_string();
        let commit = cols.get(2).filter(|s| !s.is_empty()).map(|s| s.to_string());
        apps.push(LockedFlatpak {
            app_id,
            remote,
            scope: FlatpakScope::User,
            preset: FlatpakPreset::Standard,
            commit,
        });
    }
    apps.sort_by(|a, b| a.app_id.cmp(&b.app_id));
    apps
}

/// Parse `mise ls --json` output into a deterministic `tool -> version` map.
pub fn parse_mise_ls_json(stdout: &str) -> BTreeMap<String, String> {
    let mut tools = BTreeMap::new();
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return tools;
    };
    let Some(obj) = val.as_object() else {
        return tools;
    };
    for (tool, entries) in obj {
        if let Some(arr) = entries.as_array() {
            if let Some(first) = arr.first() {
                if let Some(ver) = first.get("version").and_then(|v| v.as_str()) {
                    tools.insert(tool.clone(), ver.to_string());
                }
            }
        }
    }
    tools
}

/// Parse `distrobox list --no-color` table output (`ID | NAME | STATUS | IMAGE`).
pub fn parse_distrobox_list(stdout: &str) -> Vec<ToolboxEntry> {
    let mut boxes = Vec::new();
    for (idx, line) in stdout.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || idx == 0 && trimmed.starts_with("ID") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cols.len() >= 4 && !cols[1].is_empty() {
            boxes.push(ToolboxEntry {
                name: cols[1].to_string(),
                engine: ToolboxEngine::Distrobox,
                image: cols[3].to_string(),
                profile: None,
            });
        }
    }
    boxes.sort_by(|a, b| a.name.cmp(&b.name));
    boxes
}

/// Parse `bootc status --json` output to extract booted image reference and digest.
pub fn parse_bootc_status_json(stdout: &str) -> OsSection {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return OsSection::default();
    };
    let booted = val.pointer("/status/booted/image");
    let base_image = booted
        .and_then(|img| img.pointer("/image/image"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let booted_digest = booted
        .and_then(|img| img.get("imageDigest"))
        .and_then(|v| v.as_str())
        .map(String::from);
    OsSection {
        base_image,
        booted_digest,
    }
}

/// Snapshot current host packages into a `(PackageManifest, PackageLockfile)` pair.
pub fn export_snapshot(inspector: &dyn StateInspector) -> (PackageManifest, PackageLockfile) {
    let os = inspector.bootc_os_info();
    let locked_flatpaks = inspector.list_flatpaks();
    let mise_tools = inspector.list_mise_tools();
    let toolboxes = inspector.list_distroboxes();

    let manifest = PackageManifest {
        os: os.clone(),
        flatpaks: locked_flatpaks
            .iter()
            .map(|f| FlatpakEntry {
                app_id: f.app_id.clone(),
                remote: f.remote.clone(),
                scope: f.scope,
                preset: f.preset,
            })
            .collect(),
        mise: MiseSection {
            tools: mise_tools.clone(),
        },
        toolboxes: toolboxes.clone(),
    };

    let lockfile = PackageLockfile {
        schema_version: 1,
        os,
        flatpaks: locked_flatpaks,
        mise_tools,
        toolboxes,
    };

    (manifest, lockfile)
}

/// Write a manifest or lockfile as pretty TOML, creating parent directories.
pub fn write_toml_file<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let rendered = toml::to_string_pretty(value).context("failed to serialize TOML")?;
    std::fs::write(path, rendered)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/// Load a declarative [`PackageManifest`] from disk.
pub fn load_manifest(path: &Path) -> Result<PackageManifest> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read manifest {}", path.display()))?;
    toml::from_str(&raw).with_context(|| format!("failed to parse manifest {}", path.display()))
}

/// Load a pinned [`PackageLockfile`] from disk.
pub fn load_lockfile(path: &Path) -> Result<PackageLockfile> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read lockfile {}", path.display()))?;
    toml::from_str(&raw).with_context(|| format!("failed to parse lockfile {}", path.display()))
}

/// Build an ordered, idempotent [`CommandPlan`] from a declarative manifest (and optional lockfile).
pub fn plan_apply_manifest(
    manifest: &PackageManifest,
    lockfile: Option<&PackageLockfile>,
    home_dir: Option<&Path>,
) -> CommandPlan {
    let mut plan = CommandPlan::default();

    for app in &manifest.flatpaks {
        plan.extend(plan_flatpak_install(
            &app.app_id,
            &app.remote,
            app.scope,
            app.preset,
        ));
    }

    let tools = if let Some(lock) = lockfile {
        if !lock.mise_tools.is_empty() {
            &lock.mise_tools
        } else {
            &manifest.mise.tools
        }
    } else {
        &manifest.mise.tools
    };

    for (tool, version) in tools {
        let spec = if version.trim().is_empty() || version == "latest" {
            tool.clone()
        } else {
            format!("{tool}@{version}")
        };
        plan.extend(plan_mise_install(&spec, false, home_dir));
    }

    for tb in &manifest.toolboxes {
        match tb.engine {
            ToolboxEngine::Distrobox => {
                plan.push(CommandSpec::new(
                    format!("Ensure Distrobox toolbox `{}` ({})", tb.name, tb.image),
                    "distrobox",
                    ["create", "--name", &tb.name, "--image", &tb.image, "--yes"],
                ));
            }
            ToolboxEngine::Microvm => {
                let profile = tb.profile.as_deref().unwrap_or("default");
                plan.push(CommandSpec::new(
                    format!(
                        "Pre-pull image `{}` for microVM toolbox `{}` (profile `{profile}`)",
                        tb.image, tb.name
                    ),
                    "podman",
                    ["pull", &tb.image],
                ));
            }
        }
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeInspector;
    impl StateInspector for FakeInspector {
        fn list_flatpaks(&self) -> Vec<LockedFlatpak> {
            parse_flatpak_list("org.mozilla.firefox\tflathub\tabcdef123456\n")
        }
        fn list_mise_tools(&self) -> BTreeMap<String, String> {
            parse_mise_ls_json(
                r#"{"node":[{"version":"22.14.0"}],"python":[{"version":"3.13.1"}]}"#,
            )
        }
        fn list_distroboxes(&self) -> Vec<ToolboxEntry> {
            parse_distrobox_list(
                "ID           | NAME        | STATUS      | IMAGE\n\
                 1234567890ab | fedora-dev  | Up 2 hours  | registry.fedoraproject.org/fedora-toolbox:45\n",
            )
        }
        fn bootc_os_info(&self) -> OsSection {
            parse_bootc_status_json(
                r#"{"status":{"booted":{"image":{"image":{"image":"ghcr.io/chinstrap-os/cosmic:latest"},"imageDigest":"sha256:deadbeef"}}}}"#,
            )
        }
    }

    #[test]
    fn export_and_apply_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join("packages.toml");
        let lock_path = dir.path().join("packages.lock.toml");

        let (manifest, lockfile) = export_snapshot(&FakeInspector);
        assert_eq!(
            manifest.os.base_image.as_deref(),
            Some("ghcr.io/chinstrap-os/cosmic:latest")
        );
        assert_eq!(manifest.flatpaks.len(), 1);
        assert_eq!(lockfile.flatpaks[0].commit.as_deref(), Some("abcdef123456"));
        assert_eq!(
            manifest.mise.tools.get("node").map(String::as_str),
            Some("22.14.0")
        );
        assert_eq!(manifest.toolboxes[0].name, "fedora-dev");

        write_toml_file(&manifest_path, &manifest).unwrap();
        write_toml_file(&lock_path, &lockfile).unwrap();

        let reloaded_manifest = load_manifest(&manifest_path).unwrap();
        let reloaded_lock = load_lockfile(&lock_path).unwrap();
        assert_eq!(reloaded_manifest, manifest);
        assert_eq!(reloaded_lock, lockfile);

        let plan = plan_apply_manifest(&reloaded_manifest, Some(&reloaded_lock), None);
        // 3 flatpak steps (remote-add, install, override) + 2 mise steps + 1 distrobox step
        assert_eq!(plan.steps.len(), 6);
        assert!(plan
            .steps
            .iter()
            .any(|s| s.program == "mise" && s.args.contains(&"node@22.14.0".to_string())));
        assert!(plan
            .steps
            .iter()
            .any(|s| s.program == "distrobox" && s.args.contains(&"fedora-dev".to_string())));
    }
}
