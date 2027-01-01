//! Unified Chinstrap OS light/dark theme polarity switching across COSMIC, Niri,
//! Sway, Waybar, Mako, and Fuzzel using canonical `DESIGN.md` tokens.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Canonical Chinstrap OS desktop color polarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePolarity {
    Dark,
    Light,
}

impl ThemePolarity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            other => bail!("invalid theme polarity '{other}' (expected 'dark' or 'light')"),
        }
    }
}

/// Complete `DESIGN.md` palette token set for one polarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub polarity: ThemePolarity,
    pub bg_basalt: &'static str,
    pub surface_slate: &'static str,
    pub border_strap: &'static str,
    pub text_ice: &'static str,
    pub text_mist: &'static str,
    pub accent_sky: &'static str,
    pub status_mint: &'static str,
    pub status_amber: &'static str,
    pub status_coral: &'static str,
    pub icon_theme: &'static str,
    pub wallpaper_path: &'static str,
}

/// Canonical `DESIGN.md` Dark palette ("Chinstrap Basalt Dark").
pub const DARK_PALETTE: ThemePalette = ThemePalette {
    polarity: ThemePolarity::Dark,
    bg_basalt: "#11151b",
    surface_slate: "#19202a",
    border_strap: "#2c3646",
    text_ice: "#edf2f7",
    text_mist: "#98a6b8",
    accent_sky: "#51a2da",
    status_mint: "#4fd1c5",
    status_amber: "#f6ad55",
    status_coral: "#f56565",
    icon_theme: "Cosmic",
    wallpaper_path: "/usr/share/backgrounds/chinstrap/chinstrap-dark.svg",
};

/// Canonical `DESIGN.md` Light palette ("Chinstrap Icefield Light").
pub const LIGHT_PALETTE: ThemePalette = ThemePalette {
    polarity: ThemePolarity::Light,
    bg_basalt: "#f6f8fa",
    surface_slate: "#ffffff",
    border_strap: "#d0d7de",
    text_ice: "#11151b",
    text_mist: "#4d5b6e",
    accent_sky: "#1f6fa8",
    status_mint: "#0f766e",
    status_amber: "#b45309",
    status_coral: "#c53030",
    icon_theme: "Cosmic",
    wallpaper_path: "/usr/share/backgrounds/chinstrap/chinstrap-light.svg",
};

impl ThemePalette {
    pub fn for_polarity(polarity: ThemePolarity) -> Self {
        match polarity {
            ThemePolarity::Dark => DARK_PALETTE,
            ThemePolarity::Light => LIGHT_PALETTE,
        }
    }
}

/// Detect the active polarity under `<config_dir>` (defaults to [`ThemePolarity::Dark`]).
pub fn detect_polarity(config_dir: &Path) -> ThemePolarity {
    let is_dark_path = config_dir.join("cosmic/com.system76.CosmicTheme.Mode/v1/is_dark");
    if let Ok(raw) = std::fs::read_to_string(&is_dark_path) {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("false") {
            return ThemePolarity::Light;
        }
        if trimmed.eq_ignore_ascii_case("true") {
            return ThemePolarity::Dark;
        }
    }

    let waybar_css = config_dir.join("waybar/style.css");
    if let Ok(raw) = std::fs::read_to_string(&waybar_css) {
        if raw.contains("/* chinstrap-theme: light */") {
            return ThemePolarity::Light;
        }
        if raw.contains("/* chinstrap-theme: dark */") {
            return ThemePolarity::Dark;
        }
    }

    ThemePolarity::Dark
}

