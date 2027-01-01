//! Backend routing, command planning, and immutable-OS safety guards.

use crate::cli::{
    FlatpakPreset, FlatpakScope, InstallArgs, InstallBackend, SearchArgs, SearchBackend,
    SwitchArgs, ToolboxAction, ToolboxEngine, UpdateArgs, UpdateTarget,
};
use anyhow::{bail, Result};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Official Flathub repository metadata URL.
pub const FLATHUB_REPO_URL: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";

/// Default Fedora 45 mutable toolbox image.
pub const DEFAULT_TOOLBOX_IMAGE: &str = "registry.fedoraproject.org/fedora-toolbox:45";

/// Reverse-DNS top-level prefixes recognized as Flatpak application IDs.
const FLATPAK_PREFIXES: &[&str] = &[
    "org.",
    "com.",
    "io.",
    "net.",
    "app.",
    "dev.",
    "me.",
    "eu.",
    "uk.",
    "de.",
    "fr.",
    "ch.",
    "se.",
    "ca.",
    "us.",
    "freedesktop.",
    "gnome.",
    "kde.",
];

/// Forbidden host package managers that would attempt to mutate immutable `/usr`.
const FORBIDDEN_MUTABLE_MANAGERS: &[&str] = &["dnf", "dnf5", "yum", "rpm", "rpm-ostree", "apt"];

/// Resolved backend tier for a single install specifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBackend {
    Flatpak,
    Mise,
    Distrobox,
    Microvm,
}

/// A single external command step produced by the planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub description: String,
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    pub fn new(
        description: impl Into<String>,
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            description: description.into(),
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// Execute this command inheriting stdio, returning its exit code.
    pub fn exec(&self) -> Result<i32> {
        guard_no_usr_mutation(&self.program, &self.args)?;
        let status = Command::new(&self.program).args(&self.args).status()?;
        Ok(status.code().unwrap_or(1))
    }
}

impl fmt::Display for CommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.program)?;
        for arg in &self.args {
            if arg.contains(' ') || arg.contains('\t') {
                write!(f, " '{arg}'")?;
            } else {
                write!(f, " {arg}")?;
            }
        }
        Ok(())
    }
}

/// Ordered sequence of commands planned for an operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandPlan {
    pub steps: Vec<CommandSpec>,
}

impl CommandPlan {
    pub fn push(&mut self, step: CommandSpec) {
        self.steps.push(step);
    }

    pub fn extend(&mut self, other: CommandPlan) {
        self.steps.extend(other.steps);
    }

    /// Validate all steps and either print them (`dry_run`) or execute them in order.
    pub fn run(&self, dry_run: bool) -> Result<()> {
        for step in &self.steps {
            guard_no_usr_mutation(&step.program, &step.args)?;
        }
        if dry_run {
            for step in &self.steps {
                println!("[dry-run] # {}", step.description);
                println!("[dry-run] {step}");
            }
            return Ok(());
        }
        for step in &self.steps {
            println!("==> {}", step.description);
            let code = step.exec()?;
            if code != 0 {
                bail!("command `{step}` exited with status {code}");
            }
        }
        Ok(())
    }
}

/// Guard ensuring `chinstrap-pkg` never mutates `/usr` or invokes host RPM package managers.
pub fn guard_no_usr_mutation(program: &str, args: &[String]) -> Result<()> {
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);

    if FORBIDDEN_MUTABLE_MANAGERS.contains(&base) {
        bail!(
            "refusing to invoke `{base}`: Chinstrap OS has an immutable `/usr` (use Flatpak, mise, Distrobox/microVM toolboxes, or `bootc upgrade`)"
        );
    }
    if base == "sudo" {
        if let Some(sub) = args.first() {
            let sub_base = Path::new(sub)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(sub.as_str());
            if FORBIDDEN_MUTABLE_MANAGERS.contains(&sub_base) {
                bail!("refusing to invoke `sudo {sub_base}`: Chinstrap OS has an immutable `/usr`");
            }
        }
    }
    Ok(())
}

