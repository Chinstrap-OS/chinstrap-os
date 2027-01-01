//! Anti-aliased vector and TrueType renderer for `chinstrap-island` using
//! `tiny-skia` and `ab_glyph` with exact `DESIGN.md` Dark & Light tokens.
//!
//! Zero emoji glyphs: every icon is drawn with consistent 1.5px geometric strokes.

use crate::client::{AgentdHealth, LlmStatus};
use crate::state::{
    truncate_chars, HitAction, IslandLayout, IslandMode, IslandState, Rect, SURFACE_HEIGHT,
    SURFACE_WIDTH,
};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use std::path::Path;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

/// Resolved RGBA palette from `DESIGN.md` (dark-first, light supported).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg_basalt: Color,
    pub surface_slate: Color,
    pub border_strap: Color,
    pub text_ice: Color,
    pub text_mist: Color,
    pub accent_sky: Color,
    pub on_accent: Color,
    pub status_mint: Color,
    pub status_amber: Color,
    pub status_coral: Color,
    pub diff_add_bg: Color,
    pub diff_del_bg: Color,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            bg_basalt: rgb(0x11, 0x15, 0x1B, 0xF5),
            surface_slate: rgb(0x19, 0x20, 0x2A, 0xFA),
            border_strap: rgb(0x2C, 0x36, 0x46, 0xFF),
            text_ice: rgb(0xED, 0xF2, 0xF7, 0xFF),
            text_mist: rgb(0x98, 0xA6, 0xB8, 0xFF),
            accent_sky: rgb(0x51, 0xA2, 0xDA, 0xFF),
            on_accent: rgb(0x11, 0x15, 0x1B, 0xFF),
            status_mint: rgb(0x4F, 0xD1, 0xC5, 0xFF),
            status_amber: rgb(0xF6, 0xAD, 0x55, 0xFF),
            status_coral: rgb(0xF5, 0x65, 0x65, 0xFF),
            diff_add_bg: rgb(0x4F, 0xD1, 0xC5, 0x22),
            diff_del_bg: rgb(0xF5, 0x65, 0x65, 0x22),
        }
    }

    pub fn light() -> Self {
        Self {
            bg_basalt: rgb(0xF6, 0xF8, 0xFA, 0xF7),
            surface_slate: rgb(0xFF, 0xFF, 0xFF, 0xFC),
            border_strap: rgb(0xD0, 0xD7, 0xDE, 0xFF),
            text_ice: rgb(0x11, 0x15, 0x1B, 0xFF),
            text_mist: rgb(0x4D, 0x5B, 0x6E, 0xFF),
            accent_sky: rgb(0x1F, 0x6F, 0xA8, 0xFF),
            on_accent: rgb(0xFF, 0xFF, 0xFF, 0xFF),
            status_mint: rgb(0x0F, 0x76, 0x6E, 0xFF),
            status_amber: rgb(0xB4, 0x53, 0x09, 0xFF),
            status_coral: rgb(0xC5, 0x30, 0x30, 0xFF),
            diff_add_bg: rgb(0x0F, 0x76, 0x6E, 0x1A),
            diff_del_bg: rgb(0xC5, 0x30, 0x30, 0x1A),
        }
    }

    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

fn rgb(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(r, g, b, a)
}

/// Discovered system TrueType fonts (`Inter` + `JetBrains Mono` preferred, clean fallbacks).
pub struct LoadedFonts {
    ui_bytes: Option<Vec<u8>>,
    mono_bytes: Option<Vec<u8>>,
}

impl LoadedFonts {
    pub fn load_system() -> Self {
        let ui_candidates = [
            "/usr/share/fonts/rsms-inter-fonts/Inter-Regular.ttf",
            "/usr/share/fonts/rsms-inter-fonts/InterVariable.ttf",
            "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
            "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
        ];
        let mono_candidates = [
            "/usr/share/fonts/jetbrains-mono-fonts/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/jetbrains-mono-fonts/JetBrainsMono[wght].ttf",
            "/usr/share/fonts/adwaita-mono-fonts/AdwaitaMono-Regular.ttf",
            "/usr/share/fonts/google-noto-vf/NotoSansMono[wght].ttf",
            "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
        ];
        Self {
            ui_bytes: read_first_existing(&ui_candidates),
            mono_bytes: read_first_existing(&mono_candidates),
        }
    }