/// Compute planned `(relative_path, new_contents)` file updates for switching `<config_dir>`
/// to `polarity`, validating every RON and KDL output before returning.
pub fn plan_polarity_updates(
    config_dir: &Path,
    polarity: ThemePolarity,
) -> Result<Vec<(String, String)>> {
    let src = ThemePalette::for_polarity(polarity.toggled());
    let dst = ThemePalette::for_polarity(polarity);
    let mut updates = Vec::new();

    // 1. COSMIC theme mode (`is_dark`)
    let mode_rel = "cosmic/com.system76.CosmicTheme.Mode/v1/is_dark";
    let mode_content = format!("{}\n", dst.polarity.is_dark());
    validate_ron_text(mode_rel, &mode_content)?;
    updates.push((mode_rel.to_string(), mode_content));

    // 2. COSMIC background wallpaper path (if present)
    let bg_rel = "cosmic/com.system76.CosmicBackground/v1/all";
    let bg_path = config_dir.join(bg_rel);
    if bg_path.is_file() {
        let current = std::fs::read_to_string(&bg_path)
            .with_context(|| format!("failed to read {}", bg_path.display()))?;
        let updated = current
            .replace(DARK_PALETTE.wallpaper_path, dst.wallpaper_path)
            .replace(LIGHT_PALETTE.wallpaper_path, dst.wallpaper_path);
        validate_ron_text(bg_rel, &updated)?;
        updates.push((bg_rel.to_string(), updated));
    }

    // 3. Niri config.kdl (if present)
    let niri_rel = "niri/config.kdl";
    let niri_path = config_dir.join(niri_rel);
    if niri_path.is_file() {
        let current = std::fs::read_to_string(&niri_path)
            .with_context(|| format!("failed to read {}", niri_path.display()))?;
        let active_src = if current.contains(LIGHT_PALETTE.wallpaper_path) {
            LIGHT_PALETTE
        } else {
            src
        };
        let updated = replace_palette_tokens(&current, active_src, dst);
        updated
            .parse::<kdl::KdlDocument>()
            .with_context(|| format!("generated invalid KDL for {niri_rel}"))?;
        updates.push((niri_rel.to_string(), updated));
    }

    // 4. Sway config (if present)
    let sway_rel = "sway/config";
    let sway_path = config_dir.join(sway_rel);
    if sway_path.is_file() {
        let current = std::fs::read_to_string(&sway_path)
            .with_context(|| format!("failed to read {}", sway_path.display()))?;
        let active_src = if current.contains(LIGHT_PALETTE.wallpaper_path) {
            LIGHT_PALETTE
        } else {
            src
        };
        let updated = replace_palette_tokens(&current, active_src, dst);
        updates.push((sway_rel.to_string(), updated));
    }

    // 5. Waybar style.css (if present)
    let waybar_rel = "waybar/style.css";
    let waybar_path = config_dir.join(waybar_rel);
    if waybar_path.is_file() {
        let current = std::fs::read_to_string(&waybar_path)
            .with_context(|| format!("failed to read {}", waybar_path.display()))?;
        let active_src = if current.contains("/* chinstrap-theme: light */") {
            LIGHT_PALETTE
        } else {
            DARK_PALETTE
        };
        let updated = replace_palette_tokens(&current, active_src, dst)
            .replace(
                "/* chinstrap-theme: dark */",
                &format!("/* chinstrap-theme: {} */", dst.polarity.as_str()),
            )
            .replace(
                "/* chinstrap-theme: light */",
                &format!("/* chinstrap-theme: {} */", dst.polarity.as_str()),
            );
        updates.push((waybar_rel.to_string(), updated));
    }

    // 6. Mako config (if present)
    let mako_rel = "mako/config";
    let mako_path = config_dir.join(mako_rel);
    if mako_path.is_file() {
        let current = std::fs::read_to_string(&mako_path)
            .with_context(|| format!("failed to read {}", mako_path.display()))?;
        let active_src = if current.contains("# chinstrap-theme: light") {
            LIGHT_PALETTE
        } else {
            DARK_PALETTE
        };
        let updated = replace_palette_tokens(&current, active_src, dst)
            .replace(
                "# chinstrap-theme: dark",
                &format!("# chinstrap-theme: {}", dst.polarity.as_str()),
            )
            .replace(
                "# chinstrap-theme: light",
                &format!("# chinstrap-theme: {}", dst.polarity.as_str()),
            );
        updates.push((mako_rel.to_string(), updated));
    }

    // 7. Fuzzel fuzzel.ini (if present)
    let fuzzel_rel = "fuzzel/fuzzel.ini";
    let fuzzel_path = config_dir.join(fuzzel_rel);
    if fuzzel_path.is_file() {
        let current = std::fs::read_to_string(&fuzzel_path)
            .with_context(|| format!("failed to read {}", fuzzel_path.display()))?;
        let active_src = if current.contains("# chinstrap-theme: light") {
            LIGHT_PALETTE
        } else {
            DARK_PALETTE
        };
        let updated = replace_palette_tokens(&current, active_src, dst)
            .replace(
                "# chinstrap-theme: dark",
                &format!("# chinstrap-theme: {}", dst.polarity.as_str()),
            )
            .replace(
                "# chinstrap-theme: light",
                &format!("# chinstrap-theme: {}", dst.polarity.as_str()),
            );
        updates.push((fuzzel_rel.to_string(), updated));
    }

    Ok(updates)
}

fn validate_ron_text(label: &str, text: &str) -> Result<()> {
    ron::from_str::<ron::Value>(text)
        .with_context(|| format!("generated invalid RON for {label}"))?;
    Ok(())
}