/// Detect whether a package specifier looks like a reverse-DNS Flatpak app ID.
pub fn is_flatpak_app_id(spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed.contains('@') || trimmed.contains(':') || trimmed.contains('/') {
        return false;
    }
    let dot_count = trimmed.matches('.').count();
    if dot_count < 2 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    FLATPAK_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Resolve the target backend for a package specifier.
pub fn resolve_backend(spec: &str, requested: InstallBackend) -> Result<(ResolvedBackend, String)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        bail!("package specifier must not be empty");
    }
    match requested {
        InstallBackend::Flatpak => Ok((ResolvedBackend::Flatpak, trimmed.to_string())),
        InstallBackend::Mise => Ok((ResolvedBackend::Mise, trimmed.to_string())),
        InstallBackend::Distrobox => Ok((
            ResolvedBackend::Distrobox,
            trimmed
                .strip_prefix("toolbox:")
                .or_else(|| trimmed.strip_prefix("distrobox:"))
                .unwrap_or(trimmed)
                .to_string(),
        )),
        InstallBackend::Microvm => Ok((
            ResolvedBackend::Microvm,
            trimmed
                .strip_prefix("microvm:")
                .unwrap_or(trimmed)
                .to_string(),
        )),
        InstallBackend::Auto => {
            if let Some(name) = trimmed
                .strip_prefix("toolbox:")
                .or_else(|| trimmed.strip_prefix("distrobox:"))
            {
                if name.is_empty() {
                    bail!("toolbox name must not be empty in '{trimmed}'");
                }
                Ok((ResolvedBackend::Distrobox, name.to_string()))
            } else if let Some(name) = trimmed.strip_prefix("microvm:") {
                if name.is_empty() {
                    bail!("microvm profile name must not be empty in '{trimmed}'");
                }
                Ok((ResolvedBackend::Microvm, name.to_string()))
            } else if let Some(id) = trimmed.strip_prefix("flatpak:") {
                if id.is_empty() {
                    bail!("flatpak app ID must not be empty in '{trimmed}'");
                }
                Ok((ResolvedBackend::Flatpak, id.to_string()))
            } else if let Some(tool) = trimmed.strip_prefix("mise:") {
                if tool.is_empty() {
                    bail!("mise tool specifier must not be empty in '{trimmed}'");
                }
                Ok((ResolvedBackend::Mise, tool.to_string()))
            } else if is_flatpak_app_id(trimmed) {
                Ok((ResolvedBackend::Flatpak, trimmed.to_string()))
            } else {
                Ok((ResolvedBackend::Mise, trimmed.to_string()))
            }
        }
    }
}

/// Return Flatpak permission override flags for a named sandbox preset.
pub fn flatpak_preset_flags(preset: FlatpakPreset) -> &'static [&'static str] {
    match preset {
        FlatpakPreset::Strict => &[
            "--nofilesystem=host",
            "--nofilesystem=home",
            "--nosocket=x11",
            "--nosocket=session-bus",
            "--socket=wayland",
        ],
        FlatpakPreset::Standard => &["--nofilesystem=host", "--nosocket=x11", "--socket=wayland"],
        FlatpakPreset::Devel => &[
            "--nofilesystem=host",
            "--nosocket=x11",
            "--socket=wayland",
            "--filesystem=xdg-documents:create",
        ],
    }
}

/// Resolve the user-space `mise` binary path (`~/.local/bin/mise` preferred over `mise` on `PATH`).
pub fn resolve_mise_program(home_dir: Option<&Path>) -> String {
    if let Some(home) = home_dir {
        let local_mise = home.join(".local/bin/mise");
        if local_mise.is_file() {
            return local_mise.display().to_string();
        }
    }
    "mise".to_string()
}

