//! Persisted viewer preferences (UX-01).
//!
//! Owned by the preferences workstream; wiring into the shell is pending, so the
//! module keeps `#![allow(dead_code)]` until the integrator calls it.

#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::state::{
    DEFAULT_ZOOM_MAX_PCT, DEFAULT_ZOOM_MIN_PCT, Grouping, ScanScope, ScrollMode, StripPosition,
    ViewConfig, Workspace, valid_zoom_bounds, valid_zoom_step,
};

/// Name of the preferences file inside the platform config directory.
pub const PREFERENCES_FILE: &str = "preferences.json";

/// Stable on-disk tokens for [`StripPosition`]. `none` is accepted on load and
/// hides the strip; [`StripPosition`] itself only models the docked edges.
pub const STRIP_POSITION_TOKENS: &[&str] = &["bottom", "left", "right", "none"];
/// Stable on-disk tokens for [`ScrollMode`].
pub const SCROLL_MODE_TOKENS: &[&str] = &["smart", "zoom", "navigate"];
/// Stable on-disk tokens for [`ScanScope`].
pub const SCAN_SCOPE_TOKENS: &[&str] = &["folder", "recursive", "library"];
/// Stable on-disk tokens for [`Grouping`].
pub const GROUPING_TOKENS: &[&str] = &["flat", "folder"];
pub const SORT_MODE_TOKENS: &[&str] = &[
    "natural",
    "name-bytes",
    "mtime",
    "captured",
    "size",
    "pixels",
];
/// Stable on-disk tokens for [`Workspace`].
pub const WORKSPACE_TOKENS: &[&str] = &["simple", "browse", "wall"];
/// Stable on-disk tokens for [`Appearance`] (UX-05).
pub const APPEARANCE_TOKENS: &[&str] = &["system", "light", "dark"];
/// Stable on-disk tokens for [`crate::i18n::Language`] (UXH-04).
pub const LANGUAGE_TOKENS: &[&str] = &["system", "en", "zh"];
/// Stable on-disk tokens for [`crate::print_layout::LayoutPreset`] (PRINT-03).
pub const PRINT_LAYOUT_TOKENS: &[&str] = &["1-up", "2-up", "4-up", "3x3"];
/// Stable on-disk tokens for ICC rendering intent (M3-11).
pub const RENDERING_INTENT_TOKENS: &[&str] = &["relative-colorimetric", "perceptual"];
/// Maximum number of recent files/folders kept in preferences (OPEN-03).
pub const MAX_RECENT: usize = 12;
/// Default exponential zoom step in percent (125 = 1.25×, ZOOM-01).
pub const DEFAULT_ZOOM_STEP_PCT: u32 = 125;

/// Validates a persisted zoom step in percent (`105`..=`200`, i.e. 1.05×..=2.0×).
pub fn valid_zoom_step_pct(pct: u32) -> Option<u32> {
    valid_zoom_step(pct as f32 / 100.0).map(|_| pct)
}

/// Persisted window frame in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowBounds {
    /// A usable frame has finite coordinates and a strictly positive size.
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// Map a [`StripPosition`] to its stable on-disk token.
pub fn strip_position_token(position: StripPosition) -> &'static str {
    match position {
        StripPosition::Bottom => "bottom",
        StripPosition::Left => "left",
        StripPosition::Right => "right",
    }
}

/// Map a [`ScrollMode`] to its stable on-disk token.
pub fn scroll_mode_token(mode: ScrollMode) -> &'static str {
    match mode {
        ScrollMode::Smart => "smart",
        ScrollMode::Zoom => "zoom",
        ScrollMode::Navigate => "navigate",
    }
}

/// Map a [`ScanScope`] to its stable on-disk token.
pub fn scan_scope_token(scope: ScanScope) -> &'static str {
    match scope {
        ScanScope::Folder => "folder",
        ScanScope::Recursive => "recursive",
        ScanScope::Library => "library",
    }
}

/// Map a [`Grouping`] to its stable on-disk token.
pub fn grouping_token(grouping: Grouping) -> &'static str {
    match grouping {
        Grouping::Flat => "flat",
        Grouping::ByFolder => "folder",
    }
}

/// Chrome appearance override (UX-05). `System` follows the OS setting and
/// defaults to dark when the platform cannot report an appearance; the image
/// canvas backdrop stays dark in both modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    /// Stable on-disk token for this override.
    pub fn token(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Parse a persisted appearance token; unknown values fall back to `System`.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    /// Resolve the effective light-chrome flag against the OS appearance.
    pub fn resolve(self, os_light: bool) -> bool {
        match self {
            Self::System => os_light,
            Self::Light => true,
            Self::Dark => false,
        }
    }
}

/// Resolve the active shell palette from an appearance override and the OS
/// window appearance (UX-05). The dark canvas backdrop is shared by both.
pub fn palette_for(appearance: Appearance, os_light: bool) -> crate::theme::Palette {
    if appearance.resolve(os_light) {
        crate::theme::PALETTE_LIGHT
    } else {
        crate::theme::PALETTE_DARK
    }
}

/// Persisted viewer preferences. Every field is optional so "not set" stays
/// distinguishable from `false` or the built-in default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preferences {
    pub strip_visible: Option<bool>,
    /// One of [`STRIP_POSITION_TOKENS`].
    pub strip_position: Option<String>,
    /// One of [`SCROLL_MODE_TOKENS`].
    pub scroll_mode: Option<String>,
    /// One of [`SCAN_SCOPE_TOKENS`].
    pub scan_scope: Option<String>,
    /// One of [`GROUPING_TOKENS`].
    pub grouping: Option<String>,
    /// One of [`SORT_MODE_TOKENS`] (BRW-03); `None` means natural order.
    pub sort_mode: Option<String>,
    /// Configured zoom range in percent (1..=100 and 100..=6400, min < max).
    pub zoom_min_pct: Option<u32>,
    pub zoom_max_pct: Option<u32>,
    /// Exponential zoom step in percent for `+` / `-` (105..=200, default 125).
    pub zoom_step_pct: Option<u32>,
    pub sidebar_visible: Option<bool>,
    pub tree_visible: Option<bool>,
    /// Last explicitly selected one-click workspace preset (UX-03). Cleared when the
    /// user manually tweaks a preset-controlled layout switch; individual fields above
    /// always hold the concrete layout restored on next launch.
    pub workspace: Option<String>,
    pub window_bounds: Option<WindowBounds>,
    /// Clear prepared tile entries on exit (IDX-03).
    pub clear_tiles_on_exit: Option<bool>,
    /// Apply the display colour pass even to untagged sRGB sources (M3-09).
    pub always_apply_color: Option<bool>,
    /// Opt-in PQ/HLG → SDR tone map in the derived tile pass (M3-10).
    pub hdr_tone_map: Option<bool>,
    /// ICC rendering intent of the display colour pass (M3-11):
    /// `relative-colorimetric` (default) or `perceptual`.
    pub rendering_intent: Option<String>,
    /// One-click low-data preset: disables layered neighbour prefetch (M1-34).
    pub low_data: Option<bool>,
    /// Chrome appearance override (UX-05); `None` means follow the OS.
    pub appearance: Option<String>,
    /// Interface language override (UXH-04); `None` means follow the system locale.
    pub language: Option<String>,
    /// Slideshow interval in seconds (2..=30, BRW-04); `None` means default 5 s.
    pub slideshow_interval_secs: Option<u32>,
    /// Slideshow loops the folder / collection pass (BRW-04).
    pub slideshow_loop: Option<bool>,
    /// Slideshow visits images in random order (BRW-04).
    pub slideshow_random: Option<bool>,
    /// Multi-image print layout preset token (PRINT-03); `None` means default 4-up.
    pub print_layout: Option<String>,
    /// Print layout page margins (PRINT-03); `None` means margins on.
    pub print_layout_margins: Option<bool>,
    /// Print layout filename captions (PRINT-03); `None` means captions off.
    pub print_layout_captions: Option<bool>,
    /// Most-recently-opened files and folders, newest first, bounded by [`MAX_RECENT`].
    /// Stored locally only; never uploaded or shared.
    pub recent: Vec<PathBuf>,
    /// Unix-second open timestamps aligned with [`Self::recent`] (`0` = unknown for
    /// legacy entries). Shown as "opened N ago" instead of the file's mtime.
    pub recent_opened_at: Vec<u64>,
}