    fn ui(&self) -> Option<FontRef<'_>> {
        self.ui_bytes
            .as_deref()
            .and_then(|b| FontRef::try_from_slice(b).ok())
    }

    fn mono(&self) -> Option<FontRef<'_>> {
        self.mono_bytes
            .as_deref()
            .and_then(|b| FontRef::try_from_slice(b).ok())
            .or_else(|| self.ui())
    }
}

fn read_first_existing(paths: &[&str]) -> Option<Vec<u8>> {
    for p in paths {
        if Path::new(p).is_file() {
            if let Ok(bytes) = std::fs::read(p) {
                return Some(bytes);
            }
        }
    }
    None
}

/// Render the full `chinstrap-island` frame into a transparent RGBA `Pixmap` and return its
/// computed layout for hit-testing and Wayland `wl_region` input masking.
pub fn render_island(state: &IslandState, fonts: &LoadedFonts) -> (Pixmap, IslandLayout) {
    let mut pixmap = Pixmap::new(SURFACE_WIDTH, SURFACE_HEIGHT).expect("non-zero surface size");
    let layout = state.layout();
    let pal = Palette::for_dark(state.snapshot.dark_theme);

    let border_color = if !state.snapshot.approvals.is_empty() {
        pal.status_amber
    } else if matches!(state.snapshot.agentd, AgentdHealth::Offline(_))
        || state.snapshot.total_blocked_egress() > 0
    {
        pal.status_coral
    } else if !state.snapshot.sandboxes.is_empty() {
        pal.status_mint
    } else {
        pal.border_strap
    };

    // Draw outer capsule / popover card once (border defines elevation; no neon glow).
    let fill_color = if state.mode == IslandMode::Expanded {
        pal.surface_slate
    } else {
        pal.bg_basalt
    };
    fill_rounded_rect(&mut pixmap, layout.card, layout.radius, fill_color);
    stroke_rounded_rect(&mut pixmap, layout.card, layout.radius, 1.5, border_color);

    let ui_font = fonts.ui();
    let mono_font = fonts.mono();

    if state.mode != IslandMode::Expanded {
        render_collapsed_pill(
            &mut pixmap,
            state,
            &layout,
            pal,
            ui_font.as_ref(),
            mono_font.as_ref(),
        );
    } else {
        render_expanded_popover(
            &mut pixmap,
            state,
            &layout,
            pal,
            ui_font.as_ref(),
            mono_font.as_ref(),
        );
    }

    (pixmap, layout)
}