/// Plan Flatpak remote + install + permission preset commands for a single app ID.
pub fn plan_flatpak_install(
    app_id: &str,
    remote: &str,
    scope: FlatpakScope,
    preset: FlatpakPreset,
) -> CommandPlan {
    let mut plan = CommandPlan::default();
    if remote == "flathub" {
        plan.push(CommandSpec::new(
            format!("Ensure Flathub remote ({})", scope.flag()),
            "flatpak",
            [
                "remote-add",
                scope.flag(),
                "--if-not-exists",
                "flathub",
                FLATHUB_REPO_URL,
            ],
        ));
    }
    plan.push(CommandSpec::new(
        format!("Install Flatpak {app_id} from {remote}"),
        "flatpak",
        ["install", scope.flag(), "-y", remote, app_id],
    ));

    let mut override_args: Vec<String> = vec!["override".into(), scope.flag().into()];
    override_args.extend(
        flatpak_preset_flags(preset)
            .iter()
            .map(|s| (*s).to_string()),
    );
    override_args.push(app_id.to_string());
    plan.push(CommandSpec::new(
        format!(
            "Apply Flatpak '{}' permission preset to {app_id}",
            preset.as_str()
        ),
        "flatpak",
        override_args,
    ));

    plan
}

/// Plan a `mise use` command for a developer runtime or CLI tool.
pub fn plan_mise_install(spec: &str, project_local: bool, home_dir: Option<&Path>) -> CommandPlan {
    let mut plan = CommandPlan::default();
    let mise_bin = resolve_mise_program(home_dir);
    let mut args = vec!["use".to_string()];
    if !project_local {
        args.push("--global".to_string());
    }
    args.push(spec.to_string());
    let scope_label = if project_local {
        "project (.mise.toml)"
    } else {
        "global (~/.config/mise/config.toml)"
    };
    plan.push(CommandSpec::new(
        format!("Install mise runtime/CLI `{spec}` ({scope_label})"),
        mise_bin,
        args,
    ));
    plan
}

/// Plan commands for `chinstrap-pkg install`.
pub fn plan_install(
    args: &InstallArgs,
    home_dir: Option<&Path>,
    cwd: &Path,
) -> Result<CommandPlan> {
    if args.packages.is_empty() {
        bail!("no packages specified (pass package names or use `--from-manifest <path>`)");
    }

    let mut plan = CommandPlan::default();
    for raw_spec in &args.packages {
        let (backend, target) = resolve_backend(raw_spec, args.backend)?;
        match backend {
            ResolvedBackend::Flatpak => {
                plan.extend(plan_flatpak_install(
                    &target,
                    &args.remote,
                    args.scope,
                    args.preset,
                ));
            }
            ResolvedBackend::Mise => {
                plan.extend(plan_mise_install(&target, args.project, home_dir));
            }
            ResolvedBackend::Distrobox => {
                plan.push(CommandSpec::new(
                    format!("Create Distrobox dev toolbox `{target}`"),
                    "distrobox",
                    [
                        "create",
                        "--name",
                        &target,
                        "--image",
                        DEFAULT_TOOLBOX_IMAGE,
                        "--yes",
                    ],
                ));
            }
            ResolvedBackend::Microvm => {
                plan.push(CommandSpec::new(
                    format!("Launch isolated crun-krun microVM toolbox (profile `{target}`)"),
                    "chinstrap-run",
                    [
                        "agent",
                        "--profile",
                        &target,
                        "--workspace",
                        &cwd.display().to_string(),
                    ],
                ));
            }
        }
    }
    Ok(plan)
}

/// Plan commands for `chinstrap-pkg update`.
pub fn plan_update(args: &UpdateArgs, euid: u32, home_dir: Option<&Path>) -> CommandPlan {
    let mut plan = CommandPlan::default();
    let include_flatpak = matches!(args.only, UpdateTarget::All | UpdateTarget::Flatpak);
    let include_mise = matches!(args.only, UpdateTarget::All | UpdateTarget::Mise);
    let include_toolbox = matches!(args.only, UpdateTarget::All | UpdateTarget::Toolbox);
    let include_os = matches!(args.only, UpdateTarget::All | UpdateTarget::Os);

    if include_flatpak {
        plan.push(CommandSpec::new(
            "Update user Flatpak applications",
            "flatpak",
            ["update", "--user", "-y"],
        ));
    }
    if include_mise {
        let mise_bin = resolve_mise_program(home_dir);
        plan.push(CommandSpec::new(
            "Upgrade mise-managed developer runtimes and CLIs",
            mise_bin,
            ["upgrade"],
        ));
    }
    if include_toolbox {
        plan.push(CommandSpec::new(
            "Upgrade all Distrobox toolboxes",
            "distrobox",
            ["upgrade", "--all"],
        ));
    }
    if include_os {
        plan.push(plan_bootc_command(
            if args.check {
                "Check for base bootc OS updates"
            } else {
                "Upgrade base bootc OS image"
            },
            if args.check {
                vec!["upgrade".into(), "--check".into()]
            } else {
                vec!["upgrade".into()]
            },
            euid,
        ));
    }

    plan
}

