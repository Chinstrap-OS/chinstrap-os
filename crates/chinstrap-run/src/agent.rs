//! `crun-krun` microVM command builder for isolated AI agents and CLI workloads.

use crate::cli::AgentArgs;
use crate::profiles::AgentProfile;
use anyhow::{bail, Result};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Read-only path inside the OS image holding Chinstrap agent skill Markdown files.
pub const SKILLS_HOST_DIR: &str = "/usr/share/chinstrap/skills";

/// `NO_PROXY` list ensuring guest-to-host control-plane calls bypass the egress proxy.
pub const DEFAULT_NO_PROXY: &str = "localhost,127.0.0.1,host.containers.internal";

/// Resolved agent launch configuration after applying CLI overrides on top of a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAgentArgs {
    pub profile_name: String,
    pub workspace: PathBuf,
    pub workspace_ro: bool,
    pub image: String,
    pub cpus: u8,
    pub ram_mib: u32,
    pub egress_profile: String,
    pub local_llm: bool,
    pub cmd: Vec<String>,
}

impl ResolvedAgentArgs {
    pub fn resolve(opts: &AgentArgs, profile: &AgentProfile) -> Self {
        let egress_profile = if opts.offline {
            "offline".to_string()
        } else {
            opts.egress
                .clone()
                .unwrap_or_else(|| profile.egress_profile.clone())
        };
        let cmd = if opts.cmd.is_empty() {
            profile.cmd.clone()
        } else {
            opts.cmd.clone()
        };
        Self {
            profile_name: opts.profile.clone(),
            workspace: opts.workspace.clone(),
            workspace_ro: opts.workspace_ro,
            image: opts.image.clone().unwrap_or_else(|| profile.image.clone()),
            cpus: opts.cpus.unwrap_or(profile.cpus),
            ram_mib: opts.ram_mib.unwrap_or(profile.ram_mib),
            egress_profile,
            local_llm: opts.local_llm || profile.local_llm,
            cmd,
        }
    }
}

/// Host-registered MCP, LLM gateway, and egress proxy metadata injected into the microVM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxLaunchEnv {
    pub instance_id: String,
    pub guest_mcp_url: String,
    pub guest_llm_base_url: Option<String>,
    pub guest_egress_proxy_url: Option<String>,
    pub bearer_token: String,
    pub local_llm: bool,
}

/// Fully constructed external command ready to print (`--dry-run`) or execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    pub fn exec(&self) -> Result<i32> {
        let status = Command::new(&self.program)
            .args(&self.args)
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .status()?;
        Ok(status.code().unwrap_or(1))
    }
}

impl fmt::Display for CommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (k, v) in &self.env {
            if v.contains(' ') || v.contains('\t') {
                write!(f, "{k}='{v}' ")?;
            } else {
                write!(f, "{k}={v} ")?;
            }
        }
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

/// Enforce rootless execution for Chinstrap sandboxes.
pub fn ensure_rootless(euid: u32) -> Result<()> {
    if euid == 0 {
        bail!("refusing to run `chinstrap-run` as root (UID 0): rootless execution is required");
    }
    Ok(())
}

/// Check the current process effective UID and refuse UID 0.
pub fn check_rootless() -> Result<()> {
    let euid = unsafe { libc::geteuid() };
    ensure_rootless(euid)
}

/// Rewrite a loopback host MCP URL (`127.0.0.1`, `localhost`, or `[::1]`) so the
/// microVM guest can reach it over `passt` networking.
pub fn rewrite_mcp_url_for_guest(mcp_url: &str, mcp_host: &str) -> Result<String> {
    let trimmed_host = mcp_host.trim();
    if trimmed_host.is_empty() {
        bail!("--mcp-host must not be empty");
    }

    let formatted_host = if trimmed_host.contains(':') && !trimmed_host.starts_with('[') {
        format!("[{trimmed_host}]")
    } else {
        trimmed_host.to_string()
    };

    let (scheme, rest) = mcp_url
        .split_once("://")
        .ok_or_else(|| anyhow::anyhow!("invalid MCP URL '{mcp_url}': missing scheme"))?;

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    let (host_part, port_part) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (ipv6, remainder) = after_bracket
            .split_once(']')
            .ok_or_else(|| anyhow::anyhow!("invalid IPv6 authority in MCP URL '{mcp_url}'"))?;
        (ipv6, remainder)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, &authority[h.len()..authority.len() - p.len() + p.len()])
    } else {
        (authority, "")
    };

    let is_loopback = matches!(host_part, "127.0.0.1" | "localhost" | "::1");
    if is_loopback {
        Ok(format!(
            "{scheme}://{formatted_host}{port_part}{path_and_query}"
        ))
    } else {
        Ok(mcp_url.to_string())
    }
}