fn render_collapsed_pill(
    pixmap: &mut Pixmap,
    state: &IslandState,
    layout: &IslandLayout,
    pal: Palette,
    ui: Option<&FontRef<'_>>,
    mono: Option<&FontRef<'_>>,
) {
    let card = layout.card;
    let cy = card.y + card.h * 0.5;
    let mut x = card.x + 14.0;

    let accent = if !state.snapshot.approvals.is_empty() {
        pal.status_amber
    } else if matches!(state.snapshot.agentd, AgentdHealth::Offline(_)) {
        pal.status_coral
    } else if !state.snapshot.sandboxes.is_empty() {
        pal.status_mint
    } else {
        pal.accent_sky
    };

    // Crisp geometric chinstrap shield mark (no emoji).
    draw_chinstrap_mark(pixmap, x, cy - 6.0, 12.0, accent);
    x += 20.0;

    let primary_label = if matches!(state.snapshot.agentd, AgentdHealth::Offline(_)) {
        "Offline".to_string()
    } else if !state.snapshot.approvals.is_empty() {
        let n = state.snapshot.approvals.len();
        if n == 1 {
            "1 approval".to_string()
        } else {
            format!("{n} approvals")
        }
    } else if !state.snapshot.sandboxes.is_empty() {
        let n = state.snapshot.sandboxes.len();
        if n == 1 {
            "1 VM".to_string()
        } else {
            format!("{n} VMs")
        }
    } else {
        "Idle".to_string()
    };

    let text_color = if !state.snapshot.approvals.is_empty() {
        pal.status_amber
    } else if matches!(state.snapshot.agentd, AgentdHealth::Offline(_)) {
        pal.status_coral
    } else {
        pal.text_ice
    };

    let w = draw_text(pixmap, ui, &primary_label, x, cy + 4.0, 12.0, text_color);
    x += w + 10.0;

    // Single hairline divider.
    fill_rect(
        pixmap,
        Rect {
            x,
            y: cy - 7.0,
            w: 1.0,
            h: 14.0,
        },
        pal.border_strap,
    );
    x += 10.0;

    // Egress profile badge (compact monospace).
    let egress = state.snapshot.primary_egress_profile();
    let egress_w = draw_text(pixmap, mono, egress, x, cy + 3.5, 10.5, pal.text_mist);
    x += egress_w + 8.0;

    // Blocked egress counter if non-zero.
    let blocked = state.snapshot.total_blocked_egress();
    if blocked > 0 {
        draw_block_icon(pixmap, x, cy - 4.5, 9.0, pal.status_coral);
        x += 12.0;
        let bw = draw_text(
            pixmap,
            mono,
            &blocked.to_string(),
            x,
            cy + 3.5,
            10.5,
            pal.status_coral,
        );
        x += bw + 8.0;
    }

    // Local LLM indicator dot.
    let llm_color = match state.snapshot.llm {
        LlmStatus::Running => pal.status_mint,
        LlmStatus::Stopped | LlmStatus::Unknown => pal.border_strap,
    };
    fill_circle(pixmap, x + 3.0, cy, 3.0, llm_color);
    x += 9.0;
    let llm_w = draw_text(pixmap, mono, "LLM", x, cy + 3.5, 10.0, pal.text_mist);
    x += llm_w + 10.0;

    // Optional compact MPRIS media indicator (zero panel clock/tray duplication).
    if let Some(media) = state.snapshot.media.as_ref() {
        let remaining = (card.x + card.w - 14.0) - x;
        if remaining > 32.0 {
            draw_equalizer_icon(
                pixmap,
                x,
                cy - 5.0,
                if media.playing {
                    pal.accent_sky
                } else {
                    pal.text_mist
                },
            );
            x += 14.0;
            let max_chars = ((remaining - 14.0) / 6.2).floor().max(4.0) as usize;
            let title = truncate_chars(&media.title, max_chars);
            draw_text(pixmap, ui, &title, x, cy + 3.5, 11.0, pal.text_mist);
        }
    }
}

