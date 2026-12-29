//! `systemd-coredump` journald listener, sanitized staging, desktop notifications,
//! and ephemeral read-only crash-triage sandbox launcher.

use crate::control::{send_control_request, ControlRequest};
use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zbus::zvariant::Value as ZValue;
use zbus::{Connection, Proxy};

/// Journald `MESSAGE_ID` emitted by `systemd-coredump`.
pub const COREDUMP_MESSAGE_ID: &str = "fc2e22bc6ee647b6b90729ab34a250b1";

/// Maximum size of `coredump-info.txt` staged for forensic triage (256 KiB).
pub const MAX_COREDUMP_INFO_BYTES: usize = 256 * 1024;

/// Default backoff steps when restarting the `journalctl` follower.
const RESTART_BACKOFF_SECS: &[u64] = &[2, 5, 15, 30];

/// Notification action wait timeout before dropping the D-Bus listener.
const NOTIFICATION_WAIT_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for `coredumpctl info <pid>`.
const COREDUMPCTL_TIMEOUT: Duration = Duration::from_secs(10);

/// Structured metadata extracted from a `systemd-coredump` journald JSON event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashEvent {
    pub crash_id: String,
    pub pid: u32,
    pub comm: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Resolve the default staging root (`$XDG_RUNTIME_DIR/chinstrap/crashes`).
pub fn resolve_crashes_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.trim().is_empty() {
            return PathBuf::from(runtime_dir)
                .join("chinstrap")
                .join("crashes");
        }
    }
    PathBuf::from("/tmp/chinstrap-crashes")
}

/// Extract a journald field that may be encoded as a string, integer, or UTF-8 byte array.
fn extract_journal_string(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let val = obj.get(key)?;
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Array(arr) => {
            let bytes: Option<Vec<u8>> = arr
                .iter()
                .map(|item| item.as_u64().and_then(|v| u8::try_from(v).ok()))
                .collect();
            let s = String::from_utf8_lossy(&bytes?).trim().to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        }
        _ => None,
    }
}

/// Sanitize a process name for inclusion in a `crash_id`.
fn sanitize_comm_for_id(comm: &str) -> String {
    let mut out = String::new();
    for ch in comm.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed
    }
}

/// Parse a single JSON line from `journalctl --output=json` into a [`CrashEvent`].
///
/// Returns `Ok(None)` if the line is empty or lacks a valid `COREDUMP_PID`.
pub fn parse_journal_coredump_line(line: &str) -> Result<Option<CrashEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: Value =
        serde_json::from_str(trimmed).context("failed to parse journald JSON line")?;
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };

    let Some(pid_str) = extract_journal_string(obj, "COREDUMP_PID") else {
        return Ok(None);
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return Ok(None);
    };
    if pid == 0 {
        return Ok(None);
    }

    let comm = extract_journal_string(obj, "COREDUMP_COMM").unwrap_or_else(|| "unknown".into());
    let exe = extract_journal_string(obj, "COREDUMP_EXE");
    let signal_name = extract_journal_string(obj, "COREDUMP_SIGNAL_NAME")
        .or_else(|| extract_journal_string(obj, "COREDUMP_SIGNAL"));
    let timestamp = extract_journal_string(obj, "COREDUMP_TIMESTAMP")
        .or_else(|| extract_journal_string(obj, "__REALTIME_TIMESTAMP"));
    let user_unit = extract_journal_string(obj, "COREDUMP_USER_UNIT");
    let message = extract_journal_string(obj, "MESSAGE");

    let ts_component = timestamp
        .as_deref()
        .map(|s| {
            let digits: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).take(20).collect();
            if digits.is_empty() {
                current_unix_secs().to_string()
            } else {
                digits
            }
        })
        .unwrap_or_else(|| current_unix_secs().to_string());

    let comm_component = sanitize_comm_for_id(&comm);
    let crash_id = format!("{ts_component}-{comm_component}-{pid}");

    Ok(Some(CrashEvent {
        crash_id,
        pid,
        comm,
        exe,
        signal_name,
        timestamp,
        user_unit,
        message,
    }))
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Return `true` if the crash originated from `chinstrap-agentd` itself.
pub fn is_self_crash(event: &CrashEvent) -> bool {
    if event.comm == "chinstrap-agentd" {
        return true;
    }
    if let Some(exe) = event.exe.as_deref() {
        if exe == "chinstrap-agentd" || exe.ends_with("/chinstrap-agentd") {
            return true;
        }
    }
    event.user_unit.as_deref() == Some("chinstrap-agentd.service")
}

