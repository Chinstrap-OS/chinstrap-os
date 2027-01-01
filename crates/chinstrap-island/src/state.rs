//! Pure UI state machine, morph timing, hit-box layout, and keyboard focus cycle
//! for `chinstrap-island`.

use crate::client::{AgentdHealth, IslandSnapshot};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Fixed surface canvas width (accommodates expanded popover without Wayland resize jitter).
pub const SURFACE_WIDTH: u32 = 460;
/// Maximum surface canvas height supporting approval diff + active sandboxes + media strip.
pub const SURFACE_HEIGHT: u32 = 440;

/// Morph duration matching `DESIGN.md` ("Crisp 120–160ms ease-out state snaps").
pub const MORPH_DURATION: Duration = Duration::from_millis(140);

/// Display expansion state of the Dynamic Island pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandMode {
    Collapsed,
    Hovered,
    Expanded,
}

/// Logical rectangle in surface-local coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// Semantic action bound to an interactive hit target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    ToggleExpand,
    ClosePopover,
    ApproveProposal(String),
    DenyProposal(String),
    KillSandbox(String),
}

/// Positioned interactive control.
#[derive(Debug, Clone, PartialEq)]
pub struct HitBox {
    pub rect: Rect,
    pub action: HitAction,
}

/// Complete computed geometry for one frame (shared by renderer, pointer hit-testing,
/// keyboard focus cycling, and `wl_region` input mask).
#[derive(Debug, Clone, PartialEq)]
pub struct IslandLayout {
    pub card: Rect,
    pub radius: f32,
    pub hit_boxes: Vec<HitBox>,
}

/// Stateful controller driving `chinstrap-island`.
pub struct IslandState {
    pub snapshot: IslandSnapshot,
    pub mode: IslandMode,
    pub pointer_inside: bool,
    pub hovered_action: Option<HitAction>,
    pub focus_index: Option<usize>,
    pub reduced_motion: bool,
    seen_approvals: HashSet<String>,
    anim_from: (f32, f32),
    anim_target: (f32, f32),
    anim_start: Option<Instant>,
    pub current_size: (f32, f32),
}

impl IslandState {
    pub fn new(snapshot: IslandSnapshot, reduced_motion: bool) -> Self {
        let mut seen = HashSet::new();
        for ap in &snapshot.approvals {
            seen.insert(ap.request_id.clone());
        }
        let initial_mode = if !snapshot.approvals.is_empty() {
            IslandMode::Expanded
        } else {
            IslandMode::Collapsed
        };
        let initial_size = target_dimensions(initial_mode, &snapshot);
        Self {
            snapshot,
            mode: initial_mode,
            pointer_inside: false,
            hovered_action: None,
            focus_index: if initial_mode == IslandMode::Expanded {
                Some(0)
            } else {
                None
            },
            reduced_motion,
            seen_approvals: seen,
            anim_from: initial_size,
            anim_target: initial_size,
            anim_start: None,
            current_size: initial_size,
        }
    }

    /// Apply a fresh telemetry snapshot; auto-expands when a new approval proposal arrives.
    pub fn apply_snapshot(&mut self, next: IslandSnapshot, now: Instant) -> bool {
        let mut has_new_approval = false;
        let mut current_ids = HashSet::new();
        for ap in &next.approvals {
            current_ids.insert(ap.request_id.clone());
            if !self.seen_approvals.contains(&ap.request_id) {
                has_new_approval = true;
            }
        }
        self.seen_approvals = current_ids;

        let changed = self.snapshot != next;
        self.snapshot = next;

        if has_new_approval {
            self.set_mode(IslandMode::Expanded, now);
            self.focus_index = Some(0);
            return true;
        }

        // Retarget height gracefully when expanded items appear or disappear.
        let desired = target_dimensions(self.mode, &self.snapshot);
        if (desired.0 - self.anim_target.0).abs() > 0.5
            || (desired.1 - self.anim_target.1).abs() > 0.5
        {
            self.start_morph(desired, now);
            return true;
        }

        changed
    }

