//! Validates all skel desktop configs (COSMIC RON, Niri KDL, Sway, Waybar, Mako, Fuzzel),
//! DESIGN.md WCAG AA contrast ratios, and unified dark/light polarity switching with Git rollback.

use async_trait::async_trait;
use chinstrap_agentd::backend::{
    CosmicBackend, DesktopBackend, TilingMode, ValidationResult, WindowInfo,
};
use chinstrap_agentd::config_tx::ConfigTxManager;
use chinstrap_agentd::theme::{detect_polarity, ThemePolarity, DARK_PALETTE, LIGHT_PALETTE};
use std::path::{Path, PathBuf};

fn repo_skel_config_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../system_files/etc/skel/.config")
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            std::fs::copy(&src_path, &dst_path).unwrap();
        }
    }
}

fn hex_to_rgb(hex: &str) -> (f64, f64, f64) {
    let h = hex.trim_start_matches('#');
    let r = u8::from_str_radix(&h[0..2], 16).unwrap() as f64 / 255.0;
    let g = u8::from_str_radix(&h[2..4], 16).unwrap() as f64 / 255.0;
    let b = u8::from_str_radix(&h[4..6], 16).unwrap() as f64 / 255.0;
    (r, g, b)
}

fn relative_luminance(hex: &str) -> f64 {
    let linearize = |c: f64| {
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = hex_to_rgb(hex);
    0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

fn contrast_ratio(a: &str, b: &str) -> f64 {
    let l1 = relative_luminance(a);
    let l2 = relative_luminance(b);
    let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

struct NoopCosmicBackend;

#[async_trait]
impl DesktopBackend for NoopCosmicBackend {
    fn name(&self) -> &'static str {
        "cosmic"
    }
    async fn list_windows(&self) -> anyhow::Result<Vec<WindowInfo>> {
        Ok(Vec::new())
    }
    async fn set_tiling_mode(&self, _mode: TilingMode) -> anyhow::Result<()> {
        Ok(())
    }
    async fn validate_config(&self, staged_path: &Path) -> anyhow::Result<ValidationResult> {
        CosmicBackend.validate_config(staged_path).await
    }
    async fn reload(&self) -> anyhow::Result<()> {
        Ok(())
    }
    async fn set_sandbox_border(&self, _window_id: &str, _color: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn all_cosmic_skel_ron_files_parse_cleanly() {
    let cosmic_dir = repo_skel_config_dir().join("cosmic");
    assert!(cosmic_dir.is_dir(), "missing skel cosmic dir");

    let mut files = Vec::new();
    collect_files(&cosmic_dir, &mut files);
    files.sort();
    assert!(files.len() >= 18, "expected full COSMIC RON skel set");

    let backend = CosmicBackend;
    for path in files {
        let res = backend.validate_config(&path).await.unwrap();
        assert!(
            res.valid,
            "RON validation failed for {}: {:?}",
            path.display(),
            res.diagnostics
        );
    }
}

#[test]
fn design_md_palettes_meet_wcag_aa_contrast() {
    for pal in [DARK_PALETTE, LIGHT_PALETTE] {
        let primary_on_bg = contrast_ratio(pal.text_ice, pal.bg_basalt);
        let primary_on_surface = contrast_ratio(pal.text_ice, pal.surface_slate);
        let muted_on_surface = contrast_ratio(pal.text_mist, pal.surface_slate);
        assert!(
            primary_on_bg >= 4.5,
            "{:?} primary text on bg ratio {primary_on_bg:.2} < 4.5",
            pal.polarity
        );
        assert!(
            primary_on_surface >= 4.5,
            "{:?} primary text on surface ratio {primary_on_surface:.2} < 4.5",
            pal.polarity
        );
        assert!(
            muted_on_surface >= 4.5,
            "{:?} muted text on surface ratio {muted_on_surface:.2} < 4.5",
            pal.polarity
        );
    }
}

#[tokio::test]
async fn theme_polarity_switches_dark_to_light_and_rolls_back_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config");
    let git = tmp.path().join("history.git");
    copy_dir_recursive(&repo_skel_config_dir(), &cfg);

    assert_eq!(detect_polarity(&cfg), ThemePolarity::Dark);

    let tx = ConfigTxManager::new(cfg.clone(), git);
    let backend = NoopCosmicBackend;

    let switched = tx
        .set_theme_polarity(&backend, ThemePolarity::Light)
        .await
        .unwrap();
    assert_eq!(switched.polarity, ThemePolarity::Light);
    assert!(switched.updated_files.len() >= 6);
    assert_eq!(detect_polarity(&cfg), ThemePolarity::Light);

    // Light polarity updated across compositors and tools
    assert!(std::fs::read_to_string(cfg.join("niri/config.kdl"))
        .unwrap()
        .contains("chinstrap-light.svg"));
    assert!(std::fs::read_to_string(cfg.join("sway/config"))
        .unwrap()
        .contains("chinstrap-light.svg"));
    assert!(std::fs::read_to_string(cfg.join("waybar/style.css"))
        .unwrap()
        .contains("/* chinstrap-theme: light */"));
    assert!(std::fs::read_to_string(cfg.join("fuzzel/fuzzel.ini"))
        .unwrap()
        .contains("# chinstrap-theme: light"));
    assert!(std::fs::read_to_string(cfg.join("fuzzel/fuzzel.ini"))
        .unwrap()
        .contains("text=11151bff"));
    assert!(std::fs::read_to_string(cfg.join("mako/config"))
        .unwrap()
        .contains("# chinstrap-theme: light"));

    // Rollback 1 step restores original Dark polarity across every tracked directory
    tx.rollback(&backend, 1).await.unwrap();
    assert_eq!(detect_polarity(&cfg), ThemePolarity::Dark);
    assert!(std::fs::read_to_string(cfg.join("niri/config.kdl"))
        .unwrap()
        .contains("chinstrap-dark.svg"));
    assert!(std::fs::read_to_string(cfg.join("waybar/style.css"))
        .unwrap()
        .contains("/* chinstrap-theme: dark */"));
    assert!(std::fs::read_to_string(cfg.join("fuzzel/fuzzel.ini"))
        .unwrap()
        .contains("# chinstrap-theme: dark"));
    assert!(std::fs::read_to_string(cfg.join("fuzzel/fuzzel.ini"))
        .unwrap()
        .contains("text=edf2f7ff"));
    assert!(std::fs::read_to_string(cfg.join("mako/config"))
        .unwrap()
        .contains("# chinstrap-theme: dark"));
}