/// Validate that a `crash_id` is safe to join onto `crashes_dir` without traversal.
pub fn validate_crash_id(crash_id: &str) -> Result<()> {
    if crash_id.is_empty() || crash_id.len() > 128 {
        bail!("invalid crash_id length: must be 1..=128 characters");
    }
    if crash_id.starts_with('.') || crash_id.contains("..") {
        bail!("invalid crash_id '{crash_id}': path traversal sequences are forbidden");
    }
    if !crash_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        bail!("invalid crash_id '{crash_id}': only [A-Za-z0-9._-] are permitted");
    }
    Ok(())
}

/// Returns `true` if an env var key likely holds credentials or secrets.
fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    const SENSITIVE_SUBSTRINGS: &[&str] = &[
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "APIKEY",
        "AUTH",
        "CREDENTIAL",
        "PRIVATE_KEY",
        "AWS_",
        "COOKIE",
        "BEARER",
    ];
    SENSITIVE_SUBSTRINGS.iter().any(|pat| upper.contains(pat))
}

fn redact_header_value(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    for header in ["authorization:", "proxy-authorization:"] {
        if let Some(pos) = lower.find(header) {
            let prefix_end = pos + header.len();
            return Some(format!("{} [REDACTED]", &line[..prefix_end]));
        }
    }
    None
}

fn scrub_env_kv_line(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();
    let indent = &line[..indent_len];
    let (key, _val) = trimmed.split_once('=')?;
    let key_trimmed = key.trim();
    if !key_trimmed.is_empty()
        && key_trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && is_sensitive_env_key(key_trimmed)
    {
        return Some(format!("{indent}{key_trimmed}=[REDACTED]"));
    }
    None
}