/// Plan commands for `chinstrap-pkg search`.
pub fn plan_search(args: &SearchArgs, home_dir: Option<&Path>) -> Result<CommandPlan> {
    let query = args.query.trim();
    if query.is_empty() {
        bail!("search query must not be empty");
    }
    let mut plan = CommandPlan::default();
    if matches!(args.backend, SearchBackend::All | SearchBackend::Flatpak) {
        plan.push(CommandSpec::new(
            format!("Search Flathub/Flatpak for `{query}`"),
            "flatpak",
            ["search", query],
        ));
    }
    if matches!(args.backend, SearchBackend::All | SearchBackend::Mise) {
        let mise_bin = resolve_mise_program(home_dir);
        plan.push(CommandSpec::new(
            format!("Search mise registry for `{query}`"),
            mise_bin,
            ["search", query],
        ));
    }
    Ok(plan)
}

/// Plan `bootc switch` delegation.
pub fn plan_switch(args: &SwitchArgs, euid: u32) -> Result<CommandPlan> {
    let image_ref = args.image_ref.trim();
    if image_ref.is_empty() {
        bail!("target bootc image reference must not be empty");
    }
    let mut plan = CommandPlan::default();
    plan.push(plan_bootc_command(
        format!("Switch base bootc OS image to {image_ref}"),
        vec!["switch".into(), image_ref.to_string()],
        euid,
    ));
    Ok(plan)
}

/// Plan `chinstrap-pkg toolbox` commands.
pub fn plan_toolbox(action: &ToolboxAction, cwd: &Path) -> Result<CommandPlan> {
    let mut plan = CommandPlan::default();
    match action {
        ToolboxAction::Create {
            name,
            engine,
            image,
            workspace,
            profile,
        } => {
            if name.trim().is_empty() {
                bail!("toolbox name must not be empty");
            }
            match engine {
                ToolboxEngine::Distrobox => {
                    plan.push(CommandSpec::new(
                        format!("Create Distrobox toolbox `{name}` from {image}"),
                        "distrobox",
                        ["create", "--name", name, "--image", image, "--yes"],
                    ));
                }
                ToolboxEngine::Microvm => {
                    let ws = workspace
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(cwd))
                        .display()
                        .to_string();
                    plan.push(CommandSpec::new(
                        format!("Launch crun-krun microVM toolbox `{name}` (profile `{profile}`)"),
                        "chinstrap-run",
                        [
                            "agent",
                            "--profile",
                            profile,
                            "--image",
                            image,
                            "--workspace",
                            &ws,
                        ],
                    ));
                }
            }
        }
        ToolboxAction::Enter {
            name,
            engine,
            workspace,
        } => {
            if name.trim().is_empty() {
                bail!("toolbox name must not be empty");
            }
            match engine {
                ToolboxEngine::Distrobox => {
                    plan.push(CommandSpec::new(
                        format!("Enter Distrobox toolbox `{name}`"),
                        "distrobox",
                        ["enter", name],
                    ));
                }
                ToolboxEngine::Microvm => {
                    let ws = workspace
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(cwd))
                        .display()
                        .to_string();
                    plan.push(CommandSpec::new(
                        format!("Enter crun-krun microVM toolbox (profile `{name}`)"),
                        "chinstrap-run",
                        ["agent", "--profile", name, "--workspace", &ws],
                    ));
                }
            }
        }
        ToolboxAction::List => {
            plan.push(CommandSpec::new(
                "List Distrobox toolboxes",
                "distrobox",
                ["list"],
            ));
        }
        ToolboxAction::Rm { name } => {
            if name.trim().is_empty() {
                bail!("toolbox name must not be empty");
            }
            plan.push(CommandSpec::new(
                format!("Remove Distrobox toolbox `{name}`"),
                "distrobox",
                ["rm", "--force", name],
            ));
        }
    }
    Ok(plan)
}

