//! Peekaboo GUI shell.
//!
//! The GPUI shell is built on macOS, Windows and Linux (x11/wayland, M1-17). Other
//! targets compile the state/viewport model and tests but ship a stub binary.

#![cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    allow(dead_code)
)]
// M1-23: release GUI launches on Windows without a console flash; debug builds stay
// console-attached for logs. Piped stderr from `peekaboo view` still inherits handles.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent;
mod animation;
mod assoc_handoff;
mod bgremove;
mod browse_wall;
mod canvas_layout;
mod clipboard;
mod codec_bridge;
mod command_palette;
mod compare;
mod context_menu;
mod control;
mod display_color;
mod edit_export;
mod frame_coalesce;
mod i18n;
mod macos_imageio;
mod macos_print;
mod neighbour_prefetch;
#[cfg(target_os = "macos")]
mod objc;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod pinch;
mod platform_print;
mod print_layout;
mod print_pdf;
mod print_preview;
mod print_source;
mod retouch;

// Linux GPUI 0.2.2 has no native magnify event; zoom uses Ctrl+wheel (UX-08).
#[cfg(target_os = "linux")]
mod pinch {
    use gpui::{AsyncApp, Window};

    pub fn install(_app: AsyncApp, _window: &Window) -> bool {
        true
    }

    pub fn uninstall() {}

    pub fn take_pending() -> Vec<f32> {
        Vec::new()
    }
}
mod plugins;
mod prefs;
mod scan_cache;
mod settings;
mod slideshow;
mod source_tree;
mod startup;
mod state;
mod theme;
mod thumb_pipeline;
mod tile_prefetch;
mod upscale;
mod welcome;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod shell;

use std::path::{Path, PathBuf};

use peekaboo_core::Profile;

use crate::compare::CompareLaunch;
use crate::state::{Grouping, ScanScope, ScrollMode, StripPosition, ViewConfig};

fn parent_dir(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    if parent.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        parent.to_path_buf()
    }
}

const USAGE: &str = "\
peekaboo-gui — 秒看 viewer shell

Usage: peekaboo-gui [PATH] [--cache-dir DIR] [--folder DIR] [--no-cache] [--profile lean|default|roomy]
       [--strip bottom|left|right|none] [--wheel smart|zoom|navigate]
       [--scope folder|recursive|library] [--grouping flat|folder] [--immersive] [--debug]
       [--settings] [--control stdio] [--allow-ui-control]
       [--compare PATH] [--compare-mode split|side-by-side] [--split 0.0..1.0] [--diff]
       [--bench-pan SECS] [--bench-zoom SECS] [--bench-out FILE] [--bench-bare-window]
       peekaboo-gui --version

Options:
  PATH              image file or folder opened from the OS file association
  --cache-dir DIR   open a prepared tile directory (manifest.json + raw tiles + overview)
  --folder DIR      show the image thumbnails in DIR in the thumbnail strip
  --strip POS       thumbnail strip: bottom (default), left, right, none
  --wheel MODE      wheel/trackpad: smart (default, wheel switches + pinch zooms), zoom, navigate
  --scope SCOPE     strip scan: folder (default), recursive, library (Spotlight, all images)
  --grouping MODE   flat (default) or folder (group by parent directory)
  --immersive       start in fullscreen immersive mode (chrome hidden)
  --no-cache        use a temporary ingest cache for this session (cleared on exit)
  --profile NAME    memory budget profile: lean, default (default), roomy
  --rendering-intent INTENT  ICC rendering intent: relative-colorimetric (default) or perceptual
  --debug           show developer diagnostics (memory budget) in the info sidebar
  --settings        open the settings dialog on launch
  --control stdio   human–agent co-viewing channel (VIEW-05): read newline-delimited JSON
                    requests from stdin and answer on stdout while the window runs in the
                    foreground; no daemon, no network listener, one agent per window
  --allow-ui-control opt-in for set_view_state / set_selection on the control channel
                    (reads are always free; this never grants any file write)
  --compare PATH    start the A/B comparison view with PATH as image B (VIEW-03)
  --compare-mode M  compare layout: split (default, draggable slider) or side-by-side
  --split F         split slider position 0.0..=1.0 (default 0.5; 0.0 = all B, 1.0 = all A)
  --diff            start with the difference highlight on (differing pixels tinted)
  --bench-pan SECS  run a synthetic 300% pan benchmark for SECS seconds, print JSON and quit
  --bench-zoom SECS run a synthetic anchored zoom benchmark for SECS seconds, print JSON and quit
  --bench-out FILE  write the --bench-pan/--bench-zoom JSON report to FILE as well as stdout
  --bench-bare-window open an empty GPUI window with no shell state to measure the
                      same-build framework floor for window-visible and idle memory
  -V, --version     print version
  -h, --help        print this help";