impl Preferences {
    /// Typed strip position. The `none` token has no docked edge and yields `None`.
    pub fn strip_position(&self) -> Option<StripPosition> {
        match self.strip_position.as_deref()? {
            "bottom" => Some(StripPosition::Bottom),
            "left" => Some(StripPosition::Left),
            "right" => Some(StripPosition::Right),
            _ => None,
        }
    }

    pub fn scroll_mode(&self) -> Option<ScrollMode> {
        match self.scroll_mode.as_deref()? {
            "smart" => Some(ScrollMode::Smart),
            "zoom" => Some(ScrollMode::Zoom),
            "navigate" => Some(ScrollMode::Navigate),
            _ => None,
        }
    }

    pub fn scan_scope(&self) -> Option<ScanScope> {
        match self.scan_scope.as_deref()? {
            "folder" => Some(ScanScope::Folder),
            "recursive" => Some(ScanScope::Recursive),
            "library" => Some(ScanScope::Library),
            _ => None,
        }
    }

    pub fn grouping(&self) -> Option<Grouping> {
        match self.grouping.as_deref()? {
            "flat" => Some(Grouping::Flat),
            "folder" => Some(Grouping::ByFolder),
            _ => None,
        }
    }

    /// Typed appearance override (UX-05); `None` means follow the OS.
    pub fn appearance(&self) -> Appearance {
        self.appearance
            .as_deref()
            .and_then(Appearance::parse)
            .unwrap_or_default()
    }

