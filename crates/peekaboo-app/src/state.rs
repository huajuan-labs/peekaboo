//! Headless shell state: the shell owns only the core framebuffer and core viewport.
//!
//! Every input event is forwarded to a core operation (fit, 1:1, zoom, rotate, pan);
//! no decoding, caching or viewport math lives here.

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::path::{Path, PathBuf};

use peekaboo_core::compare_view::{
    CompareConfig, CompareMode, SPLIT_KEY_STEP, compare_panes, pane_viewport, side_by_side_gap,
};
use peekaboo_core::viewport::{ImageRect, MAX_ZOOM, MIN_ZOOM, PixelRect, ZOOM_STEP};

/// Logical-pixel step for one arrow-key pan.
pub const ARROW_PAN_STEP: f32 = 40.0;
use peekaboo_core::{
    Adjust, AdjustLut, Budget, Channel, EditOp, EditRect, ExifData, Framebuffer, Histogram,
    ImageInfo, IngestCache, IngestFirstFrame, PixelGrid, PreparedImage, Profile, RedactColor,
    StripScanStats, ThumbnailCacheStats, ThumbnailImage, ThumbnailStrip, TileData, TileGrid,
    TileRenderError, Viewport, ingest_first_frame, inspect, isolate_rect_in_place, read_exif,
};

/// Neutral edit parameters (no brightness/contrast change, colour kept).
const DEFAULT_ADJUST: Adjust = Adjust {
    brightness: 0,
    contrast: 0,
    grayscale: false,
};

/// Maximum distinct images whose unexported edit stacks are kept in memory at once.
const MAX_EDIT_SESSIONS: usize = 64;
/// Maximum undo snapshots retained per image.
const MAX_EDIT_UNDO_DEPTH: usize = 100;

/// One entry in the explicit non-destructive edit workbench list.
///
/// `enabled` lets the user toggle an op's visibility without removing it, while
/// reordering and removal mutate the ordered stack used for live preview and export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditEntry {
    pub op: EditOp,
    pub enabled: bool,
}

impl EditEntry {
    pub fn new(op: EditOp) -> Self {
        Self { op, enabled: true }
    }
}

type EditSnapshot = (Adjust, Vec<EditEntry>);

struct SavedEdits {
    adjust: Adjust,
    ops: Vec<EditEntry>,
    undo: Vec<EditSnapshot>,
    redo: Vec<EditSnapshot>,
}

use crate::compare::{CompareImage, DIFF_HIGHLIGHT_ACCENT};
use crate::theme;

/// Background-safe half of opening a prepared directory (M1-23): parses the
/// manifest, maps tiles and reads source-image header info on a worker thread,
/// returning `Send` data with no `ShellState` mutation. EXIF is deliberately left
/// to the caller's background EXIF task so no header scan blocks UI installation.
pub fn load_prepared(
    dir: &Path,
    quota_bytes: usize,
) -> Result<(PreparedImage, ImageInfo, Option<PathBuf>), String> {
    let prepared = PreparedImage::open(dir, quota_bytes).map_err(|err| err.to_string())?;
    let grid = prepared.grid();
    let source_file = prepared.source_file().map(Path::to_path_buf);
    let info = source_file
        .as_deref()
        .and_then(|path| inspect(path).ok())
        .unwrap_or_else(|| ImageInfo {
            path: source_file
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| dir.display().to_string()),
            format: "Prepared".to_string(),
            width: grid.image_w,
            height: grid.image_h,
            color_type: "Rgba8".to_string(),
            bytes: source_file
                .as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .map_or(0, |meta| meta.len()),
        });
    Ok((prepared, info, source_file))
}

/// A shell command, mapped 1:1 from a shortcut or a toolbar button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Fit,
    ActualSize,
    ZoomIn,
    ZoomOut,
    /// Restore the viewport from before the last discrete zoom / fit / 1:1 change.
    PreviousZoom,
    RotateCw,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
    PrevThumbnail,
    NextThumbnail,
    ToggleSidebar,
    ToggleStrip,
    CycleStripPosition,
    CycleScrollMode,
    ToggleFullscreen,
    CycleScanScope,
    ToggleGrouping,
    EditCrop,
    EditMosaic,
    EditRedact,
    EditRedactWhite,
    /// Explicit workbench mode for the non-destructive edit stack (UXH-05).
    ToggleEditMode,
    /// Append a 90° clockwise rotation op to the edit stack.
    EditRotateCw,
    /// Append a 90° counter-clockwise rotation op to the edit stack.
    EditRotateCcw,
    /// Append a horizontal mirror op to the edit stack.
    EditFlipH,
    /// Append a vertical mirror op to the edit stack.
    EditFlipV,
    CycleMosaicLevel,
    ToggleGrayscale,
    BrightnessDown,
    BrightnessUp,
    ContrastDown,
    ContrastUp,
    UndoEdit,
    RedoEdit,
    ClearEdits,
    ExportEdited,
    /// Copy the rendered/exported image to the OS clipboard as PNG (UXH-09).
    CopyImage,
    /// Copy the absolute path of the opened image to the OS clipboard (UXH-09).
    CopyPath,
    /// Copy the sampled source pixel as `#rrggbb` to the OS clipboard (UXH-09).
    CopyColor,
    /// Reveal the opened image (or focused folder) in the OS file manager (UXH-08).
    OpenContainingFolder,
    OpenSettings,
    WorkspaceSimple,
    WorkspaceBrowse,
    WorkspaceWall,
    ToggleSourceTree,
    /// Magnifier overlay with pixel grid and coordinate / RGBA readout (VIEW-02).
    ToggleMagnifier,
    /// Minimap overlay with the viewport rectangle and click-to-jump (VIEW-02).
    ToggleMinimap,
    /// Cycle the inspection channel RGB → R → G → B → alpha → luma (VIEW-02).
    CycleChannel,
    /// Toggle the A/B comparison view on or off (VIEW-03).
    ToggleCompare,
    /// Cycle the comparison's B image to the next sibling in the strip (VIEW-03).
    CycleCompareB,
    /// Toggle the difference highlight in the comparison view (VIEW-03).
    ToggleCompareDiff,
    /// Switch the comparison layout between split slider and side-by-side (VIEW-03).
    CycleCompareMode,
    /// Move the split slider left by one keyboard step (VIEW-03).
    CompareSplitLeft,
    /// Move the split slider right by one keyboard step (VIEW-03).
    CompareSplitRight,
    /// Esc: close transient overlays, cancel an active edit tool or leave immersive
    /// fullscreen. Never quits the application.
    Dismiss,
    /// Start or stop full-screen slideshow playback (BRW-04).
    ToggleSlideshow,
    Quit,
}

/// Where the thumbnail strip gathers images from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanScope {
    /// Only the immediate folder of the opened image (default).
    #[default]
    Folder,
    /// The folder and all its subdirectories.
    Recursive,
    /// All images indexed by macOS Spotlight across the disk.
    Library,
}

impl ScanScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => crate::i18n::tr("当前文件夹"),
            Self::Recursive => crate::i18n::tr("递归子目录"),
            Self::Library => crate::i18n::tr("全盘图库"),
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Folder => Self::Recursive,
            Self::Recursive => Self::Library,
            Self::Library => Self::Folder,
        }
    }
}

/// Whether the strip shows folder separators or one continuous flat list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Grouping {
    /// One continuous list of all images.
    Flat,
    /// Show folder labels / separators between directories (default, BRW-02).
    #[default]
    ByFolder,
}

impl Grouping {
    pub fn label(self) -> &'static str {
        match self {
            Self::Flat => crate::i18n::tr("全部平铺"),
            Self::ByFolder => crate::i18n::tr("按文件夹归类"),
        }
    }
}

/// One-click workspace preset (UX-03): sets a coherent group of layout switches
/// without touching the image, selection, zoom, edits or the Tab-toggled inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workspace {
    /// 简洁: clean canvas with the thumbnail strip hidden and flat grouping.
    Simple,
    /// 浏览: bottom thumbnail strip with folder headers and recursive scope.
    Browse,
    /// 图墙: 2D virtualised thumbnail wall with index-backed search and views (BRW-01).
    Wall,
}

impl Workspace {
    pub const ALL: [Workspace; 3] = [Self::Simple, Self::Browse, Self::Wall];

    pub fn label(self) -> &'static str {
        match self {
            Self::Simple => crate::i18n::tr("简洁"),
            Self::Browse => crate::i18n::tr("浏览"),
            Self::Wall => crate::i18n::tr("图墙"),
        }
    }

    pub const fn token(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Browse => "browse",
            Self::Wall => "wall",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        match token {
            "simple" => Some(Self::Simple),
            "browse" => Some(Self::Browse),
            "wall" => Some(Self::Wall),
            _ => None,
        }
    }

    pub const fn layout(self) -> WorkspaceLayout {
        match self {
            Self::Simple => WorkspaceLayout {
                tree_visible: false,
                wall_visible: false,
                strip_visible: false,
                strip_position: None,
                grouping: Grouping::Flat,
                // Never rescans on 简洁: entering Simple is purely a layout change.
                scan_scope: None,
            },
            Self::Browse => WorkspaceLayout {
                tree_visible: true,
                wall_visible: false,
                strip_visible: true,
                strip_position: Some(StripPosition::Bottom),
                grouping: Grouping::ByFolder,
                scan_scope: Some(ScanScope::Recursive),
            },
            Self::Wall => WorkspaceLayout {
                tree_visible: true,
                wall_visible: true,
                strip_visible: false,
                strip_position: None,
                grouping: Grouping::ByFolder,
                scan_scope: Some(ScanScope::Recursive),
            },
        }
    }
}

/// Pure layout delta applied by a [`Workspace`] preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceLayout {
    /// Left source-navigation folder tree (BRW-02).
    pub tree_visible: bool,
    /// 2D virtualised thumbnail wall replaces the single-image canvas (BRW-01).
    pub wall_visible: bool,
    pub strip_visible: bool,
    /// `None` keeps the user's current strip dock position.
    pub strip_position: Option<StripPosition>,
    pub grouping: Grouping,
    /// `None` keeps the current scan scope (no re-scan triggered).
    pub scan_scope: Option<ScanScope>,
}

/// Input snapshot for deciding which widgets float over image pixels (UX-06).
///
/// Pure value type so overlay visibility across normal / immersive / edit / preset
/// states is unit-testable without constructing a GPUI window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayInputs {
    pub immersive: bool,
    /// True while the pointer hovers the top screen edge (plus its grace period).
    pub immersive_reveal: bool,
    /// Active workspace preset highlight; `None` for custom / manually tweaked layouts.
    pub workspace: Option<Workspace>,
    pub has_image: bool,
    pub preview_only: bool,
    pub has_error: bool,
    pub edit_tool_active: bool,
    /// Explicit `?` hint (or first-run hint) that has not yet auto-dismissed.
    pub shortcut_hint_active: bool,
}

/// Resolved visibility of every overlay above canvas pixels plus the titlebar (UX-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayPlan {
    pub chrome_visible: bool,
    /// Bottom-right pill (`−` / percentage / `+` / `1:1` / `适应`) — the single zoom surface.
    pub zoom_pill: bool,
    pub preview_badge: bool,
    pub error_strip: bool,
    pub shortcut_hint: bool,
}

impl OverlayInputs {
    pub fn plan(self) -> OverlayPlan {
        let chrome_visible = !self.immersive || self.immersive_reveal;
        if !chrome_visible {
            // Immersive with pointer away from the top edge: zero canvas overlays.
            return OverlayPlan {
                chrome_visible,
                zoom_pill: false,
                preview_badge: false,
                error_strip: false,
                shortcut_hint: false,
            };
        }
        match self.workspace {
            Some(Workspace::Simple) => OverlayPlan {
                // 简洁: completely clean canvas, no floating widgets over pixels.
                chrome_visible,
                zoom_pill: false,
                preview_badge: false,
                error_strip: false,
                shortcut_hint: false,
            },
            Some(Workspace::Browse) => OverlayPlan {
                // 浏览: only the zoom pill and active error strip over pixels.
                chrome_visible,
                zoom_pill: self.has_image,
                preview_badge: false,
                error_strip: self.has_error,
                shortcut_hint: false,
            },
            Some(Workspace::Wall) => OverlayPlan {
                // 图墙: the virtualised wall owns the canvas; no floating image overlays.
                chrome_visible,
                zoom_pill: false,
                preview_badge: false,
                error_strip: false,
                shortcut_hint: false,
            },
            None => OverlayPlan {
                // Custom / normal layout: one zoom surface, transient preview badge,
                // active error strip, and shortcut hints only for tools or `?`.
                chrome_visible,
                zoom_pill: self.has_image,
                preview_badge: self.has_image && self.preview_only,
                error_strip: self.has_error,
                shortcut_hint: self.edit_tool_active || self.shortcut_hint_active,
            },
        }
    }
}

/// Short titlebar subtitle (UX-06): image dimensions / format / size appear once here
/// (replacing the old top-left canvas chip), with only a short strip position summary.
/// Long folder-scan statistics belong to [`strip_scan_summary`], not the titlebar.
pub fn titlebar_subtitle(
    image_meta: Option<(u32, u32, &str, &str, Option<usize>)>,
    position: Option<(usize, usize)>,
) -> String {
    let mut text = match image_meta {
        Some((width, height, format, size, frames)) => {
            let mut text = format!("{width} × {height} · {format} · {size}");
            if let Some(frames) = frames.filter(|count| *count > 1) {
                text.push_str(&crate::fmt!(" · {frames} 帧", frames = frames));
            }
            text
        }
        None => crate::i18n::tr("未打开图片").to_string(),
    };
    if let Some((index, total)) = position.filter(|(_, total)| *total > 0) {
        text.push_str(&format!(" · {index}/{total}"));
    }
    text
}

/// Folder-scan statistics moved off the titlebar / canvas into the strip header (UX-06).
pub fn strip_scan_summary(stats: StripScanStats, scan_scope: ScanScope) -> String {
    if stats.images == 0 {
        return crate::i18n::tr("没有支持的图片").to_string();
    }
    let mut text = crate::fmt!("{} 张 · {} 个文件夹", stats.images, stats.folders.max(1));
    if stats.skipped_unsupported > 0 {
        text.push_str(&crate::fmt!(" · {} 个未显示", stats.skipped_unsupported));
    }
    if stats.unreadable_dirs > 0 {
        text.push_str(&crate::fmt!(" · {} 个目录不可读", stats.unreadable_dirs));
    }
    if scan_scope == ScanScope::Folder && stats.subfolders > 0 {
        text.push_str(&crate::fmt!(
            " · 另有 {} 个子文件夹未扫描",
            stats.subfolders
        ));
    }
    text
}

/// How wheel and trackpad gestures are interpreted on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollMode {
    /// Trackpad pinch zooms; wheel / two-finger scroll switches images (default).
    #[default]
    Smart,
    /// Every scroll gesture zooms; pinch also zooms.
    Zoom,
    /// Wheel / two-finger scroll switches images; pinch still zooms.
    Navigate,
}

impl ScrollMode {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Smart => crate::i18n::tr("智能"),
            Self::Zoom => crate::i18n::tr("缩放"),
            Self::Navigate => crate::i18n::tr("切换"),
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Smart => Self::Zoom,
            Self::Zoom => Self::Navigate,
            Self::Navigate => Self::Smart,
        }
    }
}

/// Where the thumbnail strip is docked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StripPosition {
    #[default]
    Bottom,
    Left,
    Right,
}

impl StripPosition {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bottom => crate::i18n::tr("底部"),
            Self::Left => crate::i18n::tr("左侧"),
            Self::Right => crate::i18n::tr("右侧"),
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Bottom => Self::Left,
            Self::Left => Self::Right,
            Self::Right => Self::Bottom,
        }
    }

    pub fn is_vertical(self) -> bool {
        !matches!(self, Self::Bottom)
    }
}

/// Accumulates a scroll delta until it crosses one navigation threshold.
/// Returns the number of images to step (usually -1, 0 or 1).
pub fn scroll_navigation_step(delta_x: f32, delta_y: f32, precise: bool, accum: &mut f32) -> i32 {
    let primary = if delta_y.abs() >= delta_x.abs() {
        delta_y
    } else {
        delta_x
    };
    let scale = if precise { 1.0 } else { 48.0 };
    *accum += primary * scale;
    let threshold = 80.0;
    if *accum >= threshold {
        *accum -= threshold;
        1
    } else if *accum <= -threshold {
        *accum += threshold;
        -1
    } else {
        0
    }
}

impl Command {
    /// Maps a GPUI keystroke `key` (lowercase name or typed character) to a command.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "space" | "f" => Some(Command::Fit),
            "1" => Some(Command::ActualSize),
            "=" | "+" => Some(Command::ZoomIn),
            "-" | "_" => Some(Command::ZoomOut),
            "0" => Some(Command::PreviousZoom),
            "r" => Some(Command::RotateCw),
            "left" => Some(Command::PanLeft),
            "right" => Some(Command::PanRight),
            "up" => Some(Command::PanUp),
            "down" => Some(Command::PanDown),
            "[" | "pageup" => Some(Command::PrevThumbnail),
            "]" | "pagedown" => Some(Command::NextThumbnail),
            "tab" => Some(Command::ToggleSidebar),
            "s" => Some(Command::ToggleStrip),
            "p" => Some(Command::CycleStripPosition),
            "w" => Some(Command::CycleScrollMode),
            "F" => Some(Command::ToggleFullscreen),
            "g" => Some(Command::CycleScanScope),
            "G" => Some(Command::ToggleGrouping),
            "c" => Some(Command::EditCrop),
            "m" => Some(Command::EditMosaic),
            "b" => Some(Command::EditRedact),
            "B" => Some(Command::EditRedactWhite),
            "u" => Some(Command::CycleMosaicLevel),
            "t" => Some(Command::ToggleGrayscale),
            "j" => Some(Command::BrightnessDown),
            "k" => Some(Command::BrightnessUp),
            "n" => Some(Command::ContrastDown),
            "N" => Some(Command::ContrastUp),
            "z" => Some(Command::UndoEdit),
            "Z" => Some(Command::RedoEdit),
            "x" => Some(Command::ClearEdits),
            "e" => Some(Command::ExportEdited),
            "E" => Some(Command::ToggleEditMode),
            "C" => Some(Command::CopyImage),
            "P" => Some(Command::CopyPath),
            "V" => Some(Command::CopyColor),
            "R" => Some(Command::OpenContainingFolder),
            "l" => Some(Command::ToggleMagnifier),
            "o" => Some(Command::ToggleMinimap),
            "v" => Some(Command::CycleChannel),
            "a" => Some(Command::ToggleCompare),
            "A" => Some(Command::CycleCompareB),
            "d" => Some(Command::ToggleCompareDiff),
            "D" => Some(Command::CycleCompareMode),
            "," => Some(Command::OpenSettings),
            "y" => Some(Command::ToggleSlideshow),
            "escape" => Some(Command::Dismiss),
            _ => None,
        }
    }

    /// Maps a key press without ⌘/Ctrl/Alt to a viewer command.
    ///
    /// Menu-bound or OS shortcuts (`secondary-*`, Ctrl/Alt combos) are handled by key
    /// bindings or the OS and must never fall through to bare-key actions such as `S`
    /// (toggle strip) or `E` (export copy). Shift is allowed so uppercase `F`/`G`/`N`/`Z`
    /// still reach their Shift+key commands.
    pub fn from_bare_key(
        key: &str,
        key_char: Option<&str>,
        platform: bool,
        control: bool,
        alt: bool,
    ) -> Option<Self> {
        if platform || control || alt {
            return None;
        }
        Self::from_key(key).or_else(|| key_char.and_then(Self::from_key))
    }
}

/// Renders a shortcut glyph string (e.g. `⌥T`, `⇧⌘Z`) for the current platform.
/// macOS keeps symbol glyphs; other platforms use `Ctrl+` / `Alt+` / `Shift+` text.
pub fn platform_key_label(key: &str) -> String {
    platform_key_label_for(key, cfg!(target_os = "macos"))
}

fn platform_key_label_for(key: &str, macos: bool) -> String {
    if macos {
        return key.to_string();
    }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut rest = key;
    loop {
        if let Some(r) = rest.strip_prefix('⌘') {
            ctrl = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('⌥') {
            alt = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('⇧') {
            shift = true;
            rest = r;
        } else {
            break;
        }
    }
    let mut out = String::new();
    if ctrl {
        out.push_str("Ctrl+");
    }
    if alt {
        out.push_str("Alt+");
    }
    if shift {
        out.push_str("Shift+");
    }
    out.push_str(rest);
    out
}

/// Label for the primary (menu) modifier: `⌘` on macOS, `Ctrl+` elsewhere.
pub const fn primary_mod_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

/// Label for primary modifier + Shift: `⇧⌘` on macOS, `Ctrl+Shift+` elsewhere.
pub const fn shift_primary_mod_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⇧⌘"
    } else {
        "Ctrl+Shift+"
    }
}

/// Converts a scroll-wheel or trackpad-pinch vertical delta into a zoom multiplier.
///
/// `pinch` marks a control-modified wheel event (the legacy pinch heuristic);
/// real macOS trackpad pinch arrives as `NSEventTypeMagnify` and is converted
/// by `zoom_factor_from_magnification`. `precise` distinguishes pixel deltas
/// from discrete wheel lines. A positive delta zooms in.
pub fn zoom_factor_from_scroll(delta_y: f32, precise: bool, pinch: bool) -> f32 {
    let sensitivity = if pinch {
        0.01
    } else if precise {
        0.004
    } else {
        0.15
    };
    (delta_y * sensitivity).clamp(-1.0, 1.0).exp()
}

/// Converts a native trackpad pinch delta into a zoom multiplier.
/// The OS reports the change in scale, so `exp(mag * k)` gives smooth exponential
/// zoom; the per-event clamp prevents a single spike from jumping the viewport.
pub fn zoom_factor_from_magnification(magnification: f32) -> f32 {
    (magnification * 1.2).clamp(-0.4, 0.4).exp()
}

/// Hard bounds for the user-configurable zoom range, in percent.
pub const ZOOM_MIN_PCT_FLOOR: u32 = 1;
pub const ZOOM_MIN_PCT_CEIL: u32 = 100;
pub const ZOOM_MAX_PCT_FLOOR: u32 = 100;
pub const ZOOM_MAX_PCT_CEIL: u32 = 6400;
/// Built-in zoom range: 2% – 800%, matching `core::viewport` defaults.
pub const DEFAULT_ZOOM_MIN_PCT: u32 = 2;
pub const DEFAULT_ZOOM_MAX_PCT: u32 = 800;
/// Exponential zoom step for keyboard / toolbar zoom (ZOOM-01).
pub const DEFAULT_ZOOM_STEP: f32 = ZOOM_STEP;
pub const ZOOM_STEP_MIN: f32 = 1.05;
pub const ZOOM_STEP_MAX: f32 = 2.0;

/// Validates a configurable exponential zoom step (`1.05`..=`2.0`).
pub fn valid_zoom_step(step: f32) -> Option<f32> {
    step.is_finite()
        .then(|| {
            (ZOOM_STEP_MIN..=ZOOM_STEP_MAX)
                .contains(&step)
                .then_some(step)
        })
        .flatten()
}

/// Validates a zoom range in percent and returns `(min_zoom, max_zoom)` factors.
pub fn valid_zoom_bounds(min_pct: u32, max_pct: u32) -> Option<(f32, f32)> {
    if !(ZOOM_MIN_PCT_FLOOR..=ZOOM_MIN_PCT_CEIL).contains(&min_pct)
        || !(ZOOM_MAX_PCT_FLOOR..=ZOOM_MAX_PCT_CEIL).contains(&max_pct)
        || min_pct >= max_pct
    {
        return None;
    }
    Some((min_pct as f32 / 100.0, max_pct as f32 / 100.0))
}