/// Build an authenticated HTTP proxy URL embedding the sandbox bearer token.
pub fn build_authenticated_proxy_url(proxy_url: &str, bearer_token: &str) -> Result<String> {
    let (scheme, rest) = proxy_url
        .split_once("://")
        .ok_or_else(|| anyhow::anyhow!("invalid proxy URL '{proxy_url}': missing scheme"))?;
    let trimmed = rest.trim_end_matches('/');
    Ok(format!("{scheme}://chinstrap:{bearer_token}@{trimmed}"))
}

/// Reject dangerous workspace mounts that would leak host secrets or runtime sockets.
///
/// When `workspace_ro` is `true`, a direct child directory under
/// `$XDG_RUNTIME_DIR/chinstrap/crashes/<crash_id>` is explicitly permitted for
/// read-only crash-triage forensic microVMs.
pub fn validate_workspace_path_with_mode(
    workspace: &Path,
    home_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
    workspace_ro: bool,
) -> Result<()> {
    let normalized = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());

    if normalized == Path::new("/") {
        bail!("refusing to mount host root '/' as /workspace");
    }

    if let Some(home) = home_dir {
        let home_norm = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        if normalized == home_norm {
            bail!(
                "refusing to mount host $HOME ({}) into agent microVM",
                normalized.display()
            );
        }
        let secret_dirs = [
            (home_norm.join(".ssh"), "~/.ssh"),
            (home_norm.join(".aws"), "~/.aws"),
        ];
        for (path, label) in secret_dirs {
            if normalized.starts_with(&path) {
                bail!(
                    "refusing to mount {label} ({}) into agent microVM",
                    normalized.display()
                );
            }
        }
    }

    if let Some(runtime) = runtime_dir {
        let rt_norm = runtime
            .canonicalize()
            .unwrap_or_else(|_| runtime.to_path_buf());
        if normalized.starts_with(&rt_norm) {
            let crashes_root = rt_norm.join("chinstrap").join("crashes");
            let is_staged_crash_bundle = workspace_ro
                && normalized
                    .strip_prefix(&crashes_root)
                    .ok()
                    .map(|rel| {
                        let mut comps = rel.components();
                        matches!(comps.next(), Some(std::path::Component::Normal(_)))
                            && comps.next().is_none()
                    })
                    .unwrap_or(false);

            if !is_staged_crash_bundle {
                bail!(
                    "refusing to mount host XDG runtime directory ({}) into agent microVM",
                    normalized.display()
                );
            }
        }
    }

    Ok(())
}