fn render_expanded_popover(
    pixmap: &mut Pixmap,
    state: &IslandState,
    layout: &IslandLayout,
    pal: Palette,
    ui: Option<&FontRef<'_>>,
    mono: Option<&FontRef<'_>>,
) {
    let card = layout.card;
    let pad = 16.0;
    let inner_w = card.w - pad * 2.0;
    let focused = state.focused_action();

    // Header bar (44px)
    draw_chinstrap_mark(pixmap, card.x + pad, card.y + 16.0, 13.0, pal.accent_sky);
    draw_text(
        pixmap,
        ui,
        "Chinstrap Island",
        card.x + pad + 21.0,
        card.y + 27.0,
        13.0,
        pal.text_ice,
    );

    // Compact LLM status right-aligned next to close button
    let llm_text = match state.snapshot.llm {
        LlmStatus::Running => "LLM ready",
        LlmStatus::Stopped => "LLM stopped",
        LlmStatus::Unknown => "LLM unknown",
    };
    let llm_dot_color = match state.snapshot.llm {
        LlmStatus::Running => pal.status_mint,
        _ => pal.text_mist,
    };
    let llm_w = measure_text(ui, llm_text, 11.0);
    let llm_x = card.x + card.w - pad - 34.0 - llm_w;
    fill_circle(pixmap, llm_x - 8.0, card.y + 22.0, 3.0, llm_dot_color);
    draw_text(
        pixmap,
        ui,
        llm_text,
        llm_x,
        card.y + 26.0,
        11.0,
        pal.text_mist,
    );

    // Close button (×)
    let close_hb = layout
        .hit_boxes
        .iter()
        .find(|hb| matches!(hb.action, HitAction::ClosePopover));
    if let Some(hb) = close_hb {
        if state.hovered_action.as_ref() == Some(&hb.action) {
            fill_rounded_rect(pixmap, hb.rect, 6.0, pal.border_strap);
        }
        draw_close_icon(
            pixmap,
            hb.rect.x + 7.0,
            hb.rect.y + 7.0,
            10.0,
            pal.text_mist,
        );
        if focused.as_ref() == Some(&hb.action) {
            draw_focus_ring(pixmap, hb.rect, 6.0, pal.accent_sky);
        }
    }

    // Header strap divider
    fill_rect(
        pixmap,
        Rect {
            x: card.x,
            y: card.y + 42.0,
            w: card.w,
            h: 1.0,
        },
        pal.border_strap,
    );

    let mut y = card.y + 48.0;

    // Offline recovery banner
    if matches!(state.snapshot.agentd, AgentdHealth::Offline(_)) {
        let banner = Rect {
            x: card.x + pad,
            y: y + 4.0,
            w: inner_w,
            h: 44.0,
        };
        fill_rounded_rect(pixmap, banner, 6.0, pal.bg_basalt);
        stroke_rounded_rect(pixmap, banner, 6.0, 1.0, pal.status_coral);
        draw_text(
            pixmap,
            ui,
            "Control daemon offline",
            banner.x + 12.0,
            banner.y + 18.0,
            12.0,
            pal.status_coral,
        );
        draw_text(
            pixmap,
            mono,
            "systemctl --user start chinstrap-agentd",
            banner.x + 12.0,
            banner.y + 34.0,
            10.5,
            pal.text_mist,
        );
        y += 56.0;
    }

    // Pending config approval gate section
    if let Some(ap) = state.snapshot.approvals.first() {
        fill_circle(pixmap, card.x + pad + 4.0, y + 12.0, 4.0, pal.status_amber);
        draw_text(
            pixmap,
            ui,
            "Config change awaiting approval",
            card.x + pad + 14.0,
            y + 16.0,
            12.0,
            pal.status_amber,
        );

        let target = format!("~/.config/{}", ap.target_file);
        draw_text(
            pixmap,
            mono,
            &truncate_chars(&target, 52),
            card.x + pad,
            y + 34.0,
            11.0,
            pal.text_ice,
        );
        draw_text(
            pixmap,
            ui,
            &truncate_chars(&ap.summary, 58),
            card.x + pad,
            y + 50.0,
            11.5,
            pal.text_mist,
        );

        let diff_lines: Vec<&str> = ap
            .unified_diff
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(5)
            .collect();
        let diff_box_h = if diff_lines.is_empty() {
            0.0
        } else {
            (diff_lines.len() as f32) * 16.0 + 16.0
        };

        if !diff_lines.is_empty() {
            let diff_rect = Rect {
                x: card.x + pad,
                y: y + 58.0,
                w: inner_w,
                h: diff_box_h,
            };
            fill_rounded_rect(pixmap, diff_rect, 6.0, pal.bg_basalt);
            stroke_rounded_rect(pixmap, diff_rect, 6.0, 1.0, pal.border_strap);

            for (i, line) in diff_lines.iter().enumerate() {
                let ly = diff_rect.y + 8.0 + (i as f32) * 16.0;
                let (fg, bg) = if line.starts_with('+') && !line.starts_with("+++") {
                    (pal.status_mint, Some(pal.diff_add_bg))
                } else if line.starts_with('-') && !line.starts_with("---") {
                    (pal.status_coral, Some(pal.diff_del_bg))
                } else {
                    (pal.text_mist, None)
                };
                if let Some(bg_col) = bg {
                    fill_rect(
                        pixmap,
                        Rect {
                            x: diff_rect.x + 1.0,
                            y: ly - 2.0,
                            w: diff_rect.w - 2.0,
                            h: 15.0,
                        },
                        bg_col,
                    );
                }
                draw_text(
                    pixmap,
                    mono,
                    &truncate_chars(line, 56),
                    diff_rect.x + 8.0,
                    ly + 10.0,
                    10.5,
                    fg,
                );
            }
        }

        let btn_y = y + 62.0 + diff_box_h;
        let apply_rect = Rect {
            x: card.x + pad,
            y: btn_y,
            w: 148.0,
            h: 28.0,
        };
        let deny_rect = Rect {
            x: card.x + pad + 156.0,
            y: btn_y,
            w: 64.0,
            h: 28.0,
        };

        let apply_action = HitAction::ApproveProposal(ap.request_id.clone());
        let deny_action = HitAction::DenyProposal(ap.request_id.clone());

        fill_rounded_rect(pixmap, apply_rect, 6.0, pal.accent_sky);
        draw_text_centered(
            pixmap,
            ui,
            "Apply config change",
            apply_rect,
            12.0,
            pal.on_accent,
        );
        if focused.as_ref() == Some(&apply_action) {
            draw_focus_ring(pixmap, apply_rect, 6.0, pal.text_ice);
        }

        let deny_hovered = state.hovered_action.as_ref() == Some(&deny_action);
        if deny_hovered {
            fill_rounded_rect(pixmap, deny_rect, 6.0, pal.diff_del_bg);
        }
        stroke_rounded_rect(pixmap, deny_rect, 6.0, 1.0, pal.status_coral);
        draw_text_centered(pixmap, ui, "Deny", deny_rect, 12.0, pal.status_coral);
        if focused.as_ref() == Some(&deny_action) {
            draw_focus_ring(pixmap, deny_rect, 6.0, pal.accent_sky);
        }

        let rollback_label = "chinstrap-agentd rollback";
        let rb_w = measure_text(mono, rollback_label, 9.5);
        draw_text(
            pixmap,
            mono,
            rollback_label,
            card.x + card.w - pad - rb_w,
            btn_y + 18.0,
            9.5,
            pal.text_mist,
        );

        y = btn_y + 42.0;
        fill_rect(
            pixmap,
            Rect {
                x: card.x + pad,
                y,
                w: inner_w,
                h: 1.0,
            },
            pal.border_strap,
        );
        y += 10.0;
    }

    // Active sandboxes section
    draw_text(
        pixmap,
        ui,
        "Active sandboxes",
        card.x + pad,
        y + 14.0,
        12.0,
        pal.text_ice,
    );
    if matches!(state.snapshot.agentd, AgentdHealth::Online) {
        let egress_summary = format!("egress: {}", state.snapshot.primary_egress_profile());
        let eg_w = measure_text(mono, &egress_summary, 10.0);
        draw_text(
            pixmap,
            mono,
            &egress_summary,
            card.x + card.w - pad - eg_w,
            y + 14.0,
            10.0,
            pal.text_mist,
        );
    }
    y += 24.0;

    if state.snapshot.sandboxes.is_empty() {
        draw_text(
            pixmap,
            ui,
            "No running microVMs. Press Super+Shift+A to launch.",
            card.x + pad,
            y + 16.0,
            11.5,
            pal.text_mist,
        );
        y += 28.0;
    } else {
        for sb in state.snapshot.sandboxes.iter().take(3) {
            let short_id = if sb.instance_id.len() > 8 {
                &sb.instance_id[..8]
            } else {
                &sb.instance_id
            };
            let image_name = sb.image.rsplit('/').next().unwrap_or(&sb.image).to_string();
            let ws_name = sb
                .workspace
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("no workspace");

            draw_microvm_icon(pixmap, card.x + pad, y + 10.0, 12.0, pal.status_mint);
            draw_text(
                pixmap,
                ui,
                &truncate_chars(&image_name, 30),
                card.x + pad + 19.0,
                y + 15.0,
                12.0,
                pal.text_ice,
            );

            let meta = if sb.blocked_egress_count > 0 {
                format!("{short_id}  {ws_name}  blocked {}", sb.blocked_egress_count)
            } else {
                format!("{short_id}  {ws_name}")
            };
            draw_text(
                pixmap,
                mono,
                &truncate_chars(&meta, 38),
                card.x + pad + 19.0,
                y + 30.0,
                10.0,
                if sb.blocked_egress_count > 0 {
                    pal.status_coral
                } else {
                    pal.text_mist
                },
            );

            let kill_action = HitAction::KillSandbox(sb.instance_id.clone());
            if let Some(hb) = layout.hit_boxes.iter().find(|h| h.action == kill_action) {
                let is_hover = state.hovered_action.as_ref() == Some(&kill_action);
                if is_hover {
                    fill_rounded_rect(pixmap, hb.rect, 6.0, pal.diff_del_bg);
                }
                stroke_rounded_rect(
                    pixmap,
                    hb.rect,
                    6.0,
                    1.0,
                    if is_hover {
                        pal.status_coral
                    } else {
                        pal.border_strap
                    },
                );
                draw_text_centered(
                    pixmap,
                    ui,
                    "Terminate",
                    hb.rect,
                    11.0,
                    if is_hover {
                        pal.status_coral
                    } else {
                        pal.text_ice
                    },
                );
                if focused.as_ref() == Some(&kill_action) {
                    draw_focus_ring(pixmap, hb.rect, 6.0, pal.accent_sky);
                }
            }
            y += 42.0;
        }
    }

    // Optional compact media footer
    if let Some(media) = state.snapshot.media.as_ref() {
        fill_rect(
            pixmap,
            Rect {
                x: card.x + pad,
                y: y + 2.0,
                w: inner_w,
                h: 1.0,
            },
            pal.border_strap,
        );
        draw_equalizer_icon(
            pixmap,
            card.x + pad,
            y + 14.0,
            if media.playing {
                pal.accent_sky
            } else {
                pal.text_mist
            },
        );
        let label = if media.artist.is_empty() {
            truncate_chars(&media.title, 48)
        } else {
            truncate_chars(&format!("{} — {}", media.title, media.artist), 48)
        };
        draw_text(
            pixmap,
            ui,
            &label,
            card.x + pad + 18.0,
            y + 23.0,
            11.5,
            pal.text_mist,
        );
    }
}

