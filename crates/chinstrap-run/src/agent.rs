//! `crun-krun` microVM command builder for isolated AI agents and CLI workloads.

use crate::cli::AgentArgs;
use anyhow::{bail, Result};
use std::fmt;
use std::path::Path;
use std::process::Command;

/// Read-only path inside the OS image holding Chinstrap agent skill Markdown files.
pub const SKILLS_HOST_DIR: &str = "/usr/share/chinstrap/skills";

/// Fully constructed external command ready to print (`--dry-run`) or execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    pub fn exec(&self) -> Result<i32> {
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

/// Reject dangerous workspace mounts that would leak host secrets into an agent microVM.
pub fn validate_workspace_path(workspace: &Path, home_dir: Option<&Path>) -> Result<()> {
    let normalized = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());

    if normalized == Path::new("/") {
        bail!("refusing to mount host root '/' as /workspace");
    }

    if let Some(home) = home_dir {
        let home_norm = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        let forbidden = [
            (home_norm.clone(), "host $HOME"),
            (home_norm.join(".ssh"), "~/.ssh"),
            (home_norm.join(".aws"), "~/.aws"),
        ];
        for (path, label) in forbidden {
            if normalized == path || (label != "host $HOME" && normalized.starts_with(&path)) {
                bail!(
                    "refusing to mount {label} ({}) into agent microVM",
                    normalized.display()
                );
            }
        }
    }

    Ok(())
}

/// Build the `podman run --runtime=krun` invocation for an agent workload.
pub fn build_agent_command(opts: &AgentArgs, home_dir: Option<&Path>) -> Result<CommandSpec> {
    if opts.cpus == 0 {
        bail!("--cpus must be at least 1");
    }
    if opts.ram_mib < 128 {
        bail!("--ram-mib must be at least 128 MiB for libkrun microVMs");
    }

    validate_workspace_path(&opts.workspace, home_dir)?;

    let workspace_mount = format!("{}:/workspace:rw,Z", opts.workspace.display());
    let skills_mount = format!("{SKILLS_HOST_DIR}:{SKILLS_HOST_DIR}:ro");

    let mut args = vec![
        "run".to_string(),
        "--rm".to_string(),
        "--runtime=krun".to_string(),
        "--annotation".to_string(),
        format!("krun.cpus={}", opts.cpus),
        "--annotation".to_string(),
        format!("krun.ram_mib={}", opts.ram_mib),
        format!("--network={}", opts.network),
        "--security-opt=no-new-privileges".to_string(),
        "--cap-drop=ALL".to_string(),
        "-v".to_string(),
        workspace_mount,
        "-v".to_string(),
        skills_mount,
        "-w".to_string(),
        "/workspace".to_string(),
        opts.image.clone(),
    ];
    args.extend(opts.cmd.iter().cloned());

    Ok(CommandSpec {
        program: "podman".to_string(),
        args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_args(workspace: PathBuf) -> AgentArgs {
        AgentArgs {
            workspace,
            image: "ghcr.io/chinstrap-os/agent-base:latest".into(),
            cpus: 4,
            ram_mib: 4096,
            network: "none".into(),
            dry_run: true,
            cmd: vec!["uname".into(), "-r".into()],
        }
    }

    #[test]
    fn builds_isolated_krun_agent_command() {
        let home = Path::new("/home/dev");
        let spec = build_agent_command(&sample_args(PathBuf::from("/home/dev/proj")), Some(home))
            .expect("valid workspace should succeed");

        assert_eq!(spec.program, "podman");
        assert!(spec.args.contains(&"--runtime=krun".to_string()));
        assert!(spec.args.contains(&"krun.cpus=4".to_string()));
        assert!(spec.args.contains(&"krun.ram_mib=4096".to_string()));
        assert!(spec.args.contains(&"--network=none".to_string()));
        assert!(spec.args.contains(&"/home/dev/proj:/workspace:rw,Z".to_string()));
        assert!(spec
            .args
            .contains(&"/usr/share/chinstrap/skills:/usr/share/chinstrap/skills:ro".to_string()));
        assert!(!spec.args.iter().any(|a| a.contains(".ssh") || a.contains(".aws")));
        assert_eq!(&spec.args[spec.args.len() - 2..], &["uname", "-r"]);
    }

    #[test]
    fn rejects_home_ssh_aws_and_root_workspaces() {
        let home = Path::new("/home/dev");
        assert!(build_agent_command(&sample_args(PathBuf::from("/home/dev")), Some(home)).is_err());
        assert!(
            build_agent_command(&sample_args(PathBuf::from("/home/dev/.ssh")), Some(home)).is_err()
        );
        assert!(
            build_agent_command(&sample_args(PathBuf::from("/home/dev/.aws/sso")), Some(home))
                .is_err()
        );
        assert!(build_agent_command(&sample_args(PathBuf::from("/")), Some(home)).is_err());
    }
}