/// One discoverable shortcut: displayed in the sidebar and dispatched by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    pub key: &'static str,
    pub label: &'static str,
    pub command: Command,
}

/// Shortcuts shown in the sidebar and handled by the shell.
pub fn shortcuts() -> Vec<Shortcut> {
    vec![
        Shortcut {
            key: crate::i18n::tr("空格"),
            label: crate::i18n::tr("适应窗口"),
            command: Command::Fit,
        },
        Shortcut {
            key: "1",
            label: crate::i18n::tr("实际大小"),
            command: Command::ActualSize,
        },
        Shortcut {
            key: "+",
            label: crate::i18n::tr("放大"),
            command: Command::ZoomIn,
        },
        Shortcut {
            key: "-",
            label: crate::i18n::tr("缩小"),
            command: Command::ZoomOut,
        },
        Shortcut {
            key: "0",
            label: crate::i18n::tr("回到上一个缩放"),
            command: Command::PreviousZoom,
        },
        Shortcut {
            key: "R",
            label: crate::i18n::tr("旋转"),
            command: Command::RotateCw,
        },
        Shortcut {
            key: "←",
            label: crate::i18n::tr("向左平移"),
            command: Command::PanLeft,
        },
        Shortcut {
            key: "→",
            label: crate::i18n::tr("向右平移"),
            command: Command::PanRight,
        },
        Shortcut {
            key: "↑",
            label: crate::i18n::tr("向上平移"),
            command: Command::PanUp,
        },
        Shortcut {
            key: "↓",
            label: crate::i18n::tr("向下平移"),
            command: Command::PanDown,
        },
        Shortcut {
            key: "[",
            label: crate::i18n::tr("上一张"),
            command: Command::PrevThumbnail,
        },
        Shortcut {
            key: "]",
            label: crate::i18n::tr("下一张"),
            command: Command::NextThumbnail,
        },
        Shortcut {
            key: "Tab",
            label: crate::i18n::tr("收起/展开信息栏"),
            command: Command::ToggleSidebar,
        },
        Shortcut {
            key: "⌥1",
            label: crate::i18n::tr("简洁工作区"),
            command: Command::WorkspaceSimple,
        },
        Shortcut {
            key: "⌥2",
            label: crate::i18n::tr("浏览工作区"),
            command: Command::WorkspaceBrowse,
        },
        Shortcut {
            key: "⌥3",
            label: crate::i18n::tr("图墙工作区"),
            command: Command::WorkspaceWall,
        },
        Shortcut {
            key: "⌥T",
            label: crate::i18n::tr("收起/展开目录树"),
            command: Command::ToggleSourceTree,
        },
        Shortcut {
            key: "L",
            label: crate::i18n::tr("放大镜（源像素 + 像素网格）"),
            command: Command::ToggleMagnifier,
        },
        Shortcut {
            key: "O",
            label: crate::i18n::tr("小地图（点击跳转）"),
            command: Command::ToggleMinimap,
        },
        Shortcut {
            key: "V",
            label: crate::i18n::tr("切换通道（RGB/红/绿/蓝/透明度/亮度）"),
            command: Command::CycleChannel,
        },
        Shortcut {
            key: "A",
            label: crate::i18n::tr("A/B 对比（分割滑块 / 并排）"),
            command: Command::ToggleCompare,
        },
        Shortcut {
            key: "⇧A",
            label: crate::i18n::tr("对比图 B 换下一张"),
            command: Command::CycleCompareB,
        },
        Shortcut {
            key: "D",
            label: crate::i18n::tr("对比差异高亮"),
            command: Command::ToggleCompareDiff,
        },
        Shortcut {
            key: "⇧D",
            label: crate::i18n::tr("对比布局（分割 / 并排）"),
            command: Command::CycleCompareMode,
        },
        Shortcut {
            key: "⇧←",
            label: crate::i18n::tr("对比分割线左移"),
            command: Command::CompareSplitLeft,
        },
        Shortcut {
            key: "⇧→",
            label: crate::i18n::tr("对比分割线右移"),
            command: Command::CompareSplitRight,
        },
        Shortcut {
            key: "S",
            label: crate::i18n::tr("收起/展开缩略图栏"),
            command: Command::ToggleStrip,
        },
        Shortcut {
            key: "P",
            label: crate::i18n::tr("缩略图栏位置（底/左/右）"),
            command: Command::CycleStripPosition,
        },
        Shortcut {
            key: "W",
            label: crate::i18n::tr("滚轮模式（智能/缩放/切换）"),
            command: Command::CycleScrollMode,
        },
        Shortcut {
            key: "⇧F",
            label: crate::i18n::tr("沉浸式全屏"),
            command: Command::ToggleFullscreen,
        },
        Shortcut {
            key: "G",
            label: crate::i18n::tr("扫描范围（文件夹/递归/全盘）"),
            command: Command::CycleScanScope,
        },
        Shortcut {
            key: "⇧G",
            label: crate::i18n::tr("按文件夹归类/全部平铺"),
            command: Command::ToggleGrouping,
        },
        Shortcut {
            key: "C",
            label: crate::i18n::tr("裁剪（拖拽选区 · Enter 应用）"),
            command: Command::EditCrop,
        },
        Shortcut {
            key: "M",
            label: crate::i18n::tr("马赛克（拖拽选区）"),
            command: Command::EditMosaic,
        },
        Shortcut {
            key: "B",
            label: crate::i18n::tr("黑条实心遮挡（防 AI 猜测）"),
            command: Command::EditRedact,
        },
        Shortcut {
            key: "⇧B",
            label: crate::i18n::tr("白条实心遮挡"),
            command: Command::EditRedactWhite,
        },
        Shortcut {
            key: "U",
            label: crate::i18n::tr("切换马赛克粗细档（粗/中/细）"),
            command: Command::CycleMosaicLevel,
        },
        Shortcut {
            key: "T",
            label: crate::i18n::tr("灰度开关"),
            command: Command::ToggleGrayscale,
        },
        Shortcut {
            key: "J",
            label: crate::i18n::tr("亮度 −"),
            command: Command::BrightnessDown,
        },
        Shortcut {
            key: "K",
            label: crate::i18n::tr("亮度 +"),
            command: Command::BrightnessUp,
        },
        Shortcut {
            key: "N",
            label: crate::i18n::tr("对比度 −"),
            command: Command::ContrastDown,
        },
        Shortcut {
            key: "⇧N",
            label: crate::i18n::tr("对比度 +"),
            command: Command::ContrastUp,
        },
        Shortcut {
            key: "Z",
            label: crate::i18n::tr("撤销编辑"),
            command: Command::UndoEdit,
        },
        Shortcut {
            key: "⇧Z",
            label: crate::i18n::tr("重做编辑"),
            command: Command::RedoEdit,
        },
        Shortcut {
            key: "X",
            label: crate::i18n::tr("清除全部编辑"),
            command: Command::ClearEdits,
        },
        Shortcut {
            key: "E",
            label: crate::i18n::tr("导出编辑副本"),
            command: Command::ExportEdited,
        },
        Shortcut {
            key: "⇧E",
            label: crate::i18n::tr("编辑模式"),
            command: Command::ToggleEditMode,
        },
        Shortcut {
            key: "⇧C",
            label: crate::i18n::tr("复制图片"),
            command: Command::CopyImage,
        },
        Shortcut {
            key: "⇧P",
            label: crate::i18n::tr("复制路径"),
            command: Command::CopyPath,
        },
        Shortcut {
            key: "⇧V",
            label: crate::i18n::tr("复制颜色 (#rrggbb)"),
            command: Command::CopyColor,
        },
        Shortcut {
            key: "⇧R",
            label: crate::i18n::tr("在文件管理器中显示"),
            command: Command::OpenContainingFolder,
        },
        Shortcut {
            key: ",",
            label: crate::i18n::tr("打开设置"),
            command: Command::OpenSettings,
        },
        Shortcut {
            key: "Y",
            label: crate::i18n::tr("幻灯片播放 / 退出（空格暂停 · ←/→ 切换）"),
            command: Command::ToggleSlideshow,
        },
        Shortcut {
            key: "Esc",
            label: crate::i18n::tr("关闭浮层 / 取消编辑 / 退出全屏"),
            command: Command::Dismiss,
        },
    ]
}

/// Launch-time view preferences (CLI / environment), all optional.
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewConfig {
    pub strip_visible: Option<bool>,
    pub strip_position: Option<StripPosition>,
    pub scroll_mode: Option<ScrollMode>,
    pub scan_scope: Option<ScanScope>,
    pub grouping: Option<Grouping>,
    pub immersive: bool,
    /// Open the settings dialog on launch (`--settings`, UX-02); not persisted.
    pub open_settings: bool,
}

/// Shell state: document metadata, the core viewport and the core framebuffer.
pub struct ShellState {
    pub info: Option<ImageInfo>,
    pub exif: Option<ExifData>,
    pub histogram: Option<Histogram>,
    pub viewport: Viewport,
    pub framebuffer: Framebuffer,
    pub budget: Budget,
    pub dirty: bool,
    pub zoom_initialized: bool,
    pub scale_factor: f32,
    pub profile: Profile,
    /// One-click low-data preset: disables layered neighbour prefetch (M1-34).
    pub low_data: bool,
    image: Option<PreparedImage>,
    folder: Option<PathBuf>,
    /// Image path passed by the OS file association or selected in the strip.
    selected_path: Option<PathBuf>,
    /// File waiting for the shell's asynchronous open pipeline.
    pending_open: Option<PathBuf>,
    open_error: Option<String>,
    strip: Option<ThumbnailStrip>,
    strip_error: Option<String>,
    /// Per-tile decode failures from the last render pass (M1-24).
    render_errors: Vec<TileRenderError>,
    /// Bumped on image install so stale background prefetches are discarded (M1-30).
    prefetch_epoch: u64,
    /// Last background histogram failure; cleared on success or explicit retry (M1-24).
    histogram_error: Option<String>,
    /// Whether the info sidebar is shown; toggled by `Tab` / the toolbar button.
    /// Hidden by default so opening the viewer gives a clean, distraction-free canvas.
    sidebar_visible: bool,
    /// Whether developer-only diagnostics (memory budget breakdown) are shown in the
    /// sidebar. Enabled via `PEEKABOO_DEBUG=1` or `--debug`.
    show_debug: bool,
    /// Whether the thumbnail strip is shown; toggled by `S` or the strip button.
    strip_visible: bool,
    /// Edge the thumbnail strip is docked to.
    strip_position: StripPosition,
    /// How wheel / trackpad scroll gestures are interpreted.
    scroll_mode: ScrollMode,
    /// Whether immersive fullscreen (chrome hidden) is active.
    immersive: bool,
    /// Where the thumbnail strip gathers images from.
    scan_scope: ScanScope,
    /// Whether folder separators are shown in the strip.
    grouping: Grouping,
    /// Active inspection channel (VIEW-02); RGB shows the unmodified image.
    channel: Channel,
    /// A/B comparison switches (VIEW-03): layout, split slider, diff highlight.
    compare_config: CompareConfig,
    /// The comparison's B image; `None` when compare mode is off.
    compare: Option<CompareImage>,
    /// Configurable zoom range as factors (default `MIN_ZOOM` .. `MAX_ZOOM`).
    zoom_min: f32,
    zoom_max: f32,
    /// Exponential step for keyboard / toolbar zoom (default 1.25×, ZOOM-01).
    zoom_step: f32,
    /// Viewport from before the last discrete zoom / fit / 1:1 change (`0` restores it).
    previous_viewport: Option<Viewport>,
    /// Non-destructive edit parameters (EDIT-02): brightness/contrast/grayscale.
    edit_adjust: Adjust,
    /// Ordered, individually toggleable edit ops in source-image pixels, applied after adjust.
    edit_ops: Vec<EditEntry>,
    /// Source-image path whose edits are currently live in `edit_*` fields.
    edit_session_path: Option<PathBuf>,
    /// Per-image edit stacks retained in memory so switching images never drops unexported work.
    saved_edits: HashMap<PathBuf, SavedEdits>,
    saved_edits_lru: VecDeque<PathBuf>,
    /// Undo history snapshots of `(edit_adjust, edit_ops)`.
    edit_undo: Vec<EditSnapshot>,
    /// Redo history snapshots.
    edit_redo: Vec<EditSnapshot>,
    /// Interactive crop selection currently outlined on the canvas (not yet committed).
    pub pending_crop_overlay: Option<EditRect>,
    /// Shared view selection in source-image pixels (VIEW-05): set by a human
    /// crop/mosaic drag or by an agent `set_selection` on the control channel;
    /// readable by agents via `get_view_state` and outlined on the canvas.
    view_selection: Option<ImageRect>,
    mosaic_level: MosaicLevel,
    /// Destination display profile probed through the platform API (M3-09).
    pub display_profile: peekaboo_core::DisplayProfile,
    /// Bumped whenever the destination display profile changes, invalidating only
    /// derived display-transformed tiles.
    pub display_generation: u64,
    /// Apply the display colour pass even to untagged sRGB sources.
    pub always_apply_color: bool,
    /// Opt-in PQ/HLG → SDR tone map (M3-10), default `false`.
    pub hdr_tone_map: bool,
    /// ICC rendering intent of the display colour pass (M3-11), default relative colorimetric.
    pub rendering_intent: peekaboo_core::RenderingIntent,
}

/// Mosaic block-size preset (EDIT-04): coarser presets destroy more residual structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MosaicLevel {
    Coarse,
    #[default]
    Standard,
    Fine,
}