    /// Typed interface language override (UXH-04); `None` means follow the system locale.
    pub fn language(&self) -> crate::i18n::Language {
        self.language
            .as_deref()
            .and_then(crate::i18n::Language::parse)
            .unwrap_or_default()
    }

    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = Some(appearance.token().to_string());
    }

    /// Resolved slideshow options (BRW-04): persisted values over built-in defaults.
    pub fn slideshow_options(&self) -> crate::slideshow::SlideshowOptions {
        crate::slideshow::SlideshowOptions {
            interval_secs: self
                .slideshow_interval_secs
                .map(crate::slideshow::clamped_interval)
                .unwrap_or(crate::slideshow::DEFAULT_INTERVAL_SECS),
            loop_enabled: self.slideshow_loop.unwrap_or(true),
            random_order: self.slideshow_random.unwrap_or(false),
        }
    }

    /// Resolved multi-image print layout settings (PRINT-03): persisted values
    /// over the built-in defaults (4-up, margins on, captions off).
    pub fn print_layout_settings(&self) -> crate::print_layout::LayoutSettings {
        let defaults = crate::print_layout::LayoutSettings::default();
        crate::print_layout::LayoutSettings {
            preset: self
                .print_layout
                .as_deref()
                .and_then(crate::print_layout::LayoutPreset::parse)
                .unwrap_or(defaults.preset),
            margins: self.print_layout_margins.unwrap_or(defaults.margins),
            captions: self.print_layout_captions.unwrap_or(defaults.captions),
        }
    }

    pub fn set_strip_position(&mut self, position: StripPosition) {
        self.strip_position = Some(strip_position_token(position).to_string());
    }

    pub fn set_scroll_mode(&mut self, mode: ScrollMode) {
        self.scroll_mode = Some(scroll_mode_token(mode).to_string());
    }

    pub fn set_scan_scope(&mut self, scope: ScanScope) {
        self.scan_scope = Some(scan_scope_token(scope).to_string());
    }

    pub fn set_grouping(&mut self, grouping: Grouping) {
        self.grouping = Some(grouping_token(grouping).to_string());
    }

    /// Strip sort mode (BRW-03), defaulting to `natural`.
    pub fn sort_mode(&self) -> peekaboo_core::SortMode {
        self.sort_mode
            .as_deref()
            .and_then(peekaboo_core::SortMode::parse)
            .unwrap_or_default()
    }

    /// Selected workspace preset, or `None` when customised / never chosen.
    pub fn workspace(&self) -> Option<Workspace> {
        Workspace::from_token(self.workspace.as_deref()?)
    }

    pub fn set_workspace(&mut self, workspace: Workspace) {
        self.workspace = Some(workspace.token().to_string());
    }

    /// Stores a validated zoom range in percent.
    pub fn set_zoom_bounds(&mut self, min_pct: u32, max_pct: u32) -> bool {
        if valid_zoom_bounds(min_pct, max_pct).is_none() {
            return false;
        }
        self.zoom_min_pct = Some(min_pct);
        self.zoom_max_pct = Some(max_pct);
        true
    }

    /// Resolves the persisted ICC rendering intent, defaulting to relative colorimetric.
    pub fn color_rendering_intent(&self) -> peekaboo_core::RenderingIntent {
        self.rendering_intent
            .as_deref()
            .and_then(peekaboo_core::RenderingIntent::parse)
            .unwrap_or_default()
    }

    /// Clears the persisted view preferences (strip visibility and position, wheel
    /// mode, scan scope, grouping, sort mode, zoom bounds, sidebar visibility and
    /// window bounds) so the next launch uses built-in defaults. The recent list is
    /// kept. Returns `true` when anything was cleared.
    pub fn reset_view_settings(&mut self) -> bool {
        let changed = self.strip_visible.is_some()
            || self.strip_position.is_some()
            || self.scroll_mode.is_some()
            || self.scan_scope.is_some()
            || self.grouping.is_some()
            || self.sort_mode.is_some()
            || self.zoom_min_pct.is_some()
            || self.zoom_max_pct.is_some()
            || self.zoom_step_pct.is_some()
            || self.sidebar_visible.is_some()
            || self.tree_visible.is_some()
            || self.workspace.is_some()
            || self.window_bounds.is_some();
        self.strip_visible = None;
        self.strip_position = None;
        self.scroll_mode = None;
        self.scan_scope = None;
        self.grouping = None;
        self.sort_mode = None;
        self.zoom_min_pct = None;
        self.zoom_max_pct = None;
        self.zoom_step_pct = None;
        self.sidebar_visible = None;
        self.tree_visible = None;
        self.workspace = None;
        self.window_bounds = None;
        changed
    }

    /// Moves `path` to the front of the recent list, deduplicating and bounding it,
    /// and refreshes its open timestamp. Returns `true` when the order/membership
    /// changed (the timestamp is refreshed even when `path` was already first).
    pub fn record_recent(&mut self, path: PathBuf) -> bool {
        self.record_recent_at(path, unix_now_secs())
    }

    /// Deterministic form of [`Self::record_recent`] with an explicit timestamp.
    pub fn record_recent_at(&mut self, path: PathBuf, now_secs: u64) -> bool {
        if path.as_os_str().is_empty() {
            return false;
        }
        self.normalise_recent_opened();
        let existing = self.recent.iter().position(|entry| entry == &path);
        let order_changed = !(existing == Some(0) && self.recent.len() <= MAX_RECENT);
        if let Some(index) = existing {
            self.recent.remove(index);
            self.recent_opened_at.remove(index);
        }
        self.recent.insert(0, path);
        self.recent_opened_at.insert(0, now_secs);
        self.recent.truncate(MAX_RECENT);
        self.recent_opened_at.truncate(MAX_RECENT);
        order_changed
    }

    /// Clears the recent list. Returns `true` when it was non-empty.
    pub fn clear_recent(&mut self) -> bool {
        if self.recent.is_empty() {
            return false;
        }
        self.recent.clear();
        self.recent_opened_at.clear();
        true
    }

    /// Removes a single recent entry (including missing ones). Returns `true` when removed.
    pub fn remove_recent(&mut self, target: &Path) -> bool {
        self.normalise_recent_opened();
        let Some(index) = self.recent.iter().position(|path| path == target) else {
            return false;
        };
        self.recent.remove(index);
        self.recent_opened_at.remove(index);
        true
    }

    /// Recorded open time of `path`, or `None` when unknown (legacy entries or untimed).
    pub fn recent_opened_time(&self, path: &Path) -> Option<SystemTime> {
        let index = self.recent.iter().position(|entry| entry == path)?;
        let secs = self.recent_opened_at.get(index).copied().unwrap_or(0);
        (secs > 0).then(|| UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn normalise_recent_opened(&mut self) {
        self.recent_opened_at.resize(self.recent.len(), 0);
    }

    /// Resolves persisted values with explicit CLI overrides and built-in defaults.
    ///
    /// Precedence: explicit CLI flag > persisted value > built-in default.
    /// Built-in defaults: strip visible, bottom; wheel smart; scope recursive
    /// (OPEN-04); grouping by folder (BRW-02); zoom 2%–800%; sidebar and source
    /// tree hidden; no forced window bounds.
    /// A persisted `strip_position: "none"` hides the strip unless overridden.
    /// This is pure: CLI overrides never rewrite the persisted file.
    pub fn resolve(&self, cli: &CliOverrides) -> ResolvedPreferences {
        let defaults = ResolvedPreferences::default();
        let persisted_hides_strip = self.strip_position.as_deref() == Some("none");
        let strip_visible = cli.strip_visible.or(self.strip_visible).unwrap_or(
            if persisted_hides_strip && cli.strip_position.is_none() {
                false
            } else {
                defaults.strip_visible
            },
        );
        ResolvedPreferences {
            strip_visible,
            strip_position: cli
                .strip_position
                .or_else(|| self.strip_position())
                .unwrap_or(defaults.strip_position),
            scroll_mode: cli
                .scroll_mode
                .or_else(|| self.scroll_mode())
                .unwrap_or(defaults.scroll_mode),
            scan_scope: cli
                .scan_scope
                .or_else(|| self.scan_scope())
                .unwrap_or(defaults.scan_scope),
            grouping: cli
                .grouping
                .or_else(|| self.grouping())
                .unwrap_or(defaults.grouping),
            zoom_min_pct: self.zoom_min_pct.unwrap_or(defaults.zoom_min_pct),
            zoom_max_pct: self.zoom_max_pct.unwrap_or(defaults.zoom_max_pct),
            zoom_step_pct: self
                .zoom_step_pct
                .and_then(valid_zoom_step_pct)
                .unwrap_or(defaults.zoom_step_pct),
            sidebar_visible: cli
                .sidebar_visible
                .or(self.sidebar_visible)
                .unwrap_or(defaults.sidebar_visible),
            window_bounds: cli
                .window_bounds
                .or(self.window_bounds)
                .filter(WindowBounds::is_valid),
        }
    }

    /// Serialises the set fields as a small stable JSON object.
    pub fn to_json(&self) -> String {
        let mut fields: Vec<String> = Vec::new();
        if let Some(value) = self.strip_visible {
            fields.push(format!("\"strip_visible\": {value}"));
        }
        if let Some(value) = &self.strip_position {
            fields.push(format!("\"strip_position\": {}", json_string(value)));
        }
        if let Some(value) = &self.scroll_mode {
            fields.push(format!("\"scroll_mode\": {}", json_string(value)));
        }
        if let Some(value) = &self.scan_scope {
            fields.push(format!("\"scan_scope\": {}", json_string(value)));
        }
        if let Some(value) = &self.grouping {
            fields.push(format!("\"grouping\": {}", json_string(value)));
        }
        if let Some(value) = &self.sort_mode {
            fields.push(format!("\"sort_mode\": {}", json_string(value)));
        }
        if let (Some(min), Some(max)) = (self.zoom_min_pct, self.zoom_max_pct)
            && valid_zoom_bounds(min, max).is_some()
        {
            fields.push(format!("\"zoom_min_pct\": {min}"));
            fields.push(format!("\"zoom_max_pct\": {max}"));
        }
        if let Some(step_pct) = self.zoom_step_pct.and_then(valid_zoom_step_pct) {
            fields.push(format!("\"zoom_step_pct\": {step_pct}"));
        }
        if let Some(value) = self.sidebar_visible {
            fields.push(format!("\"sidebar_visible\": {value}"));
        }
        if let Some(value) = self.tree_visible {
            fields.push(format!("\"tree_visible\": {value}"));
        }
        if let Some(workspace) = self.workspace() {
            fields.push(format!("\"workspace\": {}", json_string(workspace.token())));
        }
        if let Some(value) = self.clear_tiles_on_exit {
            fields.push(format!("\"clear_tiles_on_exit\": {value}"));
        }
        if let Some(value) = self.always_apply_color {
            fields.push(format!("\"always_apply_color\": {value}"));
        }
        if let Some(value) = self.hdr_tone_map {
            fields.push(format!("\"hdr_tone_map\": {value}"));
        }
        if let Some(value) = self
            .rendering_intent
            .as_deref()
            .and_then(|v| peekaboo_core::RenderingIntent::parse(v).map(|_| v))
        {
            fields.push(format!("\"rendering_intent\": {}", json_string(value)));
        }
        if let Some(value) = self.low_data {
            fields.push(format!("\"low_data\": {value}"));
        }
        if let Some(appearance) = self.appearance.as_deref().and_then(Appearance::parse)
            && appearance != Appearance::System
        {
            fields.push(format!(
                "\"appearance\": {}",
                json_string(appearance.token())
            ));
        }
        if let Some(token) = self
            .language
            .as_deref()
            .and_then(crate::i18n::Language::parse)
            .map(crate::i18n::Language::token)
        {
            fields.push(format!("\"language\": {}", json_string(token)));
        }
        if let Some(secs) = self
            .slideshow_interval_secs
            .map(crate::slideshow::clamped_interval)
        {
            fields.push(format!("\"slideshow_interval_secs\": {secs}"));
        }
        if let Some(value) = self.slideshow_loop {
            fields.push(format!("\"slideshow_loop\": {value}"));
        }
        if let Some(value) = self.slideshow_random {
            fields.push(format!("\"slideshow_random\": {value}"));
        }
        if let Some(token) = self
            .print_layout
            .as_deref()
            .and_then(crate::print_layout::LayoutPreset::parse)
            .map(|preset| preset.token())
        {
            fields.push(format!("\"print_layout\": {}", json_string(token)));
        }
        if let Some(value) = self.print_layout_margins {
            fields.push(format!("\"print_layout_margins\": {value}"));
        }
        if let Some(value) = self.print_layout_captions {
            fields.push(format!("\"print_layout_captions\": {value}"));
        }
        if let Some(bounds) = self.window_bounds.filter(WindowBounds::is_valid) {
            fields.push(format!(
                "\"window_bounds\": {{\"x\": {}, \"y\": {}, \"width\": {}, \"height\": {}}}",
                bounds.x, bounds.y, bounds.width, bounds.height
            ));
        }
        if !self.recent.is_empty() {
            let items: Vec<String> = self
                .recent
                .iter()
                .take(MAX_RECENT)
                .map(|path| json_string(&path.to_string_lossy()))
                .collect();
            fields.push(format!("\"recent\": [{}]", items.join(", ")));
            let times: Vec<String> = (0..self.recent.len().min(MAX_RECENT))
                .map(|i| {
                    let secs = self.recent_opened_at.get(i).copied().unwrap_or(0);
                    format!("\"{secs}\"")
                })
                .collect();
            fields.push(format!("\"recent_opened\": [{}]", times.join(", ")));
        }
        if fields.is_empty() {
            "{}\n".to_string()
        } else {
            format!("{{\n  {}\n}}\n", fields.join(",\n  "))
        }
    }

    /// Loads preferences from `dir/preferences.json`. Never fails: missing files
    /// yield defaults without a warning; corrupt files or bad fields yield a
    /// warning and fall back to defaults (or drop just the bad field).
    pub fn load_from_dir(dir: &Path) -> LoadedPreferences {
        let path = dir.join(PREFERENCES_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => parse_bytes(&bytes, &path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => LoadedPreferences::default(),
            Err(err) => LoadedPreferences {
                prefs: Preferences::default(),
                warning: Some(format!(
                    "could not read preferences at {}: {err}",
                    path.display()
                )),
            },
        }
    }

    /// Atomically saves preferences to `dir/preferences.json`, creating `dir`
    /// (and parents) if needed. Writes a sibling temp file and renames it over
    /// the target, so readers never see a partial file.
    pub fn save_to_dir(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("could not create config dir {}: {err}", dir.display()))?;
        let target = dir.join(PREFERENCES_FILE);
        let tmp = dir.join(format!("{PREFERENCES_FILE}.tmp-{}", std::process::id()));
        let json = self.to_json();
        if let Err(err) = write_temp_file(&tmp, json.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("could not write {}: {err}", tmp.display()));
        }
        if let Err(err) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("could not replace {}: {err}", target.display()));
        }
        Ok(())
    }

    /// Loads preferences from the platform config directory.
    pub fn load() -> LoadedPreferences {
        match config_dir() {
            Ok(dir) => Self::load_from_dir(&dir),
            Err(err) => LoadedPreferences {
                prefs: Preferences::default(),
                warning: Some(format!("could not locate config directory: {err}")),
            },
        }
    }

    /// Saves preferences to the platform config directory.
    pub fn save(&self) -> Result<(), String> {
        let dir = config_dir()?;
        self.save_to_dir(&dir)
    }
}