/// Scrub `COREDUMP_ENVIRON` blocks, secret env vars, and auth headers, then truncate to 256 KiB.
pub fn scrub_coredump_info(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_COREDUMP_INFO_BYTES));
    let mut in_environ_block = false;
    let mut environ_marker_emitted = false;

    for line in raw.lines() {
        let trimmed = line.trim_start();

        if in_environ_block {
            // `coredumpctl info` indents continuation lines; exit block on a non-indented header.
            let is_indented = line.starts_with(' ') || line.starts_with('\t');
            let looks_like_env_item = trimmed.contains('=') && !trimmed.contains(": ");
            if is_indented || looks_like_env_item {
                continue;
            }
            in_environ_block = false;
        }

        if trimmed.starts_with("COREDUMP_ENVIRON=")
            || trimmed.starts_with("COREDUMP_ENVIRON:")
            || trimmed == "COREDUMP_ENVIRON"
            || trimmed.starts_with("Environment:")
            || trimmed.starts_with("Environ:")
        {
            in_environ_block = true;
            if !environ_marker_emitted {
                out.push_str("[REDACTED: COREDUMP_ENVIRON removed by chinstrap-agentd]\n");
                environ_marker_emitted = true;
            }
            continue;
        }

        if let Some(redacted) = redact_header_value(line) {
            out.push_str(&redacted);
            out.push('\n');
            continue;
        }

        if let Some(redacted) = scrub_env_kv_line(line) {
            out.push_str(&redacted);
            out.push('\n');
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    const TRUNCATION_NOTICE: &str = "\n[truncated at 256 KiB by chinstrap-agentd]\n";
    if out.len() > MAX_COREDUMP_INFO_BYTES {
        let target = MAX_COREDUMP_INFO_BYTES.saturating_sub(TRUNCATION_NOTICE.len());
        let mut end = target;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push_str(TRUNCATION_NOTICE);
    }

    out
}

/// Write sanitized `crash-summary.json` and `coredump-info.txt` into a `0700` staging directory.
pub async fn stage_crash_bundle(
    crashes_dir: &Path,
    event: &CrashEvent,
    raw_coredump_info: &str,
) -> Result<PathBuf> {
    validate_crash_id(&event.crash_id)?;

    tokio::fs::create_dir_all(crashes_dir)
        .await
        .with_context(|| format!("failed to create crashes dir {}", crashes_dir.display()))?;
    std::fs::set_permissions(crashes_dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to chmod crashes dir {}", crashes_dir.display()))?;

    let crash_dir = crashes_dir.join(&event.crash_id);
    tokio::fs::create_dir_all(&crash_dir)
        .await
        .with_context(|| format!("failed to create crash dir {}", crash_dir.display()))?;
    std::fs::set_permissions(&crash_dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to chmod crash dir {}", crash_dir.display()))?;

    let summary_path = crash_dir.join("crash-summary.json");
    let summary_json = serde_json::to_string_pretty(event)?;
    tokio::fs::write(&summary_path, summary_json)
        .await
        .with_context(|| format!("failed to write {}", summary_path.display()))?;
    std::fs::set_permissions(&summary_path, std::fs::Permissions::from_mode(0o600))?;

    let info_path = crash_dir.join("coredump-info.txt");
    let scrubbed = scrub_coredump_info(raw_coredump_info);
    tokio::fs::write(&info_path, scrubbed)
        .await
        .with_context(|| format!("failed to write {}", info_path.display()))?;
    std::fs::set_permissions(&info_path, std::fs::Permissions::from_mode(0o600))?;

    Ok(crash_dir)
}

async fn collect_coredump_info(pid: u32) -> String {
    let fut = Command::new("coredumpctl")
        .args(["info", "--no-pager", &pid.to_string()])
        .output();

    match tokio::time::timeout(COREDUMPCTL_TIMEOUT, fut).await {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if output.status.success() && !stdout.trim().is_empty() {
                stdout.into_owned()
            } else if !stdout.trim().is_empty() || !stderr.trim().is_empty() {
                format!(
                    "coredumpctl info exited with {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    output.status
                )
            } else {
                format!(
                    "coredumpctl info exited with {} with no output for PID {pid}\n",
                    output.status
                )
            }
        }
        Ok(Err(err)) => format!("failed to execute coredumpctl info for PID {pid}: {err}\n"),
        Err(_) => format!("coredumpctl info timed out for PID {pid}\n"),
    }
}

/// Build the initial triage prompt injected into the ephemeral forensic microVM.
pub fn build_triage_prompt(crash_id: &str) -> String {
    format!(
        "A host process crashed (crash_id={crash_id}). Read /usr/share/chinstrap/skills/crash-triage.md, \
         /workspace/crash-summary.json, and /workspace/coredump-info.txt (mounted read-only). \
         Identify the likely root cause grounded in the observed logs/backtrace and propose a concrete \
         fix or draft an upstream bug report."
    )
}

/// Build `chinstrap-run` CLI arguments for launching an ephemeral read-only crash triage microVM.
pub fn build_triage_run_args(crash_dir: &Path, profile: &str, crash_id: &str) -> Vec<String> {
    let prompt = build_triage_prompt(crash_id);
    vec![
        "agent".to_string(),
        "--profile".to_string(),
        profile.to_string(),
        "--workspace".to_string(),
        crash_dir.display().to_string(),
        "--workspace-ro".to_string(),
        "--".to_string(),
        "sh".to_string(),
        "-lc".to_string(),
        format!(
            "echo \"=== Chinstrap Crash Triage ({crash_id}) ===\"; \
             echo \"Prompt: {prompt}\"; \
             echo; \
             if command -v cat >/dev/null 2>&1; then cat /workspace/crash-summary.json; echo; fi; \
             exec \"${{SHELL:-/bin/sh}}\""
        ),
    ]
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_terminal_command() -> Option<String> {
    if let Ok(explicit) = std::env::var("CHINSTRAP_TERMINAL") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    for term in ["cosmic-term", "foot", "alacritty", "kitty"] {
        if find_in_path(term).is_some() {
            return Some(term.to_string());
        }
    }
    None
}

/// Validate a staged crash bundle and spawn an ephemeral read-only triage microVM.
pub async fn launch_crash_triage(
    crashes_dir: &Path,
    crash_id: &str,
    profile: &str,
) -> Result<PathBuf> {
    validate_crash_id(crash_id)?;
    let crash_dir = crashes_dir.join(crash_id);
    let summary_path = crash_dir.join("crash-summary.json");
    if !crash_dir.is_dir() || !summary_path.is_file() {
        bail!(
            "crash bundle '{}' not found in {}",
            crash_id,
            crashes_dir.display()
        );
    }

    let prompt = build_triage_prompt(crash_id);
    let run_args = build_triage_run_args(&crash_dir, profile, crash_id);

    let mut cmd = if let Some(terminal) = resolve_terminal_command() {
        let mut c = Command::new(&terminal);
        c.arg("-e").arg("chinstrap-run").args(&run_args);
        c
    } else {
        let mut c = Command::new("chinstrap-run");
        c.args(&run_args);
        c
    };

    cmd.env("CHINSTRAP_INITIAL_PROMPT", &prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    cmd.spawn().with_context(|| {
        format!(
            "failed to spawn crash triage sandbox for '{crash_id}' (profile '{profile}')"
        )
    })?;

    info!(
        crash_id = %crash_id,
        crash_dir = %crash_dir.display(),
        profile = %profile,
        "launched read-only crash triage microVM"
    );

    Ok(crash_dir)
}

/// Run the background `journalctl` coredump follower until `ct` is cancelled.
pub async fn run_crash_watcher(
    crashes_dir: PathBuf,
    triage_profile: String,
    control_socket: PathBuf,
    ct: CancellationToken,
) {
    let mut attempt = 0usize;
    let message_filter = format!("MESSAGE_ID={COREDUMP_MESSAGE_ID}");

    loop {
        if ct.is_cancelled() {
            break;
        }

        let spawn_res = Command::new("journalctl")
            .args([
                "--follow",
                "--output=json",
                "--lines=0",
                &message_filter,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();

        let mut child = match spawn_res {
            Ok(c) => {
                attempt = 0;
                info!("crash_watcher following systemd-coredump journal events");
                c
            }
            Err(err) => {
                let wait_secs =
                    RESTART_BACKOFF_SECS[attempt.min(RESTART_BACKOFF_SECS.len() - 1)];
                attempt = attempt.saturating_add(1);
                warn!(
                    error = %err,
                    retry_in_secs = wait_secs,
                    "failed to spawn journalctl; retrying later"
                );
                tokio::select! {
                    () = ct.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(wait_secs)) => continue,
                }
            }
        };

        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            let wait_secs = RESTART_BACKOFF_SECS[attempt.min(RESTART_BACKOFF_SECS.len() - 1)];
            attempt = attempt.saturating_add(1);
            tokio::select! {
                () = ct.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(wait_secs)) => continue,
            }
        };

        let mut lines = BufReader::new(stdout).lines();
        loop {
            tokio::select! {
                () = ct.cancelled() => {
                    let _ = child.kill().await;
                    return;
                }
                line_res = lines.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            match parse_journal_coredump_line(&line) {
                                Ok(Some(event)) => {
                                    if is_self_crash(&event) {
                                        info!(
                                            pid = event.pid,
                                            comm = %event.comm,
                                            "ignoring self-crash from chinstrap-agentd"
                                        );
                                        continue;
                                    }
                                    let crashes_dir = crashes_dir.clone();
                                    let control_socket = control_socket.clone();
                                    let _triage_profile = triage_profile.clone();
                                    let notify_ct = ct.clone();
                                    tokio::spawn(async move {
                                        let raw_info = collect_coredump_info(event.pid).await;
                                        match stage_crash_bundle(&crashes_dir, &event, &raw_info).await {
                                            Ok(dir) => {
                                                info!(
                                                    crash_id = %event.crash_id,
                                                    pid = event.pid,
                                                    comm = %event.comm,
                                                    signal = ?event.signal_name,
                                                    staged_dir = %dir.display(),
                                                    "staged sanitized crash bundle"
                                                );
                                                notify_and_handle_action(event, control_socket, notify_ct).await;
                                            }
                                            Err(err) => {
                                                warn!(
                                                    crash_id = %event.crash_id,
                                                    error = %err,
                                                    "failed to stage crash bundle"
                                                );
                                            }
                                        }
                                    });
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    warn!(error = %err, "ignoring malformed journald coredump line");
                                }
                            }
                        }
                        Ok(None) => {
                            warn!("journalctl stream reached EOF; restarting watcher");
                            break;
                        }
                        Err(err) => {
                            warn!(error = %err, "error reading journalctl output; restarting watcher");
                            break;
                        }
                    }
                }
            }
        }

        let _ = child.wait().await;
        let wait_secs = RESTART_BACKOFF_SECS[attempt.min(RESTART_BACKOFF_SECS.len() - 1)];
        attempt = attempt.saturating_add(1);
        tokio::select! {
            () = ct.cancelled() => break,
            () = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
        }
    }
}