/// Opt-in GUI benchmark driver (M1-22 / M1-23); off by default in normal use.
#[derive(Debug, Clone, Default)]
pub struct BenchOptions {
    pub pan_secs: Option<u64>,
    pub zoom_secs: Option<u64>,
    pub out: Option<PathBuf>,
    pub bare_window: bool,
    pub started_at: Option<std::time::Instant>,
}

#[derive(Debug)]
pub(crate) struct Args {
    cache_dir: Option<PathBuf>,
    folder: Option<PathBuf>,
    open_path: Option<PathBuf>,
    no_cache: bool,
    profile: Profile,
    debug: bool,
    view: ViewConfig,
    bench: BenchOptions,
    /// stdio control channel on (VIEW-05).
    control_stdio: bool,
    /// Opt-in for `set_view_state` / `set_selection` on the control channel.
    allow_ui_control: bool,
    /// A/B comparison launch options (VIEW-03).
    compare: CompareLaunch,
    /// ICC rendering intent override for the display colour pass (M3-11).
    rendering_intent: Option<peekaboo_core::RenderingIntent>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let mut cache_dir = None;
    let mut folder = None;
    let mut no_cache = false;
    let mut debug = false;
    let mut open_settings = false;
    let mut immersive = false;
    let mut strip = None;
    let mut wheel = None;
    let mut scope = None;
    let mut grouping = None;
    let mut bench = BenchOptions::default();
    let mut control_stdio = false;
    let mut allow_ui_control = false;
    let mut compare = CompareLaunch::default();
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut profile = Profile::Default;
    let mut rendering_intent = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-V" | "--version" => {
                println!("peekaboo-gui {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "--cache-dir" => {
                let dir = args.next().ok_or("--cache-dir requires a directory")?;
                cache_dir = Some(PathBuf::from(dir));
            }
            "--folder" => {
                let dir = args.next().ok_or("--folder requires a directory")?;
                folder = Some(PathBuf::from(dir));
            }
            "--strip" => {
                let name = args.next().ok_or("--strip requires a value")?;
                strip = Some(match name.as_str() {
                    "bottom" => (true, StripPosition::Bottom),
                    "left" => (true, StripPosition::Left),
                    "right" => (true, StripPosition::Right),
                    "none" => (false, StripPosition::Bottom),
                    other => {
                        return Err(format!(
                            "unknown strip position: {other} (expected bottom, left, right or none)"
                        ));
                    }
                });
            }
            "--wheel" => {
                let name = args.next().ok_or("--wheel requires a value")?;
                wheel = Some(match name.as_str() {
                    "smart" => ScrollMode::Smart,
                    "zoom" => ScrollMode::Zoom,
                    "navigate" => ScrollMode::Navigate,
                    other => {
                        return Err(format!(
                            "unknown wheel mode: {other} (expected smart, zoom or navigate)"
                        ));
                    }
                });
            }
            "--scope" => {
                let name = args.next().ok_or("--scope requires a value")?;
                scope = Some(match name.as_str() {
                    "folder" => ScanScope::Folder,
                    "recursive" => ScanScope::Recursive,
                    "library" => ScanScope::Library,
                    other => {
                        return Err(format!(
                            "unknown scan scope: {other} (expected folder, recursive or library)"
                        ));
                    }
                });
            }
            "--grouping" => {
                let name = args.next().ok_or("--grouping requires a value")?;
                grouping = Some(match name.as_str() {
                    "flat" => Grouping::Flat,
                    "folder" => Grouping::ByFolder,
                    other => {
                        return Err(format!(
                            "unknown grouping: {other} (expected flat or folder)"
                        ));
                    }
                });
            }
            "--control" => {
                let mode = args.next().ok_or("--control requires a mode (stdio)")?;
                match mode.as_str() {
                    "stdio" => control_stdio = true,
                    other => {
                        return Err(format!("unknown control channel: {other} (expected stdio)"));
                    }
                }
            }
            "--allow-ui-control" => allow_ui_control = true,
            "--compare" => {
                let path = args.next().ok_or("--compare requires an image path")?;
                compare.path = Some(PathBuf::from(path));
            }
            "--compare-mode" => {
                let name = args.next().ok_or("--compare-mode requires a value")?;
                compare.mode = peekaboo_core::CompareMode::parse(&name).ok_or_else(|| {
                    format!("unknown compare mode: {name} (expected split or side-by-side)")
                })?;
            }
            "--split" => {
                let raw = args
                    .next()
                    .ok_or("--split requires a value between 0 and 1")?;
                let value = raw.parse::<f32>().map_err(|_| {
                    format!("invalid --split '{raw}' (expected a number between 0 and 1)")
                })?;
                if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                    return Err(format!(
                        "invalid --split '{raw}' (expected a number between 0 and 1)"
                    ));
                }
                compare.split = value;
            }
            "--diff" => compare.diff = true,
            "--bench-pan" => {
                let secs = args
                    .next()
                    .ok_or("--bench-pan requires a duration in seconds")?
                    .parse::<u64>()
                    .map_err(|_| "--bench-pan requires a positive integer number of seconds")?;
                if secs == 0 {
                    return Err("--bench-pan requires a positive duration".into());
                }
                bench.pan_secs = Some(secs);
            }
            "--bench-zoom" => {
                let secs = args
                    .next()
                    .ok_or("--bench-zoom requires a duration in seconds")?
                    .parse::<u64>()
                    .map_err(|_| "--bench-zoom requires a positive integer number of seconds")?;
                if secs == 0 {
                    return Err("--bench-zoom requires a positive duration".into());
                }
                bench.zoom_secs = Some(secs);
            }
            "--bench-out" => {
                let path = args.next().ok_or("--bench-out requires a file path")?;
                bench.out = Some(PathBuf::from(path));
            }
            "--bench-bare-window" => bench.bare_window = true,
            "--immersive" => immersive = true,
            "--no-cache" => no_cache = true,
            "--debug" => debug = true,
            "--settings" => open_settings = true,
            "--rendering-intent" => {
                let name = args.next().ok_or("--rendering-intent requires a value")?;
                rendering_intent = Some(peekaboo_core::RenderingIntent::parse(&name).ok_or_else(
                    || {
                        format!(
                            "unknown rendering intent: {name} (expected relative-colorimetric or perceptual)"
                        )
                    },
                )?);
            }
            "--profile" => {
                let name = args.next().ok_or("--profile requires a value")?;
                profile = match name.as_str() {
                    "lean" => Profile::Lean,
                    "default" => Profile::Default,
                    "roomy" => Profile::Roomy,
                    other => {
                        return Err(format!(
                            "unknown profile: {other} (expected lean, default or roomy)"
                        ));
                    }
                };
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown argument: {other}\n\n{USAGE}"));
            }
            other => positional.push(PathBuf::from(other)),
        }
    }
    if positional.len() > 1 {
        return Err(format!(
            "expected at most one PATH, got {}\n\n{USAGE}",
            positional.len()
        ));
    }
    let open_path = positional.pop();
    if let Some(path) = &open_path {
        if path.is_dir() && folder.is_none() {
            folder = Some(path.clone());
        } else if path.is_file() && folder.is_none() {
            folder = Some(parent_dir(path));
        }
    }
    let view = ViewConfig {
        strip_visible: strip.map(|(visible, _)| visible),
        strip_position: strip.map(|(_, position)| position),
        scroll_mode: wheel,
        scan_scope: scope,
        grouping,
        immersive,
        open_settings,
    };
    Ok(Some(Args {
        cache_dir,
        folder,
        open_path,
        no_cache,
        profile,
        debug,
        view,
        bench,
        control_stdio,
        allow_ui_control,
        compare,
        rendering_intent,
    }))
}