/// Explicit per-session overrides from the command line.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CliOverrides {
    pub strip_visible: Option<bool>,
    pub strip_position: Option<StripPosition>,
    pub scroll_mode: Option<ScrollMode>,
    pub scan_scope: Option<ScanScope>,
    pub grouping: Option<Grouping>,
    pub sidebar_visible: Option<bool>,
    pub window_bounds: Option<WindowBounds>,
}

impl From<ViewConfig> for CliOverrides {
    fn from(view: ViewConfig) -> Self {
        Self {
            strip_visible: view.strip_visible,
            strip_position: view.strip_position,
            scroll_mode: view.scroll_mode,
            scan_scope: view.scan_scope,
            grouping: view.grouping,
            sidebar_visible: None,
            window_bounds: None,
        }
    }
}

/// Concrete values after applying CLI overrides over persisted preferences.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedPreferences {
    pub strip_visible: bool,
    pub strip_position: StripPosition,
    pub scroll_mode: ScrollMode,
    pub scan_scope: ScanScope,
    pub grouping: Grouping,
    pub zoom_min_pct: u32,
    pub zoom_max_pct: u32,
    pub zoom_step_pct: u32,
    pub sidebar_visible: bool,
    pub window_bounds: Option<WindowBounds>,
}

impl Default for ResolvedPreferences {
    fn default() -> Self {
        Self {
            strip_visible: true,
            strip_position: StripPosition::Bottom,
            scroll_mode: ScrollMode::Smart,
            scan_scope: ScanScope::Recursive,
            grouping: Grouping::ByFolder,
            zoom_min_pct: DEFAULT_ZOOM_MIN_PCT,
            zoom_max_pct: DEFAULT_ZOOM_MAX_PCT,
            zoom_step_pct: DEFAULT_ZOOM_STEP_PCT,
            sidebar_visible: false,
            window_bounds: None,
        }
    }
}

/// Result of [`Preferences::load`] / [`Preferences::load_from_dir`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedPreferences {
    pub prefs: Preferences,
    pub warning: Option<String>,
}

/// Platform config directory:
/// - `PEEKABOO_CONFIG_DIR` when set and non-empty;
/// - macOS: `~/Library/Application Support/Peekaboo`;
/// - Windows: `%LOCALAPPDATA%\Peekaboo\config`;
/// - Linux/other: `$XDG_CONFIG_HOME/peekaboo` or `~/.config/peekaboo`.
pub fn config_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("PEEKABOO_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Peekaboo"))
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| "LOCALAPPDATA is not set".to_string())?;
        Ok(PathBuf::from(base).join("Peekaboo").join("config"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
            return Ok(PathBuf::from(xdg).join("peekaboo"));
        }
        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
        Ok(PathBuf::from(home).join(".config").join("peekaboo"))
    }
}

/// Full path of the preferences file under the platform config directory.
pub fn preferences_path() -> Result<PathBuf, String> {
    Ok(config_dir()?.join(PREFERENCES_FILE))
}

fn write_temp_file(tmp: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(tmp)?;
    file.write_all(contents)?;
    file.sync_all()
}

fn parse_bytes(bytes: &[u8], path: &Path) -> LoadedPreferences {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => {
            return LoadedPreferences {
                prefs: Preferences::default(),
                warning: Some(format!(
                    "ignoring corrupt preferences at {}: invalid UTF-8 ({err})",
                    path.display()
                )),
            };
        }
    };
    match parse_preferences_json(text) {
        Ok(mut loaded) => {
            if let Some(warning) = loaded.warning.take() {
                loaded.warning = Some(format!("preferences at {}: {warning}", path.display()));
            }
            loaded
        }
        Err(err) => LoadedPreferences {
            prefs: Preferences::default(),
            warning: Some(format!(
                "ignoring corrupt preferences at {}: {err}",
                path.display()
            )),
        },
    }
}