/// Reject dangerous read-write workspace mounts that would leak host secrets or runtime sockets.
pub fn validate_workspace_path(
    workspace: &Path,
    home_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> Result<()> {
    validate_workspace_path_with_mode(workspace, home_dir, runtime_dir, false)
}

/// Build the rootless `podman run --rm -it --runtime=krun` invocation for an agent microVM.
pub fn build_agent_command(
    opts: &ResolvedAgentArgs,
    home_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
    euid: u32,
    sandbox: &SandboxLaunchEnv,
) -> Result<CommandSpec> {
    ensure_rootless(euid)?;

    if opts.cpus == 0 {
        bail!("--cpus must be at least 1");
    }
    if opts.ram_mib < 128 {
        bail!("--ram-mib must be at least 128 MiB for libkrun microVMs");
    }

    validate_workspace_path_with_mode(&opts.workspace, home_dir, runtime_dir, opts.workspace_ro)?;

    let mount_mode = if opts.workspace_ro { "ro,Z" } else { "rw,Z" };
    let workspace_mount = format!("{}:/workspace:{mount_mode}", opts.workspace.display());
    // `/usr` is read-only on immutable bootc/composefs images, so omit `,Z`
    // (which would call `lsetxattr` on `/usr/share/chinstrap/skills` and fail with EROFS).
    let skills_mount = format!("{SKILLS_HOST_DIR}:{SKILLS_HOST_DIR}:ro");

    let mut args = vec![
        "run".to_string(),
        "--rm".to_string(),
        "--name".to_string(),
        format!("chinstrap-agent-{}", sandbox.instance_id),
        "-it".to_string(),
        "--runtime=krun".to_string(),
        "--annotation".to_string(),
        "krun.use_passt=1".to_string(),
        "--annotation".to_string(),
        format!("krun.cpus={}", opts.cpus),
        "--annotation".to_string(),
        format!("krun.ram_mib={}", opts.ram_mib),
        // Map `host.containers.internal` (`169.254.1.2`) to host loopback `127.0.0.1`
        // so the microVM reaches `chinstrap-agentd` over `passt` without exposing it on LAN.
        "--network=pasta:--map-host-loopback,169.254.1.2".to_string(),
        "--security-opt=no-new-privileges".to_string(),
        "--cap-drop=ALL".to_string(),
        "-v".to_string(),
        workspace_mount,
        "-v".to_string(),
        skills_mount,
        "-w".to_string(),
        "/workspace".to_string(),
        "-e".to_string(),
        format!("CHINSTRAP_INSTANCE_ID={}", sandbox.instance_id),
        "-e".to_string(),
        format!("CHINSTRAP_PROFILE={}", opts.profile_name),
        "-e".to_string(),
        format!("CHINSTRAP_EGRESS_PROFILE={}", opts.egress_profile),
        "-e".to_string(),
        format!("CHINSTRAP_MCP_URL={}", sandbox.guest_mcp_url),
        "-e".to_string(),
        format!("CHINSTRAP_MCP_TOKEN={}", sandbox.bearer_token),
    ];

    if let Some(llm_url) = sandbox.guest_llm_base_url.as_deref() {
        args.push("-e".to_string());
        args.push(format!("CHINSTRAP_LLM_BASE_URL={llm_url}"));
        if sandbox.local_llm || opts.local_llm {
            args.push("-e".to_string());
            args.push(format!("OPENAI_BASE_URL={llm_url}"));
            args.push("-e".to_string());
            args.push(format!("OPENAI_API_KEY={}", sandbox.bearer_token));
        }
    }

    if let Some(proxy_url) = sandbox.guest_egress_proxy_url.as_deref() {
        let auth_proxy = build_authenticated_proxy_url(proxy_url, &sandbox.bearer_token)?;
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            args.push("-e".to_string());
            args.push(format!("{key}={auth_proxy}"));
        }
        for key in ["NO_PROXY", "no_proxy"] {
            args.push("-e".to_string());
            args.push(format!("{key}={DEFAULT_NO_PROXY}"));
        }
    }

    args.push(opts.image.clone());
    args.extend(opts.cmd.iter().cloned());

    Ok(CommandSpec {
        program: "podman".to_string(),
        args,
        env: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{AgentsConfig, EMBEDDED_DEFAULT_AGENTS_TOML};
    use std::path::PathBuf;

    fn sample_args(workspace: PathBuf) -> ResolvedAgentArgs {
        ResolvedAgentArgs {
            profile_name: "default".into(),
            workspace,
            workspace_ro: false,
            image: "ghcr.io/chinstrap-os/agent-base:latest".into(),
            cpus: 4,
            ram_mib: 4096,
            egress_profile: "dev-default".into(),
            local_llm: false,
            cmd: vec!["uname".into(), "-r".into()],
        }
    }

    fn sample_env() -> SandboxLaunchEnv {
        SandboxLaunchEnv {
            instance_id: "11111111-2222-4333-8444-555555555555".into(),
            guest_mcp_url: "http://host.containers.internal:5200/mcp".into(),
            guest_llm_base_url: Some("http://host.containers.internal:5200/llm/v1".into()),
            guest_egress_proxy_url: Some("http://host.containers.internal:5201".into()),
            bearer_token: "deadbeef".into(),
            local_llm: false,
        }
    }

    #[test]
    fn builds_rootless_krun_passt_agent_command() {
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");
        let spec = build_agent_command(
            &sample_args(PathBuf::from("/home/dev/proj")),
            Some(home),
            Some(rt),
            1000,
            &sample_env(),
        )
        .expect("valid workspace should succeed");

        assert_eq!(spec.program, "podman");
        assert!(spec.args.contains(&"--rm".to_string()));
        assert!(spec
            .args
            .contains(&"chinstrap-agent-11111111-2222-4333-8444-555555555555".to_string()));
        assert!(spec.args.contains(&"-it".to_string()));
        assert!(spec.args.contains(&"--runtime=krun".to_string()));
        assert!(spec.args.contains(&"krun.use_passt=1".to_string()));
        assert!(spec.args.contains(&"krun.cpus=4".to_string()));
        assert!(spec.args.contains(&"krun.ram_mib=4096".to_string()));
        assert!(spec
            .args
            .contains(&"--network=pasta:--map-host-loopback,169.254.1.2".to_string()));
        assert!(spec
            .args
            .contains(&"/home/dev/proj:/workspace:rw,Z".to_string()));
        assert!(spec
            .args
            .contains(&"/usr/share/chinstrap/skills:/usr/share/chinstrap/skills:ro".to_string()));
        assert!(spec
            .args
            .contains(&"CHINSTRAP_INSTANCE_ID=11111111-2222-4333-8444-555555555555".to_string()));
        assert!(spec
            .args
            .contains(&"CHINSTRAP_MCP_URL=http://host.containers.internal:5200/mcp".to_string()));
        assert!(spec
            .args
            .contains(&"CHINSTRAP_MCP_TOKEN=deadbeef".to_string()));
        assert!(spec.args.contains(
            &"CHINSTRAP_LLM_BASE_URL=http://host.containers.internal:5200/llm/v1".to_string()
        ));
        assert!(spec.args.contains(
            &"HTTP_PROXY=http://chinstrap:deadbeef@host.containers.internal:5201".to_string()
        ));
        assert!(spec.args.contains(
            &"HTTPS_PROXY=http://chinstrap:deadbeef@host.containers.internal:5201".to_string()
        ));
        assert!(spec.args.contains(&format!("NO_PROXY={DEFAULT_NO_PROXY}")));
        assert!(!spec.args.iter().any(|a| a.starts_with("OPENAI_BASE_URL=")));
        assert!(!spec
            .args
            .iter()
            .any(|a| a.contains(".ssh") || a.contains(".aws") || a.contains("/run/user/1000")));
        assert_eq!(&spec.args[spec.args.len() - 2..], &["uname", "-r"]);
    }

    #[test]
    fn profile_and_offline_overrides_wire_local_llm_and_proxy_env() {
        let cfg = AgentsConfig::from_toml_str(EMBEDDED_DEFAULT_AGENTS_TOML).unwrap();
        let local_prof = cfg.get("local").unwrap();
        let cli_args = AgentArgs {
            profile: "local".into(),
            workspace: PathBuf::from("/home/dev/proj"),
            workspace_ro: false,
            image: None,
            cpus: Some(8),
            ram_mib: None,
            egress: None,
            offline: false,
            local_llm: false,
            mcp_host: "host.containers.internal".into(),
            control_socket: None,
            dry_run: true,
            cmd: vec![],
        };
        let resolved = ResolvedAgentArgs::resolve(&cli_args, local_prof);
        assert_eq!(resolved.cpus, 8);
        assert_eq!(resolved.egress_profile, "offline");
        assert!(resolved.local_llm);

        let mut env = sample_env();
        env.local_llm = resolved.local_llm;
        let spec = build_agent_command(
            &resolved,
            Some(Path::new("/home/dev")),
            Some(Path::new("/run/user/1000")),
            1000,
            &env,
        )
        .unwrap();
        assert!(spec
            .args
            .contains(&"CHINSTRAP_EGRESS_PROFILE=offline".to_string()));
        assert!(spec
            .args
            .contains(&"OPENAI_BASE_URL=http://host.containers.internal:5200/llm/v1".to_string()));
        assert!(spec.args.contains(&"OPENAI_API_KEY=deadbeef".to_string()));

        // --offline overrides dev-default profile
        let dev_prof = cfg.get("claude").unwrap();
        let offline_cli = AgentArgs {
            profile: "claude".into(),
            offline: true,
            ..cli_args
        };
        let resolved_offline = ResolvedAgentArgs::resolve(&offline_cli, dev_prof);
        assert_eq!(resolved_offline.egress_profile, "offline");
        assert_eq!(resolved_offline.cmd, vec!["claude"]);
    }

    #[test]
    fn allows_readonly_crash_bundle_but_blocks_other_runtime_dirs() {
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");

        let mut crash_args =
            sample_args(PathBuf::from("/run/user/1000/chinstrap/crashes/123-app-42"));
        crash_args.workspace_ro = true;
        let spec = build_agent_command(&crash_args, Some(home), Some(rt), 1000, &sample_env())
            .expect("read-only crash bundle should be allowed");
        assert!(spec
            .args
            .contains(&"/run/user/1000/chinstrap/crashes/123-app-42:/workspace:ro,Z".to_string()));

        // Same path read-write must be rejected.
        crash_args.workspace_ro = false;
        assert!(
            build_agent_command(&crash_args, Some(home), Some(rt), 1000, &sample_env()).is_err()
        );

        // Parent crashes dir itself must be rejected even with ro.
        let mut parent_args = sample_args(PathBuf::from("/run/user/1000/chinstrap/crashes"));
        parent_args.workspace_ro = true;
        assert!(
            build_agent_command(&parent_args, Some(home), Some(rt), 1000, &sample_env()).is_err()
        );
    }

    #[test]
    fn refuses_root_uid() {
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");
        assert!(build_agent_command(
            &sample_args(PathBuf::from("/home/dev/proj")),
            Some(home),
            Some(rt),
            0,
            &sample_env(),
        )
        .is_err());
    }

    #[test]
    fn rejects_home_ssh_aws_root_and_runtime_dir_workspaces() {
        let home = Path::new("/home/dev");
        let rt = Path::new("/run/user/1000");
        assert!(build_agent_command(
            &sample_args(PathBuf::from("/home/dev")),
            Some(home),
            Some(rt),
            1000,
            &sample_env()
        )
        .is_err());
        assert!(build_agent_command(
            &sample_args(PathBuf::from("/home/dev/.ssh")),
            Some(home),
            Some(rt),
            1000,
            &sample_env()
        )
        .is_err());
        assert!(build_agent_command(
            &sample_args(PathBuf::from("/home/dev/.aws/sso")),
            Some(home),
            Some(rt),
            1000,
            &sample_env()
        )
        .is_err());
        assert!(build_agent_command(
            &sample_args(PathBuf::from("/run/user/1000/chinstrap")),
            Some(home),
            Some(rt),
            1000,
            &sample_env()
        )
        .is_err());
        assert!(build_agent_command(
            &sample_args(PathBuf::from("/")),
            Some(home),
            Some(rt),
            1000,
            &sample_env()
        )
        .is_err());
    }

    #[test]
    fn rewrites_loopback_mcp_urls_for_passt_guest() {
        assert_eq!(
            rewrite_mcp_url_for_guest("http://127.0.0.1:5200/mcp", "host.containers.internal")
                .unwrap(),
            "http://host.containers.internal:5200/mcp"
        );
        assert_eq!(
            rewrite_mcp_url_for_guest("http://localhost:5234/mcp", "169.254.1.2").unwrap(),
            "http://169.254.1.2:5234/mcp"
        );
        assert_eq!(
            rewrite_mcp_url_for_guest("http://[::1]:5200/mcp", "host.containers.internal").unwrap(),
            "http://host.containers.internal:5200/mcp"
        );
        assert_eq!(
            rewrite_mcp_url_for_guest("http://127.0.0.1:5200/mcp", "fd00::1").unwrap(),
            "http://[fd00::1]:5200/mcp"
        );
        assert_eq!(
            rewrite_mcp_url_for_guest(
                "http://custom.internal:8080/mcp",
                "host.containers.internal"
            )
            .unwrap(),
            "http://custom.internal:8080/mcp"
        );
    }
}