    pub fn set_mode(&mut self, next: IslandMode, now: Instant) {
        if self.mode == next {
            return;
        }
        self.mode = next;
        self.hovered_action = None;
        if next == IslandMode::Expanded {
            self.focus_index = Some(0);
        } else {
            self.focus_index = None;
        }
        let desired = target_dimensions(next, &self.snapshot);
        self.start_morph(desired, now);
    }

    pub fn toggle_expand(&mut self, now: Instant) {
        let next = match self.mode {
            IslandMode::Expanded => {
                if self.pointer_inside {
                    IslandMode::Hovered
                } else {
                    IslandMode::Collapsed
                }
            }
            IslandMode::Collapsed | IslandMode::Hovered => IslandMode::Expanded,
        };
        self.set_mode(next, now);
    }

    pub fn set_pointer_inside(&mut self, inside: bool, now: Instant) {
        if self.pointer_inside == inside {
            return;
        }
        self.pointer_inside = inside;
        if self.mode != IslandMode::Expanded {
            let next = if inside {
                IslandMode::Hovered
            } else {
                IslandMode::Collapsed
            };
            self.set_mode(next, now);
        }
        if !inside {
            self.hovered_action = None;
        }
    }

    /// Cycle keyboard focus ring forward/backward through visible interactive buttons.
    pub fn cycle_focus(&mut self, forward: bool) {
        let layout = self.layout();
        let count = layout.hit_boxes.len();
        if count == 0 {
            self.focus_index = None;
            return;
        }
        self.focus_index = Some(match (self.focus_index, forward) {
            (Some(i), true) => (i + 1) % count,
            (Some(i), false) => (i + count - 1) % count,
            (None, true) => 0,
            (None, false) => count - 1,
        });
    }

    /// Return the currently keyboard-focused action, if any.
    pub fn focused_action(&self) -> Option<HitAction> {
        let idx = self.focus_index?;
        let layout = self.layout();
        layout.hit_boxes.get(idx).map(|hb| hb.action.clone())
    }