async fn notify_and_handle_action(
    event: CrashEvent,
    control_socket: PathBuf,
    ct: CancellationToken,
) {
    let signal_label = event.signal_name.as_deref().unwrap_or("unknown signal");
    let summary = format!("{} crashed ({})", event.comm, signal_label);
    let body = format!(
        "PID {} exited with {}. Click to launch an isolated read-only triage microVM.",
        event.pid, signal_label
    );

    let investigate = match notify_via_dbus(&summary, &body, ct.clone()).await {
        Ok(clicked) => clicked,
        Err(err) => {
            warn!(error = %err, "D-Bus notification failed; falling back to notify-send");
            notify_via_notify_send(&summary, &body, ct).await
        }
    };

    if investigate {
        info!(crash_id = %event.crash_id, "user requested crash triage via notification action");
        if let Err(err) = send_control_request(
            &control_socket,
            &ControlRequest::TriageCrash {
                crash_id: event.crash_id.clone(),
            },
        )
        .await
        {
            warn!(
                crash_id = %event.crash_id,
                error = %err,
                "failed to trigger triage_crash on control.sock"
            );
        }
    }
}

async fn notify_via_dbus(summary: &str, body: &str, ct: CancellationToken) -> Result<bool> {
    let conn = Connection::session()
        .await
        .context("failed to connect to session D-Bus")?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await
    .context("failed to create Notifications D-Bus proxy")?;

    let mut action_stream = proxy
        .receive_signal("ActionInvoked")
        .await
        .context("failed to subscribe to ActionInvoked")?;
    let mut closed_stream = proxy
        .receive_signal("NotificationClosed")
        .await
        .context("failed to subscribe to NotificationClosed")?;

    let actions: Vec<&str> = vec!["investigate", "Investigate with Agent"];
    let hints: HashMap<&str, ZValue<'_>> = HashMap::new();
    let notif_id: u32 = proxy
        .call(
            "Notify",
            &(
                "Chinstrap OS",
                0u32,
                "dialog-error",
                summary,
                body,
                actions,
                hints,
                0i32,
            ),
        )
        .await
        .context("org.freedesktop.Notifications.Notify call failed")?;

    let deadline = tokio::time::sleep(NOTIFICATION_WAIT_TIMEOUT);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            () = ct.cancelled() => return Ok(false),
            () = &mut deadline => return Ok(false),
            maybe_action = action_stream.next() => {
                let Some(msg) = maybe_action else {
                    return Ok(false);
                };
                if let Ok((id, action_key)) = msg.body().deserialize::<(u32, String)>() {
                    if id == notif_id {
                        return Ok(action_key == "investigate");
                    }
                }
            }
            maybe_closed = closed_stream.next() => {
                let Some(msg) = maybe_closed else {
                    return Ok(false);
                };
                if let Ok((id, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                    if id == notif_id {
                        return Ok(false);
                    }
                }
            }
        }
    }
}

