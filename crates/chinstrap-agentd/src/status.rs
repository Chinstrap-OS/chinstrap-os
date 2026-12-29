//! Human-readable and Waybar JSON status formatters for `chinstrap-agentd status`.

use crate::approval::ApprovalRequest;
use crate::registry::SandboxContext;
use serde::{Deserialize, Serialize};
use std::fmt::Write;

/// Waybar custom module JSON payload (`return-type: "json"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaybarOutput {
    pub text: String,
    pub tooltip: String,
    pub class: String,
}

/// Format active sandboxes and pending approvals for Waybar JSON output.
pub fn format_waybar_status(
    sandboxes: &[SandboxContext],
    approvals: &[ApprovalRequest],
) -> WaybarOutput {
    let class = if !approvals.is_empty() {
        "attention"
    } else if !sandboxes.is_empty() {
        "active"
    } else {
        "idle"
    };

    let total_blocked: u64 = sandboxes.iter().map(|s| s.blocked_egress_count).sum();
    let text = match (!approvals.is_empty(), total_blocked > 0) {
        (true, true) => format!(
            "🛡 {} !{} ⛔{}",
            sandboxes.len(),
            approvals.len(),
            total_blocked
        ),
        (true, false) => format!("🛡 {} !{}", sandboxes.len(), approvals.len()),
        (false, true) => format!("🛡 {} ⛔{}", sandboxes.len(), total_blocked),
        (false, false) => format!("🛡 {}", sandboxes.len()),
    };

    let tooltip = if sandboxes.is_empty() && approvals.is_empty() {
        "Chinstrap: no active sandboxes".to_string()
    } else {
        let mut lines = Vec::new();
        for sb in sandboxes {
            let ws = sb
                .workspace
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "no workspace".to_string());
            let egress_note = match (sb.egress_profile.as_deref(), sb.blocked_egress_count) {
                (Some(prof), 0) => format!(" [egress:{prof}]"),
                (Some(prof), n) => format!(" [egress:{prof}, blocked:{n}]"),
                (None, 0) => String::new(),
                (None, n) => format!(" [blocked:{n}]"),
            };
            if let Some(app_id) = sb.app_id.as_deref() {
                lines.push(format!(
                    "[{}] {} ({app_id}) — {ws}{egress_note}",
                    sb.kind, sb.image
                ));
            } else {
                lines.push(format!("[{}] {} — {ws}{egress_note}", sb.kind, sb.image));
            }
        }
        if !approvals.is_empty() {
            lines.push(format!("Pending approvals ({}):", approvals.len()));
            for req in approvals {
                lines.push(format!(
                    "- {}: {} — {}",
                    req.request_id, req.target_file, req.summary
                ));
            }
        }
        lines.join("\n")
    };

    WaybarOutput {
        text,
        tooltip,
        class: class.to_string(),
    }
}

/// Format an offline Waybar payload when `chinstrap-agentd` is unreachable.
pub fn format_waybar_offline(reason: &str) -> WaybarOutput {
    WaybarOutput {
        text: "🛡 off".to_string(),
        tooltip: format!("chinstrap-agentd offline: {reason}"),
        class: "offline".to_string(),
    }
}