impl MosaicLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Coarse => crate::i18n::tr("粗"),
            Self::Standard => crate::i18n::tr("中"),
            Self::Fine => crate::i18n::tr("细"),
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Coarse => Self::Standard,
            Self::Standard => Self::Fine,
            Self::Fine => Self::Coarse,
        }
    }

    /// Block edge in source pixels for a drag selection with `min_side` as shorter edge.
    pub fn block_for(self, min_side: u32) -> u32 {
        let min_side = min_side.max(2);
        match self {
            Self::Coarse => (min_side / 4).clamp(24, 200),
            Self::Standard => (min_side / 6).clamp(16, 128),
            Self::Fine => (min_side / 14).clamp(6, 64),
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl ShellState {
    pub fn new(profile: Profile) -> Self {
        Self {
            info: None,
            exif: None,
            histogram: None,
            viewport: Viewport::new(1, 1),
            framebuffer: Framebuffer::new(0, 0),
            budget: Budget::for_profile(profile),
            dirty: true,
            zoom_initialized: false,
            scale_factor: 1.0,
            profile,
            low_data: false,
            image: None,
            folder: None,
            selected_path: None,
            pending_open: None,
            open_error: None,
            strip: None,
            strip_error: None,
            render_errors: Vec::new(),
            prefetch_epoch: 0,
            histogram_error: None,
            sidebar_visible: false,
            show_debug: std::env::var("PEEKABOO_DEBUG")
                .map(|v| !v.is_empty() && v != "0" && v != "false")
                .unwrap_or(false),
            strip_visible: true,
            strip_position: StripPosition::Bottom,
            scroll_mode: ScrollMode::Smart,
            immersive: false,
            scan_scope: ScanScope::Folder,
            grouping: Grouping::ByFolder,
            channel: Channel::Rgb,
            compare_config: CompareConfig::default(),
            compare: None,
            zoom_min: MIN_ZOOM,
            zoom_max: MAX_ZOOM,
            zoom_step: DEFAULT_ZOOM_STEP,
            previous_viewport: None,
            edit_adjust: DEFAULT_ADJUST,
            edit_ops: Vec::new(),
            edit_session_path: None,
            saved_edits: HashMap::new(),
            saved_edits_lru: VecDeque::new(),
            edit_undo: Vec::new(),
            edit_redo: Vec::new(),
            pending_crop_overlay: None,
            view_selection: None,
            mosaic_level: MosaicLevel::default(),
            display_profile: crate::display_color::probe_display_profile(),
            display_generation: 0,
            always_apply_color: false,
            hdr_tone_map: false,
            rendering_intent: peekaboo_core::RenderingIntent::RelativeColorimetric,
        }
    }

    /// Re-probes the destination display profile and rebuilds the display colour pass.
    /// A changed profile bumps `display_generation`, which drops only derived tiles.
    pub fn refresh_display_color(
        &mut self,
        always_apply: Option<bool>,
        hdr_tone_map: Option<bool>,
    ) {
        if let Some(enabled) = always_apply {
            self.always_apply_color = enabled;
        }
        if let Some(enabled) = hdr_tone_map {
            self.hdr_tone_map = enabled;
        }
        let profile = crate::display_color::probe_display_profile();
        if profile != self.display_profile {
            self.display_profile = profile;
            self.display_generation += 1;
        }
        self.apply_display_color_pass();
    }

    /// Sets the ICC rendering intent and rebuilds the derived display colour pass.
    /// Derived tiles are keyed by `pass_hash()`, which includes the intent, so a
    /// change never touches raw tiles or the on-disk cache.
    pub fn set_rendering_intent(&mut self, intent: peekaboo_core::RenderingIntent) {
        if self.rendering_intent == intent {
            return;
        }
        self.rendering_intent = intent;
        self.apply_display_color_pass();
    }

    /// Installs the value-type [`DisplayColorPass`] on the active prepared image.
    /// Raw tiles and the disk cache stay colour-neutral.
    fn apply_display_color_pass(&mut self) {
        let Some(image) = self.image.as_mut() else {
            return;
        };
        let tag = self
            .edit_session_path
            .as_deref()
            .or_else(|| image.source_file())
            .map(peekaboo_core::ColorTag::from_file)
            .unwrap_or_default();
        let pass = peekaboo_core::DisplayColorPass::build_with_intent(
            &tag,
            self.display_profile,
            self.display_generation,
            self.always_apply_color,
            self.hdr_tone_map,
            self.rendering_intent,
        );
        if image.display_color_pass() != &pass {
            image.set_display_color_pass(pass);
            self.dirty = true;
        }
    }

    pub fn sidebar_visible(&self) -> bool {
        self.sidebar_visible
    }

    pub fn show_debug(&self) -> bool {
        self.show_debug
    }

    pub fn set_show_debug(&mut self, enabled: bool) {
        self.show_debug = enabled;
    }

    pub fn toggle_sidebar(&mut self) -> bool {
        self.sidebar_visible = !self.sidebar_visible;
        self.sidebar_visible
    }

    pub fn set_sidebar_visible(&mut self, visible: bool) {
        self.sidebar_visible = visible;
    }

    /// True only when the histogram section can actually be seen by the user (M1-21):
    /// sidebar open and immersive chrome hidden. Gates the lazy background histogram.
    pub fn histogram_sidebar_visible(&self) -> bool {
        self.sidebar_visible && !self.immersive
    }

    pub fn strip_visible(&self) -> bool {
        self.strip_visible
    }

    pub fn set_strip_visible(&mut self, visible: bool) {
        self.strip_visible = visible;
    }

    pub fn toggle_strip(&mut self) -> bool {
        self.strip_visible = !self.strip_visible;
        self.strip_visible
    }

    /// Active inspection channel (VIEW-02); `Channel::Rgb` is the neutral default.
    pub fn channel(&self) -> Channel {
        self.channel
    }

    /// Cycles RGB → R → G → B → alpha → luma and marks the whole framebuffer dirty so
    /// every pixel is re-isolated from freshly rendered tiles. Returns `false` with no
    /// image open.
    pub fn cycle_channel(&mut self) -> bool {
        if self.info.is_none() {
            return false;
        }
        self.channel = self.channel.cycle();
        self.framebuffer.mark_all_dirty();
        self.dirty = true;
        true
    }

    // ---- A/B comparison view (VIEW-03) ----

    /// Current comparison switches (layout, split slider, diff highlight).
    pub fn compare_config(&self) -> CompareConfig {
        self.compare_config
    }

    pub fn compare_mode(&self) -> CompareMode {
        self.compare_config.mode
    }

    pub fn compare_split(&self) -> f32 {
        self.compare_config.split
    }

    pub fn compare_diff(&self) -> bool {
        self.compare_config.diff
    }

    /// True while a B image is installed (compare mode on).
    pub fn compare_active(&self) -> bool {
        self.compare.is_some()
    }

    /// Metadata of the comparison's B image, if any.
    pub fn compare_info(&self) -> Option<&ImageInfo> {
        self.compare.as_ref().map(CompareImage::info)
    }

    /// Source path of the comparison's B image, if any.
    pub fn compare_path(&self) -> Option<&Path> {
        self.compare.as_ref().map(CompareImage::path)
    }

    /// True once B's tiles (or preview) are installed and it can be rendered.
    pub fn compare_ready(&self) -> bool {
        self.compare
            .as_ref()
            .is_some_and(CompareImage::has_prepared)
    }

    /// Synchronized viewport of the B image (tests / diagnostics).
    #[cfg(test)]
    pub fn compare_viewport(&self) -> Option<Viewport> {
        self.compare.as_ref().map(CompareImage::viewport)
    }

    /// Sets the launch-time comparison switches without starting a comparison.
    pub fn set_compare_config(&mut self, config: CompareConfig) {
        self.compare_config = config;
        self.mark_compare_dirty();
    }

    /// Installs or upgrades the B image of the comparison. Starting a comparison
    /// repaints both sides from scratch; a same-path preview → tiles upgrade keeps
    /// the existing framebuffer and viewport.
    pub fn install_compare(&mut self, path: PathBuf, info: ImageInfo, prepared: PreparedImage) {
        let same = self
            .compare
            .as_ref()
            .is_some_and(|current| current.path() == path);
        if same {
            if let Some(current) = self.compare.as_mut() {
                current.install_prepared(prepared, info);
            }
        } else {
            let mut image = CompareImage::new(path, info.clone());
            image.install_prepared(prepared, info);
            self.compare = Some(image);
        }
        self.mark_compare_dirty();
    }

    /// Leaves comparison mode: drops B, its framebuffer and returns to A only.
    pub fn clear_compare(&mut self) {
        if self.compare.take().is_some() {
            self.mark_compare_dirty();
        }
    }

    pub fn cycle_compare_mode(&mut self) -> CompareMode {
        if self.compare.is_some() {
            self.compare_config.cycle_mode();
            self.mark_compare_dirty();
        }
        self.compare_config.mode
    }

    pub fn set_compare_split(&mut self, split: f32) {
        let next = peekaboo_core::compare_view::clamp_split(split);
        if (next - self.compare_config.split).abs() > 1e-6 {
            self.compare_config.set_split(next);
            self.mark_compare_dirty();
        }
    }

    pub fn nudge_compare_split(&mut self, delta: f32) -> f32 {
        let before = self.compare_config.split;
        let next = self.compare_config.nudge_split(delta);
        if (next - before).abs() > 1e-6 {
            self.mark_compare_dirty();
        }
        next
    }

    pub fn toggle_compare_diff(&mut self) -> bool {
        if self.compare.is_none() {
            return false;
        }
        self.compare_config.toggle_diff();
        self.mark_compare_dirty();
        self.compare_config.diff
    }

    /// Marks the primary and B framebuffers fully dirty so the next frame
    /// recomposes the whole comparison.
    pub fn mark_compare_dirty(&mut self) {
        self.dirty = true;
        self.framebuffer.mark_all_dirty();
        if let Some(compare) = self.compare.as_mut() {
            compare.mark_all_dirty();
        }
    }

    /// Framebuffer size the primary viewport fits and clamps against: the pane A
    /// size in side-by-side compare mode, the full framebuffer otherwise.
    fn view_dims(&self) -> (u32, u32) {
        let (fb_w, fb_h) = (
            self.framebuffer.width().max(1),
            self.framebuffer.height().max(1),
        );
        if self.compare.is_some() && self.compare_config.mode == CompareMode::SideBySide {
            let gap = side_by_side_gap(self.scale_factor);
            let panes = compare_panes(
                self.compare_config.mode,
                fb_w,
                fb_h,
                self.compare_config.split,
                gap,
            );
            (panes.a.width().max(1), panes.a.height().max(1))
        } else {
            (fb_w, fb_h)
        }
    }

    /// Viewport the primary image is rendered with: the canonical viewport, or
    /// the pane-shifted viewport for A in side-by-side compare mode.
    fn primary_render_viewport(&self) -> Viewport {
        if self.compare.is_some()
            && self.compare_config.mode == CompareMode::SideBySide
            && let Some(info) = &self.info
        {
            let (fb_w, fb_h) = (self.framebuffer.width(), self.framebuffer.height());
            let gap = side_by_side_gap(self.scale_factor);
            let panes = compare_panes(
                self.compare_config.mode,
                fb_w,
                fb_h,
                self.compare_config.split,
                gap,
            );
            return pane_viewport(
                &self.viewport,
                info.width,
                info.height,
                fb_w,
                fb_h,
                self.scale_factor,
                panes.a,
            );
        }
        self.viewport
    }

    /// Samples the magnifier grid around source pixel `(cx, cy)` through the tile cache
    /// (VIEW-02). `None` when no image is installed or the sample fails.
    pub fn sample_pixels(
        &mut self,
        cx: u32,
        cy: u32,
        side: u32,
        bounds: Option<peekaboo_core::Region>,
    ) -> Option<PixelGrid> {
        self.image
            .as_mut()
            .and_then(|image| image.sample_pixels(cx, cy, side, bounds).ok())
    }

    /// Source pixel under a physical framebuffer point (VIEW-02 magnifier hover), or
    /// `None` when the point lies outside the image.
    pub fn source_pixel_at_fb(
        &self,
        fx: f32,
        fy: f32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> Option<(u32, u32)> {
        let info = self.info.as_ref()?;
        self.viewport.fb_point_to_image_pixel(
            fx,
            fy,
            fb_w,
            fb_h,
            scale_factor,
            (info.width, info.height),
        )
    }

    /// Downscaled overview raster for the minimap (VIEW-02), bounded by `max_edge`.
    pub fn minimap_raster(&self, max_edge: u32) -> Option<(Vec<u8>, u32, u32)> {
        self.image
            .as_ref()
            .and_then(|image| image.minimap_raster(max_edge))
    }

    /// Centres the viewport on source-image point `(ix, iy)` (minimap click-to-jump).
    /// Returns `true` when the viewport moved.
    pub fn jump_to_image_point(&mut self, ix: f32, iy: f32) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let (image_w, image_h) = (info.width, info.height);
        let before = self.viewport;
        self.viewport.center_x = ix.clamp(0.0, image_w as f32);
        self.viewport.center_y = iy.clamp(0.0, image_h as f32);
        self.viewport.clamp_center(
            image_w,
            image_h,
            self.framebuffer.width(),
            self.framebuffer.height(),
            self.scale_factor,
        );
        let changed = self.viewport != before;
        if changed {
            self.dirty = true;
        }
        changed
    }

    pub fn strip_position(&self) -> StripPosition {
        self.strip_position
    }

    pub fn set_strip_position(&mut self, position: StripPosition) {
        self.strip_position = position;
    }

    pub fn cycle_strip_position(&mut self) -> StripPosition {
        self.strip_position = self.strip_position.cycle();
        self.strip_position
    }

    pub fn scroll_mode(&self) -> ScrollMode {
        self.scroll_mode
    }

    pub fn set_scroll_mode(&mut self, mode: ScrollMode) {
        self.scroll_mode = mode;
    }

    pub fn cycle_scroll_mode(&mut self) -> ScrollMode {
        self.scroll_mode = self.scroll_mode.cycle();
        self.scroll_mode
    }

    pub fn immersive(&self) -> bool {
        self.immersive
    }

    pub fn set_immersive(&mut self, enabled: bool) {
        self.immersive = enabled;
    }

    pub fn apply_view_config(&mut self, config: ViewConfig) {
        if let Some(visible) = config.strip_visible {
            self.set_strip_visible(visible);
        }
        if let Some(position) = config.strip_position {
            self.set_strip_position(position);
        }
        if let Some(mode) = config.scroll_mode {
            self.set_scroll_mode(mode);
        }
        if let Some(scope) = config.scan_scope {
            self.set_scan_scope(scope);
        }
        if let Some(grouping) = config.grouping {
            self.grouping = grouping;
        }
        if config.immersive {
            self.set_immersive(true);
        }
    }

    pub fn toggle_immersive(&mut self) -> bool {
        self.immersive = !self.immersive;
        self.immersive
    }

    pub fn scan_scope(&self) -> ScanScope {
        self.scan_scope
    }

    pub fn set_scan_scope(&mut self, scope: ScanScope) {
        self.scan_scope = scope;
    }

    pub fn cycle_scan_scope(&mut self) -> ScanScope {
        self.scan_scope = self.scan_scope.cycle();
        self.scan_scope
    }

    pub fn grouping(&self) -> Grouping {
        self.grouping
    }

    pub fn set_grouping(&mut self, grouping: Grouping) {
        self.grouping = grouping;
    }

    pub fn toggle_grouping(&mut self) -> Grouping {
        self.grouping = match self.grouping {
            Grouping::Flat => Grouping::ByFolder,
            Grouping::ByFolder => Grouping::Flat,
        };
        self.grouping
    }

    /// Opens a prepared tile directory synchronously (used by headless tests).
    /// The GUI opens `--cache-dir` asynchronously after window creation via
    /// [`load_prepared`] + [`ShellState::install_loaded_prepared`] (M1-23).
    #[allow(dead_code)]
    pub fn open_prepared(&mut self, dir: &Path) -> Result<(), Box<dyn Error>> {
        let quota_bytes = self.budget.tile_cache_mb as usize * 1024 * 1024;
        let (prepared, info, source_file) = load_prepared(dir, quota_bytes)
            .map_err(|message| -> Box<dyn Error> { message.into() })?;
        self.install_loaded_prepared(prepared, info, source_file.as_deref());
        self.exif = source_file
            .as_deref()
            .and_then(|path| read_exif(path).ok().flatten())
            .filter(|data| !data.entries.is_empty());
        Ok(())
    }

    /// Installs a background [`load_prepared`] result on the UI thread without
    /// reading EXIF synchronously; EXIF is filled later via [`ShellState::set_exif`].
    pub fn install_loaded_prepared(
        &mut self,
        prepared: PreparedImage,
        info: ImageInfo,
        source_file: Option<&Path>,
    ) {
        let (width, height) = (prepared.grid().image_w, prepared.grid().image_h);
        self.info = Some(info);
        self.exif = None;
        self.histogram = None;
        self.histogram_error = None;
        self.render_errors.clear();
        self.prefetch_epoch = self.prefetch_epoch.wrapping_add(1);
        self.begin_edit_session(source_file);
        self.reset_viewport(width, height);
        self.image = Some(prepared);
        self.apply_display_color_pass();
        self.dirty = true;
        self.open_error = None;
        // Opening a prepared image that came from a folder shows its siblings in the strip.
        if self.folder.is_none()
            && let Some(parent) = source_file.and_then(Path::parent)
        {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            self.set_folder(parent);
        }
    }

    /// Sets the folder shown in the thumbnail strip. The strip itself is opened lazily
    /// (see [`ShellState::load_folder`] / the shell's background scan).
    pub fn set_folder(&mut self, dir: &Path) {
        self.folder = Some(dir.to_path_buf());
        self.strip = None;
        self.strip_error = None;
    }

    /// Forces the shell to re-scan the folder on the next frame (e.g. after a scope change).
    pub fn invalidate_strip(&mut self) {
        self.strip = None;
        self.strip_error = None;
    }

    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// EXIF metadata read from the opened image's header via core (if any).
    pub fn exif(&self) -> Option<&ExifData> {
        self.exif.as_ref()
    }

    /// Inputs for a background histogram pass over the opened prepared tiles:
    /// `(tiles_dir, tile_grid, tile_cache_quota_bytes)`. `None` while only the reduced
    /// first-frame preview exists (tiles are still being written).
    pub fn histogram_source(&self) -> Option<(PathBuf, TileGrid, usize)> {
        self.image
            .as_ref()
            .filter(|image| !image.is_preview_only())
            .map(|image| {
                (
                    image.tiles_dir().to_path_buf(),
                    image.grid(),
                    image.quota_bytes(),
                )
            })
    }

    /// True while the canvas shows the reduced preview and tiles are still being prepared.
    pub fn is_preview_only(&self) -> bool {
        self.image
            .as_ref()
            .is_some_and(PreparedImage::is_preview_only)
    }

    /// Installs EXIF metadata read off the critical path.
    pub fn set_exif(&mut self, exif: Option<ExifData>) {
        self.exif = exif;
    }

    /// Records an error from the asynchronous open pipeline for the empty/error state.
    pub fn set_open_error(&mut self, message: Option<String>) {
        self.open_error = message;
    }

    pub fn open_error(&self) -> Option<&str> {
        self.open_error.as_deref()
    }

    /// Queues a source file for the shell's asynchronous open pipeline.
    pub fn set_pending_open(&mut self, path: PathBuf) {
        self.selected_path = Some(path.clone());
        self.pending_open = Some(path);
        self.open_error = None;
    }

    /// Takes the queued source file, if any.
    pub fn take_pending_open(&mut self) -> Option<PathBuf> {
        self.pending_open.take()
    }

    /// Path of the selected strip entry, if a strip is loaded.
    pub fn selected_thumbnail_path(&self) -> Option<PathBuf> {
        self.strip
            .as_ref()
            .and_then(|strip| strip.selected().and_then(|index| strip.path(index)))
    }

    /// Shows a reduced preview immediately (first frame) while tiles are still being prepared.
    pub fn show_preview(&mut self, info: ImageInfo, preview: &ThumbnailImage, source_path: &Path) {
        let quota_bytes = self.budget.tile_cache_mb as usize * 1024 * 1024;
        let prepared = PreparedImage::preview(&info, preview.clone(), quota_bytes);
        let (width, height) = (info.width, info.height);
        self.info = Some(info);
        self.exif = None;
        self.histogram = None;
        self.histogram_error = None;
        self.render_errors.clear();
        self.begin_edit_session(Some(source_path));
        self.reset_viewport(width, height);
        self.image = Some(prepared);
        self.apply_display_color_pass();
        self.dirty = true;
        self.open_error = None;
        self.selected_path = Some(source_path.to_path_buf());
        if let Some(strip) = &mut self.strip {
            strip.select_path(source_path);
        }
        self.ensure_source_folder(source_path);
    }

    /// Replaces the preview with the fully prepared tile image, keeping the current view
    /// when the dimensions did not change.
    pub fn install_prepared(&mut self, prepared: PreparedImage, info: ImageInfo) {
        self.prefetch_epoch = self.prefetch_epoch.wrapping_add(1);
        let dims_changed = self
            .info
            .as_ref()
            .is_none_or(|current| (current.width, current.height) != (info.width, info.height));
        let (width, height) = (info.width, info.height);
        let source_path = PathBuf::from(&info.path);
        // A different image invalidates the shared view selection (VIEW-05); a
        // same-image preview→tiles upgrade keeps it.
        let path_changed = self
            .info
            .as_ref()
            .is_none_or(|current| current.path != info.path);
        if path_changed {
            self.view_selection = None;
        }
        // Edit state is owned by `begin_edit_session` (keyed by the requested source path,
        // not `info.path`, which may point at an ingest cache proxy). Never reset edits here:
        // the user may already have edited this image while tiles were still preparing.
        self.info = Some(info);
        self.histogram = None;
        self.histogram_error = None;
        self.render_errors.clear();
        if dims_changed || self.image.is_none() {
            self.reset_viewport(width, height);
        }
        self.image = Some(prepared);
        self.apply_display_color_pass();
        self.dirty = true;
        self.open_error = None;
        self.selected_path = Some(source_path.clone());
        if let Some(strip) = &mut self.strip {
            strip.select_path(&source_path);
        }
        self.ensure_source_folder(&source_path);
    }

    /// Synchronous open used by headless tests and embedders: preview → tiles → EXIF.
    #[allow(dead_code)]
    pub fn open_image_sync(
        &mut self,
        path: &Path,
        cache: &IngestCache,
    ) -> Result<(), Box<dyn Error>> {
        match ingest_first_frame(path, cache, self.profile) {
            Ok(IngestFirstFrame::Cached { info, prepared }) => {
                self.begin_edit_session(Some(path));
                self.install_prepared(*prepared, info);
            }
            Ok(IngestFirstFrame::Preview {
                info,
                fingerprint,
                preview,
            }) => {
                self.show_preview(info.clone(), &preview, path);
                match cache.prepare(path, &info, &fingerprint, Some(&preview), self.profile) {
                    Ok(prepared) => self.install_prepared(prepared, info),
                    Err(err) => {
                        self.open_error = Some(err.to_string());
                        return Err(err);
                    }
                }
            }
            Err(err) => {
                self.open_error = Some(err.to_string());
                return Err(err);
            }
        }
        if let Some(source) = self.info.as_ref().map(|info| PathBuf::from(&info.path)) {
            self.set_exif(
                read_exif(&source)
                    .ok()
                    .flatten()
                    .filter(|data| !data.entries.is_empty()),
            );
        }
        Ok(())
    }

    fn reset_viewport(&mut self, width: u32, height: u32) {
        self.previous_viewport = None;
        self.viewport = Viewport::new(width, height);
        let (fb_w, fb_h) = self.view_dims();
        if fb_w >= 64 && fb_h >= 64 {
            self.viewport
                .fit(width, height, fb_w, fb_h, self.scale_factor);
            self.zoom_initialized = true;
        } else {
            self.zoom_initialized = false;
        }
    }

    fn ensure_source_folder(&mut self, source_path: &Path) {
        if self.folder.is_some() {
            return;
        }
        if let Some(parent) = source_path.parent() {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            self.set_folder(parent);
        }
    }

    /// Installs a histogram computed from the opened image's tiles.
    pub fn set_histogram(&mut self, hist: Histogram) {
        self.histogram = Some(hist);
        self.histogram_error = None;
    }

    /// Records a failed background histogram pass so the UI can explain it and offer retry.
    pub fn set_histogram_error(&mut self, message: String) {
        self.histogram_error = Some(message);
    }

    pub fn histogram_error(&self) -> Option<&str> {
        self.histogram_error.as_deref()
    }

    pub fn clear_histogram_error(&mut self) {
        self.histogram_error = None;
    }

    /// Number of tiles that failed to decode in the latest render pass.
    #[cfg(test)]
    pub fn render_error_count(&self) -> usize {
        self.render_errors.len()
    }

    /// Human-readable summary of tile decode failures for the non-blocking error strip.
    pub fn render_error_summary(&self) -> Option<String> {
        let first = self.render_errors.first()?;
        Some(format!(
            "{} 块图像瓦片读取失败（首处 ({}, {})：{}）",
            self.render_errors.len(),
            first.tx,
            first.ty,
            first.message
        ))
    }

    /// Marks the whole framebuffer dirty so the next frame re-decodes missing/corrupt tiles
    /// (failed tiles are not cached, so re-rendering naturally retries them).
    pub fn retry_render(&mut self) {
        self.framebuffer.mark_all_dirty();
        self.dirty = true;
    }

    /// Remembers the image path launched from the OS so the thumbnail strip selects it.
    pub fn set_selected_path(&mut self, path: PathBuf) {
        self.selected_path = Some(path);
    }

    pub fn strip(&self) -> Option<&ThumbnailStrip> {
        self.strip.as_ref()
    }

    pub fn strip_mut(&mut self) -> Option<&mut ThumbnailStrip> {
        self.strip.as_mut()
    }

    pub fn strip_error(&self) -> Option<&str> {
        self.strip_error.as_deref()
    }

    pub fn mark_strip_error(&mut self, message: impl Into<String>) {
        self.strip_error = Some(message.into());
    }

    /// Physical pixel target for strip thumbnails (72 logical px at the window scale).
    pub fn thumbnail_px(&self) -> u32 {
        (theme::THUMBNAIL_SIZE * self.scale_factor).ceil().max(16.0) as u32
    }

    /// Thumbnail cache cap from the memory profile in bytes.
    pub fn thumbnail_quota_bytes(&self) -> usize {
        self.budget.thumbnail_cache_mb as usize * 1024 * 1024
    }

    /// Installs an opened strip and selects the currently opened image when it is listed.
    pub fn install_strip(&mut self, mut strip: ThumbnailStrip) {
        let target = self
            .selected_path
            .as_deref()
            .or_else(|| self.info.as_ref().map(|info| Path::new(&info.path)));
        if let Some(path) = target {
            strip.select_path(path);
        }
        self.strip = Some(strip);
        self.strip_error = None;
    }

    /// Opens the configured folder synchronously (used by tests and headless embedders;
    /// the GUI shell scans in the background so window startup stays fast).
    #[allow(dead_code)]
    pub fn load_folder(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(dir) = self.folder.clone() else {
            return Ok(());
        };
        let strip = ThumbnailStrip::open(&dir, self.thumbnail_px(), self.thumbnail_quota_bytes())?;
        self.install_strip(strip);
        Ok(())
    }

    pub fn thumbnail_cache_stats(&self) -> Option<ThumbnailCacheStats> {
        self.strip.as_ref().map(ThumbnailStrip::cache_stats)
    }

    /// Selects a strip entry; returns `true` when the selection changed.
    pub fn select_thumbnail(&mut self, index: usize) -> bool {
        self.strip.as_mut().is_some_and(|strip| strip.select(index))
    }

    /// Moves the strip selection by `delta` entries; returns `true` when it changed.
    pub fn step_thumbnail(&mut self, delta: isize) -> bool {
        self.strip
            .as_mut()
            .is_some_and(|strip| strip.step_selection(delta))
    }

    /// True when the core framebuffer needs to be re-rendered and re-uploaded.
    pub fn needs_render(&self) -> bool {
        self.dirty
    }

    /// True when a prepared or preview tile image is installed on the canvas.
    pub fn has_image(&self) -> bool {
        self.image.is_some()
    }

    /// Records the canvas size in physical pixels. The first laid-out canvas fits the image.
    pub fn set_canvas(&mut self, fb_w: u32, fb_h: u32, scale_factor: f32) {
        let size_changed = self.framebuffer.width() != fb_w || self.framebuffer.height() != fb_h;
        if size_changed {
            self.framebuffer.resize(fb_w, fb_h);
            self.dirty = true;
        }
        if scale_factor != self.scale_factor {
            self.scale_factor = scale_factor;
            self.dirty = true;
            let px = self.thumbnail_px();
            if let Some(strip) = &mut self.strip {
                strip.set_thumb_px(px);
            }
        }
        if !self.zoom_initialized
            && size_changed
            && fb_w >= 64
            && fb_h >= 64
            && let Some(info) = &self.info
        {
            let (fit_w, fit_h) = self.view_dims();
            self.viewport
                .fit(info.width, info.height, fit_w, fit_h, scale_factor);
            self.zoom_initialized = true;
            self.dirty = true;
        }
    }

    /// Pan the viewport by a logical-screen pointer delta (drag or arrow key).
    pub fn pan_by(&mut self, dx_logical: f32, dy_logical: f32) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let (image_w, image_h) = (info.width, info.height);
        let before = self.viewport;
        self.viewport.pan_by(dx_logical, dy_logical);
        let (clamp_w, clamp_h) = self.view_dims();
        self.viewport
            .clamp_center(image_w, image_h, clamp_w, clamp_h, self.scale_factor);
        let changed = self.viewport != before;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Zoom by `factor` keeping `anchor_logical` (canvas-relative logical pixels) fixed.
    pub fn zoom_at_pointer(&mut self, factor: f32, anchor_logical: (f32, f32)) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let (image_w, image_h) = (info.width, info.height);
        let (view_w, view_h) = self.view_dims();
        let canvas_logical = (
            view_w as f32 / self.scale_factor.max(0.01),
            view_h as f32 / self.scale_factor.max(0.01),
        );
        let before = self.viewport;
        self.viewport.zoom_at(
            factor,
            Some(anchor_logical),
            canvas_logical,
            self.zoom_min,
            self.zoom_max,
        );
        self.viewport
            .clamp_center(image_w, image_h, view_w, view_h, self.scale_factor);
        let changed = self.viewport != before;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Exponential zoom step for keyboard / toolbar zoom (`+` / `-`).
    pub fn zoom_step(&self) -> f32 {
        self.zoom_step
    }

    /// Updates the configurable zoom step; returns `false` for invalid or unchanged values.
    pub fn set_zoom_step(&mut self, step: f32) -> bool {
        let Some(step) = valid_zoom_step(step) else {
            return false;
        };
        if (step - self.zoom_step).abs() < 1e-6 {
            return false;
        }
        self.zoom_step = step;
        true
    }

    fn canvas_logical(&self) -> (f32, f32) {
        let (view_w, view_h) = self.view_dims();
        (
            view_w as f32 / self.scale_factor.max(0.01),
            view_h as f32 / self.scale_factor.max(0.01),
        )
    }

    /// True when zoom and centre match the fit view (within rounding tolerance).
    pub fn is_fit_view(&self) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let (fb_w, fb_h) = self.view_dims();
        if fb_w == 0 || fb_h == 0 {
            return false;
        }
        let fit = self.viewport.fit_zoom_bounded(
            info.width,
            info.height,
            fb_w,
            fb_h,
            self.scale_factor,
            (self.zoom_min, self.zoom_max),
        );
        (self.viewport.zoom - fit).abs() <= 0.002
            && (self.viewport.center_x - info.width as f32 * 0.5).abs() <= 0.75
            && (self.viewport.center_y - info.height as f32 * 0.5).abs() <= 0.75
    }

    /// Double-click toggles fit ↔ 1:1. Entering 1:1 keeps `anchor_logical`
    /// (canvas-relative logical pixels) under the pointer and snaps the centre to
    /// whole image pixels so source pixels map to exact physical pixel multiples.
    /// Remembers the prior viewport so `0` can restore it.
    pub fn toggle_fit_actual(&mut self, anchor_logical: (f32, f32)) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let (image_w, image_h) = (info.width, info.height);
        let before = self.viewport;
        if self.is_fit_view() {
            self.viewport.zoom_to_at(
                1.0,
                Some(anchor_logical),
                self.canvas_logical(),
                self.zoom_min,
                self.zoom_max,
            );
            self.viewport.actual_size_snapped();
        } else {
            let (view_w, view_h) = self.view_dims();
            self.viewport.fit_bounded(
                image_w,
                image_h,
                view_w,
                view_h,
                self.scale_factor,
                (self.zoom_min, self.zoom_max),
            );
        }
        let (view_w, view_h) = self.view_dims();
        self.viewport
            .clamp_center(image_w, image_h, view_w, view_h, self.scale_factor);
        let changed = self.viewport != before;
        if changed {
            self.previous_viewport = Some(before);
            self.dirty = true;
        }
        changed
    }

    /// Restores the viewport from before the last discrete zoom / fit / 1:1 change
    /// (the `0` shortcut). Pressing it again toggles back to the other viewport.
    pub fn restore_previous_zoom(&mut self) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let Some(target) = self.previous_viewport else {
            return false;
        };
        let before = self.viewport;
        let mut restored = target;
        restored.zoom = restored.zoom.clamp(self.zoom_min, self.zoom_max);
        restored.clamp_center(
            info.width,
            info.height,
            self.framebuffer.width(),
            self.framebuffer.height(),
            self.scale_factor,
        );
        self.viewport = restored;
        self.previous_viewport = Some(before);
        let changed = self.viewport != before;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Discrete keyboard / toolbar zoom (`+` / `-`) anchored at the pointer and
    /// stepped exponentially by the configurable [`Self::zoom_step`].
    pub fn zoom_step_at_pointer(&mut self, zoom_in: bool, anchor_logical: (f32, f32)) -> bool {
        let before = self.viewport;
        let factor = if zoom_in {
            self.zoom_step
        } else {
            1.0 / self.zoom_step
        };
        let changed = self.zoom_at_pointer(factor, anchor_logical);
        if changed {
            self.previous_viewport = Some(before);
        }
        changed
    }

    /// Forwards a shell command to the core viewport or the thumbnail strip. Returns `true`
    /// when the view or the strip selection changed.
    pub fn apply(&mut self, command: Command) -> bool {
        match command {
            Command::Quit
            | Command::Dismiss
            | Command::CopyImage
            | Command::CopyPath
            | Command::CopyColor
            | Command::OpenContainingFolder
            | Command::OpenSettings
            | Command::WorkspaceSimple
            | Command::WorkspaceBrowse
            | Command::WorkspaceWall
            | Command::ToggleSourceTree
            | Command::ToggleMagnifier
            | Command::ToggleMinimap
            | Command::ToggleCompare
            | Command::CycleCompareB => return false,
            Command::ToggleCompareDiff => {
                return self.toggle_compare_diff();
            }
            Command::CycleCompareMode => {
                if self.compare.is_none() {
                    return false;
                }
                self.cycle_compare_mode();
                return true;
            }
            Command::CompareSplitLeft => {
                if self.compare.is_none() || self.compare_config.mode != CompareMode::Split {
                    return false;
                }
                self.nudge_compare_split(-SPLIT_KEY_STEP);
                return true;
            }
            Command::CompareSplitRight => {
                if self.compare.is_none() || self.compare_config.mode != CompareMode::Split {
                    return false;
                }
                self.nudge_compare_split(SPLIT_KEY_STEP);
                return true;
            }
            Command::ToggleSidebar => {
                self.toggle_sidebar();
                return true;
            }
            Command::ToggleStrip => {
                self.toggle_strip();
                return true;
            }
            Command::CycleStripPosition => {
                self.cycle_strip_position();
                return true;
            }
            Command::CycleScrollMode => {
                self.cycle_scroll_mode();
                return true;
            }
            Command::ToggleFullscreen => {
                self.toggle_immersive();
                return true;
            }
            Command::CycleScanScope => {
                self.cycle_scan_scope();
                return true;
            }
            Command::ToggleGrouping => {
                self.toggle_grouping();
                return true;
            }
            Command::PrevThumbnail => return self.step_thumbnail(-1),
            Command::NextThumbnail => return self.step_thumbnail(1),
            Command::ToggleGrayscale => {
                if self.info.is_none() {
                    return false;
                }
                return self.toggle_grayscale();
            }
            Command::CycleChannel => return self.cycle_channel(),
            Command::CycleMosaicLevel => {
                self.mosaic_level = self.mosaic_level.next();
                return true;
            }
            Command::BrightnessDown => {
                if self.info.is_none() {
                    return false;
                }
                return self.nudge_brightness(-10);
            }
            Command::BrightnessUp => {
                if self.info.is_none() {
                    return false;
                }
                return self.nudge_brightness(10);
            }
            Command::ContrastDown => {
                if self.info.is_none() {
                    return false;
                }
                return self.nudge_contrast(-10);
            }
            Command::ContrastUp => {
                if self.info.is_none() {
                    return false;
                }
                return self.nudge_contrast(10);
            }
            Command::UndoEdit => return self.undo_edit(),
            Command::RedoEdit => return self.redo_edit(),
            Command::ClearEdits => return self.clear_edits(),
            Command::EditCrop
            | Command::EditMosaic
            | Command::EditRedact
            | Command::EditRedactWhite
            | Command::ExportEdited => return false,
            Command::PanLeft => return self.pan_by(ARROW_PAN_STEP, 0.0),
            Command::PanRight => return self.pan_by(-ARROW_PAN_STEP, 0.0),
            Command::PanUp => return self.pan_by(0.0, ARROW_PAN_STEP),
            Command::PanDown => return self.pan_by(0.0, -ARROW_PAN_STEP),
            _ => {}
        }
        let Some(info) = &self.info else {
            return false;
        };
        let (image_w, image_h) = (info.width, info.height);
        let (fb_w, fb_h) = self.view_dims();
        let before = self.viewport;
        match command {
            Command::Fit => {
                self.previous_viewport = Some(before);
                self.viewport.fit_bounded(
                    image_w,
                    image_h,
                    fb_w,
                    fb_h,
                    self.scale_factor,
                    (self.zoom_min, self.zoom_max),
                );
            }
            Command::ActualSize => {
                self.previous_viewport = Some(before);
                self.viewport.actual_size_snapped();
                self.viewport.zoom = self.viewport.zoom.clamp(self.zoom_min, self.zoom_max);
            }
            Command::ZoomIn => {
                self.previous_viewport = Some(before);
                self.viewport.zoom_at(
                    self.zoom_step,
                    None,
                    (0.0, 0.0),
                    self.zoom_min,
                    self.zoom_max,
                );
            }
            Command::ZoomOut => {
                self.previous_viewport = Some(before);
                self.viewport.zoom_at(
                    1.0 / self.zoom_step,
                    None,
                    (0.0, 0.0),
                    self.zoom_min,
                    self.zoom_max,
                );
            }
            Command::PreviousZoom => return self.restore_previous_zoom(),
            Command::RotateCw => self.viewport.rotate_cw(),
            Command::PrevThumbnail
            | Command::NextThumbnail
            | Command::PanLeft
            | Command::PanRight
            | Command::PanUp
            | Command::PanDown
            | Command::ToggleSidebar
            | Command::ToggleStrip
            | Command::CycleStripPosition
            | Command::CycleScrollMode
            | Command::ToggleFullscreen
            | Command::CycleScanScope
            | Command::ToggleGrouping
            | Command::EditCrop
            | Command::EditMosaic
            | Command::EditRedact
            | Command::EditRedactWhite
            | Command::ToggleEditMode
            | Command::EditRotateCw
            | Command::EditRotateCcw
            | Command::EditFlipH
            | Command::EditFlipV
            | Command::CycleMosaicLevel
            | Command::ToggleGrayscale
            | Command::BrightnessDown
            | Command::BrightnessUp
            | Command::ContrastDown
            | Command::ContrastUp
            | Command::UndoEdit
            | Command::RedoEdit
            | Command::ClearEdits
            | Command::ExportEdited
            | Command::OpenSettings
            | Command::WorkspaceSimple
            | Command::WorkspaceBrowse
            | Command::WorkspaceWall
            | Command::ToggleSourceTree
            | Command::ToggleMagnifier
            | Command::ToggleMinimap
            | Command::CycleChannel
            | Command::ToggleCompare
            | Command::CycleCompareB
            | Command::ToggleCompareDiff
            | Command::CycleCompareMode
            | Command::CompareSplitLeft
            | Command::CompareSplitRight
            | Command::CopyImage
            | Command::CopyPath
            | Command::CopyColor
            | Command::OpenContainingFolder
            | Command::Dismiss
            | Command::ToggleSlideshow
            | Command::Quit => unreachable!("handled above"),
        }
        let (clamp_w, clamp_h) = self.view_dims();
        self.viewport
            .clamp_center(image_w, image_h, clamp_w, clamp_h, self.scale_factor);
        let changed = self.viewport != before;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Neighbour-ring tiles to decode off the UI thread, plus the epoch and tile source
    /// needed to backfill them safely (M1-30). Returns `None` when no prepared image is
    /// open or background prefetch is disabled.
    pub fn prefetch_tile_plan(&self) -> Option<crate::tile_prefetch::TilePrefetchRequest> {
        let image = self.image.as_ref()?;
        if !image.background_prefetch() {
            return None;
        }
        let (fb_w, fb_h) = (self.framebuffer.width(), self.framebuffer.height());
        let plan = image.prefetch_plan(
            &self.primary_render_viewport(),
            fb_w,
            fb_h,
            self.scale_factor,
        );
        if plan.is_empty() {
            return None;
        }
        Some(crate::tile_prefetch::TilePrefetchRequest {
            epoch: self.prefetch_epoch,
            plan,
            dir: image.tiles_dir().to_path_buf(),
            grid: image.grid(),
        })
    }

    /// Backfills a tile decoded on the background executor into the bounded tile cache.
    /// Stale epochs and out-of-ring results are dropped by the core renderer.
    pub fn backfill_prefetched_tile(
        &mut self,
        epoch: u64,
        tx: u32,
        ty: u32,
        tile: TileData,
    ) -> bool {
        if epoch != self.prefetch_epoch {
            return false;
        }
        self.image
            .as_mut()
            .is_some_and(|image| image.backfill_prefetched_tile(tx, ty, tile))
    }

    /// Paints the core framebuffer through the dirty-rect renderer and returns the region
    /// that must be uploaded. An idle frame returns `None`: nothing is drawn and nothing is
    /// uploaded. With no image open the canvas stays cleared and the shell keeps showing
    /// its empty-state placeholder, so nothing is uploaded either.
    ///
    /// When non-destructive edits or a pending crop selection are active the framebuffer
    /// is repainted in full and the preview layer is applied on top (adjust LUT, mosaic
    /// blocks, crop dim overlay), so the preview never compounds edits frame after frame.
    pub fn render_frame(&mut self) -> Option<PixelRect> {
        let (_, has_geometry) = self.enabled_edit_frame();
        let repaint_all = self.edits_active() || self.pending_crop_overlay.is_some();
        let primary_viewport = self.preview_viewport();
        if let Some(image) = &mut self.image {
            if repaint_all {
                self.framebuffer.mark_all_dirty();
            }
            let report =
                image.render_dirty(&mut self.framebuffer, &primary_viewport, self.scale_factor);
            self.render_errors = report.tile_errors;
        } else {
            self.render_errors.clear();
            self.framebuffer.clear(peekaboo_core::BACKGROUND_RGB);
        }
        if has_geometry {
            let (frame, _) = self.enabled_edit_frame();
            if frame.mirror_in_rotation_frame()
                && let Some(info) = &self.info
            {
                let vertical = primary_viewport.rotation.turns_cw() % 2 == 1;
                let (fb_w, fb_h) = (self.framebuffer.width(), self.framebuffer.height());
                mirror_framebuffer_image(
                    self.framebuffer.rgba_mut(),
                    (fb_w, fb_h),
                    &primary_viewport,
                    self.scale_factor,
                    (info.width, info.height),
                    vertical,
                );
            }
        }
        self.apply_preview_edits();

        // VIEW-03: render B into its own canvas-sized framebuffer with a synchronized
        // viewport, then compose the visible comparison (split slider or side-by-side)
        // in place over A's framebuffer. Only the union of both dirty rectangles is
        // recomposed; no full source frame is ever allocated.
        if let Some(compare) = self.compare.as_mut() {
            let (fb_w, fb_h) = (self.framebuffer.width(), self.framebuffer.height());
            let a_dirty = self.framebuffer.dirty_rect();
            let config = self.compare_config;
            let canonical = self.viewport;
            let scale = self.scale_factor;
            let b_ready = compare.has_prepared();
            let b_dirty = if b_ready {
                compare.render(&canonical, &config, fb_w, fb_h, scale)
            } else {
                compare.clear_dirty();
                None
            };
            if b_ready {
                let dirty = match (a_dirty, b_dirty) {
                    (Some(a), Some(b)) => Some(a.union(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                if let Some(dirty) = dirty {
                    let gap = side_by_side_gap(scale);
                    let highlight = config.diff.then_some((
                        DIFF_HIGHLIGHT_ACCENT,
                        peekaboo_core::compare_view::DIFF_HIGHLIGHT_STRENGTH,
                    ));
                    let stats = peekaboo_core::compare_view::compose_in_place(
                        self.framebuffer.rgba_mut(),
                        compare.framebuffer().rgba(),
                        fb_w,
                        fb_h,
                        config.mode,
                        config.split,
                        gap,
                        peekaboo_core::BACKGROUND_RGB,
                        highlight,
                        dirty,
                    );
                    if let Some(rect) = stats.recomposed {
                        self.framebuffer.mark_dirty(rect);
                    }
                    compare.clear_dirty();
                }
            }
        }

        // VIEW-02: isolate the active channel in place over the freshly rendered pixels.
        // Only the dirty rectangle is touched; switching channels marks the whole
        // framebuffer dirty first, so every pixel is re-isolated from tile output.
        if self.channel.is_isolated()
            && self.image.is_some()
            && let Some(rect) = self.framebuffer.dirty_rect()
        {
            let width = self.framebuffer.width() as usize;
            isolate_rect_in_place(self.framebuffer.rgba_mut(), width, rect, self.channel);
        }
        self.dirty = false;
        if self.image.is_some() {
            self.framebuffer.take_dirty_rect()
        } else {
            self.framebuffer.clear_dirty();
            None
        }
    }

    fn edit_snapshot(&self) -> EditSnapshot {
        (self.edit_adjust, self.edit_ops.clone())
    }

    fn push_edit_history(&mut self) {
        if self.edit_undo.len() >= MAX_EDIT_UNDO_DEPTH {
            self.edit_undo.remove(0);
        }
        self.edit_undo.push(self.edit_snapshot());
        self.edit_redo.clear();
    }

    fn mark_edits_changed(&mut self) {
        self.dirty = true;
        self.framebuffer.mark_all_dirty();
    }

    pub fn edit_adjust(&self) -> Adjust {
        self.edit_adjust
    }

    /// Number of active edits shown in the sidebar (adjust counts as one).
    pub fn edit_op_count(&self) -> usize {
        self.edit_ops.len() + usize::from(self.edit_adjust != DEFAULT_ADJUST)
    }

    pub fn edits_active(&self) -> bool {
        self.edit_adjust != DEFAULT_ADJUST || !self.edit_ops.is_empty()
    }

    /// Ordered workbench entries, including disabled ones.
    pub fn edit_entries(&self) -> &[EditEntry] {
        &self.edit_ops
    }

    /// Validates `ops` against the current image before committing any edit mutation.
    fn validate_combined_ops(&self, ops: &[EditOp]) -> Result<(), String> {
        let Some(info) = self.info.as_ref() else {
            return Err("未打开图片".to_string());
        };
        let mut combined = self.all_edit_ops();
        combined.extend(ops.iter().copied());
        let mut stack = peekaboo_core::EditStack::new();
        for op in combined {
            stack.push(op);
        }
        stack
            .validate(info.width, info.height)
            .map_err(|err| format!("编辑方案无效：{err}"))
    }

    /// Applies one validated batch of edit ops as a single undoable step (PLUG-04).
    ///
    /// Rejects the whole batch if the combined stack would be invalid, leaving
    /// the current canvas and edit history untouched.
    pub fn push_edit_ops(&mut self, ops: Vec<EditOp>) -> Result<(), String> {
        self.validate_combined_ops(&ops)?;
        self.push_edit_history();
        self.edit_ops.extend(ops.into_iter().map(EditEntry::new));
        self.mark_edits_changed();
        Ok(())
    }

    /// Appends a clockwise 90° / 180° / 270° rotation as one undoable op (UXH-05).
    pub fn add_edit_rotate(&mut self, degrees: u16) -> Result<(), String> {
        self.push_edit_ops(vec![EditOp::Rotate { degrees }])
    }

    /// Appends a horizontal or vertical mirror as one undoable op (UXH-05).
    pub fn add_edit_flip(&mut self, axis: peekaboo_core::EditFlipAxis) -> Result<(), String> {
        self.push_edit_ops(vec![EditOp::Flip { axis }])
    }

    /// Toggles an entry's visibility without removing it from the stack.
    pub fn toggle_edit_entry(&mut self, index: usize) -> bool {
        if self.edit_ops.get(index).is_none() {
            return false;
        }
        self.push_edit_history();
        self.edit_ops[index].enabled = !self.edit_ops[index].enabled;
        self.mark_edits_changed();
        true
    }

    /// Moves an entry one step up (`delta < 0`) or down (`delta > 0`) in the stack.
    pub fn move_edit_entry(&mut self, index: usize, delta: isize) -> bool {
        let Some(target) = index.checked_add_signed(delta) else {
            return false;
        };
        if target >= self.edit_ops.len() {
            return false;
        }
        self.push_edit_history();
        let entry = self.edit_ops.remove(index);
        self.edit_ops.insert(target, entry);
        self.mark_edits_changed();
        true
    }

    /// Removes an entry from the stack as one undoable step.
    pub fn remove_edit_entry(&mut self, index: usize) -> bool {
        if index >= self.edit_ops.len() {
            return false;
        }
        self.push_edit_history();
        self.edit_ops.remove(index);
        self.mark_edits_changed();
        true
    }

    /// Full ordered op list for export: a single Adjust op (when non-neutral) followed by
    /// the enabled workbench entries in order.
    pub fn all_edit_ops(&self) -> Vec<EditOp> {
        let mut ops = Vec::with_capacity(self.edit_ops.len() + 1);
        if self.edit_adjust != DEFAULT_ADJUST {
            ops.push(EditOp::Adjust {
                brightness: self.edit_adjust.brightness,
                contrast: self.edit_adjust.contrast,
                grayscale: self.edit_adjust.grayscale,
            });
        }
        ops.extend(
            self.edit_ops
                .iter()
                .filter(|entry| entry.enabled)
                .map(|entry| entry.op),
        );
        ops
    }

    pub fn can_undo_edit(&self) -> bool {
        !self.edit_undo.is_empty()
    }

    pub fn can_redo_edit(&self) -> bool {
        !self.edit_redo.is_empty()
    }

    pub fn undo_edit(&mut self) -> bool {
        let Some(previous) = self.edit_undo.pop() else {
            return false;
        };
        self.edit_redo.push(self.edit_snapshot());
        self.edit_adjust = previous.0;
        self.edit_ops = previous.1;
        self.mark_edits_changed();
        true
    }

    pub fn redo_edit(&mut self) -> bool {
        let Some(next) = self.edit_redo.pop() else {
            return false;
        };
        self.edit_undo.push(self.edit_snapshot());
        self.edit_adjust = next.0;
        self.edit_ops = next.1;
        self.mark_edits_changed();
        true
    }

    pub fn clear_edits(&mut self) -> bool {
        if !self.edits_active() {
            return false;
        }
        self.push_edit_history();
        self.edit_adjust = DEFAULT_ADJUST;
        self.edit_ops.clear();
        self.mark_edits_changed();
        true
    }

    /// Switches the live edit stack to `next`'s saved session (or a fresh empty stack).
    ///
    /// Idempotent for the same path, so `request_open` followed by `show_preview` /
    /// `install_prepared` never clobbers edits the user made while tiles loaded.
    pub fn begin_edit_session(&mut self, next: Option<&Path>) {
        if self.edit_session_path.as_deref() == next {
            return;
        }
        if let Some(prev) = self.edit_session_path.take() {
            if self.edits_active() || !self.edit_undo.is_empty() || !self.edit_redo.is_empty() {
                self.saved_edits.insert(
                    prev.clone(),
                    SavedEdits {
                        adjust: self.edit_adjust,
                        ops: std::mem::take(&mut self.edit_ops),
                        undo: std::mem::take(&mut self.edit_undo),
                        redo: std::mem::take(&mut self.edit_redo),
                    },
                );
                self.saved_edits_lru.retain(|path| path != &prev);
                self.saved_edits_lru.push_back(prev);
            } else {
                self.saved_edits.remove(&prev);
                self.saved_edits_lru.retain(|path| path != &prev);
            }
            while self.saved_edits.len() > MAX_EDIT_SESSIONS {
                let Some(oldest) = self.saved_edits_lru.pop_front() else {
                    break;
                };
                self.saved_edits.remove(&oldest);
            }
        }
        self.edit_session_path = next.map(Path::to_path_buf);
        self.pending_crop_overlay = None;
        let restored = next.and_then(|path| {
            self.saved_edits.get(path).map(|saved| {
                (
                    saved.adjust,
                    saved.ops.clone(),
                    saved.undo.clone(),
                    saved.redo.clone(),
                )
            })
        });
        if let Some((adjust, ops, undo, redo)) = restored {
            self.edit_adjust = adjust;
            self.edit_ops = ops;
            self.edit_undo = undo;
            self.edit_redo = redo;
            if let Some(path) = next {
                self.saved_edits_lru.retain(|entry| entry != path);
                self.saved_edits_lru.push_back(path.to_path_buf());
            }
        } else {
            self.reset_edits();
        }
        self.mark_edits_changed();
    }

    /// Drops the current image's live edit stack and history (does not switch session).
    pub fn reset_edits(&mut self) {
        self.edit_adjust = DEFAULT_ADJUST;
        self.edit_ops.clear();
        self.edit_undo.clear();
        self.edit_redo.clear();
        self.pending_crop_overlay = None;
    }

    /// Updates the interactive crop outline (in source-image pixels) shown on the canvas.
    pub fn set_pending_crop_overlay(&mut self, rect: Option<EditRect>) {
        self.pending_crop_overlay = rect;
        self.dirty = true;
        self.framebuffer.mark_all_dirty();
    }

    /// Shared view selection (VIEW-05): readable by agents over the control
    /// channel and outlined on the canvas whenever set (by a human drag or an
    /// agent `set_selection`). Returns `true` when the selection changed.
    pub fn view_selection(&self) -> Option<ImageRect> {
        self.view_selection
    }

    /// Display path of the currently selected source file, used as the `path`
    /// field of the shared view state (VIEW-05).
    pub fn selected_path_display(&self) -> Option<String> {
        self.selected_path
            .as_ref()
            .map(|path| path.display().to_string())
    }

    pub fn set_view_selection(&mut self, rect: Option<ImageRect>) -> bool {
        if self.view_selection == rect {
            return false;
        }
        self.view_selection = rect;
        self.dirty = true;
        self.framebuffer.mark_all_dirty();
        true
    }

    /// After committing a crop, centres and fits the view on the cropped area so the
    /// user immediately sees the result while the full original stays exportable.
    pub fn focus_crop_region(&mut self, rect: EditRect) {
        let (fb_w, fb_h) = (self.framebuffer.width(), self.framebuffer.height());
        if fb_w < 16 || fb_h < 16 {
            return;
        }
        let canvas_w = fb_w as f32 / self.scale_factor.max(0.01) * 0.85;
        let canvas_h = fb_h as f32 / self.scale_factor.max(0.01) * 0.85;
        let fit_x = canvas_w / rect.width.max(1) as f32;
        let fit_y = canvas_h / rect.height.max(1) as f32;
        self.viewport.zoom = fit_x.min(fit_y).clamp(0.02, 8.0);
        self.viewport.center_x = rect.x as f32 + rect.width as f32 * 0.5;
        self.viewport.center_y = rect.y as f32 + rect.height as f32 * 0.5;
        if let Some(info) = &self.info {
            self.viewport.clamp_center(
                info.width,
                info.height,
                self.framebuffer.width(),
                self.framebuffer.height(),
                self.scale_factor,
            );
        }
        self.dirty = true;
        self.framebuffer.mark_all_dirty();
    }

    pub fn nudge_brightness(&mut self, delta: i16) -> bool {
        let value = (self.edit_adjust.brightness + delta).clamp(-100, 100);
        if value == self.edit_adjust.brightness {
            return false;
        }
        self.push_edit_history();
        self.edit_adjust.brightness = value;
        self.mark_edits_changed();
        true
    }

    pub fn nudge_contrast(&mut self, delta: i16) -> bool {
        let value = (self.edit_adjust.contrast + delta).clamp(-100, 100);
        if value == self.edit_adjust.contrast {
            return false;
        }
        self.push_edit_history();
        self.edit_adjust.contrast = value;
        self.mark_edits_changed();
        true
    }

    pub fn toggle_grayscale(&mut self) -> bool {
        self.push_edit_history();
        self.edit_adjust.grayscale = !self.edit_adjust.grayscale;
        self.mark_edits_changed();
        true
    }

    pub fn add_crop(&mut self, rect: EditRect) -> Result<(), String> {
        let info = self.info.as_ref().ok_or_else(|| "未打开图片".to_string())?;
        let rect = clamp_edit_rect(rect, info.width, info.height)
            .ok_or_else(|| "裁剪区域无效".to_string())?;
        self.push_edit_history();
        self.edit_ops.push(EditEntry::new(EditOp::Crop {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }));
        self.mark_edits_changed();
        Ok(())
    }

    pub fn add_mosaic(&mut self, rect: EditRect, block: u32) -> Result<(), String> {
        if block < peekaboo_core::MIN_MOSAIC_BLOCK {
            return Err("马赛克块太小".into());
        }
        let info = self.info.as_ref().ok_or_else(|| "未打开图片".to_string())?;
        let rect = clamp_edit_rect(rect, info.width, info.height)
            .ok_or_else(|| "马赛克区域无效".to_string())?;
        self.push_edit_history();
        self.edit_ops.push(EditEntry::new(EditOp::Mosaic {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            block,
        }));
        self.mark_edits_changed();
        Ok(())
    }

    pub fn mosaic_level(&self) -> MosaicLevel {
        self.mosaic_level
    }

    pub fn mosaic_block_for(&self, rect: EditRect) -> u32 {
        self.mosaic_level.block_for(rect.width.min(rect.height))
    }

    /// Appends an opaque solid redaction (black or white bar) in source-image pixels.
    pub fn add_redact(&mut self, rect: EditRect, color: RedactColor) -> Result<(), String> {
        let info = self.info.as_ref().ok_or_else(|| "未打开图片".to_string())?;
        let rect = clamp_edit_rect(rect, info.width, info.height)
            .ok_or_else(|| "遮挡区域无效".to_string())?;
        self.push_edit_history();
        self.edit_ops.push(EditEntry::new(EditOp::Redact {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            color,
        }));
        self.mark_edits_changed();
        Ok(())
    }

    /// Last (winning) crop rect in source-image pixels, clamped to the image.
    pub fn last_crop(&self) -> Option<EditRect> {
        let info = self.info.as_ref()?;
        self.edit_ops
            .iter()
            .rev()
            .filter(|entry| entry.enabled)
            .find_map(|entry| match entry.op {
                EditOp::Crop {
                    x,
                    y,
                    width,
                    height,
                } => clamp_edit_rect(
                    EditRect {
                        x,
                        y,
                        width,
                        height,
                    },
                    info.width,
                    info.height,
                ),
                _ => None,
            })
    }

    /// Inputs for exporting an edited copy: `(tiles_dir, grid, ops, source_path)`.
    pub fn export_edit_job(&self) -> Result<(PathBuf, TileGrid, Vec<EditOp>, PathBuf), String> {
        let info = self.info.as_ref().ok_or_else(|| "未打开图片".to_string())?;
        let image = self
            .image
            .as_ref()
            .ok_or_else(|| "没有可导出的图片".to_string())?;
        if image.is_preview_only() {
            return Err("高清瓦片还在准备中，请稍后再导出".into());
        }
        if !self.edits_active() {
            return Err("还没有编辑内容".into());
        }
        Ok((
            image.tiles_dir().to_path_buf(),
            image.grid(),
            self.all_edit_ops(),
            PathBuf::from(&info.path),
        ))
    }

    /// Geometric frame produced by all enabled edit ops, and whether any geometric op
    /// is present (used to decide whether live preview needs a mirrored framebuffer).
    fn enabled_edit_frame(&self) -> (peekaboo_core::EditFrame, bool) {
        let (w, h) = self
            .info
            .as_ref()
            .map(|info| (info.width, info.height))
            .unwrap_or((1, 1));
        let mut frame = peekaboo_core::EditFrame::new(w, h);
        let mut has_geometry = false;
        for entry in &self.edit_ops {
            if entry.enabled && frame.push(entry.op) {
                has_geometry = true;
            }
        }
        (frame, has_geometry)
    }

    /// Viewport used for live preview: the user's viewport plus the clockwise turns
    /// from enabled geometric edit ops.
    fn preview_viewport(&self) -> Viewport {
        let mut viewport = self.primary_render_viewport();
        let (frame, _) = self.enabled_edit_frame();
        for _ in 0..frame.turns_cw() {
            viewport.rotate_cw();
        }
        viewport
    }

    /// Applies the edit stack to the framebuffer for live preview.
    fn apply_preview_edits(&mut self) {
        if !self.edits_active() && self.pending_crop_overlay.is_none() {
            return;
        }
        let (fb_w, fb_h) = (self.framebuffer.width(), self.framebuffer.height());
        if fb_w == 0 || fb_h == 0 {
            return;
        }
        let Some(info) = &self.info else {
            return;
        };
        let (image_w, image_h) = (info.width, info.height);
        let adjust = self.edit_adjust;
        let entries = self.edit_ops.clone();
        let viewport = self.preview_viewport();
        let scale_factor = self.scale_factor;
        let crop = self.pending_crop_overlay;
        let rgba = self.framebuffer.rgba_mut();
        if adjust.brightness != 0 || adjust.contrast != 0 || adjust.grayscale {
            AdjustLut::from_adjust(&adjust).apply(rgba);
        }
        let mut frame = peekaboo_core::EditFrame::new(image_w, image_h);
        for entry in &entries {
            if !entry.enabled {
                continue;
            }
            let is_geometry = frame.push(entry.op);
            if is_geometry {
                continue;
            }
            match entry.op {
                EditOp::Mosaic {
                    x,
                    y,
                    width,
                    height,
                    block,
                } => {
                    let rect = frame.map_rect(EditRect {
                        x,
                        y,
                        width,
                        height,
                    });
                    apply_mosaic_preview(
                        rgba,
                        (fb_w, fb_h),
                        frame.dims(),
                        &viewport,
                        scale_factor,
                        rect,
                        block,
                    );
                }
                EditOp::Redact {
                    x,
                    y,
                    width,
                    height,
                    color,
                } => {
                    let fill = color.rgba();
                    let rect = frame.map_rect(EditRect {
                        x,
                        y,
                        width,
                        height,
                    });
                    if let Some((x0, y0, x1, y1)) =
                        source_rect_to_fb(&viewport, fb_w, fb_h, scale_factor, rect)
                    {
                        let stride = fb_w as usize * 4;
                        for fy in y0..y1 {
                            let row = fy as usize * stride;
                            for fx in x0..x1 {
                                let i = row + fx as usize * 4;
                                rgba[i..i + 4].copy_from_slice(&fill);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(crop) = crop {
            apply_crop_overlay(rgba, fb_w, fb_h, &viewport, scale_factor, crop);
        }
    }

    pub fn zoom_percent(&self) -> i32 {
        (self.viewport.zoom * 100.0).round() as i32
    }

    /// Configured zoom range in percent.
    pub fn zoom_bounds_pct(&self) -> (u32, u32) {
        (
            (self.zoom_min * 100.0).round() as u32,
            (self.zoom_max * 100.0).round() as u32,
        )
    }

    /// Updates the zoom range, clamping the current zoom and centring the view.
    /// Returns `false` for invalid or unchanged bounds.
    pub fn set_zoom_bounds(&mut self, min_pct: u32, max_pct: u32) -> bool {
        let Some((min, max)) = valid_zoom_bounds(min_pct, max_pct) else {
            return false;
        };
        if (min, max) == (self.zoom_min, self.zoom_max) {
            return false;
        }
        self.zoom_min = min;
        self.zoom_max = max;
        self.viewport.zoom = self.viewport.zoom.clamp(min, max);
        if let Some(info) = &self.info {
            self.viewport.clamp_center(
                info.width,
                info.height,
                self.framebuffer.width(),
                self.framebuffer.height(),
                self.scale_factor,
            );
        }
        self.dirty = true;
        true
    }

    pub fn framebuffer_mb(&self) -> f64 {
        self.framebuffer.rgba().len() as f64 / (1024.0 * 1024.0)
    }
}

/// Clamps a source-image rect to the image, returning `None` when it is empty or starts
/// outside the image.
fn clamp_edit_rect(rect: EditRect, image_w: u32, image_h: u32) -> Option<EditRect> {
    if rect.width == 0 || rect.height == 0 || rect.x >= image_w || rect.y >= image_h {
        return None;
    }
    let x1 = rect.x.saturating_add(rect.width).min(image_w);
    let y1 = rect.y.saturating_add(rect.height).min(image_h);
    (x1 > rect.x && y1 > rect.y).then_some(EditRect {
        x: rect.x,
        y: rect.y,
        width: x1 - rect.x,
        height: y1 - rect.y,
    })
}

/// Maps a source-image rect to a clamped framebuffer rect `(x0, y0, x1, y1)` (handles
/// 90-degree rotation and zoom).
fn source_rect_to_fb(
    viewport: &Viewport,
    fb_w: u32,
    fb_h: u32,
    scale_factor: f32,
    rect: EditRect,
) -> Option<(u32, u32, u32, u32)> {
    let (min_x, min_y, max_x, max_y) = viewport.image_rect_to_fb_bounds(
        (rect.x, rect.y, rect.width, rect.height),
        fb_w,
        fb_h,
        scale_factor,
    );
    let x0 = (min_x.floor().clamp(0.0, fb_w as f32)) as u32;
    let y0 = (min_y.floor().clamp(0.0, fb_h as f32)) as u32;
    let x1 = (max_x.ceil().clamp(0.0, fb_w as f32)) as u32;
    let y1 = (max_y.ceil().clamp(0.0, fb_h as f32)) as u32;
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// Mirrors the displayed image region of the framebuffer in place for a geometric
/// flip edit op (UXH-05). Only pixels inside the displayed image bounds are touched;
/// `vertical` selects a top-bottom mirror, otherwise left-right.
fn mirror_framebuffer_image(
    rgba: &mut [u8],
    fb_size: (u32, u32),
    viewport: &Viewport,
    scale_factor: f32,
    image_size: (u32, u32),
    vertical: bool,
) {
    let (fb_w, fb_h) = fb_size;
    let (image_w, image_h) = image_size;
    let (min_x, min_y, max_x, max_y) =
        viewport.image_rect_to_fb_bounds((0, 0, image_w, image_h), fb_w, fb_h, scale_factor);
    let x0 = (min_x.floor().max(0.0) as u32).min(fb_w);
    let y0 = (min_y.floor().max(0.0) as u32).min(fb_h);
    let x1 = (max_x.ceil().max(0.0) as u32).min(fb_w);
    let y1 = (max_y.ceil().max(0.0) as u32).min(fb_h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = fb_w as usize * 4;
    let pixel = |x: u32, y: u32| {
        (y as usize * stride + x as usize * 4)..(y as usize * stride + x as usize * 4 + 4)
    };
    if vertical {
        for row in 0..((y1 - y0) / 2) {
            let top = y0 + row;
            let bottom = y1 - 1 - row;
            for x in x0..x1 {
                let a = pixel(x, top);
                let b = pixel(x, bottom);
                rgba.swap(a.start, b.start);
                rgba.swap(a.start + 1, b.start + 1);
                rgba.swap(a.start + 2, b.start + 2);
                rgba.swap(a.start + 3, b.start + 3);
            }
        }
    } else {
        for y in y0..y1 {
            for col in 0..((x1 - x0) / 2) {
                let left = x0 + col;
                let right = x1 - 1 - col;
                let a = pixel(left, y);
                let b = pixel(right, y);
                rgba.swap(a.start, b.start);
                rgba.swap(a.start + 1, b.start + 1);
                rgba.swap(a.start + 2, b.start + 2);
                rgba.swap(a.start + 3, b.start + 3);
            }
        }
    }
}

/// Pixelates a source rect directly on the framebuffer for live preview.
fn apply_mosaic_preview(
    rgba: &mut [u8],
    fb_size: (u32, u32),
    image_size: (u32, u32),
    viewport: &Viewport,
    scale_factor: f32,
    rect: EditRect,
    block: u32,
) {
    let (fb_w, fb_h) = fb_size;
    let (image_w, image_h) = image_size;
    if block < peekaboo_core::MIN_MOSAIC_BLOCK {
        return;
    }
    let Some(rect) = clamp_edit_rect(rect, image_w, image_h) else {
        return;
    };
    let (vis_l, vis_t, vis_r, vis_b) = viewport.visible_rect(fb_w, fb_h, scale_factor);
    let x0 = (vis_l.floor().max(0.0) as u32).max(rect.x);
    let y0 = (vis_t.floor().max(0.0) as u32).max(rect.y);
    let x1 = (vis_r.ceil().max(0.0) as u32).min(rect.x + rect.width);
    let y1 = (vis_b.ceil().max(0.0) as u32).min(rect.y + rect.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let first_bx = (x0 - rect.x) / block;
    let last_bx = (x1 - 1 - rect.x) / block;
    let first_by = (y0 - rect.y) / block;
    let last_by = (y1 - 1 - rect.y) / block;
    let stride = fb_w as usize * 4;
    for by in first_by..=last_by {
        let sy = rect.y + by * block;
        let sh = block.min(rect.y + rect.height - sy);
        for bx in first_bx..=last_bx {
            let sx = rect.x + bx * block;
            let sw = block.min(rect.x + rect.width - sx);
            let Some((fx0, fy0, fx1, fy1)) = source_rect_to_fb(
                viewport,
                fb_w,
                fb_h,
                scale_factor,
                EditRect {
                    x: sx,
                    y: sy,
                    width: sw,
                    height: sh,
                },
            ) else {
                continue;
            };
            let (mut sr, mut sg, mut sb, mut sa, mut count) = (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
            for fy in fy0..fy1 {
                let row = fy as usize * stride;
                for fx in fx0..fx1 {
                    let i = row + fx as usize * 4;
                    sr += u64::from(rgba[i]);
                    sg += u64::from(rgba[i + 1]);
                    sb += u64::from(rgba[i + 2]);
                    sa += u64::from(rgba[i + 3]);
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let avg = [
                ((sr + count / 2) / count) as u8,
                ((sg + count / 2) / count) as u8,
                ((sb + count / 2) / count) as u8,
                ((sa + count / 2) / count) as u8,
            ];
            for fy in fy0..fy1 {
                let row = fy as usize * stride;
                for fx in fx0..fx1 {
                    let i = row + fx as usize * 4;
                    rgba[i..i + 4].copy_from_slice(&avg);
                }
            }
        }
    }
}

/// Dims everything outside the crop rect and draws a thin light border around it.
fn apply_crop_overlay(
    rgba: &mut [u8],
    fb_w: u32,
    fb_h: u32,
    viewport: &Viewport,
    scale_factor: f32,
    crop: EditRect,
) {
    let Some((x0, y0, x1, y1)) = source_rect_to_fb(viewport, fb_w, fb_h, scale_factor, crop) else {
        return;
    };
    let stride = fb_w as usize * 4;
    for fy in 0..fb_h {
        let row = fy as usize * stride;
        let inside_y = fy >= y0 && fy < y1;
        for fx in 0..fb_w {
            if inside_y && fx >= x0 && fx < x1 {
                continue;
            }
            let i = row + fx as usize * 4;
            for channel in &mut rgba[i..i + 3] {
                *channel = (u32::from(*channel) * 35 / 100) as u8;
            }
        }
    }
    let thickness = 2_u32;
    let set_white = |rgba: &mut [u8], fx: u32, fy: u32| {
        if fx < fb_w && fy < fb_h {
            let i = fy as usize * stride + fx as usize * 4;
            rgba[i..i + 3].copy_from_slice(&[245, 245, 247]);
        }
    };
    for fy in y0.saturating_sub(thickness)..y0.min(fb_h) {
        for fx in x0.saturating_sub(thickness)..(x1 + thickness).min(fb_w) {
            set_white(rgba, fx, fy);
        }
    }
    for fy in y1.min(fb_h)..(y1 + thickness).min(fb_h) {
        for fx in x0.saturating_sub(thickness)..(x1 + thickness).min(fb_w) {
            set_white(rgba, fx, fy);
        }
    }
    for fx in x0.saturating_sub(thickness)..x0.min(fb_w) {
        for fy in y0..y1.min(fb_h) {
            set_white(rgba, fx, fy);
        }
    }
    for fx in x1.min(fb_w)..(x1 + thickness).min(fb_w) {
        for fy in y0..y1.min(fb_h) {
            set_white(rgba, fx, fy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peekaboo_core::{Rotation, TileGrid, histogram_tiles};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-app-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 1024x1024 prepared image: 512 px tiles, 64x48 green overview, solid-colour tiles.
    fn prepared_fixture(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        let manifest = serde_json::json!({
            "image_w": 1024,
            "image_h": 1024,
            "tile_size": 512,
            "overview_w": 64,
            "overview_h": 48,
            "overview_file": "overview.png",
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        image::RgbImage::from_pixel(64, 48, image::Rgb([0, 200, 0]))
            .save(dir.join("overview.png"))
            .unwrap();
        for (tx, ty, color) in [
            (0, 0, [10, 20, 30, 255]),
            (1, 0, [40, 50, 60, 255]),
            (0, 1, [70, 80, 90, 255]),
            (1, 1, [100, 110, 120, 255]),
        ] {
            let mut pixels = Vec::with_capacity(512 * 512 * 4);
            for _ in 0..(512 * 512) {
                pixels.extend_from_slice(&color);
            }
            std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), pixels).unwrap();
        }
        dir
    }

    #[test]
    fn shortcuts_cover_every_command_and_map_keys() {
        for command in [
            Command::Fit,
            Command::ActualSize,
            Command::ZoomIn,
            Command::ZoomOut,
            Command::RotateCw,
            Command::PanLeft,
            Command::PanRight,
            Command::PanUp,
            Command::PanDown,
            Command::PrevThumbnail,
            Command::NextThumbnail,
            Command::ToggleSidebar,
            Command::ToggleStrip,
            Command::CycleStripPosition,
            Command::CycleScrollMode,
            Command::ToggleFullscreen,
            Command::CycleScanScope,
            Command::ToggleGrouping,
            Command::EditCrop,
            Command::EditMosaic,
            Command::EditRedact,
            Command::EditRedactWhite,
            Command::CycleMosaicLevel,
            Command::ToggleGrayscale,
            Command::BrightnessDown,
            Command::BrightnessUp,
            Command::ContrastDown,
            Command::ContrastUp,
            Command::UndoEdit,
            Command::RedoEdit,
            Command::ClearEdits,
            Command::ExportEdited,
            Command::CopyImage,
            Command::CopyPath,
            Command::CopyColor,
            Command::OpenContainingFolder,
            Command::OpenSettings,
            Command::WorkspaceSimple,
            Command::WorkspaceBrowse,
            Command::WorkspaceWall,
            Command::ToggleSourceTree,
            Command::ToggleMagnifier,
            Command::ToggleMinimap,
            Command::CycleChannel,
            Command::ToggleCompare,
            Command::CycleCompareB,
            Command::ToggleCompareDiff,
            Command::CycleCompareMode,
            Command::CompareSplitLeft,
            Command::CompareSplitRight,
            Command::Dismiss,
        ] {
            assert!(
                shortcuts()
                    .iter()
                    .any(|shortcut| shortcut.command == command),
                "{command:?} has no discoverable shortcut"
            );
        }
        // Quit is intentionally not a single key: it lives in the app menu (⌘Q / Ctrl+Q).
        assert!(!shortcuts().iter().any(|s| s.command == Command::Quit));
        assert_eq!(Command::from_key("space"), Some(Command::Fit));
        assert_eq!(Command::from_key("1"), Some(Command::ActualSize));
        assert_eq!(Command::from_key("="), Some(Command::ZoomIn));
        assert_eq!(Command::from_key("+"), Some(Command::ZoomIn));
        assert_eq!(Command::from_key("-"), Some(Command::ZoomOut));
        assert_eq!(Command::from_key("r"), Some(Command::RotateCw));
        assert_eq!(Command::from_key("left"), Some(Command::PanLeft));
        assert_eq!(Command::from_key("right"), Some(Command::PanRight));
        assert_eq!(Command::from_key("up"), Some(Command::PanUp));
        assert_eq!(Command::from_key("down"), Some(Command::PanDown));
        assert_eq!(Command::from_key("["), Some(Command::PrevThumbnail));
        assert_eq!(Command::from_key("]"), Some(Command::NextThumbnail));
        assert_eq!(Command::from_key("tab"), Some(Command::ToggleSidebar));
        assert_eq!(Command::from_key("l"), Some(Command::ToggleMagnifier));
        assert_eq!(Command::from_key("o"), Some(Command::ToggleMinimap));
        assert_eq!(Command::from_key("v"), Some(Command::CycleChannel));
        assert_eq!(Command::from_key("a"), Some(Command::ToggleCompare));
        assert_eq!(Command::from_key("A"), Some(Command::CycleCompareB));
        assert_eq!(Command::from_key("d"), Some(Command::ToggleCompareDiff));
        assert_eq!(Command::from_key("D"), Some(Command::CycleCompareMode));
        assert_eq!(Command::from_key(","), Some(Command::OpenSettings));
        assert_eq!(Command::from_key("C"), Some(Command::CopyImage));
        assert_eq!(Command::from_key("P"), Some(Command::CopyPath));
        assert_eq!(Command::from_key("V"), Some(Command::CopyColor));
        assert_eq!(Command::from_key("R"), Some(Command::OpenContainingFolder));
        assert_eq!(Command::from_key("escape"), Some(Command::Dismiss));
        assert_eq!(Command::from_key("q"), None);
    }

    #[test]
    fn bare_key_guard_blocks_platform_ctrl_and_alt_combos() {
        // Plain keys and Shift-uppercase keys still work.
        assert_eq!(
            Command::from_bare_key("s", Some("s"), false, false, false),
            Some(Command::ToggleStrip)
        );
        assert_eq!(
            Command::from_bare_key("F", Some("F"), false, false, false),
            Some(Command::ToggleFullscreen)
        );
        assert_eq!(
            Command::from_bare_key("=", Some("+"), false, false, false),
            Some(Command::ZoomIn)
        );
        // Unbound ⌘/Ctrl combinations must not fall through to bare-key actions.
        for (key, ch) in [
            ("s", "s"),
            ("p", "p"),
            ("w", "w"),
            ("f", "f"),
            ("g", "g"),
            ("t", "t"),
            ("c", "c"),
            ("e", "e"),
            ("x", "x"),
        ] {
            assert_eq!(
                Command::from_bare_key(key, Some(ch), true, false, false),
                None,
                "platform+{key} must not trigger a bare command"
            );
            assert_eq!(
                Command::from_bare_key(key, Some(ch), false, true, false),
                None,
                "ctrl+{key} must not trigger a bare command"
            );
            assert_eq!(
                Command::from_bare_key(key, Some(ch), false, false, true),
                None,
                "alt+{key} must not trigger a bare command"
            );
        }
        assert_eq!(
            Command::from_bare_key("escape", None, true, false, false),
            None
        );
    }

    #[test]
    fn platform_key_labels_translate_glyphs_off_macos() {
        assert_eq!(platform_key_label_for("⌥1", true), "⌥1");
        assert_eq!(platform_key_label_for("⇧Z", true), "⇧Z");
        assert_eq!(platform_key_label_for("⌥1", false), "Alt+1");
        assert_eq!(platform_key_label_for("⇧B", false), "Shift+B");
        assert_eq!(platform_key_label_for("⇧⌘Z", false), "Ctrl+Shift+Z");
        assert_eq!(platform_key_label_for("Esc", false), "Esc");
        assert_eq!(platform_key_label_for(",", false), ",");
    }

    #[test]
    fn sidebar_starts_hidden_and_toggles_visible_and_back() {
        let mut state = ShellState::new(Profile::Default);
        assert!(!state.sidebar_visible(), "clean canvas by default");
        assert!(state.apply(Command::ToggleSidebar));
        assert!(state.sidebar_visible());
        assert!(state.apply(Command::ToggleSidebar));
        assert!(!state.sidebar_visible());
    }

    #[test]
    fn view_settings_cycle_and_toggle() {
        let mut state = ShellState::new(Profile::Default);
        assert!(state.strip_visible());
        assert_eq!(state.strip_position(), StripPosition::Bottom);
        assert_eq!(state.scroll_mode(), ScrollMode::Smart);
        assert!(!state.immersive());

        assert!(state.apply(Command::ToggleStrip));
        assert!(!state.strip_visible());
        assert!(state.apply(Command::ToggleStrip));
        assert!(state.strip_visible());

        assert!(state.apply(Command::CycleStripPosition));
        assert_eq!(state.strip_position(), StripPosition::Left);
        assert!(state.strip_position().is_vertical());
        assert!(state.apply(Command::CycleStripPosition));
        assert_eq!(state.strip_position(), StripPosition::Right);
        assert!(state.apply(Command::CycleStripPosition));
        assert_eq!(state.strip_position(), StripPosition::Bottom);

        assert!(state.apply(Command::CycleScrollMode));
        assert_eq!(state.scroll_mode(), ScrollMode::Zoom);
        assert!(state.apply(Command::CycleScrollMode));
        assert_eq!(state.scroll_mode(), ScrollMode::Navigate);
        assert!(state.apply(Command::CycleScrollMode));
        assert_eq!(state.scroll_mode(), ScrollMode::Smart);

        assert!(state.apply(Command::ToggleFullscreen));
        assert!(state.immersive());
        assert!(state.apply(Command::ToggleFullscreen));
        assert!(!state.immersive());

        assert_eq!(state.scan_scope(), ScanScope::Folder);
        assert_eq!(state.grouping(), Grouping::ByFolder);
        assert!(state.apply(Command::CycleScanScope));
        assert_eq!(state.scan_scope(), ScanScope::Recursive);
        assert!(state.apply(Command::CycleScanScope));
        assert_eq!(state.scan_scope(), ScanScope::Library);
        assert!(state.apply(Command::CycleScanScope));
        assert_eq!(state.scan_scope(), ScanScope::Folder);
        assert!(state.apply(Command::ToggleGrouping));
        assert_eq!(state.grouping(), Grouping::Flat);
        assert!(state.apply(Command::ToggleGrouping));
        assert_eq!(state.grouping(), Grouping::ByFolder);
    }

    #[test]
    fn load_prepared_and_install_loaded_prepared_defer_exif_to_background() {
        let dir = prepared_fixture("async-load-prepared");
        let quota = 48 * 1024 * 1024;
        // Background half returns Send data without touching ShellState; EXIF deferred.
        let (prepared, info, source_file) = load_prepared(&dir, quota).unwrap();
        assert!(source_file.is_none());
        let mut state = ShellState::new(Profile::Default);
        // The window/canvas already exists before the background load finishes (M1-23).
        state.set_canvas(640, 480, 1.0);
        assert!(!state.has_image());
        state.install_loaded_prepared(prepared, info, source_file.as_deref());
        assert!(state.has_image());
        assert!(state.needs_render());
        let dirty = state
            .render_frame()
            .expect("installing tiles after window creation yields a dirty frame");
        assert!(dirty.width() > 0 && dirty.height() > 0);
        assert!(!state.needs_render());
        assert!(state.exif().is_none());
        assert_eq!(state.info.as_ref().unwrap().width, 1024);
        assert!(load_prepared(Path::new("/nonexistent/prepared-dir"), quota).is_err());
    }

    #[test]
    fn scroll_navigation_step_accumulates_and_steps_once_per_threshold() {
        let mut accum = 0.0;
        assert_eq!(scroll_navigation_step(0.0, 30.0, true, &mut accum), 0);
        assert_eq!(scroll_navigation_step(0.0, 30.0, true, &mut accum), 0);
        assert_eq!(scroll_navigation_step(0.0, 30.0, true, &mut accum), 1);
        assert_eq!(scroll_navigation_step(0.0, -30.0, true, &mut accum), 0);
        assert_eq!(scroll_navigation_step(0.0, -30.0, true, &mut accum), 0);
        assert_eq!(scroll_navigation_step(0.0, -30.0, true, &mut accum), -1);

        // Discrete wheel lines and horizontal swipes also navigate.
        let mut accum = 0.0;
        assert_eq!(scroll_navigation_step(2.0, 0.0, false, &mut accum), 1);
        let mut accum = 0.0;
        assert_eq!(scroll_navigation_step(0.0, -2.0, false, &mut accum), -1);
    }

    #[test]
    fn zoom_bounds_clamp_all_zoom_operations_and_reject_invalid_ranges() {
        assert!(valid_zoom_bounds(2, 800).is_some());
        assert!(valid_zoom_bounds(2, 3200).is_some());
        assert_eq!(valid_zoom_bounds(0, 800), None);
        assert_eq!(valid_zoom_bounds(800, 800), None);
        assert_eq!(valid_zoom_bounds(200, 100), None);
        assert_eq!(valid_zoom_bounds(2, 6401), None);
        assert_eq!(valid_zoom_bounds(101, 800), None);
        assert_eq!(valid_zoom_bounds(2, 99), None);

        let dir = prepared_fixture("zoom-bounds");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        state.set_canvas(400, 300, 1.0);
        state.render_frame();
        assert_eq!(state.zoom_bounds_pct(), (2, 800));
        assert!(state.set_zoom_bounds(5, 3200));
        assert_eq!(state.zoom_bounds_pct(), (5, 3200));
        assert!(!state.set_zoom_bounds(5, 3200));
        assert!(!state.set_zoom_bounds(10, 5));

        while state.apply(Command::ZoomIn) {}
        assert_eq!(state.zoom_percent(), 3200);
        assert!(!state.apply(Command::ZoomIn));
        while state.apply(Command::ZoomOut) {}
        assert_eq!(state.zoom_percent(), 5);
        assert!(!state.apply(Command::ZoomOut));
        assert!(state.zoom_at_pointer(100.0, (100.0, 100.0)));
        assert_eq!(state.zoom_percent(), 500);
        assert!(state.zoom_at_pointer(100.0, (100.0, 100.0)));
        assert_eq!(state.zoom_percent(), 3200);
        assert!(state.set_zoom_bounds(2, 800));
        assert_eq!(state.zoom_percent(), 800);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn configurable_zoom_step_fit_actual_toggle_and_previous_zoom() {
        assert_eq!(Command::from_key("0"), Some(Command::PreviousZoom));
        assert!((DEFAULT_ZOOM_STEP - 1.25).abs() < 1e-6);
        assert!(valid_zoom_step(1.1).is_some());
        assert_eq!(valid_zoom_step(1.0), None);
        assert_eq!(valid_zoom_step(2.01), None);
        assert_eq!(valid_zoom_step(f32::NAN), None);

        let dir = prepared_fixture("zoom-step-toggle");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        state.set_canvas(800, 600, 2.0);
        state.render_frame();
        assert!(state.is_fit_view());
        // Start at 1:1 so the image is larger than the viewport and anchored zoom
        // is not overridden by centre clamping.
        assert!(state.apply(Command::ActualSize));

        assert!(state.set_zoom_step(1.5));
        assert!(!state.set_zoom_step(1.5));
        assert!(!state.set_zoom_step(1.0));
        let anchor = (240.0, 180.0);
        let anchor_phys = (anchor.0 * 2.0, anchor.1 * 2.0);
        let before = state
            .viewport
            .fb_to_image(anchor_phys.0, anchor_phys.1, 800, 600, 2.0);
        let fit_zoom = state.viewport.zoom;
        assert!(state.zoom_step_at_pointer(true, anchor));
        assert!((state.viewport.zoom - fit_zoom * 1.5).abs() < 1e-4);
        let after = state
            .viewport
            .fb_to_image(anchor_phys.0, anchor_phys.1, 800, 600, 2.0);
        assert!(
            (before.0 - after.0).abs() < 0.02 && (before.1 - after.1).abs() < 0.02,
            "anchor drifted from {before:?} to {after:?}, vp={:?}, zoom={}",
            state.viewport,
            state.viewport.zoom
        );

        let zoomed = state.viewport;
        assert!(state.apply(Command::PreviousZoom));
        assert_eq!(state.viewport.zoom, 1.0);
        assert!(state.apply(Command::PreviousZoom));
        assert_eq!(state.viewport, zoomed);

        // Double-click toggles fit ↔ 1:1 with whole-pixel snapping.
        assert!(state.apply(Command::Fit));
        assert!(state.is_fit_view());
        assert!(state.toggle_fit_actual(anchor));
        assert_eq!(state.viewport.zoom, 1.0);
        assert_eq!(state.viewport.center_x.fract(), 0.0);
        assert_eq!(state.viewport.center_y.fract(), 0.0);
        assert!(state.toggle_fit_actual(anchor));
        assert!(state.is_fit_view());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn magnification_delta_maps_to_bounded_anchored_zoom() {
        assert_eq!(zoom_factor_from_magnification(0.0), 1.0);
        assert!(zoom_factor_from_magnification(0.05) > 1.0);
        assert!(zoom_factor_from_magnification(-0.05) < 1.0);
        assert!(
            (zoom_factor_from_magnification(0.05) * zoom_factor_from_magnification(-0.05) - 1.0)
                .abs()
                < 1e-6
        );
        assert_eq!(zoom_factor_from_magnification(10.0), 0.4_f32.exp());
        assert_eq!(zoom_factor_from_magnification(-10.0), (-0.4_f32).exp());

        let dir = prepared_fixture("magnification");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        state.set_canvas(400, 300, 1.0);
        state.render_frame();
        assert!(state.apply(Command::ActualSize));
        let anchor = (120.0, 90.0);
        let before = state
            .viewport
            .fb_to_image(anchor.0, anchor.1, 400, 300, 1.0);
        assert!(state.zoom_at_pointer(zoom_factor_from_magnification(0.08), anchor));
        let after = state
            .viewport
            .fb_to_image(anchor.0, anchor.1, 400, 300, 1.0);
        assert!((before.0 - after.0).abs() < 1e-3);
        assert!((before.1 - after.1).abs() < 1e-3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gestures_map_to_core_viewport_operations() {
        // Scroll / pinch factor conversion: positive zooms in, negative zooms out.
        assert_eq!(zoom_factor_from_scroll(0.0, true, true), 1.0);
        assert!(zoom_factor_from_scroll(10.0, false, false) > 1.0);
        assert!(zoom_factor_from_scroll(-10.0, false, false) < 1.0);
        assert!(zoom_factor_from_scroll(10.0, true, false) > 1.0);
        assert!(zoom_factor_from_scroll(10.0, true, true) > 1.0);
        assert!(
            zoom_factor_from_scroll(10.0, true, true) > zoom_factor_from_scroll(10.0, true, false)
        );

        let dir = prepared_fixture("gestures");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        state.set_canvas(400, 300, 1.0);
        state.render_frame();

        // Fit mode shows the whole 1024x1024 image inside 400x300, so horizontal pan is
        // clamped to keep the smaller image centred (M1-25). At 1:1 the image is larger
        // than the canvas and a positive logical dx moves the image right (center_x decreases).
        assert!(!state.pan_by(20.0, 0.0));
        assert_eq!(state.viewport.center_x, 512.0);
        assert!(state.apply(Command::ActualSize));
        let before = state.viewport.center_x;
        assert!(state.pan_by(20.0, 0.0));
        assert!(state.viewport.center_x < before);
        assert!(state.needs_render());
        state.render_frame();

        // Wheel-at-pointer: zoom anchored on the anchor keeps that image point fixed.
        let anchor = (100.0, 75.0);
        let zoom_before = state.viewport.zoom;
        let anchor_before = state
            .viewport
            .fb_to_image(anchor.0, anchor.1, 400, 300, 1.0);
        let factor = zoom_factor_from_scroll(20.0, true, false);
        assert!(state.zoom_at_pointer(factor, anchor));
        assert!(state.viewport.zoom > zoom_before);
        let anchor_after = state
            .viewport
            .fb_to_image(anchor.0, anchor.1, 400, 300, 1.0);
        assert!((anchor_before.0 - anchor_after.0).abs() < 1e-3);
        assert!((anchor_before.1 - anchor_after.1).abs() < 1e-3);
        state.render_frame();

        // Pinch: same anchored zoom with a stronger factor.
        let pinch = zoom_factor_from_scroll(20.0, true, true);
        assert!(state.zoom_at_pointer(pinch, anchor));
        assert!(state.viewport.zoom > zoom_before * factor);

        // Arrow keys: each direction pans the core viewport by one step.
        for (key, axis, sign) in [
            ("left", 0, -1.0),
            ("right", 0, 1.0),
            ("up", 1, -1.0),
            ("down", 1, 1.0),
        ] {
            let before = (state.viewport.center_x, state.viewport.center_y);
            assert!(state.apply(Command::from_key(key).unwrap()));
            let after = (state.viewport.center_x, state.viewport.center_y);
            let delta = if axis == 0 {
                (after.0 - before.0) * sign
            } else {
                (after.1 - before.1) * sign
            };
            assert!(
                delta > 0.0,
                "arrow {key} did not pan in the expected direction"
            );
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shell_state_paints_the_core_framebuffer_and_forwards_commands() {
        let dir = prepared_fixture("state");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        let info = state.info.as_ref().unwrap();
        assert_eq!((info.width, info.height), (1024, 1024));
        assert_eq!(info.format, "Prepared");
        assert!(state.needs_render());

        // First laid-out canvas fits the image and paints the overview from core.
        state.set_canvas(400, 300, 1.0);
        let expected_fit = state.viewport.fit_zoom(1024, 1024, 400, 300, 1.0);
        assert!((state.viewport.zoom - expected_fit).abs() < 1e-5);
        assert!(state.zoom_initialized);
        state.render_frame();
        assert!(!state.needs_render());
        assert_eq!(state.framebuffer.pixel(200, 150), Some([0, 200, 0, 255]));

        // 1:1 forwards to core and the stream renderer draws the visible tile.
        assert!(state.apply(Command::ActualSize));
        assert_eq!(state.viewport.zoom, 1.0);
        assert!(state.needs_render());
        state.render_frame();
        assert_eq!(
            state.framebuffer.pixel(200, 150),
            Some([100, 110, 120, 255])
        );

        // Zoom, rotate and fit all go through core viewport operations.
        let zoom_before = state.viewport.zoom;
        assert!(state.apply(Command::ZoomIn));
        assert!(state.viewport.zoom > zoom_before);
        assert!(state.apply(Command::ZoomOut));
        assert!((state.viewport.zoom - zoom_before).abs() < 1e-5);
        assert!(state.apply(Command::RotateCw));
        assert_eq!(state.viewport.rotation, Rotation::Cw90);
        assert!(state.apply(Command::Fit));
        assert!((state.viewport.zoom - expected_fit).abs() < 1e-5);
        assert_eq!(state.zoom_percent(), (expected_fit * 100.0).round() as i32);

        // Quit is handled by the shell, not the state.
        assert!(!state.apply(Command::Quit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_state_clears_to_the_canvas_backdrop_and_ignores_view_commands() {
        let mut state = ShellState::new(Profile::Lean);
        assert_eq!(state.budget.total_mb, 96);
        state.set_canvas(120, 80, 1.0);
        assert_eq!(
            state.render_frame(),
            None,
            "the empty canvas is never uploaded over the placeholder"
        );
        assert_eq!(state.framebuffer.pixel(10, 10), Some([5, 5, 6, 255]));
        assert!(!state.apply(Command::Fit));
        assert!(!state.apply(Command::ActualSize));
    }

    #[test]
    fn idle_frames_and_unchanged_commands_do_no_work() {
        let dir = prepared_fixture("idle");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        state.set_canvas(1400, 1000, 1.0);

        let first = state
            .render_frame()
            .expect("first frame repaints the whole canvas");
        assert_eq!(first, PixelRect::full(1400, 1000).unwrap());
        assert_eq!(state.render_frame(), None, "idle frame uploads nothing");

        // Fit when already fitted changes nothing: no repaint, no upload.
        assert!(!state.apply(Command::Fit));
        assert!(!state.needs_render());
        assert_eq!(state.render_frame(), None);

        // 1:1 changes the viewport and yields a dirty region; repeating it is idle.
        assert!(state.apply(Command::ActualSize));
        let dirty = state.render_frame().expect("1:1 repaints the canvas");
        assert!(dirty.width() <= 1400 && dirty.height() <= 1000);
        assert!(!state.apply(Command::ActualSize));
        assert_eq!(state.render_frame(), None);

        // Zoom clamps at the maximum: the command stops reporting changes.
        while state.apply(Command::ZoomIn) {
            assert!(state.render_frame().is_some());
        }
        assert!(!state.apply(Command::ZoomIn));
        assert_eq!(state.render_frame(), None);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folder_strip_lists_selects_steps_and_uses_the_profile_quota() {
        let dir = temp_dir("strip");
        for name in ["a.png", "b.jpg", "c.png"] {
            image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
                .save(dir.join(name))
                .unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"ignore me").unwrap();

        let mut state = ShellState::new(Profile::Lean);
        state.set_folder(&dir);
        assert_eq!(state.folder(), Some(dir.as_path()));
        assert!(state.strip().is_none());
        state.load_folder().unwrap();

        let strip = state.strip().unwrap();
        assert_eq!(strip.names(), &["a.png", "b.jpg", "c.png"]);
        assert_eq!(strip.thumb_px(), 72);
        assert_eq!(strip.quota_bytes(), 8 * 1024 * 1024);
        assert_eq!(
            state.thumbnail_cache_stats().unwrap().quota_bytes,
            8 * 1024 * 1024
        );

        assert!(state.select_thumbnail(1));
        assert_eq!(state.strip().unwrap().selected(), Some(1));
        assert!(state.step_thumbnail(1));
        assert_eq!(state.strip().unwrap().selected(), Some(2));
        assert!(!state.step_thumbnail(1));

        // Arrow keys work without an opened image and report selection changes.
        assert!(state.apply(Command::PrevThumbnail));
        assert_eq!(state.strip().unwrap().selected(), Some(1));
        assert!(state.apply(Command::NextThumbnail));
        assert_eq!(state.strip().unwrap().selected(), Some(2));
        assert!(!state.apply(Command::NextThumbnail));

        // A Retina scale factor doubles the decode target and drops stale-size entries.
        state.set_canvas(200, 150, 2.0);
        assert_eq!(state.strip().unwrap().thumb_px(), 144);
        assert_eq!(state.thumbnail_px(), 144);
        let _ = state.render_frame();

        // Clicking a thumbnail does not schedule a canvas repaint.
        assert!(state.select_thumbnail(0));
        assert!(!state.needs_render());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opening_prepared_image_loads_exif_from_its_source_file() {
        let dir = prepared_fixture("exif");
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let mut tiff: Vec<u8> = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&4u32.to_le_bytes());
        tiff.extend_from_slice(b"Cam\0"); // inline value (<= 4 bytes)
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&payload);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let source = dir.join("source.jpg");
        std::fs::write(&source, jpeg).unwrap();
        let manifest = serde_json::json!({
            "image_w": 1024, "image_h": 1024, "tile_size": 512,
            "overview_w": 64, "overview_h": 48, "overview_file": "overview.png",
            "source_file": source.to_string_lossy()
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();

        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        let exif = state.exif().unwrap();
        assert_eq!(exif.entries.len(), 1);
        assert_eq!(exif.entries[0].name, "Make");
        assert_eq!(exif.entries[0].value, "Cam");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn os_associated_image_is_selected_when_the_strip_loads() {
        let dir = temp_dir("assoc");
        for name in ["a.png", "b.jpg", "c.png"] {
            image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
                .save(dir.join(name))
                .unwrap();
        }
        let mut state = ShellState::new(Profile::Lean);
        state.set_folder(&dir);
        state.set_selected_path(dir.join("b.jpg"));
        state.load_folder().unwrap();
        assert_eq!(state.strip().unwrap().selected(), Some(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opening_a_prepared_image_selects_its_source_in_the_strip() {
        let root = temp_dir("source");
        let prepared_dir = root.join("tiles");
        std::fs::create_dir_all(&prepared_dir).unwrap();
        let source = root.join("photo.png");
        image::RgbImage::from_pixel(32, 24, image::Rgb([4, 5, 6]))
            .save(&source)
            .unwrap();
        let manifest = serde_json::json!({
            "image_w": 32,
            "image_h": 24,
            "tile_size": 32,
            "overview_w": 4,
            "overview_h": 3,
            "overview_file": "overview.png",
            "source_file": source.display().to_string()
        });
        std::fs::write(prepared_dir.join("manifest.json"), manifest.to_string()).unwrap();
        image::RgbImage::from_pixel(4, 3, image::Rgb([0, 200, 0]))
            .save(prepared_dir.join("overview.png"))
            .unwrap();
        let mut tile = Vec::with_capacity(32 * 24 * 4);
        for _ in 0..(32 * 24) {
            tile.extend_from_slice(&[10, 20, 30, 255]);
        }
        std::fs::write(prepared_dir.join("tile_0_0.rgba"), tile).unwrap();

        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&prepared_dir).unwrap();
        assert_eq!(state.folder(), Some(root.as_path()));
        state.load_folder().unwrap();
        let strip = state.strip().unwrap();
        assert_eq!(strip.names(), &["photo.png"]);
        assert_eq!(strip.selected(), Some(0));
        assert_eq!(
            state.info.as_ref().unwrap().path,
            source.display().to_string()
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn opening_prepared_image_exposes_a_quota_bounded_histogram_source() {
        let dir = prepared_fixture("histogram");
        let mut state = ShellState::new(Profile::Lean);
        assert!(state.histogram_source().is_none());
        state.open_prepared(&dir).unwrap();
        let (tiles, grid, quota) = state.histogram_source().unwrap();
        assert_eq!(tiles, dir);
        assert_eq!(grid, TileGrid::new(1024, 1024, 512));
        assert_eq!(quota, 32 * 1024 * 1024);

        let hist = histogram_tiles(&tiles, grid, quota, 1).unwrap();
        assert_eq!(hist.sampled_pixels, 1024 * 1024);
        assert_eq!(hist.red[10], 512 * 512);
        assert_eq!(hist.red[100], 512 * 512);
        assert!(hist.peak_bytes <= 512 * 512 * 4);
        state.set_histogram(hist);
        assert_eq!(
            state.histogram.as_ref().unwrap().sampled_pixels,
            1024 * 1024
        );

        // Reopening clears the previous image's histogram until the new pass finishes.
        state.open_prepared(&dir).unwrap();
        assert!(state.histogram.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lazy_histogram_runs_only_for_visible_sidebar_and_samples_bounded_tiles() {
        use peekaboo_core::{
            GUI_HISTOGRAM_MAX_TILES, GUI_HISTOGRAM_STRIDE, histogram_tiles_sampled,
        };

        let dir = prepared_fixture("lazy-histogram");
        let mut state = ShellState::new(Profile::Lean);
        state.open_prepared(&dir).unwrap();
        // Sidebar closed by default: no histogram pass should run.
        assert!(!state.sidebar_visible());
        assert!(!state.histogram_sidebar_visible());
        state.set_sidebar_visible(true);
        assert!(state.histogram_sidebar_visible());
        state.set_immersive(true);
        assert!(!state.histogram_sidebar_visible());
        state.set_immersive(false);

        let (tiles, grid, quota) = state.histogram_source().unwrap();
        let hist = histogram_tiles_sampled(
            &tiles,
            grid,
            quota,
            GUI_HISTOGRAM_MAX_TILES,
            GUI_HISTOGRAM_STRIDE,
        )
        .unwrap();
        assert!(hist.approximate);
        // Fixture is 4 tiles (2x2), fewer than GUI_HISTOGRAM_MAX_TILES: all 4 tiles visited
        // at stride 4 -> 4 * 128 * 128 = 65,536 sampled pixels, peak <= 1 tile.
        assert_eq!(hist.sampled_pixels, 4 * 128 * 128);
        assert!(hist.peak_bytes <= 512 * 512 * 4);
        state.set_histogram(hist);
        assert!(state.histogram.as_ref().unwrap().approximate);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn write_test_jpeg(path: &Path, width: u32, height: u32, color: image::Rgb<u8>) {
        image::RgbImage::from_pixel(width, height, color)
            .save(path)
            .unwrap();
    }

    #[test]
    fn opening_a_source_file_shows_the_image_without_cache_dir() {
        let dir = temp_dir("open-source");
        let cache_root = temp_dir("open-cache");
        let source = dir.join("photo.jpg");
        write_test_jpeg(&source, 320, 240, image::Rgb([200, 30, 30]));
        let cache = IngestCache::new(&cache_root);

        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(800, 600, 1.0);
        state.set_pending_open(source.clone());
        assert_eq!(state.take_pending_open(), Some(source.clone()));

        state.open_image_sync(&source, &cache).unwrap();
        let info = state.info.as_ref().expect("image info is installed");
        assert_eq!((info.width, info.height), (320, 240));
        assert_eq!(info.path, source.display().to_string());
        assert!(!state.is_preview_only());
        assert!(state.histogram_source().is_some());
        assert_eq!(state.folder(), Some(dir.as_path()));
        assert!(state.render_frame().is_some());
        let center = state.framebuffer.pixel(400, 300).unwrap();
        assert!(center[0] > 150 && center[1] < 80, "{center:?}");

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    #[test]
    fn preview_shows_first_then_refines_without_blocking_histogram() {
        let dir = temp_dir("preview-state");
        let cache_root = temp_dir("preview-cache");
        let source = dir.join("photo.jpg");
        write_test_jpeg(&source, 640, 480, image::Rgb([30, 30, 200]));
        let cache = IngestCache::new(&cache_root);
        let profile = Profile::Default;

        let (info, fingerprint, preview) =
            match peekaboo_core::ingest_first_frame(&source, &cache, profile).unwrap() {
                peekaboo_core::IngestFirstFrame::Preview {
                    info,
                    fingerprint,
                    preview,
                } => (info, fingerprint, preview),
                peekaboo_core::IngestFirstFrame::Cached { .. } => panic!("expected cache miss"),
            };

        let mut state = ShellState::new(profile);
        state.set_canvas(800, 600, 1.0);
        state.show_preview(info.clone(), &preview, &source);
        assert!(state.is_preview_only());
        assert!(
            state.histogram_source().is_none(),
            "histogram waits for tiles"
        );
        assert!(state.exif.is_none(), "EXIF is read off the critical path");
        assert!(state.render_frame().is_some());
        let preview_pixel = state.framebuffer.pixel(400, 300).unwrap();
        assert!(preview_pixel[2] > 150 && preview_pixel[0] < 80);

        let prepared = cache
            .prepare(&source, &info, &fingerprint, Some(&preview), profile)
            .unwrap();
        state.install_prepared(prepared, info);
        assert!(!state.is_preview_only());
        assert!(state.histogram_source().is_some());
        assert!(state.render_frame().is_some());
        let tile_pixel = state.framebuffer.pixel(400, 300).unwrap();
        assert!(tile_pixel[2] > 150 && tile_pixel[0] < 80, "{tile_pixel:?}");

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    #[test]
    fn previous_and_next_selection_resolves_the_thumbnail_source_path() {
        let dir = temp_dir("prev-next");
        let cache_root = temp_dir("prev-next-cache");
        let first = dir.join("a.jpg");
        let second = dir.join("b.jpg");
        write_test_jpeg(&first, 120, 90, image::Rgb([200, 30, 30]));
        write_test_jpeg(&second, 120, 90, image::Rgb([30, 200, 30]));
        let cache = IngestCache::new(&cache_root);

        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(400, 300, 1.0);
        state.set_folder(&dir);
        state.load_folder().unwrap();
        assert!(state.select_thumbnail(0));
        assert_eq!(state.selected_thumbnail_path(), Some(first.clone()));
        state.open_image_sync(&first, &cache).unwrap();
        assert_eq!(
            state.info.as_ref().unwrap().path,
            first.display().to_string()
        );

        assert!(state.apply(Command::NextThumbnail));
        assert_eq!(state.selected_thumbnail_path(), Some(second.clone()));
        state.open_image_sync(&second, &cache).unwrap();
        assert_eq!(
            state.info.as_ref().unwrap().path,
            second.display().to_string()
        );
        assert!(state.render_frame().is_some());
        let pixel = state.framebuffer.pixel(200, 150).unwrap();
        assert!(pixel[1] > 150 && pixel[0] < 80, "{pixel:?}");

        assert!(state.apply(Command::PrevThumbnail));
        assert_eq!(state.selected_thumbnail_path(), Some(first.clone()));

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    #[test]
    fn thumbnail_selection_change_always_yields_matching_open_target() {
        let dir = temp_dir("selection-target");
        for (name, color) in [
            ("a.jpg", image::Rgb([200, 30, 30])),
            ("b.jpg", image::Rgb([30, 200, 30])),
            ("c.jpg", image::Rgb([30, 30, 200])),
        ] {
            write_test_jpeg(&dir.join(name), 80, 60, color);
        }
        let mut state = ShellState::new(Profile::Lean);
        state.set_folder(&dir);
        state.load_folder().unwrap();
        // Nothing selected yet: no open target to hand to the shell's open pipeline.
        assert_eq!(state.selected_thumbnail_path(), None);

        // A reported change always names the entry the canvas should load; selecting the
        // same index again reports no change and keeps the target unchanged (M1-27).
        assert!(state.select_thumbnail(0));
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("a.jpg")));
        assert!(!state.select_thumbnail(0));
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("a.jpg")));

        // Stepping moves selection and open target together; boundary steps report false
        // and leave both unchanged.
        assert!(state.step_thumbnail(1));
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("b.jpg")));
        assert!(state.step_thumbnail(1));
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("c.jpg")));
        assert!(!state.step_thumbnail(1));
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("c.jpg")));

        // Out-of-range selection never moves or reports a change.
        assert!(!state.select_thumbnail(99));
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("c.jpg")));

        // Without a strip there is never a selection change or open target.
        let mut empty = ShellState::new(Profile::Lean);
        assert!(!empty.select_thumbnail(0));
        assert!(!empty.step_thumbnail(1));
        assert_eq!(empty.selected_thumbnail_path(), None);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scope_switch_reselects_cached_strip_without_touching_the_viewport() {
        // UX-07: cached path lists rebuild a fresh ThumbnailStrip; install_strip must
        // re-select the open image and leave zoom/pan untouched, degrading gracefully
        // when the active image is outside the newly selected scope.
        let dir = temp_dir("scope-switch");
        let mut state = ShellState::new(Profile::Lean);
        state.set_folder(&dir);
        state.set_selected_path(dir.join("b.jpg"));
        state.viewport = Viewport {
            zoom: 2.5,
            center_x: 37.0,
            center_y: 19.0,
            rotation: Default::default(),
        };
        let viewport = state.viewport;

        let folder = ThumbnailStrip::from_names(
            &dir,
            vec!["a.jpg".to_string(), "b.jpg".to_string()],
            64,
            1024 * 1024,
        );
        state.install_strip(folder);
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("b.jpg")));
        assert_eq!(state.strip().unwrap().selected(), Some(1));
        assert_eq!(state.viewport, viewport);

        // Rebuilt recursive strip restores cached enumeration stats and selection.
        let stats = StripScanStats {
            images: 3,
            folders: 2,
            skipped_unsupported: 2,
            unreadable_dirs: 1,
            ..StripScanStats::default()
        };
        let mut recursive = ThumbnailStrip::from_names(
            &dir,
            vec![
                "a.jpg".to_string(),
                "b.jpg".to_string(),
                "sub/c.jpg".to_string(),
            ],
            64,
            1024 * 1024,
        );
        recursive.set_stats(stats);
        state.mark_strip_error("stale error");
        state.install_strip(recursive);
        assert_eq!(state.strip().unwrap().stats(), stats);
        assert_eq!(state.selected_thumbnail_path(), Some(dir.join("b.jpg")));
        assert_eq!(state.strip_error(), None);
        assert_eq!(state.viewport, viewport);

        // A scope that does not contain the open image simply has no selection.
        let narrow = ThumbnailStrip::from_names(&dir, vec!["a.jpg".to_string()], 64, 1024 * 1024);
        state.install_strip(narrow);
        assert_eq!(state.strip().unwrap().selected(), None);
        assert_eq!(state.selected_thumbnail_path(), None);
        assert_eq!(state.viewport, viewport);
    }

    #[test]
    fn opening_a_missing_file_records_an_error_for_the_canvas() {
        let dir = temp_dir("missing");
        let cache_root = temp_dir("missing-cache");
        let cache = IngestCache::new(&cache_root);
        let mut state = ShellState::new(Profile::Default);
        let missing = dir.join("nope.jpg");
        assert!(state.open_image_sync(&missing, &cache).is_err());
        assert!(state.open_error().is_some());
        assert!(state.info.is_none());
        assert_eq!(state.render_frame(), None);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    #[test]
    fn edits_adjust_undo_redo_clear_and_reset_behave_non_destructively() {
        let mut state = ShellState::new(Profile::Lean);
        // Without an image, adjust shortcuts do nothing.
        assert!(!state.apply(Command::BrightnessUp));
        assert!(!state.apply(Command::ToggleGrayscale));
        assert!(!state.edits_active());

        state.info = Some(test_image_info(1024, 1024));
        assert!(state.apply(Command::BrightnessUp));
        assert_eq!(state.edit_adjust().brightness, 10);
        assert!(state.apply(Command::ContrastDown));
        assert_eq!(state.edit_adjust().contrast, -10);
        assert!(state.apply(Command::ToggleGrayscale));
        assert!(state.edit_adjust().grayscale);
        assert_eq!(state.edit_op_count(), 1);
        assert_eq!(state.all_edit_ops().len(), 1);

        // Clamps at +/-100.
        for _ in 0..20 {
            state.nudge_brightness(10);
        }
        assert_eq!(state.edit_adjust().brightness, 100);
        assert!(!state.nudge_brightness(10));

        let crop = EditRect {
            x: 100,
            y: 120,
            width: 300,
            height: 200,
        };
        state.add_crop(crop).unwrap();
        state.add_mosaic(crop, 8).unwrap();
        assert_eq!(state.edit_op_count(), 3);
        assert!(state.can_undo_edit());
        assert!(state.undo_edit());
        assert!(state.can_redo_edit());
        assert!(state.redo_edit());
        assert!(state.clear_edits());
        assert!(!state.edits_active());
        // Clear is itself undoable.
        assert!(state.undo_edit());
        assert!(state.edits_active());

        state.reset_edits();
        assert!(!state.edits_active());
        assert!(!state.can_undo_edit());
        assert!(!state.can_redo_edit());
        assert!(state.pending_crop_overlay.is_none());
    }

    #[test]
    fn edits_persist_per_image_across_switches_and_repeated_installs() {
        let mut state = ShellState::new(Profile::Lean);
        state.info = Some(test_image_info(1024, 1024));
        let a = PathBuf::from("/tmp/peekaboo-edit-session-a.png");
        let b = PathBuf::from("/tmp/peekaboo-edit-session-b.png");
        let region = EditRect {
            x: 10,
            y: 10,
            width: 200,
            height: 80,
        };

        state.begin_edit_session(Some(&a));
        assert!(state.apply(Command::BrightnessUp));
        state.add_redact(region, RedactColor::Black).unwrap();
        assert!(state.apply(Command::BrightnessUp));
        assert_eq!(state.edit_adjust().brightness, 20);
        assert!(state.undo_edit());
        assert_eq!(state.edit_adjust().brightness, 10);
        assert!(state.can_redo_edit());

        state.begin_edit_session(Some(&b));
        state.info = Some(test_image_info(1024, 1024));
        assert!(!state.edits_active());
        assert!(state.apply(Command::ContrastDown));
        assert_eq!(state.edit_adjust().contrast, -10);

        state.begin_edit_session(Some(&a));
        assert_eq!(state.edit_adjust().brightness, 10);
        assert_eq!(state.edit_ops.len(), 1);
        assert!(state.can_undo_edit() && state.can_redo_edit());
        assert!(state.redo_edit());
        assert_eq!(state.edit_adjust().brightness, 20);

        // Repeated callbacks for the same source path (preview -> full tiles) must not wipe edits.
        state.begin_edit_session(Some(&a));
        assert_eq!(state.edit_adjust().brightness, 20);
        assert_eq!(state.edit_ops.len(), 1);

        state.begin_edit_session(Some(&b));
        assert_eq!(state.edit_adjust().contrast, -10);
        assert_eq!(state.edit_adjust().brightness, 0);
        assert!(state.edit_ops.is_empty());
    }

    #[test]
    fn edit_sessions_and_undo_stacks_are_bounded() {
        let mut state = ShellState::new(Profile::Lean);
        state.info = Some(test_image_info(1024, 1024));
        state.begin_edit_session(Some(Path::new("/tmp/undo-cap.png")));
        for _ in 0..(MAX_EDIT_UNDO_DEPTH + 30) {
            state.push_edit_history();
        }
        assert_eq!(state.edit_undo.len(), MAX_EDIT_UNDO_DEPTH);

        for index in 0..(MAX_EDIT_SESSIONS + 12) {
            let path = PathBuf::from(format!("/tmp/peekaboo-lru-{index}.png"));
            state.begin_edit_session(Some(&path));
            state.edit_ops.push(EditEntry::new(EditOp::Redact {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                color: RedactColor::Black,
            }));
        }
        assert!(state.saved_edits.len() <= MAX_EDIT_SESSIONS);
        assert!(state.saved_edits_lru.len() <= MAX_EDIT_SESSIONS);
    }

    #[test]
    fn crop_rects_clamp_and_focus_viewport_and_export_job_requires_tiles() {
        let mut state = ShellState::new(Profile::Lean);
        assert!(state.export_edit_job().is_err());
        state.info = Some(test_image_info(1024, 1024));
        assert!(
            state
                .add_crop(EditRect {
                    x: 1000,
                    y: 0,
                    width: 100,
                    height: 50,
                })
                .is_ok()
        );
        assert_eq!(
            state.last_crop(),
            Some(EditRect {
                x: 1000,
                y: 0,
                width: 24,
                height: 50,
            })
        );
        assert!(
            state
                .add_crop(EditRect {
                    x: 2000,
                    y: 0,
                    width: 10,
                    height: 10,
                })
                .is_err()
        );
        assert!(
            state
                .add_mosaic(
                    EditRect {
                        x: 10,
                        y: 10,
                        width: 50,
                        height: 50,
                    },
                    1,
                )
                .is_err()
        );

        state.set_canvas(800, 600, 1.0);
        state.focus_crop_region(EditRect {
            x: 100,
            y: 100,
            width: 200,
            height: 100,
        });
        assert!((state.viewport.center_x - 200.0).abs() < 0.01);
        assert!((state.viewport.center_y - 150.0).abs() < 0.01);
    }

    #[test]
    fn preview_edits_apply_once_per_frame_and_do_not_compound_on_redraw() {
        let dir = temp_dir("edit-preview-src");
        let cache_root = temp_dir("edit-preview-cache");
        let cache = IngestCache::new(&cache_root);
        let png_path = dir.join("input.png");
        image::RgbImage::from_pixel(64, 64, image::Rgb([100, 100, 100]))
            .save(&png_path)
            .unwrap();
        let mut state = ShellState::new(Profile::Lean);
        state
            .open_image_sync(&png_path, &cache)
            .expect("sync open fixture");
        state.set_canvas(320, 240, 1.0);
        let _ = state.render_frame();

        assert!(state.toggle_grayscale());
        assert!(state.nudge_brightness(20));
        assert!(state.needs_render());
        let first = state.render_frame().expect("edited frame repaints");
        assert!(first.width() > 0);
        let after_first = state.framebuffer.rgba().to_vec();
        // Re-render with unchanged view must produce identical pixels (no compounding).
        state.dirty = true;
        state.framebuffer.mark_all_dirty();
        let second = state.render_frame().expect("second repaint");
        assert_eq!(second, first);
        assert_eq!(state.framebuffer.rgba(), after_first.as_slice());

        // Pending crop overlay dims corners, and clearing it restores base image.
        assert!(state.clear_edits());
        let _ = state.render_frame();
        let clean = state.framebuffer.rgba().to_vec();
        state.set_pending_crop_overlay(Some(EditRect {
            x: 16,
            y: 16,
            width: 32,
            height: 32,
        }));
        let _ = state.render_frame();
        assert_ne!(state.framebuffer.rgba(), clean.as_slice());
        state.set_pending_crop_overlay(None);
        let _ = state.render_frame();
        assert_eq!(state.framebuffer.rgba(), clean.as_slice());

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    #[test]
    fn export_job_rejects_preview_only_and_switching_images_resets_edits() {
        let dir = temp_dir("edit-preview-only-src");
        let cache_root = temp_dir("edit-preview-only-cache");
        let cache = IngestCache::new(&cache_root);
        let png_path = dir.join("preview.png");
        image::RgbImage::from_pixel(256, 256, image::Rgb([10, 200, 30]))
            .save(&png_path)
            .unwrap();
        let mut state = ShellState::new(Profile::Lean);
        if let Ok(IngestFirstFrame::Preview { info, preview, .. }) =
            ingest_first_frame(&png_path, &cache, Profile::Lean)
        {
            state.show_preview(info, &preview, &png_path);
            assert!(state.is_preview_only());
            assert!(state.export_edit_job().is_err());
            state
                .add_crop(EditRect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 100,
                })
                .unwrap();
            let err = state.export_edit_job().unwrap_err();
            assert!(err.contains("高清瓦片"), "unexpected error: {err}");
        }
        // Switching to a different image clears the edit stack.
        assert!(state.edits_active());
        let other_path = dir.join("other.png");
        image::RgbImage::from_pixel(128, 128, image::Rgb([50, 60, 70]))
            .save(&other_path)
            .unwrap();
        state
            .open_image_sync(&other_path, &cache)
            .expect("sync open other image");
        assert!(!state.edits_active());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    #[test]
    fn mosaic_levels_and_redact_preview_and_undo_behave() {
        assert_eq!(MosaicLevel::Coarse.block_for(100), 25);
        assert_eq!(MosaicLevel::Standard.block_for(300), 50);
        assert_eq!(MosaicLevel::Standard.block_for(1000), 128);
        assert_eq!(MosaicLevel::Fine.block_for(1400), 64);
        assert!(MosaicLevel::Coarse.block_for(2000) > MosaicLevel::Standard.block_for(2000));

        let mut state = ShellState::new(Profile::Lean);
        assert_eq!(state.mosaic_level(), MosaicLevel::Standard);
        assert!(state.apply(Command::CycleMosaicLevel));
        assert_eq!(state.mosaic_level(), MosaicLevel::Fine);
        assert!(state.apply(Command::CycleMosaicLevel));
        assert_eq!(state.mosaic_level(), MosaicLevel::Coarse);

        // Redact preview paints exact opaque black onto the framebuffer and is undoable.
        let dir = temp_dir("redact-preview-src");
        let cache_root = temp_dir("redact-preview-cache");
        let cache = IngestCache::new(&cache_root);
        let png_path = dir.join("redact.png");
        image::RgbImage::from_pixel(64, 64, image::Rgb([180, 190, 200]))
            .save(&png_path)
            .unwrap();
        state
            .open_image_sync(&png_path, &cache)
            .expect("open redact fixture");
        state.set_canvas(64, 64, 1.0);
        let _ = state.render_frame();

        let redact = EditRect {
            x: 0,
            y: 0,
            width: 32,
            height: 64,
        };
        state.add_redact(redact, RedactColor::Black).unwrap();
        // Brightness +80 afterwards in UI terms must NOT lighten an already-baked redact box.
        assert!(state.nudge_brightness(80));
        let _ = state.render_frame();
        let (fb_w, fb_h) = (state.framebuffer.width(), state.framebuffer.height());
        let (fx0, fy0) = state.viewport.image_to_fb(0.0, 0.0, fb_w, fb_h, 1.0);
        let i = (fy0 as usize * fb_w as usize + fx0 as usize) * 4;
        assert_eq!(&state.framebuffer.rgba()[i..i + 4], &[0, 0, 0, 255]);
        // Export stack has Adjust before Redact so brightness never lifts the black fill.
        let export_ops = state.all_edit_ops();
        assert!(matches!(export_ops[0], EditOp::Adjust { .. }));
        assert!(matches!(export_ops[1], EditOp::Redact { .. }));
        assert!(state.undo_edit());
        assert!(!state.edits_active() || state.edit_op_count() < 2);

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    fn test_image_info(w: u32, h: u32) -> ImageInfo {
        ImageInfo {
            path: String::new(),
            width: w,
            height: h,
            format: "PNG".to_string(),
            bytes: 0,
            color_type: "RGBA8".to_string(),
        }
    }

    /// Acceptance: the shell contains no decoding, caching or viewport math.
    #[test]
    fn shell_has_no_decoding_caching_or_viewport_math() {
        // Only the non-test source counts: the tests below call core helpers directly.
        let state_src = include_str!("state.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or_default();
        let shell_src = include_str!("shell.rs");
        let forbidden = [
            concat!("zune", "_jpeg"),
            concat!("image", "::open"),
            concat!("Image", "Reader"),
            concat!("Tile", "Cache"),
            concat!("Raw", "TileDecoder"),
            concat!("Stream", "Renderer"),
            concat!("decode", "_tile"),
            concat!("blit", "_tile"),
            concat!("image", "_to_fb"),
            concat!("fb", "_to_image"),
            concat!("visible", "_tile_range"),
            concat!("fit", "_zoom"),
        ];
        for token in forbidden {
            assert!(
                !state_src.contains(token),
                "shell state must not contain {token}"
            );
            assert!(
                !shell_src.contains(token),
                "shell view must not contain {token}"
            );
        }
    }

    #[test]
    fn missing_and_corrupt_tiles_paint_placeholder_and_surface_errors_then_retry() {
        let dir = prepared_fixture("tile-errors");
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(1400, 1200, 1.0);
        std::fs::remove_file(dir.join("tile_0_0.rgba")).unwrap();
        // Corrupt tile (1, 0): truncated payload.
        std::fs::write(dir.join("tile_1_0.rgba"), vec![7_u8; 128]).unwrap();
        state.open_prepared(&dir).unwrap();
        state.viewport.zoom = 1.0;
        state.dirty = true;
        state.viewport.center_x = 512.0;
        state.viewport.center_y = 256.0;

        state.render_frame();
        assert_eq!(state.render_error_count(), 2);
        let summary = state.render_error_summary().expect("summary present");
        assert!(summary.contains("2 块"), "{summary}");

        // Placeholder colour (140, 42, 42) appears in both failed tile regions, while
        // healthy tile (0, 1) still paints its own colour.
        let placeholder = [
            peekaboo_core::PLACEHOLDER_RGB[0],
            peekaboo_core::PLACEHOLDER_RGB[1],
            peekaboo_core::PLACEHOLDER_RGB[2],
            255,
        ];
        let mut placeholder_count = 0_usize;
        let rgba = state.framebuffer.rgba();
        for px in rgba.as_chunks::<4>().0 {
            if *px == placeholder {
                placeholder_count += 1;
            }
        }
        assert!(
            placeholder_count > 400_000,
            "both failed tiles painted placeholders, got {placeholder_count} px"
        );
        assert_eq!(state.render_frame(), None, "idle frame uploads nothing new");
        assert_eq!(
            state.render_error_count(),
            2,
            "error state persists across idle frames"
        );

        // Restore the missing tile and retry: placeholders and errors clear.
        std::fs::write(
            dir.join("tile_0_0.rgba"),
            [10_u8, 20, 30, 255].repeat(512 * 512),
        )
        .unwrap();
        std::fs::write(
            dir.join("tile_1_0.rgba"),
            [40_u8, 50, 60, 255].repeat(512 * 512),
        )
        .unwrap();
        state.retry_render();
        assert!(state.render_frame().is_some());
        assert_eq!(state.render_error_summary(), None);
        assert!(
            !state
                .framebuffer
                .rgba()
                .as_chunks::<4>()
                .0
                .contains(&placeholder)
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn strip_and_histogram_errors_record_details_and_clear_on_success() {
        let mut state = ShellState::new(Profile::Default);
        assert_eq!(state.strip_error(), None);
        state.mark_strip_error("权限不足 (os error 13)");
        assert_eq!(state.strip_error(), Some("权限不足 (os error 13)"));
        state.invalidate_strip();
        assert_eq!(state.strip_error(), None);

        assert_eq!(state.histogram_error(), None);
        state.set_histogram_error("histogram quota exceeded".into());
        assert_eq!(state.histogram_error(), Some("histogram quota exceeded"));
        state.clear_histogram_error();
        assert_eq!(state.histogram_error(), None);
    }

    #[test]
    fn workspace_presets_change_only_layout_and_never_touch_inspector_or_image() {
        let simple = Workspace::Simple.layout();
        assert!(!simple.tree_visible);
        assert!(!simple.strip_visible);
        assert_eq!(simple.grouping, Grouping::Flat);
        assert_eq!(
            simple.scan_scope, None,
            "简洁 never triggers a folder re-scan"
        );
        assert_eq!(simple.strip_position, None);

        let browse = Workspace::Browse.layout();
        assert!(browse.tree_visible);
        assert!(browse.strip_visible);
        assert_eq!(browse.grouping, Grouping::ByFolder);
        assert_eq!(browse.scan_scope, Some(ScanScope::Recursive));
        assert_eq!(browse.strip_position, Some(StripPosition::Bottom));

        assert_eq!(
            Workspace::from_token(Workspace::Simple.token()),
            Some(Workspace::Simple)
        );
        assert_eq!(
            Workspace::from_token(Workspace::Browse.token()),
            Some(Workspace::Browse)
        );
        assert_eq!(Workspace::from_token("expert"), None);

        // Applying the underlying state setters leaves image/selection/zoom/edits intact.
        let mut state = ShellState::new(Profile::Default);
        state.set_sidebar_visible(true);
        for ws in Workspace::ALL {
            let layout = ws.layout();
            state.set_strip_visible(layout.strip_visible);
            if let Some(position) = layout.strip_position {
                state.set_strip_position(position);
            }
            state.set_grouping(layout.grouping);
            if let Some(scope) = layout.scan_scope {
                state.set_scan_scope(scope);
            }
            assert!(state.sidebar_visible(), "inspector remains Tab-controlled");
        }
        // Preset commands are dispatched by the shell, not state.apply.
        assert!(!state.apply(Command::WorkspaceSimple));
        assert!(!state.apply(Command::WorkspaceBrowse));
    }

    #[test]
    fn overlay_plan_normal_view_hides_persistent_hint_and_dedupes_zoom() {
        let base = OverlayInputs {
            immersive: false,
            immersive_reveal: false,
            workspace: None,
            has_image: true,
            preview_only: false,
            has_error: false,
            edit_tool_active: false,
            shortcut_hint_active: false,
        };
        let normal = base.plan();
        assert!(normal.chrome_visible);
        assert!(normal.zoom_pill, "single bottom-right zoom pill stays");
        assert!(!normal.preview_badge);
        assert!(!normal.error_strip);
        assert!(
            !normal.shortcut_hint,
            "no permanent shortcut hint on image pixels"
        );

        // Preview badge shows only while preview tiles are still being prepared.
        assert!(
            OverlayInputs {
                preview_only: true,
                ..base
            }
            .plan()
            .preview_badge
        );
        assert!(
            !base.plan().preview_badge,
            "badge gone once full tiles are ready"
        );

        // Explicit `?` hint or active edit tool reveals the shortcut hint.
        assert!(
            OverlayInputs {
                shortcut_hint_active: true,
                ..base
            }
            .plan()
            .shortcut_hint
        );
        assert!(
            OverlayInputs {
                edit_tool_active: true,
                ..base
            }
            .plan()
            .shortcut_hint
        );

        // Error strip appears only for active errors.
        assert!(
            OverlayInputs {
                has_error: true,
                ..base
            }
            .plan()
            .error_strip
        );

        // No image -> no zoom pill even in custom layout.
        assert!(
            !OverlayInputs {
                has_image: false,
                ..base
            }
            .plan()
            .zoom_pill
        );
    }

    #[test]
    fn overlay_plan_immersive_hides_everything_until_top_edge_reveal() {
        for workspace in [None, Some(Workspace::Simple), Some(Workspace::Browse)] {
            for edit_tool_active in [false, true] {
                let hidden = OverlayInputs {
                    immersive: true,
                    immersive_reveal: false,
                    workspace,
                    has_image: true,
                    preview_only: true,
                    has_error: true,
                    edit_tool_active,
                    shortcut_hint_active: true,
                }
                .plan();
                assert!(!hidden.chrome_visible);
                assert!(!hidden.zoom_pill);
                assert!(!hidden.preview_badge);
                assert!(!hidden.error_strip);
                assert!(!hidden.shortcut_hint);

                let revealed = OverlayInputs {
                    immersive_reveal: true,
                    ..OverlayInputs {
                        immersive: true,
                        immersive_reveal: false,
                        workspace,
                        has_image: true,
                        preview_only: true,
                        has_error: true,
                        edit_tool_active,
                        shortcut_hint_active: true,
                    }
                }
                .plan();
                assert!(revealed.chrome_visible, "top-edge pointer reveals chrome");
                assert_eq!(revealed.zoom_pill, workspace != Some(Workspace::Simple));
            }
        }
    }

    #[test]
    fn overlay_plan_presets_match_simple_and_browse_contracts() {
        let inputs = OverlayInputs {
            immersive: false,
            immersive_reveal: false,
            workspace: Some(Workspace::Simple),
            has_image: true,
            preview_only: true,
            has_error: true,
            edit_tool_active: true,
            shortcut_hint_active: true,
        };
        let simple = inputs.plan();
        assert!(!simple.zoom_pill);
        assert!(!simple.preview_badge);
        assert!(!simple.error_strip);
        assert!(!simple.shortcut_hint);
        assert!(!Workspace::Simple.layout().strip_visible);
        assert!(!Workspace::Simple.layout().tree_visible);

        let browse = OverlayInputs {
            workspace: Some(Workspace::Browse),
            ..inputs
        }
        .plan();
        assert!(browse.chrome_visible);
        assert!(browse.zoom_pill);
        assert!(browse.error_strip);
        assert!(!browse.preview_badge);
        assert!(
            !browse.shortcut_hint,
            "浏览 shows no persistent or tool shortcut hint over pixels"
        );
    }

    #[test]
    fn titlebar_subtitle_and_strip_summary_separate_short_and_long_stats() {
        let subtitle =
            titlebar_subtitle(Some((6000, 4000, "JPEG", "12.5 MB", None)), Some((3, 42)));
        assert_eq!(subtitle, "6000 × 4000 · JPEG · 12.5 MB · 3/42");
        assert!(!subtitle.contains("未显示"));
        assert!(!subtitle.contains("子文件夹"));
        assert!(!subtitle.contains("个文件夹"));

        let anim = titlebar_subtitle(Some((800, 600, "GIF", "4 MB", Some(12))), None);
        assert_eq!(
            anim,
            format!(
                "800 × 600 · GIF · 4 MB{}",
                crate::fmt!(" · {frames} 帧", frames = 12)
            )
        );
        assert_eq!(
            titlebar_subtitle(None, Some((0, 5))),
            format!("{} · 0/5", crate::i18n::tr("未打开图片"))
        );

        let stats = StripScanStats {
            images: 42,
            folders: 3,
            subfolders: 7,
            skipped_unsupported: 4,
            unreadable_dirs: 1,
        };
        let summary = strip_scan_summary(stats, ScanScope::Folder);
        assert!(crate::i18n::contains_any(&summary, "42 张", "42 images"));
        assert!(crate::i18n::contains_any(
            &summary,
            "3 个文件夹",
            "3 folders"
        ));
        assert!(crate::i18n::contains_any(
            &summary,
            "4 个未显示",
            "4 hidden"
        ));
        assert!(crate::i18n::contains_any(
            &summary,
            "1 个目录不可读",
            "1 unreadable"
        ));
        assert!(crate::i18n::contains_any(
            &summary,
            "7 个子文件夹未扫描",
            "7 more subfolders"
        ));
        // Recursive scope hides the "unscanned subfolders" suffix.
        assert!(!crate::i18n::contains_any(
            &strip_scan_summary(stats, ScanScope::Recursive),
            "子文件夹未扫描",
            "subfolders not scanned"
        ));
        assert_eq!(
            strip_scan_summary(StripScanStats::default(), ScanScope::Folder),
            crate::i18n::tr("没有支持的图片")
        );
    }

    #[test]
    fn channel_cycle_isolates_framebuffer_pixels_and_restores_rgb() {
        let dir = temp_dir("inspect-channel");
        let cache_root = temp_dir("inspect-channel-cache");
        let source = dir.join("photo.jpg");
        write_test_jpeg(&source, 64, 48, image::Rgb([200, 100, 50]));
        let cache = IngestCache::new(&cache_root);

        let mut state = ShellState::new(Profile::Default);
        // Without an image the channel cycle is a no-op.
        assert_eq!(state.channel(), Channel::Rgb);
        assert!(!state.apply(Command::CycleChannel));
        assert_eq!(state.channel(), Channel::Rgb);

        state.set_canvas(320, 240, 1.0);
        state.open_image_sync(&source, &cache).unwrap();
        assert!(state.render_frame().is_some());
        let raw = state.framebuffer.pixel(160, 120).unwrap();
        assert!(raw[0] > 150 && raw[1] > 60 && raw[2] < 100, "{raw:?}");

        let expected = [
            (Channel::Red, [200, 200, 200, 255]),
            (Channel::Green, [100, 100, 100, 255]),
            (Channel::Blue, [50, 50, 50, 255]),
            (Channel::Alpha, [255, 255, 255, 255]),
            (Channel::Luma, [124, 124, 124, 255]),
        ];
        for (channel, pixel) in expected {
            assert!(state.apply(Command::CycleChannel));
            assert_eq!(state.channel(), channel);
            assert!(state.render_frame().is_some());
            assert_eq!(state.framebuffer.pixel(160, 120), Some(pixel));
        }
        // One more step returns to the unmodified RGB frame.
        assert!(state.apply(Command::CycleChannel));
        assert_eq!(state.channel(), Channel::Rgb);
        assert!(state.render_frame().is_some());
        assert_eq!(state.framebuffer.pixel(160, 120), Some(raw));

        // Minimap raster and magnifier sampling read the installed image.
        let (rgba, w, h) = state.minimap_raster(64).expect("overview raster");
        assert!(w <= 64 && h <= 64 && rgba.len() == (w * h * 4) as usize);
        let grid = state
            .sample_pixels(32, 24, 5, None)
            .expect("magnifier grid");
        assert_eq!((grid.width, grid.height), (5, 5));
        assert_eq!(grid.pixel_at(32, 24), Some([200, 100, 50, 255]));

        // Click-to-jump centres the viewport and clamps to the pannable range.
        state.viewport.zoom = 8.0;
        state.viewport.center_x = 32.0;
        state.viewport.center_y = 24.0;
        assert!(state.jump_to_image_point(1.0, 1.0));
        assert_eq!(
            (state.viewport.center_x, state.viewport.center_y),
            (20.0, 15.0)
        );
        assert!(state.jump_to_image_point(63.0, 47.0));
        assert_eq!(
            (state.viewport.center_x, state.viewport.center_y),
            (44.0, 33.0)
        );

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cache_root).unwrap();
    }

    /// Solid prepared fixture with arbitrary dimensions and colour (VIEW-03).
    fn prepared_solid(tag: &str, width: u32, height: u32, color: [u8; 4]) -> PathBuf {
        let dir = temp_dir(tag);
        let tile_size = 512_u32;
        let manifest = serde_json::json!({
            "image_w": width,
            "image_h": height,
            "tile_size": tile_size,
            "overview_w": 8,
            "overview_h": 8,
            "overview_file": "overview.png",
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        let mut overview = Vec::with_capacity(8 * 8 * 4);
        for _ in 0..(8 * 8) {
            overview.extend_from_slice(&color);
        }
        image::RgbaImage::from_raw(8, 8, overview)
            .unwrap()
            .save(dir.join("overview.png"))
            .unwrap();
        for ty in 0..height.div_ceil(tile_size) {
            for tx in 0..width.div_ceil(tile_size) {
                let tw = (width - tx * tile_size).min(tile_size);
                let th = (height - ty * tile_size).min(tile_size);
                let mut pixels = Vec::with_capacity(tw as usize * th as usize * 4);
                for _ in 0..(tw * th) {
                    pixels.extend_from_slice(&color);
                }
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), pixels).unwrap();
            }
        }
        dir
    }

    fn install_compare_from_dir(state: &mut ShellState, dir: &Path, path: PathBuf) {
        let quota_bytes = state.budget.tile_cache_mb as usize * 1024 * 1024;
        let (prepared, info, _) = load_prepared(dir, quota_bytes).unwrap();
        state.install_compare(path, info, prepared);
    }

    #[test]
    fn compare_view_composes_different_sizes_and_synchronizes_viewport() {
        let a_dir = prepared_solid("cmp-a", 1024, 1024, [10, 20, 30, 255]);
        let b_dir = prepared_solid("cmp-b", 512, 1024, [200, 100, 50, 255]);
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(400, 200, 1.0);
        state.open_prepared(&a_dir).unwrap();
        install_compare_from_dir(&mut state, &b_dir, b_dir.join("b.png"));

        // Shared zoom/rotation/centre clamped for B's narrower bounds.
        state.viewport.zoom = 0.4;
        state.viewport.center_x = 256.0;
        state.viewport.center_y = 512.0;
        state.viewport.rotation = peekaboo_core::Rotation::Cw90;
        state.mark_compare_dirty();
        assert!(state.render_frame().is_some());
        let b_vp = state.compare_viewport().unwrap();
        assert_eq!(b_vp.zoom, state.viewport.zoom);
        assert_eq!(b_vp.rotation, state.viewport.rotation);
        assert_eq!((b_vp.center_x, b_vp.center_y), (256.0, 512.0));

        // Split 50 %: left half shows A, right half shows B at the same zoom.
        assert_eq!(state.framebuffer.pixel(180, 100), Some([10, 20, 30, 255]));
        assert_eq!(state.framebuffer.pixel(250, 100), Some([200, 100, 50, 255]));

        // Keyboard slider shortcuts move the split by 5 % and clamp at both ends.
        assert!(state.apply(Command::CompareSplitRight));
        assert!((state.compare_split() - 0.55).abs() < 1e-6);
        assert!(state.apply(Command::CompareSplitLeft));
        assert!((state.compare_split() - 0.5).abs() < 1e-6);

        // Side-by-side: each pane shows its own image centred; the 2 px gap is background.
        assert_eq!(state.cycle_compare_mode(), CompareMode::SideBySide);
        state.mark_compare_dirty();
        assert!(state.render_frame().is_some());
        assert_eq!(state.framebuffer.pixel(99, 100), Some([10, 20, 30, 255]));
        assert_eq!(state.framebuffer.pixel(300, 100), Some([200, 100, 50, 255]));
        assert_eq!(state.framebuffer.pixel(199, 100), Some([5, 5, 6, 255]));
        assert_eq!(state.framebuffer.pixel(200, 100), Some([5, 5, 6, 255]));
        // Both sides share zoom and rotation even when their sizes differ.
        assert_eq!(state.compare_viewport().unwrap().zoom, state.viewport.zoom);
        assert_eq!(
            state.compare_viewport().unwrap().rotation,
            state.viewport.rotation
        );

        std::fs::remove_dir_all(&a_dir).unwrap();
        std::fs::remove_dir_all(&b_dir).unwrap();
    }

    #[test]
    fn compare_identical_images_zero_size_split_and_diff_highlight() {
        let a_dir = prepared_solid("cmp-same-a", 64, 64, [10, 20, 30, 255]);
        let same_dir = prepared_solid("cmp-same-b", 64, 64, [10, 20, 30, 255]);
        let diff_dir = prepared_solid("cmp-diff-b", 64, 64, [200, 100, 50, 255]);
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(200, 100, 1.0);
        state.open_prepared(&a_dir).unwrap();
        install_compare_from_dir(&mut state, &same_dir, same_dir.join("same.png"));

        // Diff highlight on identical images never changes a pixel.
        assert!(state.toggle_compare_diff());
        assert!(state.render_frame().is_some());
        assert_eq!(state.framebuffer.pixel(100, 50), Some([10, 20, 30, 255]));

        // Swap in a different B: only the differing visible pixels are tinted.
        install_compare_from_dir(&mut state, &diff_dir, diff_dir.join("diff.png"));
        state.set_compare_split(0.5);
        assert!(state.render_frame().is_some());
        let a_side = state.framebuffer.pixel(75, 50).unwrap();
        let b_side = state.framebuffer.pixel(125, 50).unwrap();
        let accent = crate::compare::DIFF_HIGHLIGHT_ACCENT;
        assert_ne!(&a_side[..3], &[10, 20, 30]);
        assert_ne!(&b_side[..3], &[200, 100, 50]);
        assert!(
            a_side[0] > 10 && a_side[0] <= accent[0],
            "a_side={a_side:?}"
        );
        assert!(
            b_side[2] > 50 && b_side[2] <= accent[2],
            "b_side={b_side:?}"
        );

        // Zero-size A or B side from split = 0.0 / 1.0 (no panic, no partial tint).
        assert!(!state.toggle_compare_diff());
        state.set_compare_split(0.0);
        assert!(state.render_frame().is_some());
        assert_eq!(state.framebuffer.pixel(100, 50), Some([200, 100, 50, 255]));
        state.set_compare_split(1.0);
        assert!(state.render_frame().is_some());
        assert_eq!(state.framebuffer.pixel(100, 50), Some([10, 20, 30, 255]));
        state.clear_compare();
        assert!(!state.compare_active());
        assert!(state.render_frame().is_some());

        std::fs::remove_dir_all(&a_dir).unwrap();
        std::fs::remove_dir_all(&same_dir).unwrap();
        std::fs::remove_dir_all(&diff_dir).unwrap();
    }

    /// M1-30: the shell produces a pure prefetch plan and backfill is epoch-gated and
    /// bounded by the renderer's keep ring.
    #[test]
    fn prefetch_plan_and_epoch_gated_backfill_are_bounded() {
        let dir = prepared_solid("prefetch", 2048, 2048, [40, 80, 120, 255]);
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(400, 300, 1.0);
        state.open_prepared(&dir).unwrap();
        state.viewport.zoom = 3.0;
        state.viewport.center_x = 1024.0;
        state.viewport.center_y = 1024.0;
        let dirty = state.render_frame();
        assert_eq!(
            dirty,
            PixelRect::full(400, 300),
            "first frame paints canvas"
        );

        let request = state
            .prefetch_tile_plan()
            .expect("background prefetch request");
        assert_eq!(request.dir, dir);
        assert!(!request.plan.is_empty());
        assert!(request.plan.len() <= 8);
        let (tx, ty) = request.plan[0];
        let (x, y) = request.grid.tile_origin(tx, ty);
        let (w, h) = request.grid.tile_dims(tx, ty);
        let tile = TileData {
            x,
            y,
            width: w,
            height: h,
            rgba: vec![[40_u8, 80, 120, 255]; w as usize * h as usize]
                .concat()
                .into(),
        };
        assert!(
            !state.backfill_prefetched_tile(request.epoch + 1, tx, ty, tile.clone()),
            "stale epoch must be discarded"
        );
        assert!(state.backfill_prefetched_tile(request.epoch, tx, ty, tile));
        assert!(
            !state.backfill_prefetched_tile(
                request.epoch,
                0,
                0,
                TileData {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                    rgba: vec![0; w as usize * h as usize].into(),
                }
            ),
            "out-of-ring backfill must be rejected"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edit_workbench_supports_rotate_flip_reorder_toggle_remove_and_undo() {
        let mut state = ShellState::new(Profile::Lean);
        state.info = Some(test_image_info(200, 100));
        assert!(state.add_edit_rotate(90).is_ok());
        assert!(
            state
                .add_edit_flip(peekaboo_core::EditFlipAxis::Horizontal)
                .is_ok()
        );
        assert!(state.add_edit_rotate(45).is_err());
        assert_eq!(state.edit_entries().len(), 2);
        assert_eq!(state.all_edit_ops().len(), 2);

        // Toggle visibility without removing the entry.
        assert!(state.toggle_edit_entry(0));
        assert!(!state.edit_entries()[0].enabled);
        assert_eq!(
            state.all_edit_ops(),
            vec![EditOp::Flip {
                axis: peekaboo_core::EditFlipAxis::Horizontal
            }]
        );
        assert!(state.toggle_edit_entry(0));

        // Reorder and remove are single undoable steps across the whole stack.
        assert!(state.move_edit_entry(0, 1));
        assert!(matches!(state.all_edit_ops()[0], EditOp::Flip { .. }));
        assert!(state.remove_edit_entry(1));
        assert_eq!(state.all_edit_ops().len(), 1);
        assert!(state.undo_edit());
        assert_eq!(state.all_edit_ops().len(), 2);
        assert!(state.redo_edit());
        assert_eq!(state.all_edit_ops().len(), 1);
        let mut undone = 0;
        while state.undo_edit() {
            undone += 1;
        }
        assert!(undone >= 6);
        assert!(!state.edits_active());
    }
}