async fn notify_via_notify_send(summary: &str, body: &str, ct: CancellationToken) -> bool {
    let fut = Command::new("notify-send")
        .args([
            "--app-name=Chinstrap OS",
            "--icon=dialog-error",
            "--action=investigate=Investigate with Agent",
            summary,
            body,
        ])
        .output();

    tokio::select! {
        () = ct.cancelled() => false,
        res = tokio::time::timeout(NOTIFICATION_WAIT_TIMEOUT, fut) => {
            match res {
                Ok(Ok(output)) if output.status.success() => {
                    String::from_utf8_lossy(&output.stdout).trim() == "investigate"
                }
                Ok(Ok(output)) => {
                    warn!(status = %output.status, "notify-send exited non-zero");
                    false
                }
                Ok(Err(err)) => {
                    warn!(error = %err, "notify-send unavailable");
                    false
                }
                Err(_) => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_journald_coredump_json_strings_and_byte_arrays() {
        let line = json!({
            "MESSAGE_ID": COREDUMP_MESSAGE_ID,
            "COREDUMP_PID": "4242",
            "COREDUMP_COMM": "my-app",
            "COREDUMP_EXE": "/usr/bin/my-app",
            "COREDUMP_SIGNAL_NAME": "SIGSEGV",
            "COREDUMP_TIMESTAMP": "1735400000000000",
            "COREDUMP_USER_UNIT": "my-app.service",
            "MESSAGE": b"Process 4242 (my-app) of user 1000 dumped core.".to_vec(),
        })
        .to_string();

        let event = parse_journal_coredump_line(&line)
            .unwrap()
            .expect("should parse valid coredump event");
        assert_eq!(event.pid, 4242);
        assert_eq!(event.comm, "my-app");
        assert_eq!(event.exe.as_deref(), Some("/usr/bin/my-app"));
        assert_eq!(event.signal_name.as_deref(), Some("SIGSEGV"));
        assert_eq!(event.timestamp.as_deref(), Some("1735400000000000"));
        assert_eq!(event.user_unit.as_deref(), Some("my-app.service"));
        assert_eq!(
            event.message.as_deref(),
            Some("Process 4242 (my-app) of user 1000 dumped core.")
        );
        assert!(event.crash_id.contains("my-app"));
        assert!(event.crash_id.ends_with("-4242"));
        validate_crash_id(&event.crash_id).unwrap();
    }

    #[test]
    fn ignores_non_coredump_lines() {
        assert!(parse_journal_coredump_line("").unwrap().is_none());
        assert!(parse_journal_coredump_line(r#"{"MESSAGE":"hello"}"#)
            .unwrap()
            .is_none());
    }

    #[test]
    fn filters_self_crashes_from_chinstrap_agentd() {
        let base = CrashEvent {
            crash_id: "1-other-100".into(),
            pid: 100,
            comm: "other".into(),
            exe: Some("/usr/bin/other".into()),
            signal_name: Some("SIGABRT".into()),
            timestamp: None,
            user_unit: Some("other.service".into()),
            message: None,
        };
        assert!(!is_self_crash(&base));

        let by_comm = CrashEvent {
            comm: "chinstrap-agentd".into(),
            ..base.clone()
        };
        assert!(is_self_crash(&by_comm));

        let by_exe = CrashEvent {
            exe: Some("/usr/bin/chinstrap-agentd".into()),
            ..base.clone()
        };
        assert!(is_self_crash(&by_exe));

        let by_unit = CrashEvent {
            user_unit: Some("chinstrap-agentd.service".into()),
            ..base
        };
        assert!(is_self_crash(&by_unit));
    }

    #[test]
    fn scrubs_environ_blocks_and_sensitive_values() {
        let raw = "\
           PID: 4242 (demo)
    Executable: /usr/bin/demo
COREDUMP_ENVIRON=
  OPENAI_API_KEY=sk-super-secret
  HOME=/home/dev
Message: Process dumped core
AWS_SECRET_ACCESS_KEY=topsecretvalue
API_TOKEN=tok_123456
Authorization: Bearer abcdef123456
Proxy-Authorization: Basic c2VjcmV0
SAFE_SETTING=enabled
";
        let scrubbed = scrub_coredump_info(raw);
        assert!(scrubbed.contains("[REDACTED: COREDUMP_ENVIRON removed by chinstrap-agentd]"));
        assert!(!scrubbed.contains("sk-super-secret"));
        assert!(!scrubbed.contains("topsecretvalue"));
        assert!(!scrubbed.contains("tok_123456"));
        assert!(!scrubbed.contains("abcdef123456"));
        assert!(!scrubbed.contains("c2VjcmV0"));
        assert!(scrubbed.contains("AWS_SECRET_ACCESS_KEY=[REDACTED]"));
        assert!(scrubbed.contains("API_TOKEN=[REDACTED]"));
        assert!(scrubbed.contains("Authorization: [REDACTED]"));
        assert!(scrubbed.contains("Proxy-Authorization: [REDACTED]"));
        assert!(scrubbed.contains("SAFE_SETTING=enabled"));
        assert!(scrubbed.contains("PID: 4242 (demo)"));
    }

    #[test]
    fn truncates_coredump_info_to_256_kib() {
        let huge = "A".repeat(MAX_COREDUMP_INFO_BYTES + 10_000);
        let scrubbed = scrub_coredump_info(&huge);
        assert!(scrubbed.len() <= MAX_COREDUMP_INFO_BYTES);
        assert!(scrubbed.contains("[truncated at 256 KiB by chinstrap-agentd]"));
    }

    #[test]
    fn validates_crash_ids_against_traversal() {
        assert!(validate_crash_id("1735400000-myapp-4242").is_ok());
        assert!(validate_crash_id("").is_err());
        assert!(validate_crash_id("../etc").is_err());
        assert!(validate_crash_id(".hidden").is_err());
        assert!(validate_crash_id("foo/bar").is_err());
        assert!(validate_crash_id("foo\\bar").is_err());
        assert!(validate_crash_id("foo bar").is_err());
    }

    #[tokio::test]
    async fn stages_crash_bundle_with_0700_dirs_and_scrubbed_info() {
        let root = tempfile::tempdir().unwrap();
        let crashes_dir = root.path().join("crashes");
        let event = CrashEvent {
            crash_id: "1735400000-demo-99".into(),
            pid: 99,
            comm: "demo".into(),
            exe: Some("/usr/bin/demo".into()),
            signal_name: Some("SIGSEGV".into()),
            timestamp: Some("1735400000".into()),
            user_unit: None,
            message: Some("dumped core".into()),
        };

        let staged = stage_crash_bundle(
            &crashes_dir,
            &event,
            "PID: 99\nGITHUB_TOKEN=ghp_secret\nStack trace line 1\n",
        )
        .await
        .unwrap();

        assert_eq!(staged, crashes_dir.join("1735400000-demo-99"));
        let mode = std::fs::metadata(&staged).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let root_mode = std::fs::metadata(&crashes_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(root_mode, 0o700);

        let summary_text = std::fs::read_to_string(staged.join("crash-summary.json")).unwrap();
        let parsed: CrashEvent = serde_json::from_str(&summary_text).unwrap();
        assert_eq!(parsed, event);

        let info_text = std::fs::read_to_string(staged.join("coredump-info.txt")).unwrap();
        assert!(!info_text.contains("ghp_secret"));
        assert!(info_text.contains("GITHUB_TOKEN=[REDACTED]"));
        assert!(info_text.contains("Stack trace line 1"));
    }

    #[test]
    fn builds_readonly_triage_run_args() {
        let args = build_triage_run_args(
            Path::new("/run/user/1000/chinstrap/crashes/123-demo-42"),
            "local",
            "123-demo-42",
        );
        assert!(args.contains(&"--profile".to_string()));
        assert!(args.contains(&"local".to_string()));
        assert!(args.contains(&"--workspace-ro".to_string()));
        assert!(args.contains(&"/run/user/1000/chinstrap/crashes/123-demo-42".to_string()));
    }
}