fn plan_bootc_command(
    description: impl Into<String>,
    subargs: Vec<String>,
    euid: u32,
) -> CommandSpec {
    if euid == 0 {
        CommandSpec::new(description, "bootc", subargs)
    } else {
        let mut args = vec!["bootc".to_string()];
        args.extend(subargs);
        CommandSpec::new(description, "sudo", args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_detects_flatpak_mise_distrobox_and_microvm_specs() {
        assert_eq!(
            resolve_backend("org.mozilla.firefox", InstallBackend::Auto).unwrap(),
            (ResolvedBackend::Flatpak, "org.mozilla.firefox".into())
        );
        assert_eq!(
            resolve_backend("com.usebruno.Bruno", InstallBackend::Auto).unwrap(),
            (ResolvedBackend::Flatpak, "com.usebruno.Bruno".into())
        );
        assert_eq!(
            resolve_backend("node@22", InstallBackend::Auto).unwrap(),
            (ResolvedBackend::Mise, "node@22".into())
        );
        assert_eq!(
            resolve_backend("cargo:ripgrep", InstallBackend::Auto).unwrap(),
            (ResolvedBackend::Mise, "cargo:ripgrep".into())
        );
        assert_eq!(
            resolve_backend("toolbox:rust-dev", InstallBackend::Auto).unwrap(),
            (ResolvedBackend::Distrobox, "rust-dev".into())
        );
        assert_eq!(
            resolve_backend("microvm:local", InstallBackend::Auto).unwrap(),
            (ResolvedBackend::Microvm, "local".into())
        );
    }

    #[test]
    fn plans_flatpak_with_strict_and_standard_presets() {
        let strict = plan_flatpak_install(
            "org.mozilla.firefox",
            "flathub",
            FlatpakScope::User,
            FlatpakPreset::Strict,
        );
        assert_eq!(strict.steps.len(), 3);
        assert_eq!(strict.steps[0].program, "flatpak");
        assert!(strict.steps[0].args.contains(&"remote-add".to_string()));
        assert!(strict.steps[1].args.contains(&"install".to_string()));
        assert!(strict.steps[2]
            .args
            .contains(&"--nofilesystem=home".to_string()));
        assert!(strict.steps[2].args.contains(&"--nosocket=x11".to_string()));
        assert!(strict.steps[2]
            .args
            .contains(&"--socket=wayland".to_string()));
    }

    #[test]
    fn plans_update_delegating_os_to_sudo_bootc_upgrade() {
        let args = UpdateArgs {
            only: UpdateTarget::All,
            check: true,
        };
        let plan = plan_update(&args, 1000, None);
        assert_eq!(plan.steps.len(), 4);
        assert_eq!(plan.steps[0].program, "flatpak");
        assert_eq!(plan.steps[1].program, "mise");
        assert_eq!(plan.steps[2].program, "distrobox");
        assert_eq!(plan.steps[3].program, "sudo");
        assert_eq!(plan.steps[3].args, vec!["bootc", "upgrade", "--check"]);

        let root_os = plan_update(
            &UpdateArgs {
                only: UpdateTarget::Os,
                check: false,
            },
            0,
            None,
        );
        assert_eq!(root_os.steps[0].program, "bootc");
        assert_eq!(root_os.steps[0].args, vec!["upgrade"]);
    }

    #[test]
    fn rejects_mutable_usr_package_managers() {
        assert!(guard_no_usr_mutation("dnf", &["install".into(), "htop".into()]).is_err());
        assert!(guard_no_usr_mutation("sudo", &["dnf".into(), "install".into()]).is_err());
        assert!(guard_no_usr_mutation("rpm-ostree", &["install".into()]).is_err());
        assert!(guard_no_usr_mutation("sudo", &["bootc".into(), "upgrade".into()]).is_ok());
    }
}