/// Replace all exact `DESIGN.md` hex tokens (both `#rrggbb` and bare `rrggbb`), icon themes,
/// and wallpaper paths from `src` to `dst` using neutral placeholders so overlapping values
/// (`#11151b` as dark bg vs light fg) never collide during the swap.
fn replace_palette_tokens(input: &str, src: ThemePalette, dst: ThemePalette) -> String {
    if src.polarity == dst.polarity {
        return input.to_string();
    }

    let pairs: &[(&str, &str)] = &[
        (src.bg_basalt, dst.bg_basalt),
        (src.surface_slate, dst.surface_slate),
        (src.border_strap, dst.border_strap),
        (src.text_ice, dst.text_ice),
        (src.text_mist, dst.text_mist),
        (src.accent_sky, dst.accent_sky),
        (src.status_mint, dst.status_mint),
        (src.status_amber, dst.status_amber),
        (src.status_coral, dst.status_coral),
    ];

    let mut text = input.to_string();

    // Pass 1: replace only `src` tokens with neutral placeholders.
    for (idx, (src_hex, _)) in pairs.iter().enumerate() {
        let src_bare = src_hex.trim_start_matches('#');
        let ph_hash = format!("__CHINSTRAP_HASH_{idx}__");
        let ph_bare = format!("__CHINSTRAP_BARE_{idx}__");
        text = replace_ascii_ci(&text, src_hex, &ph_hash);
        text = replace_ascii_ci(&text, src_bare, &ph_bare);
    }

    text = text
        .replace(src.wallpaper_path, "__CHINSTRAP_WALLPAPER__")
        .replace(src.icon_theme, "__CHINSTRAP_ICONS__");

    // Pass 2: materialize destination tokens.
    for (idx, (_, dst_hex)) in pairs.iter().enumerate() {
        let dst_bare = dst_hex.trim_start_matches('#');
        text = text.replace(&format!("__CHINSTRAP_HASH_{idx}__"), dst_hex);
        text = text.replace(&format!("__CHINSTRAP_BARE_{idx}__"), dst_bare);
    }

    text.replace("__CHINSTRAP_WALLPAPER__", dst.wallpaper_path)
        .replace("__CHINSTRAP_ICONS__", dst.icon_theme)
        .replace(polarity_label(src.polarity), polarity_label(dst.polarity))
}

fn polarity_label(polarity: ThemePolarity) -> &'static str {
    match polarity {
        ThemePolarity::Dark => "Chinstrap Basalt Dark",
        ThemePolarity::Light => "Chinstrap Icefield Light",
    }
}

fn replace_ascii_ci(haystack: &str, needle: &str, replacement: &str) -> String {
    let h_lower = haystack.to_ascii_lowercase();
    let n_lower = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut cursor = 0;
    while let Some(pos) = h_lower[cursor..].find(&n_lower) {
        let start = cursor + pos;
        out.push_str(&haystack[cursor..start]);
        out.push_str(replacement);
        cursor = start + needle.len();
    }
    out.push_str(&haystack[cursor..]);
    out
}

/// Result returned when theme polarity is switched and snapshotted into Git.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeSwitchResult {
    pub polarity: ThemePolarity,
    pub updated_files: Vec<String>,
    pub pre_commit: Option<String>,
    pub commit_sha: String,
    pub reloaded: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_toggles_polarity() {
        assert_eq!(ThemePolarity::parse("dark").unwrap(), ThemePolarity::Dark);
        assert_eq!(ThemePolarity::parse("Light").unwrap(), ThemePolarity::Light);
        assert!(ThemePolarity::parse("sepia").is_err());
        assert_eq!(ThemePolarity::Dark.toggled(), ThemePolarity::Light);
        assert_eq!(ThemePolarity::Light.toggled(), ThemePolarity::Dark);
    }

    #[test]
    fn swaps_hex_tokens_without_collision() {
        let dark = "bg=#11151b fg=#edf2f7 border=#2c3646 bg_bare=11151bf2";
        let light = replace_palette_tokens(dark, DARK_PALETTE, LIGHT_PALETTE);
        assert_eq!(
            light,
            "bg=#f6f8fa fg=#11151b border=#d0d7de bg_bare=f6f8faf2"
        );
        let back = replace_palette_tokens(&light, LIGHT_PALETTE, DARK_PALETTE);
        assert_eq!(
            back,
            "bg=#11151b fg=#edf2f7 border=#2c3646 bg_bare=11151bf2"
        );
    }
}