fn parse_preferences_json(text: &str) -> Result<LoadedPreferences, String> {
    let mut reader = JsonReader::new(text);
    reader.skip_ws();
    reader.expect(b'{')?;
    let mut prefs = Preferences::default();
    let mut warnings: Vec<String> = Vec::new();
    reader.skip_ws();
    if reader.peek() == Some(b'}') {
        reader.pos += 1;
    } else {
        loop {
            reader.skip_ws();
            let key = reader.parse_string()?;
            reader.skip_ws();
            reader.expect(b':')?;
            reader.skip_ws();
            let value_start = reader.pos;
            let result: Result<(), String> = match key.as_str() {
                "strip_visible" => reader
                    .parse_bool()
                    .map(|value| prefs.strip_visible = Some(value)),
                "strip_position" => reader
                    .parse_token(STRIP_POSITION_TOKENS, "strip position")
                    .map(|value| prefs.strip_position = Some(value)),
                "scroll_mode" => reader
                    .parse_token(SCROLL_MODE_TOKENS, "wheel mode")
                    .map(|value| prefs.scroll_mode = Some(value)),
                "scan_scope" => reader
                    .parse_token(SCAN_SCOPE_TOKENS, "scan scope")
                    .map(|value| prefs.scan_scope = Some(value)),
                "grouping" => reader
                    .parse_token(GROUPING_TOKENS, "grouping")
                    .map(|value| prefs.grouping = Some(value)),
                "sort_mode" => reader
                    .parse_token(SORT_MODE_TOKENS, "sort mode")
                    .map(|value| prefs.sort_mode = Some(value)),
                "zoom_min_pct" => reader
                    .parse_u32()
                    .map(|value| prefs.zoom_min_pct = Some(value)),
                "zoom_max_pct" => reader
                    .parse_u32()
                    .map(|value| prefs.zoom_max_pct = Some(value)),
                "zoom_step_pct" => reader
                    .parse_u32()
                    .map(|value| prefs.zoom_step_pct = Some(value)),
                "sidebar_visible" => reader
                    .parse_bool()
                    .map(|value| prefs.sidebar_visible = Some(value)),
                "tree_visible" => reader
                    .parse_bool()
                    .map(|value| prefs.tree_visible = Some(value)),
                "workspace" => reader
                    .parse_token(WORKSPACE_TOKENS, "workspace")
                    .map(|value| prefs.workspace = Some(value)),
                "window_bounds" => reader
                    .parse_window_bounds()
                    .map(|value| prefs.window_bounds = Some(value)),
                "clear_tiles_on_exit" => reader
                    .parse_bool()
                    .map(|value| prefs.clear_tiles_on_exit = Some(value)),
                "always_apply_color" => reader
                    .parse_bool()
                    .map(|value| prefs.always_apply_color = Some(value)),
                "hdr_tone_map" => reader
                    .parse_bool()
                    .map(|value| prefs.hdr_tone_map = Some(value)),
                "rendering_intent" => reader
                    .parse_token(RENDERING_INTENT_TOKENS, "rendering_intent")
                    .map(|value| prefs.rendering_intent = Some(value)),
                "low_data" => reader
                    .parse_bool()
                    .map(|value| prefs.low_data = Some(value)),
                "appearance" => reader
                    .parse_token(APPEARANCE_TOKENS, "appearance")
                    .map(|value| prefs.appearance = Some(value)),
                "language" => reader
                    .parse_token(LANGUAGE_TOKENS, "language")
                    .map(|value| prefs.language = Some(value)),
                "slideshow_interval_secs" => reader
                    .parse_u32()
                    .map(|value| prefs.slideshow_interval_secs = Some(value)),
                "slideshow_loop" => reader
                    .parse_bool()
                    .map(|value| prefs.slideshow_loop = Some(value)),
                "slideshow_random" => reader
                    .parse_bool()
                    .map(|value| prefs.slideshow_random = Some(value)),
                "print_layout" => reader
                    .parse_token(PRINT_LAYOUT_TOKENS, "print_layout")
                    .map(|value| prefs.print_layout = Some(value)),
                "print_layout_margins" => reader
                    .parse_bool()
                    .map(|value| prefs.print_layout_margins = Some(value)),
                "print_layout_captions" => reader
                    .parse_bool()
                    .map(|value| prefs.print_layout_captions = Some(value)),
                "recent" => reader
                    .parse_string_array()
                    .map(|values| prefs.recent = normalise_recent(values)),
                "recent_opened" => reader.parse_string_array().map(|values| {
                    prefs.recent_opened_at = values
                        .iter()
                        .map(|value| value.parse::<u64>().unwrap_or(0))
                        .collect();
                }),
                _ => reader.skip_value(),
            };
            if let Err(message) = result {
                reader.pos = value_start;
                reader
                    .skip_value()
                    .map_err(|err| format!("invalid JSON near byte {value_start}: {err}"))?;
                if is_known_key(&key) {
                    warnings.push(format!("ignored `{key}`: {message}"));
                }
            }
            reader.skip_ws();
            match reader.peek() {
                Some(b',') => reader.pos += 1,
                Some(b'}') => {
                    reader.pos += 1;
                    break;
                }
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }
    reader.skip_ws();
    if reader.pos != reader.src.len() {
        return Err("trailing characters after preferences object".to_string());
    }
    if let (Some(min), Some(max)) = (prefs.zoom_min_pct, prefs.zoom_max_pct)
        && valid_zoom_bounds(min, max).is_none()
    {
        warnings.push(
            "ignored invalid zoom range (min must be 1–100%, max 100–6400%, min < max)".to_string(),
        );
        prefs.zoom_min_pct = None;
        prefs.zoom_max_pct = None;
    }
    let warning = if warnings.is_empty() {
        None
    } else {
        Some(format!("ignored invalid fields: {}", warnings.join("; ")))
    };
    prefs.normalise_recent_opened();
    Ok(LoadedPreferences { prefs, warning })
}

fn is_known_key(key: &str) -> bool {
    matches!(
        key,
        "strip_visible"
            | "strip_position"
            | "scroll_mode"
            | "scan_scope"
            | "grouping"
            | "sort_mode"
            | "zoom_min_pct"
            | "zoom_max_pct"
            | "zoom_step_pct"
            | "sidebar_visible"
            | "tree_visible"
            | "workspace"
            | "window_bounds"
            | "clear_tiles_on_exit"
            | "always_apply_color"
            | "hdr_tone_map"
            | "rendering_intent"
            | "low_data"
            | "appearance"
            | "language"
            | "slideshow_interval_secs"
            | "slideshow_loop"
            | "slideshow_random"
            | "print_layout"
            | "print_layout_margins"
            | "print_layout_captions"
            | "recent"
            | "recent_opened"
    )
}

/// Filters empty/duplicate entries and caps the list at [`MAX_RECENT`].
fn normalise_recent(entries: Vec<String>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(entries.len().min(MAX_RECENT));
    for entry in entries {
        if entry.is_empty() {
            continue;
        }
        let path = PathBuf::from(entry);
        if !out.contains(&path) {
            out.push(path);
        }
        if out.len() == MAX_RECENT {
            break;
        }
    }
    out
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Minimal JSON reader for the flat preferences object. Unknown fields are
/// skipped as generic JSON values; malformed syntax is reported as an error.
struct JsonReader<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> JsonReader<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "expected `{}` near byte {}",
                byte as char, self.pos
            ))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err("unterminated string".to_string());
            };
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(esc) = self.peek() else {
                        return Err("unterminated escape sequence".to_string());
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xd800..=0xdbff).contains(&code) {
                                self.expect(b'\\')?;
                                self.expect(b'u')?;
                                let low = self.parse_hex4()?;
                                if !(0xdc00..=0xdfff).contains(&low) {
                                    return Err("invalid unicode surrogate pair".to_string());
                                }
                                let combined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                                let ch = char::from_u32(combined)
                                    .ok_or_else(|| "invalid unicode scalar".to_string())?;
                                out.push(ch);
                            } else if (0xdc00..=0xdfff).contains(&code) {
                                return Err("unpaired unicode surrogate".to_string());
                            } else {
                                let ch = char::from_u32(code)
                                    .ok_or_else(|| "invalid unicode scalar".to_string())?;
                                out.push(ch);
                            }
                        }
                        _ => return Err("invalid escape sequence".to_string()),
                    }
                }
                0x00..=0x1f => return Err("control character in string".to_string()),
                _ => {
                    let ch = self.src[self.pos..]
                        .chars()
                        .next()
                        .ok_or_else(|| "unterminated string".to_string())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        let mut value = 0u32;
        for _ in 0..4 {
            let Some(byte) = self.peek() else {
                return Err("truncated unicode escape".to_string());
            };
            let digit = match byte {
                b'0'..=b'9' => u32::from(byte - b'0'),
                b'a'..=b'f' => u32::from(byte - b'a') + 10,
                b'A'..=b'F' => u32::from(byte - b'A') + 10,
                _ => return Err("invalid unicode escape".to_string()),
            };
            value = value * 16 + digit;
            self.pos += 1;
        }
        Ok(value)
    }

    fn parse_bool(&mut self) -> Result<bool, String> {
        if self.src[self.pos..].starts_with("true") {
            self.pos += 4;
            Ok(true)
        } else if self.src[self.pos..].starts_with("false") {
            self.pos += 5;
            Ok(false)
        } else {
            Err("expected boolean".to_string())
        }
    }

    fn parse_u32(&mut self) -> Result<u32, String> {
        let start = self.pos;
        if !matches!(self.peek(), Some(b'0'..=b'9')) {
            return Err("expected non-negative integer".to_string());
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.src[start..self.pos]
            .parse::<u32>()
            .map_err(|_| "expected integer in 0..=4294967295".to_string())
    }

    fn parse_number(&mut self) -> Result<f64, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid number".to_string()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid number".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid number".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        self.src[start..self.pos]
            .parse::<f64>()
            .map_err(|_| "invalid number".to_string())
    }

    fn parse_token(&mut self, allowed: &[&str], label: &str) -> Result<String, String> {
        let token = self.parse_string()?;
        if allowed.contains(&token.as_str()) {
            Ok(token)
        } else {
            Err(format!(
                "unknown {label} `{token}` (expected {})",
                allowed.join(", ")
            ))
        }
    }

    fn parse_string_array(&mut self) -> Result<Vec<String>, String> {
        self.expect(b'[')?;
        let mut values = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(values);
        }
        loop {
            self.skip_ws();
            values.push(self.parse_string()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(values);
                }
                _ => return Err("expected ',' or ']' in string array".to_string()),
            }
        }
    }

    fn parse_window_bounds(&mut self) -> Result<WindowBounds, String> {
        self.expect(b'{')?;
        let mut x = None;
        let mut y = None;
        let mut width = None;
        let mut height = None;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
        } else {
            loop {
                self.skip_ws();
                let key = self.parse_string()?;
                self.skip_ws();
                self.expect(b':')?;
                self.skip_ws();
                match key.as_str() {
                    "x" => x = Some(self.parse_number()?),
                    "y" => y = Some(self.parse_number()?),
                    "width" => width = Some(self.parse_number()?),
                    "height" => height = Some(self.parse_number()?),
                    _ => self.skip_value()?,
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err("expected ',' or '}' in window_bounds".to_string()),
                }
            }
        }
        let x = x.ok_or_else(|| "window_bounds is missing `x`".to_string())? as f32;
        let y = y.ok_or_else(|| "window_bounds is missing `y`".to_string())? as f32;
        let width = width.ok_or_else(|| "window_bounds is missing `width`".to_string())? as f32;
        let height = height.ok_or_else(|| "window_bounds is missing `height`".to_string())? as f32;
        let bounds = WindowBounds {
            x,
            y,
            width,
            height,
        };
        if !bounds.is_valid() {
            return Err(
                "window_bounds must have finite coordinates and positive width and height"
                    .to_string(),
            );
        }
        Ok(bounds)
    }

    fn expect_literal(&mut self, literal: &str) -> Result<(), String> {
        if self.src[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(format!("invalid literal (expected {literal})"))
        }
    }

    fn skip_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    self.parse_string()?;
                    self.skip_ws();
                    self.expect(b':')?;
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("expected ',' or '}'".to_string()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("expected ',' or ']'".to_string()),
                    }
                }
            }
            Some(b'"') => {
                self.parse_string()?;
                Ok(())
            }
            Some(b't') => self.expect_literal("true"),
            Some(b'f') => self.expect_literal("false"),
            Some(b'n') => self.expect_literal("null"),
            Some(b'-' | b'0'..=b'9') => {
                self.parse_number()?;
                Ok(())
            }
            _ => Err("unexpected value".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "peekaboo-prefs-{tag}-{}-{stamp}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn full_preferences() -> Preferences {
        Preferences {
            language: None,
            strip_visible: Some(true),
            strip_position: Some("left".to_string()),
            scroll_mode: Some("navigate".to_string()),
            scan_scope: Some("recursive".to_string()),
            grouping: Some("folder".to_string()),
            sort_mode: Some("natural".to_string()),
            zoom_min_pct: Some(5),
            zoom_max_pct: Some(1600),
            zoom_step_pct: None,
            sidebar_visible: Some(true),
            tree_visible: Some(true),
            workspace: Some("browse".to_string()),
            clear_tiles_on_exit: Some(true),
            always_apply_color: Some(true),
            hdr_tone_map: Some(true),
            rendering_intent: Some("perceptual".to_string()),
            low_data: Some(true),
            appearance: Some("light".to_string()),
            slideshow_interval_secs: Some(8),
            slideshow_loop: Some(false),
            slideshow_random: Some(true),
            print_layout: Some("3x3".to_string()),
            print_layout_margins: Some(false),
            print_layout_captions: Some(true),
            window_bounds: Some(WindowBounds {
                x: -120.5,
                y: 48.0,
                width: 1280.0,
                height: 800.0,
            }),
            recent: vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b")],
            recent_opened_at: vec![1_700_000_000, 0],
        }
    }

    #[test]
    fn recent_records_newest_first_deduplicates_and_bounds() {
        let mut prefs = Preferences::default();
        assert!(!prefs.record_recent(PathBuf::new()));
        for i in 0..(MAX_RECENT + 5) {
            assert!(prefs.record_recent(PathBuf::from(format!("/img/{i}.png"))));
        }
        assert_eq!(prefs.recent.len(), MAX_RECENT);
        assert_eq!(
            prefs.recent[0],
            PathBuf::from(format!("/img/{}.png", MAX_RECENT + 4))
        );
        assert_eq!(prefs.recent[MAX_RECENT - 1], PathBuf::from("/img/5.png"));
        // Re-recording an existing entry moves it to the front without growing the list.
        assert!(prefs.record_recent(PathBuf::from("/img/8.png")));
        assert_eq!(prefs.recent.len(), MAX_RECENT);
        assert_eq!(prefs.recent[0], PathBuf::from("/img/8.png"));
        // Recording the front entry again is a no-op.
        assert!(!prefs.record_recent(PathBuf::from("/img/8.png")));
        assert!(prefs.clear_recent());
        assert!(prefs.recent.is_empty());
        assert!(!prefs.clear_recent());
    }

    #[test]
    fn recent_round_trip_and_corrupt_entries_are_handled() {
        let dir = TempDir::new("recent");
        let prefs = full_preferences();
        prefs.save_to_dir(dir.path()).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs.recent, prefs.recent);

        // Duplicate, empty and over-long entries in a hand-edited file are normalised.
        let many = (0..20)
            .map(|i| format!("/p/{i}.png"))
            .collect::<Vec<_>>()
            .join("\", \"");
        let json = format!(r#"{{"recent": ["", "/p/1.png", "/p/1.png", "{many}"]}}"#);
        std::fs::write(dir.path().join(PREFERENCES_FILE), json).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs.recent.len(), MAX_RECENT);
        assert_eq!(loaded.prefs.recent[0], PathBuf::from("/p/1.png"));
        assert_eq!(loaded.prefs.recent[1], PathBuf::from("/p/0.png"));

        // Non-string array entries produce a warning and drop just the recent field.
        std::fs::write(
            dir.path().join(PREFERENCES_FILE),
            r#"{"recent": ["/ok.png", 42], "strip_visible": true}"#,
        )
        .unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert!(loaded.warning.is_some());
        assert!(loaded.prefs.recent.is_empty());
        assert_eq!(loaded.prefs.strip_visible, Some(true));
    }

    #[test]
    fn missing_recent_entries_stay_until_explicitly_removed() {
        let dir = TempDir::new("prune");
        let alive = dir.path().join("alive.png");
        let gone = dir.path().join("gone.png");
        std::fs::write(&alive, b"png").unwrap();
        let mut prefs = Preferences::default();
        assert!(prefs.record_recent_at(gone.clone(), 1_700_000_100));
        assert!(prefs.record_recent_at(alive.clone(), 1_700_000_200));

        // Missing entry stays after reload (no background pruning), marked only by mtime lookup at render.
        prefs.save_to_dir(dir.path()).unwrap();
        let loaded = Preferences::load_from_dir(dir.path()).prefs;
        assert_eq!(loaded.recent, vec![alive.clone(), gone.clone()]);
        assert_eq!(loaded.recent_opened_at, vec![1_700_000_200, 1_700_000_100]);
        assert_eq!(
            loaded.recent_opened_time(&gone),
            Some(UNIX_EPOCH + Duration::from_secs(1_700_000_100))
        );

        // Re-recording an entry refreshes its open time without duplicating it.
        let mut prefs = loaded;
        assert!(prefs.record_recent_at(gone.clone(), 1_700_000_300));
        assert_eq!(prefs.recent_opened_at[0], 1_700_000_300);
        assert!(prefs.record_recent_at(alive.clone(), 1_700_000_400));
        assert!(!prefs.record_recent_at(alive.clone(), 1_700_000_500));
        assert_eq!(prefs.recent_opened_at, vec![1_700_000_500, 1_700_000_300]);

        assert!(prefs.remove_recent(&gone));
        assert!(!prefs.remove_recent(&gone));
        assert_eq!(prefs.recent, vec![alive]);
        assert_eq!(prefs.recent_opened_at, vec![1_700_000_500]);
        assert!(prefs.clear_recent());
        assert!(prefs.recent_opened_at.is_empty());
    }

    #[test]
    fn legacy_recent_without_timestamps_loads_with_unknown_open_time() {
        let prefs = parse_preferences_json(r#"{"recent": ["/tmp/a.png", "/tmp/b.png"]}"#)
            .unwrap()
            .prefs;
        assert_eq!(prefs.recent_opened_at, vec![0, 0]);
        assert_eq!(prefs.recent_opened_time(Path::new("/tmp/a.png")), None);
        assert_eq!(prefs.recent_opened_time(Path::new("/tmp/c.png")), None);

        // Key order must not matter: recent_opened before recent keeps its values.
        let prefs = parse_preferences_json(
            r#"{"recent_opened": ["123", "456"], "recent": ["/tmp/a.png", "/tmp/b.png"]}"#,
        )
        .unwrap()
        .prefs;
        assert_eq!(prefs.recent_opened_at, vec![123, 456]);
    }

    #[test]
    fn print_layout_settings_default_and_round_trip() {
        use crate::print_layout::{LayoutPreset, LayoutSettings};

        // Unset fields resolve to the built-in layout defaults.
        let defaults = Preferences::default().print_layout_settings();
        assert_eq!(defaults, LayoutSettings::default());
        assert_eq!(defaults.preset, LayoutPreset::FourUp);
        assert!(defaults.margins);
        assert!(!defaults.captions);

        let prefs = full_preferences();
        let loaded = parse_preferences_json(&prefs.to_json()).unwrap().prefs;
        assert_eq!(loaded.print_layout.as_deref(), Some("3x3"));
        assert_eq!(loaded.print_layout_margins, Some(false));
        assert_eq!(loaded.print_layout_captions, Some(true));
        assert_eq!(
            loaded.print_layout_settings(),
            LayoutSettings {
                preset: LayoutPreset::ContactSheet,
                margins: false,
                captions: true,
            }
        );

        // An unknown token is reported as an ignored field and falls back to the default.
        let parsed =
            parse_preferences_json(r#"{"print_layout": "16-up", "print_layout_margins": false}"#);
        let loaded = parsed.unwrap();
        assert!(loaded.warning.is_some());
        assert_eq!(
            loaded.prefs.print_layout_settings().preset,
            LayoutPreset::FourUp
        );
        assert!(!loaded.prefs.print_layout_settings().margins);
    }

    #[test]
    fn language_override_round_trips_and_follows_system_locale() {
        let dir = TempDir::new("language");
        let mut prefs = Preferences::default();
        assert_eq!(prefs.language(), crate::i18n::Language::System);
        assert_eq!(
            prefs.language().resolve(),
            crate::i18n::detect_system_locale()
        );
        for token in ["en", "zh", "system"] {
            prefs.language = Some(token.to_string());
            prefs.save_to_dir(dir.path()).unwrap();
            let loaded = Preferences::load_from_dir(dir.path()).prefs;
            assert_eq!(loaded.language().token(), token);
        }
        // Unknown tokens fall back to System instead of failing startup.
        std::fs::write(
            dir.path().join(PREFERENCES_FILE),
            r#"{"language": "klingon"}"#,
        )
        .unwrap();
        assert_eq!(
            Preferences::load_from_dir(dir.path()).prefs.language(),
            crate::i18n::Language::System
        );
    }

    #[test]
    fn appearance_override_round_trips_and_resolves_against_os() {
        assert_eq!(Appearance::parse("system"), Some(Appearance::System));
        assert_eq!(Appearance::parse("light"), Some(Appearance::Light));
        assert_eq!(Appearance::parse("dark"), Some(Appearance::Dark));
        assert_eq!(Appearance::parse("sepia"), None);
        assert!(Appearance::System.resolve(true));
        assert!(!Appearance::System.resolve(false));
        assert!(Appearance::Light.resolve(false));
        assert!(!Appearance::Dark.resolve(true));
        assert_eq!(
            palette_for(Appearance::System, true),
            crate::theme::PALETTE_LIGHT
        );
        assert_eq!(
            palette_for(Appearance::System, false),
            crate::theme::PALETTE_DARK
        );
        assert_eq!(
            palette_for(Appearance::Light, false),
            crate::theme::PALETTE_LIGHT
        );
        assert_eq!(
            palette_for(Appearance::Dark, true),
            crate::theme::PALETTE_DARK
        );
        assert_eq!(
            crate::theme::PALETTE_LIGHT.bg_canvas,
            crate::theme::PALETTE_DARK.bg_canvas
        );

        let dir = TempDir::new("appearance");
        let mut prefs = Preferences::default();
        assert_eq!(prefs.appearance(), Appearance::System);
        prefs.save_to_dir(dir.path()).unwrap();
        assert_eq!(
            Preferences::load_from_dir(dir.path()).prefs.appearance(),
            Appearance::System
        );

        prefs.set_appearance(Appearance::Light);
        prefs.save_to_dir(dir.path()).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs.appearance(), Appearance::Light);
        assert_eq!(loaded.prefs.appearance.as_deref(), Some("light"));

        // Resetting view settings must keep the appearance override.
        assert!(!prefs.reset_view_settings());
        assert_eq!(prefs.appearance(), Appearance::Light);
    }

    #[test]
    fn round_trip_save_load_preserves_all_fields() {
        let dir = TempDir::new("roundtrip");
        let prefs = full_preferences();
        prefs.save_to_dir(dir.path()).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs, prefs);
        assert_eq!(loaded.prefs.strip_position(), Some(StripPosition::Left));
        assert_eq!(loaded.prefs.scroll_mode(), Some(ScrollMode::Navigate));
        assert_eq!(loaded.prefs.scan_scope(), Some(ScanScope::Recursive));
        assert_eq!(loaded.prefs.grouping(), Some(Grouping::ByFolder));
        assert_eq!(loaded.prefs.window_bounds, prefs.window_bounds);
        assert_eq!(loaded.prefs.low_data, Some(true));
    }

    #[test]
    fn reset_view_settings_clears_view_fields_but_keeps_recent() {
        let mut prefs = full_preferences();
        let recent = prefs.recent.clone();
        assert!(prefs.reset_view_settings());
        assert!(!prefs.reset_view_settings());
        assert_eq!(prefs.strip_visible, None);
        assert_eq!(prefs.strip_position, None);
        assert_eq!(prefs.scroll_mode, None);
        assert_eq!(prefs.scan_scope, None);
        assert_eq!(prefs.grouping, None);
        assert_eq!(prefs.sidebar_visible, None);
        assert_eq!(prefs.window_bounds, None);
        assert_eq!(prefs.recent, recent);
        assert!(!prefs.recent.is_empty());
        assert_eq!(
            prefs.resolve(&CliOverrides::default()),
            ResolvedPreferences::default()
        );
    }

    #[test]
    fn typed_setters_and_accessors_cover_every_variant() {
        let mut prefs = Preferences::default();
        for position in [
            StripPosition::Bottom,
            StripPosition::Left,
            StripPosition::Right,
        ] {
            prefs.set_strip_position(position);
            assert_eq!(prefs.strip_position(), Some(position));
        }
        for mode in [ScrollMode::Smart, ScrollMode::Zoom, ScrollMode::Navigate] {
            prefs.set_scroll_mode(mode);
            assert_eq!(prefs.scroll_mode(), Some(mode));
        }
        for scope in [ScanScope::Folder, ScanScope::Recursive, ScanScope::Library] {
            prefs.set_scan_scope(scope);
            assert_eq!(prefs.scan_scope(), Some(scope));
        }
        for grouping in [Grouping::Flat, Grouping::ByFolder] {
            prefs.set_grouping(grouping);
            assert_eq!(prefs.grouping(), Some(grouping));
        }
    }

    #[test]
    fn corrupt_json_falls_back_to_defaults_with_warning() {
        let dir = TempDir::new("corrupt");
        std::fs::write(dir.path().join(PREFERENCES_FILE), "{ not json").unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.prefs, Preferences::default());
        assert!(loaded.warning.is_some());

        std::fs::write(dir.path().join(PREFERENCES_FILE), "[]").unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.prefs, Preferences::default());
        assert!(loaded.warning.is_some());

        std::fs::write(dir.path().join(PREFERENCES_FILE), [0xff, 0xfe, 0xfd]).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.prefs, Preferences::default());
        assert!(loaded.warning.is_some());
    }

    #[test]
    fn unknown_fields_are_ignored_without_warning() {
        let dir = TempDir::new("unknown");
        let json = r#"{
            "strip_visible": false,
            "unknown_flag": true,
            "extra_number": 42.5,
            "nested": {"a": [1, 2, {"b": "c"}]},
            "future": "value",
            "nothing": null
        }"#;
        std::fs::write(dir.path().join(PREFERENCES_FILE), json).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs.strip_visible, Some(false));
        assert_eq!(loaded.prefs.strip_position, None);
        assert_eq!(loaded.prefs.scroll_mode, None);
        assert_eq!(loaded.prefs.scan_scope, None);
        assert_eq!(loaded.prefs.grouping, None);
        assert_eq!(loaded.prefs.sidebar_visible, None);
        assert_eq!(loaded.prefs.window_bounds, None);
    }

    #[test]
    fn invalid_token_loads_as_none_with_warning() {
        let dir = TempDir::new("bad-token");
        let json = r#"{"strip_position": "top", "scroll_mode": "smart"}"#;
        std::fs::write(dir.path().join(PREFERENCES_FILE), json).unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert!(loaded.warning.is_some());
        assert_eq!(loaded.prefs.strip_position, None);
        assert_eq!(loaded.prefs.strip_position(), None);
        assert_eq!(loaded.prefs.scroll_mode.as_deref(), Some("smart"));
        assert_eq!(loaded.prefs.scroll_mode(), Some(ScrollMode::Smart));
    }

    #[test]
    fn zoom_bounds_persist_validate_and_reset() {
        let dir = TempDir::new("zoom-bounds");
        let mut prefs = Preferences::default();
        assert!(!prefs.set_zoom_bounds(800, 800));
        assert!(!prefs.set_zoom_bounds(2, 50));
        assert!(prefs.set_zoom_bounds(5, 3200));
        prefs.save_to_dir(dir.path()).unwrap();
        let mut loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs.zoom_min_pct, Some(5));
        assert_eq!(loaded.prefs.zoom_max_pct, Some(3200));
        let resolved = loaded.prefs.resolve(&CliOverrides::default());
        assert_eq!((resolved.zoom_min_pct, resolved.zoom_max_pct), (5, 3200));
        assert!(loaded.prefs.reset_view_settings());
        assert_eq!(loaded.prefs.zoom_min_pct, None);
        assert_eq!(loaded.prefs.zoom_max_pct, None);

        std::fs::write(
            dir.path().join(PREFERENCES_FILE),
            r#"{"zoom_min_pct": 50, "zoom_max_pct": 10}"#,
        )
        .unwrap();
        let bad = Preferences::load_from_dir(dir.path());
        assert!(bad.warning.is_some());
        assert_eq!(bad.prefs.zoom_min_pct, None);
        assert_eq!(bad.prefs.zoom_max_pct, None);

        std::fs::write(
            dir.path().join(PREFERENCES_FILE),
            r#"{"zoom_min_pct": 2, "zoom_max_pct": 2400}"#,
        )
        .unwrap();
        let custom = Preferences::load_from_dir(dir.path());
        assert_eq!(custom.warning, None);
        assert!(custom.prefs.to_json().contains("\"zoom_max_pct\": 2400"));
    }

    #[test]
    fn none_strip_position_token_is_accepted_and_hides_strip() {
        let dir = TempDir::new("none-token");
        std::fs::write(
            dir.path().join(PREFERENCES_FILE),
            r#"{"strip_position": "none"}"#,
        )
        .unwrap();
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs.strip_position.as_deref(), Some("none"));
        assert_eq!(loaded.prefs.strip_position(), None);
        let resolved = loaded.prefs.resolve(&CliOverrides::default());
        assert!(!resolved.strip_visible);
        assert_eq!(resolved.strip_position, StripPosition::Bottom);

        // An explicit CLI override still wins over the persisted hidden strip.
        let cli = CliOverrides {
            strip_position: Some(StripPosition::Right),
            ..CliOverrides::default()
        };
        let resolved = loaded.prefs.resolve(&cli);
        assert!(resolved.strip_visible);
        assert_eq!(resolved.strip_position, StripPosition::Right);
    }

    #[test]
    fn missing_file_returns_defaults_without_warning() {
        let dir = TempDir::new("missing");
        let loaded = Preferences::load_from_dir(dir.path());
        assert_eq!(loaded.prefs, Preferences::default());
        assert_eq!(loaded.warning, None);
    }

    #[test]
    fn cli_overrides_win_over_persisted_values_and_defaults() {
        let persisted = full_preferences();
        let cli_bounds = WindowBounds {
            x: 10.0,
            y: 20.0,
            width: 640.0,
            height: 480.0,
        };
        let cli = CliOverrides {
            strip_visible: Some(false),
            strip_position: None,
            scroll_mode: Some(ScrollMode::Zoom),
            scan_scope: Some(ScanScope::Library),
            grouping: None,
            sidebar_visible: None,
            window_bounds: Some(cli_bounds),
        };
        let resolved = persisted.resolve(&cli);
        assert!(!resolved.strip_visible, "CLI overrides persisted strip");
        assert_eq!(
            resolved.strip_position,
            StripPosition::Left,
            "persisted value used when CLI is unset"
        );
        assert_eq!(resolved.scroll_mode, ScrollMode::Zoom);
        assert_eq!(resolved.scan_scope, ScanScope::Library);
        assert_eq!(resolved.grouping, Grouping::ByFolder);
        assert!(resolved.sidebar_visible);
        assert_eq!(resolved.window_bounds, Some(cli_bounds));

        let defaults = Preferences::default().resolve(&CliOverrides::default());
        assert_eq!(defaults, ResolvedPreferences::default());
        assert!(defaults.strip_visible);
        assert_eq!(defaults.strip_position, StripPosition::Bottom);
        assert_eq!(defaults.scroll_mode, ScrollMode::Smart);
        assert_eq!(defaults.scan_scope, ScanScope::Recursive);
        assert_eq!(defaults.grouping, Grouping::ByFolder);
        assert!(!defaults.sidebar_visible);
        assert_eq!(defaults.window_bounds, None);
    }

    #[test]
    fn cli_overrides_do_not_rewrite_the_persisted_file() {
        let dir = TempDir::new("cli-pure");
        let persisted = full_preferences();
        persisted.save_to_dir(dir.path()).unwrap();
        let path = dir.path().join(PREFERENCES_FILE);
        let before = std::fs::read(&path).unwrap();

        let loaded = Preferences::load_from_dir(dir.path());
        let cli = CliOverrides {
            strip_visible: Some(false),
            strip_position: Some(StripPosition::Right),
            scroll_mode: Some(ScrollMode::Smart),
            scan_scope: Some(ScanScope::Folder),
            grouping: Some(Grouping::Flat),
            sidebar_visible: Some(false),
            window_bounds: None,
        };
        let _resolved = loaded.prefs.resolve(&cli);

        let after = std::fs::read(&path).unwrap();
        assert_eq!(before, after);
        assert_eq!(Preferences::load_from_dir(dir.path()).prefs, persisted);
    }

    #[test]
    fn atomic_save_leaves_no_temp_file_and_creates_parent_dirs() {
        let root = TempDir::new("atomic");
        let dir = root.path().join("nested").join("config");
        let prefs = full_preferences();
        prefs.save_to_dir(&dir).unwrap();
        prefs.save_to_dir(&dir).unwrap();

        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec![PREFERENCES_FILE.to_string()]);
        assert!(
            names.iter().all(|name| !name.contains(".tmp-")),
            "temp file left behind: {names:?}"
        );
        assert_eq!(Preferences::load_from_dir(&dir).prefs, prefs);
    }

    #[test]
    fn non_positive_window_bounds_are_rejected_with_warning() {
        let dir = TempDir::new("bad-bounds");
        for json in [
            r#"{"window_bounds": {"x": 0, "y": 0, "width": 0, "height": 600}}"#,
            r#"{"window_bounds": {"x": 0, "y": 0, "width": 800, "height": -10}}"#,
            r#"{"window_bounds": {"x": 0, "y": 0, "width": 800}}"#,
            r#"{"window_bounds": "fullscreen"}"#,
        ] {
            std::fs::write(dir.path().join(PREFERENCES_FILE), json).unwrap();
            let loaded = Preferences::load_from_dir(dir.path());
            assert_eq!(loaded.prefs.window_bounds, None, "input: {json}");
            assert!(loaded.warning.is_some(), "expected warning for: {json}");
        }
    }

    #[test]
    fn config_dir_honours_peekaboo_config_dir() {
        let dir = TempDir::new("env");
        let previous = std::env::var_os("PEEKABOO_CONFIG_DIR");
        // SAFETY: this is the only test in this module that mutates the process
        // environment, and it restores the previous value before returning.
        unsafe {
            std::env::set_var("PEEKABOO_CONFIG_DIR", dir.path());
        }
        assert_eq!(config_dir().unwrap(), dir.path());
        assert_eq!(
            preferences_path().unwrap(),
            dir.path().join(PREFERENCES_FILE)
        );

        // Round-trip through the public load/save entry points uses the override.
        let prefs = full_preferences();
        prefs.save().unwrap();
        let loaded = Preferences::load();
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.prefs, prefs);

        unsafe {
            match previous {
                Some(value) => std::env::set_var("PEEKABOO_CONFIG_DIR", value),
                None => std::env::remove_var("PEEKABOO_CONFIG_DIR"),
            }
        }
    }

    #[test]
    fn workspace_preset_round_trips_and_resolves_through_layout_fields() {
        let dir = TempDir::new("workspace-preset");
        let mut prefs = Preferences::default();
        assert_eq!(prefs.workspace(), None);

        for workspace in Workspace::ALL {
            prefs.set_workspace(workspace);
            let layout = workspace.layout();
            prefs.tree_visible = Some(layout.tree_visible);
            prefs.strip_visible = Some(layout.strip_visible);
            prefs.set_grouping(layout.grouping);
            if let Some(position) = layout.strip_position {
                prefs.set_strip_position(position);
            }
            if let Some(scope) = layout.scan_scope {
                prefs.set_scan_scope(scope);
            }
            prefs.save_to_dir(dir.path()).unwrap();
            let loaded = Preferences::load_from_dir(dir.path());
            assert_eq!(loaded.warning, None);
            assert_eq!(loaded.prefs.workspace(), Some(workspace));

            let resolved = loaded.prefs.resolve(&CliOverrides::default());
            assert_eq!(resolved.strip_visible, layout.strip_visible);
            assert_eq!(resolved.grouping, layout.grouping);
            if let Some(position) = layout.strip_position {
                assert_eq!(resolved.strip_position, position);
            }
            if let Some(scope) = layout.scan_scope {
                assert_eq!(resolved.scan_scope, scope);
            }
            // Inspector visibility is independent of the workspace preset (UX-03).
            assert!(!resolved.sidebar_visible);
            assert_eq!(loaded.prefs.tree_visible, Some(layout.tree_visible));
        }

        // Invalid tokens are ignored with a warning instead of failing the file.
        let path = dir.path().join(PREFERENCES_FILE);
        std::fs::write(&path, "{\n  \"workspace\": \"pro\"\n}\n").unwrap();
        let bad = Preferences::load_from_dir(dir.path());
        assert_eq!(bad.prefs.workspace(), None);
        assert!(bad.warning.is_some());

        // Reset clears the preset and its fields.
        let mut prefs = full_preferences();
        assert!(prefs.reset_view_settings());
        assert_eq!(prefs.workspace(), None);
    }
}