/// Format a human-readable status table of active sandboxes and pending approvals.
pub fn format_human_status(sandboxes: &[SandboxContext], approvals: &[ApprovalRequest]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Active sandboxes: {}", sandboxes.len());
    if sandboxes.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        let _ = writeln!(
            out,
            "  {:<12} {:<6} {:<12} {:<7} {:<32} WORKSPACE",
            "INSTANCE", "KIND", "EGRESS", "BLOCKED", "IMAGE"
        );
        for sb in sandboxes {
            let short_id = if sb.instance_id.len() > 10 {
                &sb.instance_id[..10]
            } else {
                &sb.instance_id
            };
            let egress = sb.egress_profile.as_deref().unwrap_or("-");
            let ws = sb
                .workspace
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "-".to_string());
            let _ = writeln!(
                out,
                "  {:<12} {:<6} {:<12} {:<7} {:<32} {}",
                short_id, sb.kind, egress, sb.blocked_egress_count, sb.image, ws
            );
        }
    }

    let _ = writeln!(out, "\nPending approvals: {}", approvals.len());
    if approvals.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for req in approvals {
            let _ = writeln!(
                out,
                "  {}  ~/.config/{}  — {}",
                req.request_id, req.target_file, req.summary
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::SandboxKind;
    use std::path::PathBuf;

    fn sample_agent() -> SandboxContext {
        SandboxContext {
            instance_id: "11111111-2222-3333-4444-555555555555".into(),
            kind: SandboxKind::Agent,
            app_id: None,
            image: "ghcr.io/chinstrap-os/agent:latest".into(),
            workspace: Some(PathBuf::from("/home/dev/repo")),
            started_at: 100,
            container_name: Some("chinstrap-agent-1111".into()),
            pid: Some(1234),
            egress_profile: Some("dev-default".into()),
            blocked_egress_count: 3,
        }
    }

    fn sample_gui() -> SandboxContext {
        SandboxContext {
            instance_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            kind: SandboxKind::Gui,
            app_id: Some("org.example.Editor".into()),
            image: "ghcr.io/chinstrap-os/editor:latest".into(),
            workspace: None,
            started_at: 200,
            container_name: Some("chinstrap-gui-aaaa".into()),
            pid: Some(5678),
            egress_profile: None,
            blocked_egress_count: 0,
        }
    }

    fn sample_approval() -> ApprovalRequest {
        ApprovalRequest {
            request_id: "req-1".into(),
            instance_id: "11111111-2222-3333-4444-555555555555".into(),
            image: "ghcr.io/chinstrap-os/agent:latest".into(),
            target_file: "niri/config.kdl".into(),
            summary: "Adjust gaps to 12px".into(),
            unified_diff: "--- a/niri/config.kdl\n+++ b/niri/config.kdl\n".into(),
        }
    }

    #[test]
    fn waybar_idle_state() {
        let out = format_waybar_status(&[], &[]);
        assert_eq!(out.class, "idle");
        assert_eq!(out.text, "🛡 0");
        assert_eq!(out.tooltip, "Chinstrap: no active sandboxes");

        let json_line = serde_json::to_string(&out).unwrap();
        assert!(!json_line.contains('\n'));
    }

    #[test]
    fn waybar_active_state() {
        let sandboxes = vec![sample_agent(), sample_gui()];
        let out = format_waybar_status(&sandboxes, &[]);
        assert_eq!(out.class, "active");
        assert_eq!(out.text, "🛡 2 ⛔3");
        assert!(out
            .tooltip
            .contains("[agent] ghcr.io/chinstrap-os/agent:latest — /home/dev/repo [egress:dev-default, blocked:3]"));
        assert!(out.tooltip.contains(
            "[gui] ghcr.io/chinstrap-os/editor:latest (org.example.Editor) — no workspace"
        ));

        let json_line = serde_json::to_string(&out).unwrap();
        assert!(!json_line.contains('\n'));
    }

    #[test]
    fn waybar_attention_state() {
        let sandboxes = vec![sample_agent()];
        let approvals = vec![sample_approval()];
        let out = format_waybar_status(&sandboxes, &approvals);
        assert_eq!(out.class, "attention");
        assert_eq!(out.text, "🛡 1 !1 ⛔3");
        assert!(out.tooltip.contains("Pending approvals (1):"));
        assert!(out.tooltip.contains("niri/config.kdl"));
        assert!(out.tooltip.contains("Adjust gaps to 12px"));

        let json_line = serde_json::to_string(&out).unwrap();
        assert!(!json_line.contains('\n'));
    }

    #[test]
    fn waybar_offline_state() {
        let out = format_waybar_offline("connection refused");
        assert_eq!(out.class, "offline");
        assert!(out.tooltip.contains("connection refused"));
    }

    #[test]
    fn human_status_formats_tables() {
        let text = format_human_status(&[sample_agent()], &[sample_approval()]);
        assert!(text.contains("Active sandboxes: 1"));
        assert!(text.contains("agent"));
        assert!(text.contains("dev-default"));
        assert!(text.contains("3"));
        assert!(text.contains("/home/dev/repo"));
        assert!(text.contains("Pending approvals: 1"));
        assert!(text.contains("req-1"));
    }
}