fn main() {
    let started_at = std::time::Instant::now();
    let parsed = match parse_args(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    let Some(mut args) = parsed else {
        return;
    };
    args.bench.started_at = Some(started_at);

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        if let Err(err) = shell::run(args) {
            eprintln!("peekaboo-gui: {err}");
            std::process::exit(1);
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = args;
        eprintln!("peekaboo-gui: the GPUI shell is not available on this platform yet (M1-17)");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Args>, String> {
        parse_args(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn parses_cache_dir_folder_and_profile() {
        let args = parse(&[
            "--cache-dir",
            "tiles",
            "--folder",
            "photos",
            "--profile",
            "lean",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(args.cache_dir, Some(PathBuf::from("tiles")));
        assert_eq!(args.folder, Some(PathBuf::from("photos")));
        assert_eq!(args.open_path, None);
        assert!(!args.no_cache);
        assert_eq!(args.profile, Profile::Lean);
    }

    #[test]
    fn defaults_to_the_default_profile_and_no_cache_dir() {
        let args = parse(&[]).unwrap().unwrap();
        assert_eq!(args.cache_dir, None);
        assert_eq!(args.folder, None);
        assert_eq!(args.open_path, None);
        assert!(!args.no_cache);
        assert!(!args.debug);
        assert_eq!(args.profile, Profile::Default);
        let args = parse(&["--no-cache"]).unwrap().unwrap();
        assert!(args.no_cache);
        let args = parse(&["--debug"]).unwrap().unwrap();
        assert!(args.debug);
        let args = parse(&["--settings"]).unwrap().unwrap();
        assert!(args.view.open_settings);
    }

    #[test]
    fn parses_positional_image_and_folder_from_file_association() {
        let dir = std::env::temp_dir().join(format!("peekaboo-assoc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let image = dir.join("photo.jpg");
        std::fs::write(&image, b"fake").unwrap();

        let image_str = image.to_string_lossy().into_owned();
        let args = parse(&[&image_str, "--profile", "roomy"]).unwrap().unwrap();
        assert_eq!(args.open_path, Some(image.clone()));
        assert_eq!(args.folder, Some(dir.clone()));
        assert_eq!(args.profile, Profile::Roomy);

        let dir_str = dir.to_string_lossy().into_owned();
        let args = parse(&[&dir_str]).unwrap().unwrap();
        assert_eq!(args.open_path, Some(dir.clone()));
        assert_eq!(args.folder, Some(dir.clone()));

        assert!(parse(&[&image_str, &dir_str]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_view_preferences_and_rejects_invalid_values() {
        let args = parse(&["--strip", "left", "--wheel", "navigate", "--immersive"])
            .unwrap()
            .unwrap();
        assert_eq!(args.view.strip_visible, Some(true));
        assert_eq!(args.view.strip_position, Some(StripPosition::Left));
        assert_eq!(args.view.scroll_mode, Some(ScrollMode::Navigate));
        assert!(args.view.immersive);

        let args = parse(&["--strip", "none"]).unwrap().unwrap();
        assert_eq!(args.view.strip_visible, Some(false));
        assert_eq!(args.view.strip_position, Some(StripPosition::Bottom));

        assert!(
            parse(&["--strip", "top"])
                .unwrap_err()
                .contains("unknown strip position")
        );
        assert!(
            parse(&["--wheel", "spin"])
                .unwrap_err()
                .contains("unknown wheel mode")
        );

        let args = parse(&["--scope", "library", "--grouping", "folder"])
            .unwrap()
            .unwrap();
        assert_eq!(args.view.scan_scope, Some(ScanScope::Library));
        assert_eq!(args.view.grouping, Some(Grouping::ByFolder));
        assert!(
            parse(&["--scope", "disk"])
                .unwrap_err()
                .contains("unknown scan scope")
        );
        assert!(
            parse(&["--grouping", "color"])
                .unwrap_err()
                .contains("unknown grouping")
        );
    }

    #[test]
    fn parses_bench_pan_options_and_rejects_invalid_values() {
        let args = parse(&["--bench-pan", "3", "--bench-out", "target/pan.json"])
            .unwrap()
            .unwrap();
        assert_eq!(args.bench.pan_secs, Some(3));
        assert_eq!(args.bench.out, Some(PathBuf::from("target/pan.json")));
        let zoom = parse(&["--bench-zoom", "2"]).unwrap().unwrap();
        assert_eq!(zoom.bench.zoom_secs, Some(2));
        assert!(parse(&["--bench-zoom", "0"]).is_err());
        assert!(parse(&["--bench-zoom", "abc"]).is_err());
        assert!(parse(&["--bench-zoom"]).is_err());
        assert!(parse(&["--bench-pan", "0"]).is_err());
        assert!(parse(&["--bench-pan", "abc"]).is_err());
        assert!(parse(&["--bench-pan"]).is_err());
        assert!(parse(&["--bench-out"]).is_err());
        let bare = parse(&["--bench-bare-window"]).unwrap().unwrap();
        assert!(bare.bench.bare_window);
        assert_eq!(bare.bench.started_at, None);
        assert!(!parse(&[]).unwrap().unwrap().bench.bare_window);
    }

    #[test]
    fn version_and_help_exit_early() {
        assert!(parse(&["--version"]).unwrap().is_none());
        assert!(parse(&["-h"]).unwrap().is_none());
    }

    #[test]
    fn rejects_unknown_profile_and_arguments() {
        assert!(
            parse(&["--profile", "huge"])
                .unwrap_err()
                .contains("unknown profile: huge")
        );
        assert!(
            parse(&["--bogus"])
                .unwrap_err()
                .contains("unknown argument")
        );
        assert!(
            parse(&["--cache-dir"])
                .unwrap_err()
                .contains("--cache-dir requires a directory")
        );
        assert!(
            parse(&["--folder"])
                .unwrap_err()
                .contains("--folder requires a directory")
        );
    }

    fn relative_luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let v = ((color >> shift) & 0xFF) as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (l1, l2) = (
            relative_luminance(a).max(relative_luminance(b)),
            relative_luminance(a).min(relative_luminance(b)),
        );
        (l1 + 0.05) / (l2 + 0.05)
    }

    #[test]
    fn confirmed_interaction_tokens_meet_contrast_and_line_height_floors() {
        // INF-05 / UX-05: both palettes clear WCAG AA (4.5:1) and focus-ring
        // non-text contrast (3:1) on every chrome surface. The photo canvas
        // backdrop stays dark in light chrome, so it is only a surface in the
        // dark palette where chrome text can sit on it.
        for (label, palette, dark_chrome) in [
            ("dark", theme::PALETTE_DARK, true),
            ("light", theme::PALETTE_LIGHT, false),
        ] {
            assert_eq!(
                palette.bg_canvas,
                theme::BG_CANVAS,
                "{label}: canvas backdrop"
            );
            let mut surfaces = vec![
                palette.bg_app,
                palette.bg_panel,
                palette.bg_control,
                palette.state_hover,
            ];
            if dark_chrome {
                surfaces.insert(0, palette.bg_canvas);
            }
            for surface in surfaces {
                assert!(
                    contrast_ratio(palette.text_tertiary_accessible, surface) >= 4.5,
                    "{label}: text-tertiary-accessible fails AA on {surface:#x}"
                );
                assert!(
                    contrast_ratio(palette.focus_ring, surface) >= 3.0,
                    "{label}: focus-ring fails non-text contrast on {surface:#x}"
                );
            }
            // On STATE_PRESSED text-tertiary-accessible drops below 4.5:1;
            // pressed labels use text-secondary.
            assert!(
                contrast_ratio(palette.text_tertiary_accessible, palette.state_pressed) < 4.5,
                "{label}: pressed labels must use text-secondary"
            );
            assert!(
                contrast_ratio(palette.text_secondary, palette.state_pressed) >= 4.5,
                "{label}: text-secondary fails AA on STATE_PRESSED"
            );
            assert!(
                contrast_ratio(palette.accent, palette.on_accent) >= 4.5,
                "{label}: accent/on-accent fails AA"
            );
        }

        // Every typography line height leaves >= 1.4x font size vertical room (CoreText check).
        for (size, line_height) in [
            (theme::TYPE_METRIC, theme::TYPE_METRIC_LINE_HEIGHT),
            (theme::TYPE_TITLE, theme::TYPE_TITLE_LINE_HEIGHT),
            (theme::TYPE_HEADING, theme::TYPE_HEADING_LINE_HEIGHT),
            (theme::TYPE_BODY, theme::TYPE_BODY_LINE_HEIGHT),
            (theme::TYPE_CAPTION, theme::TYPE_CAPTION_LINE_HEIGHT),
            (theme::TYPE_MICRO, theme::TYPE_MICRO_LINE_HEIGHT),
        ] {
            assert!(
                line_height >= size * 1.4,
                "line height {line_height} too tight for {size}"
            );
        }

        let motion = (
            theme::MOTION_REDUCED_MS,
            theme::MOTION_FAST_MS,
            theme::MOTION_BASE_MS,
        );
        assert_eq!(motion.0, 0);
        assert!(motion.1 < motion.2);
        let focus_geom = (theme::FOCUS_RING_WIDTH, theme::FOCUS_RING_OFFSET);
        assert!(focus_geom.0 >= 2.0 && focus_geom.1 >= 2.0);
        let disabled_opacity = theme::DISABLED_OPACITY;
        assert!((0.0..1.0).contains(&disabled_opacity));
    }

    #[test]
    fn both_locales_longest_strings_fit_design_token_layouts() {
        // UXH-04: the settings content column is SETTINGS_SIZE_W - SETTINGS_NAV_WIDTH
        // (580 px). At the body font token it fits >= 40 characters per line; detail
        // copy wraps to at most 6 lines, and short menu/label strings stay on one line.
        let content_px = theme::SETTINGS_SIZE_W - theme::SETTINGS_NAV_WIDTH;
        let chars_per_line = (content_px / theme::TYPE_BODY) as usize;
        assert!(chars_per_line >= 40, "content column too narrow");
        let max_wrapped = chars_per_line * 6;
        for (zh, en) in crate::i18n::CATALOG {
            assert!(zh.chars().count() <= max_wrapped, "zh overflow: {zh}");
            assert!(en.chars().count() <= max_wrapped, "en overflow: {en}");
            if zh.chars().count() <= 10 {
                assert!(
                    en.chars().count() <= 48,
                    "single-line label overflow: {zh} -> {en}"
                );
            }
        }
        // Design-token contrast floors hold for both palettes; locale selection
        // never alters palette tokens.
        for palette in [theme::PALETTE_DARK, theme::PALETTE_LIGHT] {
            assert!(contrast_ratio(palette.text_secondary, palette.bg_panel) >= 4.5);
            assert!(contrast_ratio(palette.text_primary, palette.bg_panel) >= 4.5);
        }
    }

    #[test]
    fn parses_compare_launch_flags_and_rejects_invalid_values() {
        use peekaboo_core::CompareMode;

        let args = parse(&[
            "--compare",
            "b.png",
            "--compare-mode",
            "side-by-side",
            "--split",
            "0.35",
            "--diff",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(args.compare.path, Some(PathBuf::from("b.png")));
        assert_eq!(args.compare.mode, CompareMode::SideBySide);
        assert!((args.compare.split - 0.35).abs() < 1e-6);
        assert!(args.compare.diff);

        let defaults = parse(&[]).unwrap().unwrap().compare;
        assert_eq!(defaults.mode, CompareMode::Split);
        assert_eq!(defaults.split, 0.5);
        assert!(!defaults.diff);
        assert!(defaults.path.is_none());

        assert!(
            parse(&["--compare-mode", "diagonal"])
                .unwrap_err()
                .contains("unknown compare mode")
        );
        assert!(
            parse(&["--split", "1.5"])
                .unwrap_err()
                .contains("invalid --split")
        );
        assert!(
            parse(&["--split", "nan"])
                .unwrap_err()
                .contains("invalid --split")
        );
        assert!(parse(&["--compare"]).is_err());
    }
}