    /// Advance active ease-out morph animation; returns `true` while still animating.
    pub fn tick_animation(&mut self, now: Instant) -> bool {
        let Some(start) = self.anim_start else {
            return false;
        };
        if self.reduced_motion {
            self.current_size = self.anim_target;
            self.anim_start = None;
            return true;
        }
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        let t = (elapsed / MORPH_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        // Cubic ease-out (crisp atomic snap, zero bouncy overshoot).
        let eased = 1.0 - (1.0 - t).powi(3);
        self.current_size = (
            self.anim_from.0 + (self.anim_target.0 - self.anim_from.0) * eased,
            self.anim_from.1 + (self.anim_target.1 - self.anim_from.1) * eased,
        );
        if t >= 1.0 {
            self.current_size = self.anim_target;
            self.anim_start = None;
        }
        true
    }

    #[cfg(test)]
    pub fn is_animating(&self) -> bool {
        self.anim_start.is_some()
    }

    fn start_morph(&mut self, desired: (f32, f32), now: Instant) {
        if self.reduced_motion {
            self.current_size = desired;
            self.anim_from = desired;
            self.anim_target = desired;
            self.anim_start = None;
            return;
        }
        self.anim_from = self.current_size;
        self.anim_target = desired;
        self.anim_start = Some(now);
    }

    /// Compute the centered pill/popover geometry and hit targets.
    pub fn layout(&self) -> IslandLayout {
        let (w, h) = self.current_size;
        let x = ((SURFACE_WIDTH as f32) - w) * 0.5;
        let y = 2.0;
        let card = Rect { x, y, w, h };

        if self.mode != IslandMode::Expanded {
            return IslandLayout {
                card,
                radius: h * 0.5,
                hit_boxes: vec![HitBox {
                    rect: card,
                    action: HitAction::ToggleExpand,
                }],
            };
        }

        let mut hit_boxes = Vec::new();
        let pad = 16.0;
        let inner_w = (w - pad * 2.0).max(120.0);

        // Close button in top-right of header bar.
        let close_rect = Rect {
            x: x + w - pad - 24.0,
            y: y + 10.0,
            w: 24.0,
            h: 24.0,
        };

        let mut cursor_y = y + 48.0;

        if matches!(self.snapshot.agentd, AgentdHealth::Offline(_)) {
            cursor_y += 56.0;
        }

        if let Some(ap) = self.snapshot.approvals.first() {
            let diff_lines = visible_diff_line_count(&ap.unified_diff);
            let diff_box_h = if diff_lines > 0 {
                (diff_lines as f32) * 16.0 + 16.0
            } else {
                0.0
            };
            // Header + target + summary + diff box + button row
            let btn_y = cursor_y + 62.0 + diff_box_h;
            let apply_rect = Rect {
                x: x + pad,
                y: btn_y,
                w: 148.0,
                h: 28.0,
            };
            let deny_rect = Rect {
                x: x + pad + 156.0,
                y: btn_y,
                w: 64.0,
                h: 28.0,
            };
            // Keyboard focus order puts primary action first, then Deny.
            hit_boxes.push(HitBox {
                rect: apply_rect,
                action: HitAction::ApproveProposal(ap.request_id.clone()),
            });
            hit_boxes.push(HitBox {
                rect: deny_rect,
                action: HitAction::DenyProposal(ap.request_id.clone()),
            });
            cursor_y = btn_y + 52.0;
        }

        // Sandbox rows section header
        cursor_y += 24.0;
        if !self.snapshot.sandboxes.is_empty() {
            for sb in self.snapshot.sandboxes.iter().take(3) {
                let kill_rect = Rect {
                    x: x + pad + inner_w - 76.0,
                    y: cursor_y + 6.0,
                    w: 76.0,
                    h: 24.0,
                };
                hit_boxes.push(HitBox {
                    rect: kill_rect,
                    action: HitAction::KillSandbox(sb.instance_id.clone()),
                });
                cursor_y += 42.0;
            }
        }

        hit_boxes.push(HitBox {
            rect: close_rect,
            action: HitAction::ClosePopover,
        });

        IslandLayout {
            card,
            radius: 8.0,
            hit_boxes,
        }
    }
}

/// Number of diff lines shown inside the compact inline preview well.
pub fn visible_diff_line_count(diff: &str) -> usize {
    diff.lines()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .count()
}

/// Target `(width, height)` for each mode based on live snapshot contents.
pub fn target_dimensions(mode: IslandMode, snapshot: &IslandSnapshot) -> (f32, f32) {
    match mode {
        IslandMode::Collapsed => {
            let mut w: f32 = 178.0;
            if snapshot.total_blocked_egress() > 0 {
                w += 30.0;
            }
            if let Some(media) = snapshot.media.as_ref() {
                w += 24.0 + (media.title.chars().count().min(18) as f32) * 6.0;
            }
            if !snapshot.approvals.is_empty() {
                w += 28.0;
            }
            (w.min(SURFACE_WIDTH as f32 - 16.0), 34.0)
        }
        IslandMode::Hovered => {
            let mut w: f32 = 310.0;
            if snapshot.media.is_some() {
                w += 68.0;
            }
            (w.min(SURFACE_WIDTH as f32 - 16.0), 38.0)
        }
        IslandMode::Expanded => {
            let w = 440.0;
            let mut h = 48.0; // header
            if matches!(snapshot.agentd, AgentdHealth::Offline(_)) {
                h += 56.0;
            }
            if let Some(ap) = snapshot.approvals.first() {
                let diff_lines = visible_diff_line_count(&ap.unified_diff);
                let diff_box_h = if diff_lines > 0 {
                    (diff_lines as f32) * 16.0 + 16.0
                } else {
                    0.0
                };
                h += 62.0 + diff_box_h + 52.0;
            }
            h += 24.0; // sandboxes header
            if snapshot.sandboxes.is_empty() {
                h += 32.0;
            } else {
                h += (snapshot.sandboxes.len().min(3) as f32) * 42.0;
            }
            if snapshot.media.is_some() {
                h += 36.0;
            }
            h += 14.0; // bottom padding
            (w, h.min(SURFACE_HEIGHT as f32))
        }
    }
}

/// Deterministic single-line truncation with ellipsis (no multi-line pill wrapping).
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars <= 1 {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ApprovalInfo, LlmStatus, SandboxInfo};