fn fill_rect(pixmap: &mut Pixmap, r: Rect, color: Color) {
    let mut pb = PathBuilder::new();
    pb.push_rect(tiny_skia::Rect::from_xywh(r.x, r.y, r.w, r.h).unwrap());
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn rounded_rect_path(r: Rect, radius: f32) -> Option<tiny_skia::Path> {
    let rad = radius.min(r.w * 0.5).min(r.h * 0.5);
    let k = 0.552_284_8 * rad;
    let x0 = r.x;
    let y0 = r.y;
    let x1 = r.x + r.w;
    let y1 = r.y + r.h;

    let mut pb = PathBuilder::new();
    pb.move_to(x0 + rad, y0);
    pb.line_to(x1 - rad, y0);
    pb.cubic_to(x1 - rad + k, y0, x1, y0 + rad - k, x1, y0 + rad);
    pb.line_to(x1, y1 - rad);
    pb.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
    pb.line_to(x0 + rad, y1);
    pb.cubic_to(x0 + rad - k, y1, x0, y1 - rad + k, x0, y1 - rad);
    pb.line_to(x0, y0 + rad);
    pb.cubic_to(x0, y0 + rad - k, x0 + rad - k, y0, x0 + rad, y0);
    pb.close();
    pb.finish()
}

fn fill_rounded_rect(pixmap: &mut Pixmap, r: Rect, radius: f32, color: Color) {
    if let Some(path) = rounded_rect_path(r, radius) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn stroke_rounded_rect(pixmap: &mut Pixmap, r: Rect, radius: f32, width: f32, color: Color) {
    let inset = width * 0.5;
    let inner = Rect {
        x: r.x + inset,
        y: r.y + inset,
        w: (r.w - width).max(1.0),
        h: (r.h - width).max(1.0),
    };
    if let Some(path) = rounded_rect_path(inner, (radius - inset).max(0.0)) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_focus_ring(pixmap: &mut Pixmap, r: Rect, radius: f32, color: Color) {
    let outer = Rect {
        x: r.x - 3.5,
        y: r.y - 3.5,
        w: r.w + 7.0,
        h: r.h + 7.0,
    };
    stroke_rounded_rect(pixmap, outer, radius + 3.0, 1.5, color);
}

fn draw_chinstrap_mark(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(x + size * 0.15, y + size * 0.2);
    pb.line_to(x + size * 0.5, y + size * 0.85);
    pb.line_to(x + size * 0.85, y + size * 0.2);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.8,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
    fill_circle(pixmap, x + size * 0.5, y + size * 0.85, 1.5, color);
}

fn draw_microvm_icon(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: Color) {
    let r = Rect {
        x,
        y: y + 1.0,
        w: size,
        h: size - 2.0,
    };
    stroke_rounded_rect(pixmap, r, 2.0, 1.4, color);
    fill_rect(
        pixmap,
        Rect {
            x: x + 3.0,
            y: y + 4.0,
            w: size - 6.0,
            h: size - 8.0,
        },
        color,
    );
}

fn draw_block_icon(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.push_circle(x + size * 0.5, y + size * 0.5, size * 0.42);
    pb.move_to(x + size * 0.22, y + size * 0.78);
    pb.line_to(x + size * 0.78, y + size * 0.22);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.4,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_equalizer_icon(pixmap: &mut Pixmap, x: f32, y: f32, color: Color) {
    for (dx, h, oy) in [(0.0, 5.0, 5.0), (4.0, 10.0, 0.0), (8.0, 7.0, 3.0)] {
        fill_rect(
            pixmap,
            Rect {
                x: x + dx,
                y: y + oy,
                w: 2.0,
                h,
            },
            color,
        );
    }
}

fn draw_close_icon(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(x, y);
    pb.line_to(x + size, y + size);
    pb.move_to(x + size, y);
    pb.line_to(x, y + size);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.5,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// Measure rendered advance width of `text` in pixels for optical centering / right alignment.
fn measure_text(font_opt: Option<&FontRef<'_>>, text: &str, px_size: f32) -> f32 {
    let Some(font) = font_opt else {
        return text.chars().count() as f32 * (px_size * 0.55);
    };
    let scale = PxScale::from(px_size);
    let scaled = font.as_scaled(scale);
    let mut width = 0.0;
    let mut prev = None;
    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, gid);
        }
        width += scaled.h_advance(gid);
        prev = Some(gid);
    }
    width
}

fn draw_text_centered(
    pixmap: &mut Pixmap,
    font_opt: Option<&FontRef<'_>>,
    text: &str,
    rect: Rect,
    px_size: f32,
    color: Color,
) {
    let tw = measure_text(font_opt, text, px_size);
    let start_x = rect.x + (rect.w - tw) * 0.5;
    let baseline_y = rect.y + rect.h * 0.5 + px_size * 0.34;
    draw_text(pixmap, font_opt, text, start_x, baseline_y, px_size, color);
}

/// Alpha-blend TrueType text onto `pixmap` returning total horizontal advance in pixels.
fn draw_text(
    pixmap: &mut Pixmap,
    font_opt: Option<&FontRef<'_>>,
    text: &str,
    start_x: f32,
    baseline_y: f32,
    px_size: f32,
    color: Color,
) -> f32 {
    let Some(font) = font_opt else {
        return text.chars().count() as f32 * (px_size * 0.55);
    };
    let scale = PxScale::from(px_size);
    let scaled = font.as_scaled(scale);
    let mut caret_x = start_x;
    let mut prev_glyph = None;

    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let pixels = pixmap.pixels_mut();
    let cr = color.red();
    let cg = color.green();
    let cb = color.blue();
    let ca = color.alpha();

    for ch in text.chars() {
        let glyph_id = font.glyph_id(ch);
        if let Some(prev) = prev_glyph {
            caret_x += scaled.kern(prev, glyph_id);
        }
        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(caret_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let x = bounds.min.x as i32 + gx as i32;
                let y = bounds.min.y as i32 + gy as i32;
                if x >= 0 && y >= 0 && x < pw && y < ph {
                    let src_a = coverage * ca;
                    if src_a <= 0.004 {
                        return;
                    }
                    let idx = (y as usize) * (pw as usize) + (x as usize);
                    let dst = pixels[idx];
                    let inv = 1.0 - src_a;
                    let dr = dst.red() as f32 / 255.0;
                    let dg = dst.green() as f32 / 255.0;
                    let db = dst.blue() as f32 / 255.0;
                    let da = dst.alpha() as f32 / 255.0;

                    let out_a = src_a + da * inv;
                    let out_r = cr * src_a + dr * inv;
                    let out_g = cg * src_a + dg * inv;
                    let out_b = cb * src_a + db * inv;

                    pixels[idx] = tiny_skia::PremultipliedColorU8::from_rgba(
                        (out_r.clamp(0.0, 1.0) * 255.0) as u8,
                        (out_g.clamp(0.0, 1.0) * 255.0) as u8,
                        (out_b.clamp(0.0, 1.0) * 255.0) as u8,
                        (out_a.clamp(0.0, 1.0) * 255.0) as u8,
                    )
                    .unwrap_or(dst);
                }
            });
        }
        caret_x += scaled.h_advance(glyph_id);
        prev_glyph = Some(glyph_id);
    }

    caret_x - start_x
}

/// Convert premultiplied RGBA (`tiny-skia`) pixels into Wayland `wl_shm::Format::Argb8888`.
pub fn write_argb8888(pixmap: &Pixmap, dst: &mut [u8]) {
    let (src_chunks, _) = pixmap.data().as_chunks::<4>();
    let (dst_chunks, _) = dst.as_chunks_mut::<4>();
    for (src_px, dst_px) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
        // RGBA premul -> BGRA little-endian (wl_shm ARGB8888)
        dst_px[0] = src_px[2];
        dst_px[1] = src_px[1];
        dst_px[2] = src_px[0];
        dst_px[3] = src_px[3];
    }
}