    fn sample_snapshot(with_approval: bool) -> IslandSnapshot {
        IslandSnapshot {
            agentd: AgentdHealth::Online,
            sandboxes: vec![SandboxInfo {
                instance_id: "11111111-2222-3333-4444-555555555555".into(),
                kind: "agent".into(),
                app_id: None,
                image: "ghcr.io/chinstrap-os/agent-claude:latest".into(),
                workspace: Some("/home/dev/chinstrap-os".into()),
                egress_profile: Some("dev-default".into()),
                blocked_egress_count: 1,
            }],
            approvals: if with_approval {
                vec![ApprovalInfo {
                    request_id: "req-1".into(),
                    instance_id: "11111111-2222-3333-4444-555555555555".into(),
                    image: "ghcr.io/chinstrap-os/agent-claude:latest".into(),
                    target_file: "niri/config.kdl".into(),
                    summary: "Set gaps to 12px".into(),
                    unified_diff:
                        "--- a/niri/config.kdl\n+++ b/niri/config.kdl\n-gaps 8\n+gaps 12\n".into(),
                }]
            } else {
                Vec::new()
            },
            llm: LlmStatus::Running,
            media: None,
            dark_theme: true,
        }
    }

    #[test]
    fn new_approval_auto_expands_and_populates_focus_cycle() {
        let now = Instant::now();
        let mut state = IslandState::new(sample_snapshot(false), true);
        assert_eq!(state.mode, IslandMode::Collapsed);

        let changed = state.apply_snapshot(sample_snapshot(true), now);
        assert!(changed);
        assert_eq!(state.mode, IslandMode::Expanded);
        assert_eq!(
            state.focused_action(),
            Some(HitAction::ApproveProposal("req-1".into()))
        );

        state.cycle_focus(true);
        assert_eq!(
            state.focused_action(),
            Some(HitAction::DenyProposal("req-1".into()))
        );

        state.cycle_focus(true);
        assert_eq!(
            state.focused_action(),
            Some(HitAction::KillSandbox(
                "11111111-2222-3333-4444-555555555555".into()
            ))
        );

        state.cycle_focus(true);
        assert_eq!(state.focused_action(), Some(HitAction::ClosePopover));
    }

    #[test]
    fn morph_animation_interpolates_and_respects_reduced_motion() {
        let now = Instant::now();
        let mut state = IslandState::new(sample_snapshot(false), false);
        let collapsed_h = state.current_size.1;
        state.set_mode(IslandMode::Expanded, now);
        assert!(state.is_animating());

        state.tick_animation(now + Duration::from_millis(70));
        assert!(state.current_size.1 > collapsed_h);
        assert!(state.current_size.1 < state.anim_target.1);

        state.tick_animation(now + MORPH_DURATION);
        assert!(!state.is_animating());
        assert_eq!(state.current_size, state.anim_target);
    }

    #[test]
    fn truncate_chars_adds_single_ellipsis() {
        assert_eq!(truncate_chars("short", 10), "short");
        assert_eq!(truncate_chars("abcdefghijkl", 6), "abcde…");
    }
}
