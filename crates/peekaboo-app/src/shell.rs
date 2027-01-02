//! GPUI shell: window, toolbar, info sidebar and discoverable shortcuts.
//!
//! The shell is a view layer only. It owns the core [`Framebuffer`] and core [`Viewport`]
//! (through [`ShellState`]), paints the framebuffer through a GPUI `RenderImage`, and
//! forwards key presses and toolbar clicks to core viewport operations.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    AnyElement, App, Application, Bounds, ClickEvent, ClipboardItem, Context, ExternalPaths,
    FocusHandle, FontWeight, KeyBinding, KeyDownEvent, Menu, MenuItem, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, PathPromptOptions, Pixels, Point, Render, RenderImage,
    ScrollDelta, ScrollHandle, ScrollWheelEvent, SystemMenuType, TitlebarOptions, Window,
    WindowBounds, WindowHandle, WindowOptions, canvas, div, hsla, img, point, prelude::*, px, rgb,
    size,
};
use image::{Frame, ImageBuffer, Rgba};
use peekaboo_core::compare_view::{CompareConfig, CompareMode, split_fraction_from_x, split_x};
use peekaboo_core::{
    BrowseContext, BrowseFilter, BrowseView, Channel, DEFAULT_INDEX_FILE, DecodeLimits, EditRect,
    GUI_HISTOGRAM_MAX_TILES, GUI_HISTOGRAM_STRIDE, Histogram, ImageInfoV1, Index, IngestCache,
    IngestFirstFrame, L1_DWELL, L2_DWELL, MAGNIFIER_CELL_LOGICAL, MAGNIFIER_DEFAULT_SIZE,
    MINIMAP_MAX_EDGE, PREFETCH_PREVIEW_MAX_EDGE, PixelGrid, PixelRect, PreparedImage, RedactColor,
    SortMode, StripScan, StripScanStats, ThumbnailStrip, TravelDirection, default_cache_root,
    histogram_tiles_sampled, ingest_first_frame, ingest_first_frame_with_preview, magnifier_patch,
    minimap_layout, read_exif,
};

use crate::agent::{self, AgentRequest, EditPlan, PlanAction};
use crate::animation::{AnimationState, FrameCache, MAX_CACHED_FRAMES, PLAYBACK_INTERVAL_MS};
use crate::bgremove::{self, BackgroundFill, BgRemoveMetrics, BgRemoveRequest};
use crate::browse_wall::{
    BrowseWall, WALL_CELL_H, WALL_CELL_W, WALL_PREVIEW_PX, WALL_THUMB_BUDGET, WALL_THUMB_PX,
    WallRelease, enrich_paths,
};
use crate::canvas_layout::CanvasLayout;
use crate::codec_bridge;
use crate::compare::{CompareLaunch, CompareSummary};
use crate::context_menu::{self, ContextMenuAction, ContextMenuTarget};
use crate::edit_export;
use crate::frame_coalesce::{FrameCoalescer, FrameDecision, average_per_sec};
#[cfg(target_os = "macos")]
use crate::macos_imageio;
use crate::neighbour_prefetch::NeighbourPrefetch;
use crate::parent_dir;
use crate::pinch;
use crate::plugins;
use crate::retouch::{self, RetouchControl, RetouchMode, RetouchRequest};
use crate::scan_cache::{CachedScan, ScanCache, ScanKey, SpotlightCache};
use crate::settings::{self, SettingsSection};
use crate::source_tree::{SourceTree, TreeRow};
use crate::state::zoom_factor_from_magnification;
use crate::state::{
    Command, Grouping, OverlayInputs, ScanScope, ScrollMode, ShellState, StripPosition, Workspace,
    platform_key_label, primary_mod_label, scroll_navigation_step, shift_primary_mod_label,
    shortcuts, strip_scan_summary, titlebar_subtitle, zoom_factor_from_scroll,
};
use crate::theme;
use crate::thumb_pipeline::{
    InsertOutcome, MAX_INFLIGHT_THUMB_DECODES, ThumbKey, ThumbPipeline, render_image_from_rgba,
};
use crate::tile_prefetch::TilePrefetch;
use crate::upscale::{self, UpscaleMetrics, UpscaleMode, UpscaleRequest};
use crate::welcome;

/// Thumbnails rendered beyond the visible strip window on each side.
const STRIP_OVERSCAN: usize = 2;
/// Height of the browsing wall's view/search header (BRW-01).
const WALL_HEADER_H: f32 = 48.0;
/// Minimap overlay box in logical px (VIEW-02); its raster is capped at MINIMAP_MAX_EDGE.
const MINIMAP_BOX_W: f32 = MINIMAP_MAX_EDGE as f32;
const MINIMAP_BOX_H: f32 = 144.0;
/// Transient first-run shortcut hint lifetime; cleared as soon as an image opens.
const FIRST_RUN_HINT_DURATION: Duration = Duration::from_secs(10);
/// Grace period keeping immersive chrome reachable after the pointer leaves the top edge.
const IMMERSIVE_REVEAL_HOLD: Duration = Duration::from_millis(1600);

mod menu_actions {
    use gpui::actions;

    actions!(
        peekaboo,
        [
            MenuHide,
            MenuQuit,
            MenuOpen,
            MenuOpenFolder,
            MenuExportCopy,
            MenuCopyImage,
            MenuCopyPath,
            MenuCopyColor,
            MenuRevealInFinder,
            MenuPrint,
            MenuPrintActualSize,
            MenuPrintLayout,
            MenuCloseWindow,
            MenuUndo,
            MenuRedo,
            MenuCrop,
            MenuMosaic,
            MenuRedact,
            MenuClearEdits,
            MenuZoomIn,
            MenuZoomOut,
            MenuFit,
            MenuActualSize,
            MenuRotate,
            MenuPrevImage,
            MenuNextImage,
            MenuToggleInfo,
            MenuToggleStrip,
            MenuOpenSettings,
            MenuMinimize,
            MenuFullscreen,
            MenuToggleSlideshow,
            MenuWorkspaceSimple,
            MenuWorkspaceBrowse,
            MenuWorkspaceWall,
            MenuToggleSourceTree,
            MenuAnimationToggle,
            MenuAnimationPrev,
            MenuAnimationNext,
            MenuOpenPalette,
            MenuCheckRelease
        ]
    );
}

pub use menu_actions::{
    MenuActualSize, MenuAnimationNext, MenuAnimationPrev, MenuAnimationToggle, MenuCheckRelease,
    MenuClearEdits, MenuCloseWindow, MenuCopyColor, MenuCopyImage, MenuCopyPath, MenuCrop,
    MenuExportCopy, MenuFit, MenuFullscreen, MenuHide, MenuMinimize, MenuMosaic, MenuNextImage,
    MenuOpen, MenuOpenFolder, MenuOpenPalette, MenuOpenSettings, MenuPrevImage, MenuPrint,
    MenuPrintActualSize, MenuPrintLayout, MenuQuit, MenuRedact, MenuRedo, MenuRevealInFinder,
    MenuRotate, MenuToggleInfo, MenuToggleSlideshow, MenuToggleSourceTree, MenuToggleStrip,
    MenuUndo, MenuWorkspaceBrowse, MenuWorkspaceSimple, MenuWorkspaceWall, MenuZoomIn, MenuZoomOut,
};

/// Key bindings for menu items. GPUI derives each menu item's displayed shortcut from
/// these bindings and dispatches the action before `on_key_down`, so `secondary-*` combos
/// are handled by the menu action handlers (not duplicated in `on_key_down`).
pub(crate) fn menu_key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("secondary-o", MenuOpen, None),
        KeyBinding::new("secondary-shift-o", MenuOpenFolder, None),
        KeyBinding::new("secondary-e", MenuExportCopy, None),
        KeyBinding::new("secondary-c", MenuCopyImage, None),
        KeyBinding::new("secondary-shift-c", MenuCopyPath, None),
        KeyBinding::new("secondary-alt-c", MenuCopyColor, None),
        KeyBinding::new("secondary-shift-r", MenuRevealInFinder, None),
        KeyBinding::new("secondary-p", MenuPrint, None),
        KeyBinding::new("secondary-shift-p", MenuPrintActualSize, None),
        KeyBinding::new("secondary-alt-p", MenuPrintLayout, None),
        KeyBinding::new("secondary-w", MenuCloseWindow, None),
        KeyBinding::new("secondary-q", MenuQuit, None),
        KeyBinding::new("secondary-h", MenuHide, None),
        KeyBinding::new("secondary-z", MenuUndo, None),
        KeyBinding::new("secondary-shift-z", MenuRedo, None),
        KeyBinding::new("secondary-=", MenuZoomIn, None),
        KeyBinding::new("secondary-+", MenuZoomIn, None),
        KeyBinding::new("secondary--", MenuZoomOut, None),
        KeyBinding::new("secondary-0", MenuFit, None),
        KeyBinding::new("secondary-1", MenuActualSize, None),
        KeyBinding::new("secondary-r", MenuRotate, None),
        KeyBinding::new("secondary-b", MenuToggleInfo, None),
        KeyBinding::new("secondary-m", MenuMinimize, None),
        KeyBinding::new("ctrl-secondary-f", MenuFullscreen, None),
        KeyBinding::new("secondary-,", MenuOpenSettings, None),
        // ⌥1 / ⌥2 / ⌥3 switch workspace presets; ⌘1 stays bound to 1:1 actual size.
        KeyBinding::new("alt-1", MenuWorkspaceSimple, None),
        KeyBinding::new("alt-2", MenuWorkspaceBrowse, None),
        KeyBinding::new("alt-3", MenuWorkspaceWall, None),
        KeyBinding::new("alt-t", MenuToggleSourceTree, None),
        KeyBinding::new("alt-space", MenuAnimationToggle, None),
        KeyBinding::new("alt-left", MenuAnimationPrev, None),
        KeyBinding::new("alt-right", MenuAnimationNext, None),
        KeyBinding::new("?", MenuOpenPalette, None),
        KeyBinding::new("secondary-alt-u", MenuCheckRelease, None),
    ]
}

/// Native menu bar layout. Index 0 is the macOS application menu; naming the last
/// menu `"Window"` lets GPUI register it with `setWindowsMenu:` so macOS manages windows.
pub(crate) fn app_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "Peekaboo".into(),
            items: vec![
                MenuItem::action(crate::i18n::tr("设置…"), MenuOpenSettings),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("隐藏 Peekaboo"), MenuHide),
                MenuItem::separator(),
                MenuItem::os_submenu(crate::i18n::tr("服务"), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("退出 Peekaboo"), MenuQuit),
            ],
        },
        Menu {
            name: crate::i18n::tr("文件").into(),
            items: vec![
                MenuItem::action(crate::i18n::tr("打开图片或文件夹…"), MenuOpen),
                MenuItem::action(crate::i18n::tr("打开文件夹…"), MenuOpenFolder),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("导出编辑副本…"), MenuExportCopy),
                MenuItem::action(crate::i18n::tr("复制图片"), MenuCopyImage),
                MenuItem::action(crate::i18n::tr("复制路径"), MenuCopyPath),
                MenuItem::action(crate::i18n::tr("复制颜色 (#rrggbb)"), MenuCopyColor),
                MenuItem::action(crate::i18n::tr("在文件管理器中显示"), MenuRevealInFinder),
                MenuItem::action(crate::i18n::tr("打印…"), MenuPrint),
                MenuItem::action(crate::i18n::tr("按实际大小打印…"), MenuPrintActualSize),
                MenuItem::action(crate::i18n::tr("打印布局…"), MenuPrintLayout),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("关闭窗口"), MenuCloseWindow),
            ],
        },
        Menu {
            name: crate::i18n::tr("编辑").into(),
            items: vec![
                MenuItem::action(crate::i18n::tr("撤销"), MenuUndo),
                MenuItem::action(crate::i18n::tr("重做"), MenuRedo),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("裁剪"), MenuCrop),
                MenuItem::action(crate::i18n::tr("马赛克"), MenuMosaic),
                MenuItem::action(crate::i18n::tr("黑条遮挡"), MenuRedact),
                MenuItem::action(crate::i18n::tr("清除全部编辑"), MenuClearEdits),
            ],
        },
        Menu {
            name: crate::i18n::tr("图像").into(),
            items: vec![
                MenuItem::action(crate::i18n::tr("放大"), MenuZoomIn),
                MenuItem::action(crate::i18n::tr("缩小"), MenuZoomOut),
                MenuItem::action(crate::i18n::tr("适应窗口"), MenuFit),
                MenuItem::action(crate::i18n::tr("实际大小 (1:1)"), MenuActualSize),
                MenuItem::action(crate::i18n::tr("顺时针旋转"), MenuRotate),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("播放 / 暂停动画"), MenuAnimationToggle),
                MenuItem::action(crate::i18n::tr("上一帧"), MenuAnimationPrev),
                MenuItem::action(crate::i18n::tr("下一帧"), MenuAnimationNext),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("上一张图片"), MenuPrevImage),
                MenuItem::action(crate::i18n::tr("下一张图片"), MenuNextImage),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("显示 / 收起信息栏"), MenuToggleInfo),
                MenuItem::action(crate::i18n::tr("显示 / 收起缩略图栏"), MenuToggleStrip),
            ],
        },
        Menu {
            // macOS `setWindowsMenu:` requires the literal title "Window"; other
            // platforms use a localised title matching the rest of the menu bar.
            name: if cfg!(target_os = "macos") {
                "Window".into()
            } else {
                crate::i18n::tr("窗口").into()
            },
            items: vec![
                MenuItem::action(crate::i18n::tr("简洁工作区"), MenuWorkspaceSimple),
                MenuItem::action(crate::i18n::tr("浏览工作区"), MenuWorkspaceBrowse),
                MenuItem::action(crate::i18n::tr("图墙工作区"), MenuWorkspaceWall),
                MenuItem::action(crate::i18n::tr("显示 / 收起目录树"), MenuToggleSourceTree),
                MenuItem::separator(),
                MenuItem::action(crate::i18n::tr("最小化"), MenuMinimize),
                MenuItem::action(crate::i18n::tr("进入 / 退出全屏"), MenuFullscreen),
                MenuItem::action(crate::i18n::tr("幻灯片播放 / 退出"), MenuToggleSlideshow),
            ],
        },
        Menu {
            name: crate::i18n::tr("帮助").into(),
            items: vec![
                MenuItem::action(crate::i18n::tr("快捷键与命令…"), MenuOpenPalette),
                MenuItem::action(crate::i18n::tr("检查更新…"), MenuCheckRelease),
            ],
        },
    ]
}

/// Active canvas editing tool (EDIT-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditTool {
    Crop,
    Mosaic,
    Redact(RedactColor),
}

/// Open right-click context menu and the item it was opened on (UXH-08).
struct ContextMenuState {
    target: ContextMenuTarget,
    origin: (f32, f32),
    path: Option<PathBuf>,
}

/// Explicit, user-initiated release status lookup (UXH-03); no background timer.
enum ReleaseNotice {
    Pending,
    Ready(peekaboo_url::ReleaseStatus),
}

/// Upper bound for one local OCR run (Vision's first model load can take a few seconds).
const OCR_TIMEOUT: Duration = Duration::from_secs(120);

/// State of the local OCR sidecar for the currently opened image.
enum OcrPanelState {
    Idle,
    Running,
    Ready(plugins::OcrResult),
    Error(String),
}

/// State of one local AI retouch request (PLUG-03).
enum RetouchPanelState {
    Idle,
    Running(Arc<RetouchControl>),
    Ready { output: PathBuf, bytes: u64 },
    Error(String),
}

/// State of one local AI chat-edit plan (PLUG-04).
enum AgentPanelState {
    Idle,
    Running(Arc<AtomicBool>),
    Ready(EditPlan),
    Error(String),
}

/// State of one on-demand upscale/denoise/deblur run (M4-02).
enum UpscalePanelState {
    Idle,
    Running(Arc<RetouchControl>),
    Ready {
        output: PathBuf,
        metrics: UpscaleMetrics,
    },
    Error(String),
}

/// State of one on-demand background removal run (M4-03).
enum BgRemovePanelState {
    Idle,
    Running(Arc<RetouchControl>),
    Ready {
        output: PathBuf,
        metrics: BgRemoveMetrics,
    },
    Error(String),
}

/// Launches the GPUI shell, optionally opening a prepared tile directory, a folder strip
/// and/or a source image file.
pub fn run(args: crate::Args) -> Result<(), Box<dyn Error>> {
    let crate::Args {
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
    } = args;
    let mut state = ShellState::new(profile);
    state.set_compare_config(CompareConfig {
        mode: compare.mode,
        split: compare.split,
        diff: compare.diff,
    });
    if debug {
        state.set_show_debug(true);
    }
    state.apply_view_config(view);
    // Persisted preferences fill in anything the CLI did not override (UX-01).
    let loaded_prefs = crate::prefs::Preferences::load();
    if let Some(warning) = &loaded_prefs.warning {
        eprintln!("peekaboo-gui: {warning}");
    }
    let resolved = loaded_prefs
        .prefs
        .resolve(&crate::prefs::CliOverrides::from(view));
    state.set_strip_visible(resolved.strip_visible);
    state.set_strip_position(resolved.strip_position);
    state.set_scroll_mode(resolved.scroll_mode);
    state.set_scan_scope(resolved.scan_scope);
    state.set_grouping(resolved.grouping);
    state.set_zoom_bounds(resolved.zoom_min_pct, resolved.zoom_max_pct);
    state.set_zoom_step(resolved.zoom_step_pct as f32 / 100.0);
    state.set_sidebar_visible(resolved.sidebar_visible);
    let initial_prefs = loaded_prefs.prefs;
    crate::i18n::set_language(initial_prefs.language());
    state.always_apply_color = initial_prefs.always_apply_color.unwrap_or(false);
    state.hdr_tone_map = initial_prefs.hdr_tone_map.unwrap_or(false);
    state.rendering_intent =
        rendering_intent.unwrap_or_else(|| initial_prefs.color_rendering_intent());
    state.low_data = initial_prefs.low_data.unwrap_or(false);
    let saved_bounds = resolved.window_bounds;
    let open_settings = view.open_settings;
    // M1-23: no prepared/EXIF/histogram work before the window exists. `--cache-dir`
    // is handed to `ShellView` and loaded on a background executor after `open_window`.
    let initial_prepared_dir = cache_dir;
    let initial_image_expected =
        initial_prepared_dir.is_some() || open_path.as_ref().is_some_and(|path| path.is_file());
    if let Some(dir) = &folder {
        state.set_folder(dir);
    }
    if let Some(path) = open_path {
        if path.is_file() {
            state.set_pending_open(path);
        } else {
            state.set_selected_path(path);
        }
    }
    let cache = if no_cache || std::env::var_os("PEEKABOO_NO_CACHE").is_some() {
        IngestCache::ephemeral()
    } else {
        IngestCache::default_location().unwrap_or_else(|_| IngestCache::ephemeral())
    };
    let os_open_paths: Arc<std::sync::Mutex<Vec<PathBuf>>> = Arc::default();
    let app = Application::new();
    {
        let queue = Arc::clone(&os_open_paths);
        app.on_open_urls(move |urls| {
            let mut queue = queue.lock().expect("os open queue lock");
            for url in urls {
                if let Some(path) = file_url_to_path(&url) {
                    queue.push(path);
                }
            }
        });
    }
    app.run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        {
            cx.on_app_quit(|_cx| async {
                crate::pinch::uninstall();
            })
            .detach();
        }

        cx.bind_keys(menu_key_bindings());
        cx.set_menus(app_menus());

        let bounds = saved_bounds
            .filter(crate::prefs::WindowBounds::is_valid)
            .map(|b| Bounds::new(point(px(b.x), px(b.y)), size(px(b.width), px(b.height))))
            .unwrap_or_else(|| {
                Bounds::centered(
                    None,
                    size(px(theme::WINDOW_DEFAULT_W), px(theme::WINDOW_DEFAULT_H)),
                    cx,
                )
            });
        if bench.bare_window {
            let bare_started = bench.started_at.unwrap_or_else(Instant::now);
            if let Err(err) = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Peekaboo bare baseline".into()),
                        appears_transparent: true,
                        traffic_light_position: None,
                    }),
                    ..Default::default()
                },
                move |_window, cx| {
                    let created_at = Instant::now();
                    cx.new(|_cx| BareWindowView {
                        tracker: crate::startup::StartupTracker::new(
                            bare_started,
                            created_at,
                            false,
                            true,
                        ),
                    })
                },
            ) {
                eprintln!(
                    "{}",
                    crate::fmt!(
                        "peekaboo-gui: 无法创建基准窗口 (failed to create bare window): {err}",
                        err = err
                    )
                );
                std::process::exit(1);
            }
            cx.activate(true);
            return;
        }
        if let Err(err) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(crate::i18n::tr("秒看 — Peekaboo").into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            },
            |window, cx| {
                let os_open = Arc::clone(&os_open_paths);
                let process_started_at = bench.started_at.unwrap_or_else(Instant::now);
                if state.immersive() {
                    window.toggle_fullscreen();
                }
                if !crate::pinch::install(cx.to_async(), window) {
                    eprintln!("peekaboo-gui: could not install trackpad pinch bridge");
                }
                cx.new(|cx| {
                    let mut view = ShellView::new(
                        state,
                        cache,
                        initial_prepared_dir,
                        initial_image_expected,
                        process_started_at,
                        cx,
                    );
                    view.os_open_paths = Some(os_open);
                    view.prefs = initial_prefs;
                    view.slideshow =
                        crate::slideshow::Slideshow::new(view.prefs.slideshow_options());
                    view.slideshow_window = window.window_handle().downcast::<ShellView>();
                    view.refresh_palette(window, cx);
                    cx.observe_window_appearance(window, |this, window, cx| {
                        this.refresh_palette(window, cx);
                    })
                    .detach();
                    cx.observe_window_activation(window, |this, window, cx| {
                        if !window.is_window_active() {
                            this.on_slideshow_blur(cx);
                        }
                    })
                    .detach();
                    view.tree_visible = view.prefs.tree_visible.unwrap_or(false);
                    view.settings_open = open_settings;
                    view.immersive_toggle_at = if view.state.immersive() {
                        Some(Instant::now())
                    } else {
                        None
                    };
                    view.observe_window_bounds(window, cx);
                    view.focus_handle.focus(window);
                    view.bench = bench;
                    view.compare_launch = compare;
                    view.control = crate::control::ControlOptions { allow_ui_control };
                    if control_stdio {
                        view.spawn_control_channel(cx);
                    }
                    view
                })
            },
        ) {
            eprintln!(
                "{}",
                crate::fmt!(
                    "peekaboo-gui: 无法创建窗口 (failed to create window): {err}",
                    err = err
                )
            );
            std::process::exit(1);
        }
        cx.activate(true);
    });
    Ok(())
}

/// Writes one control-channel response line to stdout and flushes immediately,
/// so a piped agent sees the answer without waiting for process exit (VIEW-05).
fn write_control_response(response: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{response}");
    let _ = out.flush();
}

struct ShellView {
    state: ShellState,
    cache: IngestCache,
    /// Bumped for every requested image open so stale async results are ignored.
    open_epoch: u64,
    /// Source file currently being opened (prevents duplicate background work).
    opening_path: Option<PathBuf>,
    image: Option<Arc<RenderImage>>,
    /// Bounded ring of recently replaced canvas images. GPUI 0.2.2's Windows
    /// DirectX atlas takes an atlas texture slot out immediately on `drop_image`,
    /// so releasing an image still referenced by a cached/pending scene can panic
    /// in `directx_atlas.rs` `texture()`. Retiring a few generations keeps every
    /// live scene's atlas index occupied while bounding GPU memory to 4 frames.
    retired_images: VecDeque<Arc<RenderImage>>,
    /// Coalesces rapid dirty frames and records per-second upload/allocation bytes (M1-22).
    frames: FrameCoalescer,
    /// True while a deferred-upload notification timer is in flight.
    upload_flush_scheduled: bool,
    /// Opt-in synthetic pan benchmark driver (M1-22).
    bench: crate::BenchOptions,
    /// stdio control-channel permissions (VIEW-05): reads are free, view
    /// changes require `--allow-ui-control`.
    control: crate::control::ControlOptions,
    bench_started: bool,
    bench_started_at: Option<Instant>,
    /// Deferred `--cache-dir` directory loaded only after window creation (M1-23).
    initial_prepared_dir: Option<PathBuf>,
    initial_prepared_started: bool,
    startup: crate::startup::StartupTracker,
    strip_scroll: ScrollHandle,
    sidebar_scroll: ScrollHandle,
    /// Bounded decode queue, keyed failure state and single-copy BGRA strip textures.
    thumb_pipeline: ThumbPipeline,
    /// Bounded off-UI-thread neighbour-ring tile prefetch (M1-30).
    tile_prefetch: TilePrefetch,
    /// Layered neighbour-image prefetch state and dedicated quota bucket (M1-34).
    neighbour_prefetch: NeighbourPrefetch,
    /// Lazily opened index for zero-decode L0 neighbour metadata probes (M1-34).
    prefetch_index: Option<Arc<Index>>,
    prefetch_index_attempted: bool,
    /// Folder and scan scope for which a scan is already in flight (prevents duplicates).
    strip_requested: Option<(PathBuf, ScanScope)>,
    /// Bumped for every new folder scan so stale async results are ignored.
    strip_epoch: u64,
    /// Bounded path-list caches and explicit scan feedback (UX-07).
    scan_cache: ScanCache,
    spotlight_cache: SpotlightCache,
    scan_status: Option<String>,
    /// Prepared tile directory whose histogram is in flight (or already computed).
    histogram_requested: Option<PathBuf>,
    /// Bumped for every opened image so stale histogram results are ignored.
    histogram_epoch: u64,
    /// Scroll the selected thumbnail into view on the next frame.
    reveal_selection: bool,
    /// Window coordinates of the last mouse-down while dragging the canvas.
    drag_last: Option<Point<Pixels>>,
    /// Last pointer position in window logical pixels; anchors native pinch zoom.
    last_mouse_position: Option<Point<Pixels>>,
    /// Paths delivered via macOS LaunchServices / OS file association (`open -a`, Finder).
    os_open_paths: Option<Arc<std::sync::Mutex<Vec<PathBuf>>>>,
    /// Immersive chrome is revealed while the pointer hovers near the top edge.
    immersive_reveal: bool,
    /// Deadline after which immersive chrome hides again once the pointer leaves the top edge.
    immersive_reveal_hold_until: Option<Instant>,
    /// Expiry instant for the explicit `?` / first-run shortcut hint (UX-06).
    shortcuts_hint_until: Option<Instant>,
    /// Time of the last fullscreen toggle, used to ignore native transition frames.
    immersive_toggle_at: Option<Instant>,
    /// Accumulator for wheel/trackpad image navigation.
    scroll_accum: f32,
    /// Timestamp of the last image navigation step (debounces momentum scrolling).
    last_scroll_step: Option<Instant>,
    /// Local OCR sidecar state for the current image; reset when the image changes.
    ocr: OcrPanelState,
    /// Bumped for every OCR run/reset so stale results are ignored.
    ocr_epoch: u64,
    /// Cooperative cancel flag shared with the in-flight OCR child process.
    ocr_cancel: Arc<AtomicBool>,
    ocr_scroll: ScrollHandle,
    /// Last time the user copied the OCR plugin build command (drives button feedback).
    plugin_hint_copied_at: Option<Instant>,
    /// Locally declared packs shown in the sidebar; refreshed on sidebar open / 刷新.
    packs: plugins::PackDiscovery,
    packs_loaded: bool,
    /// Local AI retouch panel state for the current image (PLUG-03).
    retouch: RetouchPanelState,
    retouch_epoch: u64,
    retouch_mode: RetouchMode,
    retouch_prompt: String,
    retouch_prompt_focused: bool,
    /// Local AI chat-edit agent state for the current image (PLUG-04).
    agent: AgentPanelState,
    agent_epoch: u64,
    agent_instruction: String,
    agent_instruction_focused: bool,
    /// On-demand enhancement panel state (M4-02).
    upscale: UpscalePanelState,
    upscale_epoch: u64,
    upscale_mode: UpscaleMode,
    /// On-demand background removal panel state (M4-03).
    bgremove: BgRemovePanelState,
    bgremove_epoch: u64,
    bgremove_fill: BackgroundFill,
    /// Left source-navigation folder tree (BRW-02); `None` until a folder is open.
    source_tree: Option<SourceTree>,
    /// Whether the left source tree panel is shown; part of workspace presets.
    tree_visible: bool,
    /// 2D virtualised thumbnail wall (BRW-01); replaces the single-image canvas in 图墙.
    wall: BrowseWall,
    wall_scroll: ScrollHandle,
    /// Decoded wall thumbnails keyed by path, bounded by [`WALL_THUMB_BUDGET`].
    wall_thumbs: HashMap<PathBuf, Arc<RenderImage>>,
    wall_thumb_order: VecDeque<PathBuf>,
    wall_thumb_bytes: usize,
    wall_pending: HashSet<PathBuf>,
    wall_failed: HashSet<(PathBuf, u32)>,
    wall_preview: Option<(PathBuf, Arc<RenderImage>)>,
    wall_preview_pending: HashSet<PathBuf>,
    /// Lazily loaded persistent index for L0/L1 metadata enrichment and search.
    wall_index: Option<Arc<Index>>,
    wall_index_attempted: bool,
    /// Bumped on every wall source or view change so stale decodes are ignored.
    wall_epoch: u64,
    /// Timer arming hold-to-preview on a pressed wall cell.
    wall_hold_at: Option<Instant>,
    /// Saved browsing context while viewing a full-size image from the wall.
    wall_context: Option<BrowseContext>,
    /// Magnifier overlay (VIEW-02): off by default, toggled by `L`.
    magnifier_on: bool,
    /// Minimap overlay (VIEW-02): off by default, toggled by `O`.
    minimap_on: bool,
    /// Source pixel under the pointer while the magnifier is on.
    magnifier_center: Option<(u32, u32)>,
    /// Sampled pixel grid around `magnifier_center` (tiles only, no full frame).
    magnifier_grid: Option<PixelGrid>,
    /// Cached magnifier texture and the channel it was built for.
    magnifier_image: Option<(Channel, Arc<RenderImage>)>,
    /// Cached minimap texture keyed by `(source path, preview_only)`.
    minimap_image: Option<(String, bool, Arc<RenderImage>)>,
    /// A/B comparison launch options (VIEW-03): `path` is taken once A is open.
    compare_launch: CompareLaunch,
    /// B image path currently loading in the background (prevents duplicate loads).
    compare_pending: Option<PathBuf>,
    /// Bumped for every requested B image so stale async results are ignored.
    compare_epoch: u64,
    /// Core comparison summary for the compare badge (`None` until computed).
    compare_diff_summary: Option<CompareSummary>,
    /// Last background comparison failure shown in the compare badge.
    compare_diff_error: Option<String>,
    /// True while a background core comparison is in flight.
    compare_diff_inflight: bool,
    /// Bumped for every requested diff summary so stale results are ignored.
    compare_diff_epoch: u64,
    /// Last B load failure shown in the compare badge.
    compare_error: Option<String>,
    /// True while the split slider is being dragged.
    compare_drag: bool,
    /// Persisted user preferences (UX-01), saved when a persisted setting changes.
    prefs: crate::prefs::Preferences,
    /// Active runtime colour palette (UX-05); chrome widgets read only this value.
    palette: theme::Palette,
    /// Whether the settings dialog is open (UX-02); not persisted.
    settings_open: bool,
    /// Whether the narrow-width titlebar overflow menu is open; transient.
    titlebar_overflow_open: bool,
    /// Section shown in the settings dialog's content column.
    settings_section: SettingsSection,
    /// Throttles window-frame writes while the user is dragging a window edge.
    last_prefs_save: Option<Instant>,
    /// Last window frame seen by the bounds observer (initial frame is not saved).
    last_observed_bounds: Option<crate::prefs::WindowBounds>,
    /// Explicit non-destructive editing workbench mode (UXH-05).
    edit_mode: bool,
    /// Active editing tool (crop / mosaic drag selection).
    edit_tool: Option<EditTool>,
    /// Open right-click context menu (UXH-08).
    context_menu: Option<ContextMenuState>,
    /// Searchable shortcut / command palette (UXH-10).
    palette_open: bool,
    palette_query: String,
    palette_selected: usize,
    /// Explicit release status notice (UXH-03); only populated on user action.
    release_notice: Option<ReleaseNotice>,
    /// Selection rectangle in source-image pixels while dragging or awaiting Enter.
    edit_selection: Option<EditRect>,
    /// Framebuffer-space drag anchor while selecting with an edit tool.
    edit_drag_start: Option<(f32, f32)>,
    /// Export/edit status message shown in the sidebar.
    edit_message: Option<String>,
    export_in_flight: bool,
    /// Note shown when missing recent entries were pruned (OPEN-03).
    recent_note: Option<String>,
    /// Result of the last one-click cache purge (IDX-03).
    cache_note: Option<String>,
    /// 36 px recent-entry thumbnails decoded on the background executor (UX-04).
    recent_thumbs: HashMap<PathBuf, Arc<RenderImage>>,
    pending_recent_thumbs: HashSet<PathBuf>,
    failed_recent_thumbs: HashSet<PathBuf>,
    /// External file drag over the welcome panel (UX-04).
    drop_active: bool,
    last_drop_move: Instant,
    /// Explicit confirmation before erasing the recent list (UX-04).
    confirm_clear_recent: bool,
    /// Playback state for animated sources (GIF/WebP/APNG); static sources have total 0.
    animation: AnimationState,
    /// Bounded LRU of decoded animation frame proxies (FMT-04).
    animation_cache: FrameCache,
    /// Last bounds reported by the laid-out canvas element (M1-28).
    canvas_layout: Option<CanvasLayout>,
    /// Shared with the layout probe so identical bounds do not re-notify.
    canvas_layout_seen: Arc<std::sync::Mutex<Option<CanvasLayout>>>,
    /// Canvas origin in window logical pixels and physical scale for pointer mapping.
    canvas_origin_x: f32,
    canvas_origin_y: f32,
    canvas_scale: f32,
    canvas_fb_w: u32,
    canvas_fb_h: u32,
    /// Full-screen slideshow playback state (BRW-04).
    slideshow: crate::slideshow::Slideshow,
    /// Whether slideshow entered immersive fullscreen itself (so exit restores it).
    slideshow_entered_fullscreen: bool,
    /// Owner window handle for timer-driven fullscreen exit.
    slideshow_window: Option<WindowHandle<Self>>,
    /// Multi-image print layout preview state (PRINT-03); `None` when closed.
    print_preview: Option<crate::print_preview::PrintPreview>,
    /// Bounded thumbnails for the visible preview page, keyed by image index.
    print_preview_thumbs: HashMap<usize, Arc<RenderImage>>,
    print_preview_pending: HashSet<usize>,
    print_preview_failed: HashSet<usize>,
    /// Whether a background layout PDF render is in flight (PRINT-03).
    print_render_in_flight: bool,
    focus_handle: FocusHandle,
}

struct BareWindowView {
    tracker: crate::startup::StartupTracker,
}

impl Render for BareWindowView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.tracker.mark_first_render(Instant::now());
        if let Some(report) = self.tracker.take_report(Instant::now()) {
            eprintln!("{}", crate::startup::StartupTracker::format_line(&report));
        }
        div().size_full().bg(rgb(theme::BG_APP))
    }
}

impl ShellView {
    fn new(
        state: ShellState,
        cache: IngestCache,
        initial_prepared_dir: Option<PathBuf>,
        initial_image_expected: bool,
        process_started_at: Instant,
        cx: &mut Context<Self>,
    ) -> Self {
        let window_created_at = Instant::now();
        let (profile, low_data) = (state.profile, state.low_data);
        let mut view = Self {
            state,
            cache,
            open_epoch: 0,
            opening_path: None,
            image: None,
            retired_images: VecDeque::new(),
            frames: FrameCoalescer::default(),
            upload_flush_scheduled: false,
            bench: crate::BenchOptions::default(),
            control: crate::control::ControlOptions::default(),
            bench_started: false,
            bench_started_at: None,
            initial_prepared_dir,
            initial_prepared_started: false,
            startup: crate::startup::StartupTracker::new(
                process_started_at,
                window_created_at,
                initial_image_expected,
                false,
            ),
            strip_scroll: ScrollHandle::new(),
            sidebar_scroll: ScrollHandle::new(),
            thumb_pipeline: ThumbPipeline::new(
                theme::THUMBNAIL_SIZE as u32,
                8 * 1024 * 1024,
                MAX_INFLIGHT_THUMB_DECODES,
            ),
            tile_prefetch: TilePrefetch::new(),
            neighbour_prefetch: NeighbourPrefetch::new(profile, low_data),
            prefetch_index: None,
            prefetch_index_attempted: false,
            strip_requested: None,
            strip_epoch: 0,
            scan_cache: ScanCache::default(),
            spotlight_cache: SpotlightCache::default(),
            scan_status: None,
            histogram_requested: None,
            histogram_epoch: 0,
            reveal_selection: false,
            drag_last: None,
            last_mouse_position: None,
            os_open_paths: None,
            immersive_reveal: false,
            immersive_reveal_hold_until: None,
            shortcuts_hint_until: Some(Instant::now() + FIRST_RUN_HINT_DURATION),
            immersive_toggle_at: None,
            scroll_accum: 0.0,
            last_scroll_step: None,
            ocr: OcrPanelState::Idle,
            ocr_epoch: 0,
            ocr_cancel: Arc::new(AtomicBool::new(false)),
            ocr_scroll: ScrollHandle::new(),
            plugin_hint_copied_at: None,
            packs: plugins::PackDiscovery::default(),
            packs_loaded: false,
            retouch: RetouchPanelState::Idle,
            retouch_epoch: 0,
            retouch_mode: RetouchMode::Erase,
            retouch_prompt: RetouchMode::Erase.default_prompt().to_string(),
            retouch_prompt_focused: false,
            agent: AgentPanelState::Idle,
            agent_epoch: 0,
            agent_instruction: String::new(),
            agent_instruction_focused: false,
            upscale: UpscalePanelState::Idle,
            upscale_epoch: 0,
            upscale_mode: UpscaleMode::Denoise,
            bgremove: BgRemovePanelState::Idle,
            bgremove_epoch: 0,
            bgremove_fill: BackgroundFill::Transparent,
            source_tree: None,
            tree_visible: false,
            wall: BrowseWall::from_items(
                Vec::new(),
                BrowseView::Folder,
                SortMode::Natural,
                BrowseFilter::default(),
                String::new(),
                None,
            ),
            wall_scroll: ScrollHandle::new(),
            wall_thumbs: HashMap::new(),
            wall_thumb_order: VecDeque::new(),
            wall_thumb_bytes: 0,
            wall_pending: HashSet::new(),
            wall_failed: HashSet::new(),
            wall_preview: None,
            wall_preview_pending: HashSet::new(),
            wall_index: None,
            wall_index_attempted: false,
            wall_epoch: 0,
            wall_hold_at: None,
            wall_context: None,
            magnifier_on: false,
            minimap_on: false,
            magnifier_center: None,
            magnifier_grid: None,
            magnifier_image: None,
            minimap_image: None,
            compare_launch: CompareLaunch::default(),
            compare_pending: None,
            compare_epoch: 0,
            compare_diff_summary: None,
            compare_diff_error: None,
            compare_diff_inflight: false,
            compare_diff_epoch: 0,
            compare_error: None,
            compare_drag: false,
            prefs: crate::prefs::Preferences::default(),
            palette: theme::PALETTE_DARK,
            settings_open: false,
            titlebar_overflow_open: false,
            settings_section: SettingsSection::Interface,
            last_prefs_save: None,
            last_observed_bounds: None,
            edit_mode: false,
            edit_tool: None,
            context_menu: None,
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            release_notice: None,
            edit_selection: None,
            edit_drag_start: None,
            edit_message: None,
            export_in_flight: false,
            recent_note: None,
            cache_note: None,
            recent_thumbs: HashMap::new(),
            pending_recent_thumbs: HashSet::new(),
            failed_recent_thumbs: HashSet::new(),
            drop_active: false,
            last_drop_move: Instant::now(),
            confirm_clear_recent: false,
            animation: AnimationState::new(0),
            animation_cache: FrameCache::new(MAX_CACHED_FRAMES),
            canvas_layout: None,
            canvas_layout_seen: Arc::new(std::sync::Mutex::new(None)),
            canvas_origin_x: 0.0,
            canvas_origin_y: 0.0,
            canvas_scale: 1.0,
            canvas_fb_w: 0,
            canvas_fb_h: 0,
            slideshow: crate::slideshow::Slideshow::default(),
            slideshow_entered_fullscreen: false,
            slideshow_window: None,
            print_preview: None,
            print_preview_thumbs: HashMap::new(),
            print_preview_pending: HashSet::new(),
            print_preview_failed: HashSet::new(),
            print_render_in_flight: false,
            focus_handle: cx.focus_handle(),
        };
        view.arm_shortcuts_hint_timer(cx);
        // M3-09: poll the window's display profile so moving the window to another
        // monitor bumps the generation and drops only derived tiles.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if this
                    .update(cx, |view, _cx| view.state.refresh_display_color(None, None))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // M1-23: never let external benchmark scripts wait forever on a failed open.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(crate::startup::STARTUP_FALLBACK_TIMEOUT)
                .await;
            this.update(cx, |view, _cx| {
                view.flush_startup_report(Instant::now());
            })
            .ok();
        })
        .detach();
        view
    }

    /// Reports startup milestones once, when due (or at the fallback deadline).
    fn flush_startup_report(&mut self, now: Instant) {
        if let Some(report) = self.startup.take_report(now) {
            eprintln!("{}", crate::startup::StartupTracker::format_line(&report));
        }
    }

    /// Loads `--cache-dir` (manifest/mmap + header info) on a worker thread after
    /// the window exists, then installs tiles and reads EXIF asynchronously (M1-23).
    fn start_initial_prepared(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.initial_prepared_started {
            return;
        }
        self.initial_prepared_started = true;
        let Some(dir) = self.initial_prepared_dir.take() else {
            return;
        };
        self.open_epoch = self.open_epoch.wrapping_add(1);
        self.tile_prefetch.reset();
        let epoch = self.open_epoch;
        let quota_bytes = self.state.budget.tile_cache_mb as usize * 1024 * 1024;
        let handle = window.window_handle();
        let task = cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { crate::state::load_prepared(&dir, quota_bytes) })
                .await;
            this.update(cx, |view, cx| {
                if view.open_epoch != epoch {
                    return;
                }
                match loaded {
                    Ok((prepared, info, source_file)) => {
                        view.state
                            .install_loaded_prepared(prepared, info, source_file.as_deref());
                        view.invalidate_inspection_caches();
                        view.reveal_selection = true;
                        view.startup.mark_prepared_ready(Instant::now());
                        if let Some(source_file) = source_file {
                            view.spawn_exif(source_file, epoch, cx);
                        }
                        // Paint immediately after the async load: on some GPUI backends
                        // (Linux/Xvfb) a background `cx.notify()` alone may not re-run
                        // the canvas layout effect that drives `paint_dirty`.
                        cx.defer(move |cx| {
                            if let Some(handle) = handle.downcast::<ShellView>() {
                                handle
                                    .update(cx, |view, window, cx| {
                                        view.paint_dirty(window, cx);
                                        cx.notify();
                                    })
                                    .ok();
                            }
                        });
                        cx.notify();
                    }
                    Err(message) => {
                        eprintln!("peekaboo-gui: prepared open failed: {message}");
                        view.state.set_open_error(Some(message));
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        task.detach();
    }

    /// Opens the native file/folder picker and opens the selection (⌘O / 打开 button).
    fn open_dialog(&mut self, directories_only: bool, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: !directories_only,
            directories: true,
            multiple: true,
            prompt: Some(if directories_only {
                crate::i18n::tr("选择图片文件夹").into()
            } else {
                crate::i18n::tr("打开图片或文件夹").into()
            }),
        };
        let rx = cx.prompt_for_paths(options);
        let task = cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            this.update(cx, |view, cx| {
                view.handle_open_paths(paths, cx);
            })
            .ok();
        });
        task.detach();
    }

    /// Routes picked or dropped paths: a folder becomes the strip root and opens its
    /// first image; a file (or several files) opens the first one with its folder in the
    /// strip.
    fn handle_open_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.settings_open = false;
        let mut folder: Option<PathBuf> = None;
        let mut image: Option<PathBuf> = None;
        for path in paths {
            if path.is_dir() {
                folder = Some(path);
                break;
            }
            if path.is_file() && image.is_none() {
                image = Some(path);
            }
        }
        if let Some(dir) = folder {
            self.record_recent_path(&dir);
            self.state.set_folder(&dir);
            self.strip_requested = None;
            self.strip_epoch = self.strip_epoch.wrapping_add(1);
            let scan = match self.state.scan_scope() {
                ScanScope::Folder => StripScan::Folder,
                _ => StripScan::Recursive,
            };
            if let Some(first) = first_image_in_dir(&dir, scan) {
                self.request_open(first, cx);
            } else {
                self.state
                    .set_open_error(Some(crate::fmt!("'{}' 中没有支持的图片", dir.display())));
            }
        } else if let Some(file) = image {
            self.record_recent_path(&file);
            if let Some(parent) = file.parent() {
                let parent = if parent.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    parent.to_path_buf()
                };
                if self.state.folder() != Some(parent.as_path()) {
                    self.state.set_folder(&parent);
                    self.strip_requested = None;
                    self.strip_epoch = self.strip_epoch.wrapping_add(1);
                }
            }
            self.request_open(file, cx);
        }
        cx.notify();
    }

    /// Records an opened file or folder in the local recent list (OPEN-03).
    fn record_recent_path(&mut self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        self.prefs.record_recent(path.to_path_buf());
        if let Err(err) = self.prefs.save() {
            eprintln!("peekaboo-gui: could not save recent list: {err}");
        }
        self.recent_note = None;
        self.confirm_clear_recent = false;
    }

    /// Explicit single-entry removal; missing entries stay visible until the user
    /// removes them instead of vanishing on a background timer.
    fn remove_recent_entry(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.prefs.remove_recent(path) {
            self.recent_thumbs.remove(path);
            if let Err(err) = self.prefs.save() {
                eprintln!("peekaboo-gui: could not save recent list: {err}");
            }
        }
        self.recent_note = None;
        self.confirm_clear_recent = false;
        cx.notify();
    }

    /// Clears failed thumbnail markers so the next render pass retries decoding them.
    fn retry_failed_thumbnails(&mut self, cx: &mut Context<Self>) {
        if self.thumb_pipeline.failed_len() > 0 {
            self.thumb_pipeline.retry_failed();
            cx.notify();
        }
    }

    fn clear_recent(&mut self, cx: &mut Context<Self>) {
        if self.prefs.clear_recent() {
            let _ = self.prefs.save();
        }
        self.recent_note = None;
        self.confirm_clear_recent = false;
        cx.notify();
    }

    fn on_file_drop(
        &mut self,
        paths: &ExternalPaths,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_active = false;
        self.confirm_clear_recent = false;
        let paths = paths.paths().to_vec();
        self.handle_open_paths(paths, cx);
    }

    fn open_button(
        &self,
        id: &'static str,
        label: &'static str,
        directories_only: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_3))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_secondary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(label);
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            move |this, _window, cx| this.open_dialog(directories_only, cx),
        )
    }

    /// Primary welcome CTA: ACCENT / ON_ACCENT, visually distinct from the secondary button.
    fn welcome_primary_button(
        &self,
        id: &'static str,
        label: &'static str,
        directories_only: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_4))
            .rounded_md()
            .bg(rgb(self.palette.accent))
            .border_1()
            .border_color(rgb(self.palette.accent))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(self.palette.on_accent))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(label);
        focusable_action(
            button,
            !self.settings_open,
            self.palette.text_primary,
            cx,
            move |this, _window, cx| this.open_dialog(directories_only, cx),
        )
    }

    /// Secondary crate::i18n::tr("清空最近记录") control that requires an explicit confirmation click.
    fn clear_recent_control(
        &self,
        in_modal: bool,
        cx: &mut Context<Self>,
        id_prefix: &'static str,
    ) -> AnyElement {
        if self.confirm_clear_recent {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(theme::SPACE_2))
                .child(self.sidebar_action_scoped(
                    id_prefix,
                    crate::i18n::tr("确认清空？"),
                    true,
                    in_modal,
                    cx,
                    |this, _window, cx| this.clear_recent(cx),
                ))
                .child(self.sidebar_action_scoped(
                    "recent-clear-cancel",
                    crate::i18n::tr("取消"),
                    true,
                    in_modal,
                    cx,
                    |this, _window, cx| {
                        this.confirm_clear_recent = false;
                        cx.notify();
                    },
                ))
                .into_any_element()
        } else {
            self.sidebar_action_scoped(
                id_prefix,
                crate::i18n::tr("清空最近记录"),
                true,
                in_modal,
                cx,
                |this, _window, cx| {
                    this.confirm_clear_recent = true;
                    cx.notify();
                },
            )
            .into_any_element()
        }
    }

    /// Watches window resize/move events so the frame is restored on next launch (UX-01).
    /// The initial frame is recorded silently so launching with CLI-only overrides does
    /// not rewrite the preferences file.
    fn observe_window_bounds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_observed_bounds = Some(Self::window_frame(window));
        cx.observe_window_bounds(window, |view, window, _cx| {
            let frame = Self::window_frame(window);
            if !frame.is_valid() || view.last_observed_bounds == Some(frame) {
                return;
            }
            view.last_observed_bounds = Some(frame);
            view.prefs.window_bounds = Some(frame);
            if view
                .last_prefs_save
                .is_none_or(|saved| saved.elapsed() >= Duration::from_millis(400))
            {
                view.last_prefs_save = Some(Instant::now());
                if let Err(err) = view.prefs.save() {
                    eprintln!("peekaboo-gui: could not save preferences: {err}");
                }
            }
        })
        .detach();
    }

    /// Current window frame in logical pixels.
    fn window_frame(window: &Window) -> crate::prefs::WindowBounds {
        let bounds = window.bounds();
        crate::prefs::WindowBounds {
            x: bounds.origin.x.to_f64() as f32,
            y: bounds.origin.y.to_f64() as f32,
            width: bounds.size.width.to_f64() as f32,
            height: bounds.size.height.to_f64() as f32,
        }
    }

    /// Copies the current window frame into `prefs`; returns true when it changed.
    fn capture_window_bounds(&mut self, window: &Window) -> bool {
        let frame = Self::window_frame(window);
        if frame.is_valid() && self.prefs.window_bounds != Some(frame) {
            self.prefs.window_bounds = Some(frame);
            true
        } else {
            false
        }
    }

    /// Persists the view settings the user changed through commands or the sidebar.
    fn sync_prefs(&mut self, window: &Window) {
        self.prefs.strip_visible = Some(self.state.strip_visible());
        self.prefs.set_strip_position(self.state.strip_position());
        self.prefs.set_scroll_mode(self.state.scroll_mode());
        self.prefs.set_scan_scope(self.state.scan_scope());
        self.prefs.set_grouping(self.state.grouping());
        let (zoom_min, zoom_max) = self.state.zoom_bounds_pct();
        self.prefs.set_zoom_bounds(zoom_min, zoom_max);
        self.prefs.zoom_step_pct = Some((self.state.zoom_step() * 100.0).round() as u32);
        self.prefs.sidebar_visible = Some(self.state.sidebar_visible());
        self.prefs.tree_visible = Some(self.tree_visible);
        self.capture_window_bounds(window);
        self.last_prefs_save = Some(Instant::now());
        if let Err(err) = self.prefs.save() {
            eprintln!("peekaboo-gui: could not save preferences: {err}");
        }
    }

    /// Applies a settings language override and persists it for next launch (UXH-04).
    fn apply_language(
        &mut self,
        language: crate::i18n::Language,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.language = Some(language.token().to_string());
        crate::i18n::set_language(language);
        crate::settings::invalidate_tables();
        if let Err(err) = self.prefs.save() {
            eprintln!("peekaboo-gui: could not save preferences: {err}");
        }
        cx.notify();
    }

    /// Recomputes the active palette from the appearance override and OS window
    /// appearance. `System` follows the OS and defaults to dark when unavailable.
    fn refresh_palette(&mut self, window: &Window, cx: &mut Context<Self>) {
        use gpui::WindowAppearance;
        let os_light = matches!(
            window.appearance(),
            WindowAppearance::Light | WindowAppearance::VibrantLight
        );
        let next = crate::prefs::palette_for(self.prefs.appearance(), os_light);
        if self.palette != next {
            self.palette = next;
            cx.notify();
        }
    }

    /// Applies a settings appearance override and persists it for next launch.
    fn apply_appearance(
        &mut self,
        appearance: crate::prefs::Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.set_appearance(appearance);
        self.refresh_palette(window, cx);
        if let Err(err) = self.prefs.save() {
            eprintln!("peekaboo-gui: could not save preferences: {err}");
        }
    }

    /// Applies native trackpad pinch deltas captured by the platform bridge
    /// (macOS `NSEventTypeMagnify` monitor; Windows Precision Touchpad
    /// `MK_CONTROL` wheel subclass). Pinch always zooms, independent of
    /// `ScrollMode`, anchored at the pointer or canvas centre.
    fn apply_pending_magnify(&mut self) {
        let deltas = pinch::take_pending();
        if deltas.is_empty() || self.settings_open {
            return;
        }
        let anchor = self.canvas_anchor();
        for mag in deltas {
            self.scroll_accum = 0.0;
            self.state
                .zoom_at_pointer(zoom_factor_from_magnification(mag), anchor);
        }
    }

    /// Toggles the magnifier overlay (VIEW-02). Off by default; needs an open image.
    fn toggle_magnifier(&mut self, cx: &mut Context<Self>) {
        if self.state.info.is_none() {
            return;
        }
        self.magnifier_on = !self.magnifier_on;
        if self.magnifier_on {
            self.refresh_magnifier();
        }
        cx.notify();
    }

    /// Toggles the minimap overlay (VIEW-02). Off by default; needs an open image.
    fn toggle_minimap(&mut self, cx: &mut Context<Self>) {
        if self.state.info.is_none() {
            return;
        }
        self.minimap_on = !self.minimap_on;
        if self.minimap_on {
            self.ensure_minimap_image();
        }
        cx.notify();
    }

    /// Drops cached inspection textures after the prepared tiles replace the preview,
    /// so the magnifier and minimap read the sharp tiles (VIEW-02).
    fn invalidate_inspection_caches(&mut self) {
        self.magnifier_grid = None;
        self.magnifier_image = None;
        self.minimap_image = None;
    }

    /// Re-samples the magnifier grid around the source pixel under the pointer when the
    /// magnifier is on. Only covering tiles are read through the core tile cache, so no
    /// full frame is allocated. Returns `true` when the sampled centre changed.
    fn refresh_magnifier(&mut self) -> bool {
        if !self.magnifier_on {
            return false;
        }
        let Some(pos) = self.last_mouse_position else {
            return false;
        };
        let Some((fx, fy)) = self.window_to_fb(pos, false) else {
            return false;
        };
        let Some((cx, cy)) = self.state.source_pixel_at_fb(
            fx,
            fy,
            self.canvas_fb_w,
            self.canvas_fb_h,
            self.canvas_scale.max(0.01),
        ) else {
            return false;
        };
        if self.magnifier_center == Some((cx, cy)) && self.magnifier_grid.is_some() {
            return false;
        }
        self.magnifier_center = Some((cx, cy));
        self.magnifier_grid = self
            .state
            .sample_pixels(cx, cy, MAGNIFIER_DEFAULT_SIZE, None);
        self.magnifier_image = None;
        true
    }

    /// Builds the magnified pixel-grid texture for the current grid and channel.
    fn ensure_magnifier_image(&mut self) {
        let Some(grid) = self.magnifier_grid.clone() else {
            return;
        };
        let channel = self.state.channel();
        if self
            .magnifier_image
            .as_ref()
            .is_some_and(|(built, _)| *built == channel)
        {
            return;
        }
        let patch = magnifier_patch(&grid, channel, MAGNIFIER_CELL_LOGICAL, true, true);
        if let Some(image) = render_image_from_rgba(patch.width, patch.height, patch.rgba) {
            self.magnifier_image = Some((channel, image));
        }
    }

    /// Builds the bounded minimap texture from the overview when it is missing or stale.
    fn ensure_minimap_image(&mut self) {
        if !self.minimap_on {
            return;
        }
        let Some(info) = self.state.info.as_ref() else {
            return;
        };
        let preview_only = self.state.is_preview_only();
        if self
            .minimap_image
            .as_ref()
            .is_some_and(|(path, preview, _)| *preview == preview_only && *path == info.path)
        {
            return;
        }
        let path = info.path.clone();
        if let Some((rgba, w, h)) = self.state.minimap_raster(MINIMAP_MAX_EDGE)
            && let Some(image) = render_image_from_rgba(w, h, rgba)
        {
            self.minimap_image = Some((path, preview_only, image));
        }
    }

    /// Minimap click-to-jump (VIEW-02): maps the click to a source-image point and
    /// centres the viewport there, then repaints the canvas.
    fn on_minimap_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let Some((image_w, image_h)) = self
            .state
            .info
            .as_ref()
            .map(|info| (info.width, info.height))
        else {
            return;
        };
        let scale = self.canvas_scale.max(0.01);
        let canvas_h = self.canvas_fb_h as f32 / scale;
        let box_left = self.canvas_origin_x + theme::CANVAS_OVERLAY_INSET;
        let box_top = self.canvas_origin_y + canvas_h - theme::CANVAS_OVERLAY_INSET - MINIMAP_BOX_H;
        let mx = event.position.x.to_f64() as f32 - box_left;
        let my = event.position.y.to_f64() as f32 - box_top;
        let layout = minimap_layout(image_w, image_h, MINIMAP_BOX_W, MINIMAP_BOX_H);
        let (ix, iy) = layout.box_to_image(mx, my);
        self.focus_handle.focus(window);
        if self.state.jump_to_image_point(ix, iy) {
            self.paint_dirty(window, cx);
            cx.notify();
        }
    }

    // ---- A/B comparison view (VIEW-03) ----

    /// Candidate B paths from the thumbnail strip (or a fresh header-only folder
    /// enumeration when the strip has not loaded yet), excluding the open A image.
    fn compare_candidates(&self) -> Vec<PathBuf> {
        let Some(a_path) = self
            .state
            .info
            .as_ref()
            .map(|info| PathBuf::from(&info.path))
        else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        if let Some(strip) = self.state.strip() {
            for index in 0..strip.len() {
                if let Some(path) = strip.path(index)
                    && !same_path(&path, &a_path)
                {
                    paths.push(path);
                }
            }
        }
        if paths.is_empty() {
            let dir = a_path.parent().unwrap_or_else(|| Path::new("."));
            let scan = match self.state.scan_scope() {
                ScanScope::Folder => StripScan::Folder,
                _ => StripScan::Recursive,
            };
            if let Ok(strip) = ThumbnailStrip::open_with(dir, scan, 1, 1) {
                for index in 0..strip.len() {
                    if let Some(path) = strip.path(index)
                        && !same_path(&path, &a_path)
                    {
                        paths.push(path);
                    }
                }
            }
        }
        paths
    }

    /// `A`: close the comparison, or open it with the launch `--compare` path
    /// (when given) or the next sibling image in the folder.
    fn toggle_compare(&mut self, cx: &mut Context<Self>) {
        if self.state.compare_active() {
            self.clear_compare_state();
            cx.notify();
            return;
        }
        let path = self
            .compare_launch
            .path
            .take()
            .or_else(|| self.compare_candidates().into_iter().next());
        match path {
            Some(path) => self.start_compare(path, cx),
            None => {
                self.compare_error = Some(
                    crate::i18n::tr(
                        "没有可对比的第二张图片：用 --compare PATH 指定，或打开含多张图片的文件夹",
                    )
                    .to_string(),
                );
                cx.notify();
            }
        }
    }

    /// `⇧A`: cycle image B to the next sibling in the strip.
    fn cycle_compare_b(&mut self, cx: &mut Context<Self>) {
        let candidates = self.compare_candidates();
        if candidates.is_empty() {
            self.compare_error =
                Some(crate::i18n::tr("当前文件夹没有第二张可对比的图片").to_string());
            cx.notify();
            return;
        }
        let current = self
            .state
            .compare_path()
            .map(Path::to_path_buf)
            .or_else(|| self.compare_pending.clone());
        let next = match current {
            Some(current) => candidates
                .iter()
                .position(|path| same_path(path, &current))
                .map(|index| candidates[(index + 1) % candidates.len()].clone())
                .unwrap_or_else(|| candidates[0].clone()),
            None => candidates[0].clone(),
        };
        self.start_compare(next, cx);
    }

    fn clear_compare_state(&mut self) {
        self.state.clear_compare();
        self.compare_pending = None;
        self.compare_error = None;
        self.compare_diff_summary = None;
        self.compare_diff_error = None;
        self.compare_diff_inflight = false;
        self.compare_drag = false;
        self.compare_epoch = self.compare_epoch.wrapping_add(1);
        self.compare_diff_epoch = self.compare_diff_epoch.wrapping_add(1);
    }

    /// Starts loading B on the background executor: reduced preview first (or
    /// cached tiles), then the prepared tile directory, with epoch guards so a
    /// stale B never replaces a newer one.
    fn start_compare(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self
            .state
            .info
            .as_ref()
            .is_some_and(|info| same_path(Path::new(&info.path), &path))
        {
            self.compare_error = Some(crate::i18n::tr("对比图 B 不能与当前图片相同").to_string());
            cx.notify();
            return;
        }
        self.compare_pending = Some(path.clone());
        self.compare_error = None;
        self.compare_diff_summary = None;
        self.compare_diff_error = None;
        self.compare_diff_inflight = false;
        self.compare_epoch = self.compare_epoch.wrapping_add(1);
        self.compare_diff_epoch = self.compare_diff_epoch.wrapping_add(1);
        let epoch = self.compare_epoch;

        let cache = self.cache.clone();
        let profile = self.state.profile;
        let quota_bytes = self.state.budget.tile_cache_mb as usize * 1024 * 1024;
        let task = cx.spawn(async move |this, cx| {
            let first_cache = cache.clone();
            let first_path = path.clone();
            let first = cx
                .background_executor()
                .spawn(async move {
                    let limits = DecodeLimits::for_profile(profile);
                    let source =
                        codec_bridge::prepare_ingest_source(&first_path, &first_cache, &limits)?;
                    let ingest_path = source.ingest_path.clone();
                    let mut frame = ingest_first_frame(&ingest_path, &first_cache, profile)
                        .map_err(|err| err.to_string())?;
                    apply_os_codec_display(&mut frame, &source);
                    Ok::<_, String>((ingest_path, frame))
                })
                .await;
            match first {
                Ok((_, IngestFirstFrame::Cached { info, prepared })) => {
                    this.update(cx, |view, cx| {
                        if view.compare_epoch != epoch {
                            return;
                        }
                        view.state.install_compare(path, info, *prepared);
                        view.compare_pending = None;
                        view.compare_error = None;
                        cx.notify();
                    })
                    .ok();
                }
                Ok((
                    prep_path,
                    IngestFirstFrame::Preview {
                        info,
                        fingerprint,
                        preview,
                    },
                )) => {
                    let installed = this
                        .update(cx, |view, cx| {
                            if view.compare_epoch != epoch {
                                return false;
                            }
                            let prepared =
                                PreparedImage::preview(&info, preview.clone(), quota_bytes);
                            view.state
                                .install_compare(path.clone(), info.clone(), prepared);
                            view.compare_pending = None;
                            view.compare_error = None;
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !installed {
                        return;
                    }
                    let info_for_prepare = info.clone();
                    let prepared = cx
                        .background_executor()
                        .spawn(async move {
                            cache
                                .prepare(
                                    &prep_path,
                                    &info_for_prepare,
                                    &fingerprint,
                                    Some(&preview),
                                    profile,
                                )
                                .map_err(|err| err.to_string())
                        })
                        .await;
                    this.update(cx, |view, cx| {
                        if view.compare_epoch != epoch {
                            return;
                        }
                        match prepared {
                            Ok(prepared) => {
                                view.state.install_compare(path, info, prepared);
                                view.compare_error = None;
                                cx.notify();
                            }
                            Err(err) => {
                                view.compare_error = Some(err);
                                cx.notify();
                            }
                        }
                    })
                    .ok();
                }
                Err(err) => {
                    this.update(cx, |view, cx| {
                        if view.compare_epoch != epoch {
                            return;
                        }
                        view.compare_pending = None;
                        view.compare_error = Some(err);
                        cx.notify();
                    })
                    .ok();
                }
            }
        });
        task.detach();
    }

    /// Computes the core pixel-diff summary (count + bounding box) for the
    /// compare badge on the background executor when the highlight is on.
    /// `peekaboo compare` / MCP `compare_images` return the same numbers as JSON.
    fn ensure_compare_summary(&mut self, cx: &mut Context<Self>) {
        if !self.state.compare_diff()
            || !self.state.compare_ready()
            || self.compare_diff_inflight
            || self.compare_diff_summary.is_some()
            || self.compare_diff_error.is_some()
        {
            return;
        }
        let (Some(a_info), Some(b_path)) = (
            self.state.info.clone(),
            self.state.compare_path().map(Path::to_path_buf),
        ) else {
            return;
        };
        let a_path = PathBuf::from(&a_info.path);
        let profile = self.state.profile;
        self.compare_diff_inflight = true;
        self.compare_diff_epoch = self.compare_diff_epoch.wrapping_add(1);
        let epoch = self.compare_diff_epoch;
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    peekaboo_core::compare_images_region_with_profile(
                        &a_path, &b_path, None, profile,
                    )
                    .map_err(|err| err.to_string())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.compare_diff_epoch != epoch {
                    return;
                }
                view.compare_diff_inflight = false;
                match result {
                    Ok(value) => {
                        view.compare_diff_summary = Some(CompareSummary::from_result(&value))
                    }
                    Err(err) => view.compare_diff_error = Some(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Toggles the settings dialog (UX-02).
    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = !self.settings_open;
        // Anchor keyboard focus on the shell view: Tab in the modal then walks only
        // the dialog's tab stops, and Esc restores canvas shortcut focus.
        self.focus_handle.focus(window);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    fn select_settings_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        if self.settings_section != section {
            self.settings_section = section;
            cx.notify();
        }
    }

    /// Docks the thumbnail strip at `position` from the settings dialog and persists it.
    fn apply_strip_position(
        &mut self,
        position: StripPosition,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.strip_position() != position {
            self.state.set_strip_position(position);
            self.prefs.workspace = None;
            self.reveal_selection = true;
            self.sync_prefs(window);
            cx.notify();
        }
    }

    fn apply_scroll_mode(&mut self, mode: ScrollMode, window: &Window, cx: &mut Context<Self>) {
        if self.state.scroll_mode() != mode {
            self.state.set_scroll_mode(mode);
            self.sync_prefs(window);
            cx.notify();
        }
    }

    /// Changes the strip scan scope; clicking the active 全盘图库 refreshes it (UX-07).
    fn apply_scan_scope(&mut self, scope: ScanScope, window: &Window, cx: &mut Context<Self>) {
        if self.state.scan_scope() == scope {
            if scope == ScanScope::Library {
                self.refresh_scan_cache(cx);
            }
            return;
        }
        self.state.set_scan_scope(scope);
        self.prefs.workspace = None;
        self.state.invalidate_strip();
        self.strip_requested = None;
        self.strip_epoch = self.strip_epoch.wrapping_add(1);
        self.sync_prefs(window);
        cx.notify();
    }

    /// Drops cached path lists and re-scans the active scope (e.g. for newly added
    /// images in Spotlight) without blanking the current image or canvas.
    fn refresh_scan_cache(&mut self, cx: &mut Context<Self>) {
        self.scan_cache.clear();
        self.spotlight_cache.invalidate();
        self.state.invalidate_strip();
        self.strip_requested = None;
        self.strip_epoch = self.strip_epoch.wrapping_add(1);
        cx.notify();
    }

    fn apply_grouping(&mut self, grouping: Grouping, window: &Window, cx: &mut Context<Self>) {
        if self.state.grouping() != grouping {
            self.state.set_grouping(grouping);
            self.prefs.workspace = None;
            self.sync_prefs(window);
            cx.notify();
        }
    }

    /// Applies one of the shared `peekaboo-natural-v1` sort presets (BRW-03) to the
    /// current strip and persists it for the next launch.
    fn apply_sort_mode(
        &mut self,
        mode: peekaboo_core::SortMode,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.sort_mode = Some(mode.token().to_string());
        self.prefs.workspace = None;
        if let Some(strip) = self.state.strip_mut() {
            strip.sort_by_mode(mode);
        }
        self.sync_prefs(window);
        cx.notify();
    }

    /// Applies a one-click workspace preset (UX-03): changes layout switches only and
    /// leaves the current image, folder, selection, zoom, uncommitted edits and the
    /// Tab-controlled right-hand inspector untouched.
    fn apply_workspace(&mut self, workspace: Workspace, window: &Window, cx: &mut Context<Self>) {
        let layout = workspace.layout();
        let scope_changed = layout
            .scan_scope
            .is_some_and(|scope| scope != self.state.scan_scope());
        self.tree_visible = layout.tree_visible;
        if self.tree_visible {
            self.sync_source_tree();
        }
        let wall_was_visible = self.prefs.workspace() == Some(Workspace::Wall);
        if layout.wall_visible {
            if !wall_was_visible {
                self.wall.release(Instant::now());
            }
            self.sync_wall_source(cx);
        } else {
            self.wall.cancel_press();
            self.wall_preview = None;
            self.wall_hold_at = None;
        }
        self.state.set_strip_visible(layout.strip_visible);
        if let Some(position) = layout.strip_position {
            self.state.set_strip_position(position);
        }
        self.state.set_grouping(layout.grouping);
        if let Some(scope) = layout.scan_scope {
            self.state.set_scan_scope(scope);
        }
        if scope_changed {
            self.state.invalidate_strip();
            self.strip_requested = None;
            self.strip_epoch = self.strip_epoch.wrapping_add(1);
        }
        self.reveal_selection = true;
        self.prefs.set_workspace(workspace);
        self.sync_prefs(window);
        cx.notify();
    }

    /// Changes the minimum or maximum zoom independently, keeping the pair valid.
    fn apply_zoom_bound(
        &mut self,
        min_pct: u32,
        max_pct: u32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.set_zoom_bounds(min_pct, max_pct) {
            self.sync_prefs(window);
            cx.notify();
        }
    }

    /// Changes the exponential zoom step for `+` / `-` (ZOOM-01).
    fn apply_zoom_step(&mut self, step_pct: u32, window: &Window, cx: &mut Context<Self>) {
        if self.state.set_zoom_step(step_pct as f32 / 100.0) {
            self.sync_prefs(window);
            cx.notify();
        }
    }

    /// Restores built-in view defaults from the About page (UX-02); the recent list is
    /// kept. Window bounds are cleared from the file but the current frame stays until
    /// the next move or resize.
    fn reset_view_preferences(&mut self, cx: &mut Context<Self>) {
        let defaults = crate::prefs::ResolvedPreferences::default();
        self.state.set_strip_visible(defaults.strip_visible);
        self.state.set_strip_position(defaults.strip_position);
        self.state.set_scroll_mode(defaults.scroll_mode);
        self.state.set_scan_scope(defaults.scan_scope);
        self.state.set_grouping(defaults.grouping);
        self.state
            .set_zoom_bounds(defaults.zoom_min_pct, defaults.zoom_max_pct);
        self.state
            .set_zoom_step(defaults.zoom_step_pct as f32 / 100.0);
        self.state.set_sidebar_visible(defaults.sidebar_visible);
        self.tree_visible = false;
        self.source_tree = None;
        self.state.invalidate_strip();
        self.strip_requested = None;
        self.strip_epoch = self.strip_epoch.wrapping_add(1);
        self.reveal_selection = true;
        self.prefs.reset_view_settings();
        self.last_prefs_save = Some(Instant::now());
        if let Err(err) = self.prefs.save() {
            eprintln!("peekaboo-gui: could not save preferences: {err}");
        }
        cx.notify();
    }

    fn dispatch(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::WorkspaceSimple => {
                self.apply_workspace(Workspace::Simple, window, cx);
                return;
            }
            Command::WorkspaceBrowse => {
                self.apply_workspace(Workspace::Browse, window, cx);
                return;
            }
            Command::WorkspaceWall => {
                self.apply_workspace(Workspace::Wall, window, cx);
                return;
            }
            Command::ToggleSourceTree => {
                self.toggle_source_tree(window, cx);
                return;
            }
            Command::ToggleMagnifier => {
                self.toggle_magnifier(cx);
                return;
            }
            Command::ToggleMinimap => {
                self.toggle_minimap(cx);
                return;
            }
            Command::CycleChannel => {
                if self.state.cycle_channel() {
                    self.paint_dirty(window, cx);
                    cx.notify();
                }
                return;
            }
            Command::ToggleCompare => {
                self.toggle_compare(cx);
                return;
            }
            Command::CycleCompareB => {
                self.cycle_compare_b(cx);
                return;
            }
            _ => {}
        }
        if command == Command::Dismiss {
            self.dismiss_transient(window, cx);
            return;
        }
        if command == Command::OpenSettings {
            self.toggle_settings(window, cx);
            return;
        }
        if matches!(
            command,
            Command::EditCrop
                | Command::EditMosaic
                | Command::EditRedact
                | Command::EditRedactWhite
        ) {
            let tool = match command {
                Command::EditCrop => EditTool::Crop,
                Command::EditMosaic => EditTool::Mosaic,
                Command::EditRedact => EditTool::Redact(RedactColor::Black),
                Command::EditRedactWhite => EditTool::Redact(RedactColor::White),
                _ => unreachable!(),
            };
            self.toggle_edit_tool(tool, window, cx);
            return;
        }
        if command == Command::ToggleEditMode {
            self.edit_mode = !self.edit_mode;
            if self.edit_mode && !self.state.sidebar_visible() {
                self.state.set_sidebar_visible(true);
                self.prefs.sidebar_visible = Some(true);
                self.sync_prefs(window);
            }
            cx.notify();
            return;
        }
        if matches!(
            command,
            Command::EditRotateCw
                | Command::EditRotateCcw
                | Command::EditFlipH
                | Command::EditFlipV
        ) {
            let op = match command {
                Command::EditRotateCw => peekaboo_core::EditOp::Rotate { degrees: 90 },
                Command::EditRotateCcw => peekaboo_core::EditOp::Rotate { degrees: 270 },
                Command::EditFlipH => peekaboo_core::EditOp::Flip {
                    axis: peekaboo_core::EditFlipAxis::Horizontal,
                },
                Command::EditFlipV => peekaboo_core::EditOp::Flip {
                    axis: peekaboo_core::EditFlipAxis::Vertical,
                },
                _ => unreachable!(),
            };
            self.commit_edit_op(op, window, cx);
            return;
        }
        if command == Command::ExportEdited {
            self.export_edited(cx);
            return;
        }
        if command == Command::CopyImage {
            self.copy_image(cx);
            return;
        }
        if command == Command::CopyPath {
            self.copy_path(None, cx);
            return;
        }
        if command == Command::CopyColor {
            self.copy_color(cx);
            return;
        }
        if command == Command::OpenContainingFolder {
            self.reveal_path(None, cx);
            return;
        }
        if command == Command::ToggleFullscreen {
            window.toggle_fullscreen();
            self.state.toggle_immersive();
            self.immersive_reveal = false;
            self.immersive_reveal_hold_until = None;
            self.immersive_toggle_at = Some(Instant::now());
            cx.notify();
            return;
        }
        if command == Command::ToggleSlideshow {
            self.toggle_slideshow(window, cx);
            return;
        }
        if command == Command::Quit {
            self.sync_prefs(window);
            cx.quit();
            return;
        }
        if matches!(command, Command::ZoomIn | Command::ZoomOut) {
            let anchor = self.canvas_anchor();
            if self
                .state
                .zoom_step_at_pointer(command == Command::ZoomIn, anchor)
            {
                self.paint_dirty(window, cx);
                cx.notify();
            }
            return;
        }
        if self.slideshow.is_active()
            && let Some(delta) = match command {
                Command::PrevThumbnail => Some(-1),
                Command::NextThumbnail => Some(1),
                _ => None,
            }
        {
            if let Some(index) = self.slideshow.step(delta, Instant::now()) {
                self.open_slideshow_index(index, cx);
                self.arm_slideshow_timer(cx);
            }
            cx.notify();
            return;
        }
        if self.state.apply(command) {
            if command == Command::ToggleCompareDiff {
                if self.state.compare_diff() {
                    self.ensure_compare_summary(cx);
                } else {
                    self.compare_diff_summary = None;
                    self.compare_diff_error = None;
                    self.compare_diff_inflight = false;
                    self.compare_diff_epoch = self.compare_diff_epoch.wrapping_add(1);
                }
            }
            if command == Command::ClearEdits {
                self.edit_message = Some(crate::fmt!(
                    "已清除全部编辑 · 按 Z 或 {}Z 撤销",
                    primary_mod_label()
                ));
            }
            if matches!(
                command,
                Command::ToggleStrip
                    | Command::CycleStripPosition
                    | Command::CycleScanScope
                    | Command::ToggleGrouping
            ) {
                // Manual layout tweaks after a preset customise the workspace without error.
                self.prefs.workspace = None;
                self.sync_prefs(window);
            } else if matches!(command, Command::ToggleSidebar | Command::CycleScrollMode) {
                self.sync_prefs(window);
            }
            if let Some(direction) = match command {
                Command::PrevThumbnail => Some(TravelDirection::Backward),
                Command::NextThumbnail => Some(TravelDirection::Forward),
                _ => None,
            } {
                self.reveal_selection = true;
                self.neighbour_prefetch.note_navigation(Some(direction));
                self.arm_neighbour_prefetch_timers(cx);
                if let Some(path) = self.state.selected_thumbnail_path() {
                    self.request_open(path, cx);
                }
            }
            if matches!(command, Command::ToggleStrip | Command::CycleStripPosition) {
                self.reveal_selection = true;
            }
            if command == Command::CycleScanScope {
                self.state.invalidate_strip();
                self.strip_requested = None;
                self.strip_epoch = self.strip_epoch.wrapping_add(1);
            }
            self.paint_dirty(window, cx);
            cx.notify();
        }
    }

    // ---- Full-screen slideshow (BRW-04) ----

    fn slideshow_seed() -> u64 {
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
    }

    fn toggle_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slideshow.is_active() {
            self.stop_slideshow(window, cx);
            return;
        }
        let Some(strip) = self.state.strip() else {
            self.slideshow.message =
                Some(crate::i18n::tr("幻灯片需要先打开一个文件夹或图库中的图片").to_string());
            cx.notify();
            return;
        };
        let len = strip.len();
        if len < 2 {
            self.slideshow.message =
                Some(crate::i18n::tr("当前列表不足两张图片，无法播放幻灯片").to_string());
            cx.notify();
            return;
        }
        let current = strip.selected();
        let options = self.prefs.slideshow_options();
        let seed = Self::slideshow_seed();
        if let Some(index) = self
            .slideshow
            .start(len, current, options, seed, Instant::now())
        {
            self.settings_open = false;
            if !self.state.immersive() {
                self.dispatch(Command::ToggleFullscreen, window, cx);
                self.slideshow_entered_fullscreen = true;
            } else {
                self.slideshow_entered_fullscreen = false;
            }
            self.open_slideshow_index(index, cx);
            self.arm_slideshow_timer(cx);
        }
        cx.notify();
    }

    fn open_slideshow_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self.state.strip().and_then(|strip| strip.path(index)) else {
            self.slideshow.on_decode_error(Instant::now());
            cx.notify();
            return;
        };
        self.reveal_selection = true;
        self.neighbour_prefetch
            .note_navigation(Some(TravelDirection::Forward));
        self.request_open(path, cx);
    }

    fn stop_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.slideshow.is_active() {
            return;
        }
        self.slideshow.stop();
        self.tile_prefetch.reset();
        self.neighbour_prefetch.reclaim_all();
        if self.slideshow_entered_fullscreen && self.state.immersive() {
            self.dispatch(Command::ToggleFullscreen, window, cx);
        }
        self.slideshow_entered_fullscreen = false;
        cx.notify();
    }

    fn on_slideshow_blur(&mut self, cx: &mut Context<Self>) {
        if self.slideshow.is_playing() {
            self.slideshow
                .pause(crate::slideshow::PauseReason::Blur, Instant::now());
            cx.notify();
        }
    }

    fn on_slideshow_decode_error(&mut self, cx: &mut Context<Self>) {
        if self.slideshow.is_playing() {
            self.slideshow.on_decode_error(Instant::now());
            cx.notify();
        }
    }

    /// Arms a single-shot timer for the current slideshow deadline, invalidated by epoch.
    fn arm_slideshow_timer(&mut self, cx: &mut Context<Self>) {
        let Some(wait) = self.slideshow.wait_until(Instant::now()) else {
            return;
        };
        let epoch = self.slideshow.epoch();
        let handle = self.slideshow_window;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let finished = this
                .update(cx, |view, cx| {
                    if view.slideshow.epoch() != epoch {
                        return None;
                    }
                    match view.slideshow.tick(Instant::now()) {
                        crate::slideshow::TickOutcome::Open(index) => {
                            view.open_slideshow_index(index, cx);
                            view.arm_slideshow_timer(cx);
                            Some(false)
                        }
                        crate::slideshow::TickOutcome::Finished => Some(true),
                        crate::slideshow::TickOutcome::None => None,
                    }
                })
                .ok()
                .flatten();
            if finished == Some(true)
                && let Some(handle) = handle
            {
                handle
                    .update(cx, |view, window, cx| view.stop_slideshow(window, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn sync_slideshow_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.prefs.slideshow_options();
        self.slideshow
            .set_options(options, Instant::now(), Self::slideshow_seed());
        self.arm_slideshow_timer(cx);
        self.sync_prefs(window);
        cx.notify();
    }

    fn apply_slideshow_interval(&mut self, secs: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.slideshow_interval_secs = Some(crate::slideshow::clamped_interval(secs));
        self.sync_slideshow_options(window, cx);
    }

    fn apply_slideshow_loop(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.slideshow_loop = Some(enabled);
        self.sync_slideshow_options(window, cx);
    }

    fn apply_slideshow_random(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.slideshow_random = Some(enabled);
        self.sync_slideshow_options(window, cx);
    }

    /// Arms a timer that clears the current shortcut-hint deadline and notifies the view
    /// so transient hints auto-dismiss even when the window is otherwise idle (UX-06).
    fn arm_shortcuts_hint_timer(&mut self, cx: &mut Context<Self>) {
        let Some(until) = self.shortcuts_hint_until else {
            return;
        };
        let wait = until.saturating_duration_since(Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |view, cx| {
                if view
                    .shortcuts_hint_until
                    .is_some_and(|u| Instant::now() >= u)
                {
                    view.shortcuts_hint_until = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn shortcuts_hint_active(&self) -> bool {
        self.shortcuts_hint_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Starts the asynchronous open pipeline for `path`: reduced preview first, then
    /// streamed tiles and EXIF off the critical path. A newer request bumps `open_epoch`
    /// so any older in-flight result is discarded instead of replacing the canvas.
    fn request_open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.state.open_error().is_none()
            && self
                .state
                .info
                .as_ref()
                .is_some_and(|info| same_path(Path::new(&info.path), &path))
        {
            return;
        }
        if self
            .opening_path
            .as_deref()
            .is_some_and(|current| same_path(current, &path))
        {
            return;
        }
        self.state.begin_edit_session(Some(&path));
        self.record_recent_path(&path);
        self.open_epoch = self.open_epoch.wrapping_add(1);
        self.tile_prefetch.reset();
        self.neighbour_prefetch.note_navigation(None);
        let cached_preview = self.neighbour_prefetch.preview(&path).cloned();
        let epoch = self.open_epoch;
        self.reset_animation();
        // A new primary image invalidates the cached core diff summary; if it is
        // the same file as B, drop the comparison rather than comparing a file to itself.
        self.compare_diff_summary = None;
        self.compare_diff_error = None;
        self.compare_diff_inflight = false;
        self.compare_diff_epoch = self.compare_diff_epoch.wrapping_add(1);
        if self
            .state
            .compare_path()
            .is_some_and(|b| same_path(b, &path))
        {
            self.clear_compare_state();
        }
        #[cfg(target_os = "macos")]
        self.spawn_frame_count(path.clone(), epoch, cx);
        self.reset_ocr();
        self.magnifier_center = None;
        self.magnifier_grid = None;
        self.magnifier_image = None;
        self.minimap_image = None;
        self.edit_tool = None;
        self.edit_selection = None;
        self.edit_drag_start = None;
        self.edit_message = None;
        self.shortcuts_hint_until = None;
        self.state.pending_crop_overlay = None;
        self.opening_path = Some(path.clone());
        self.state.set_selected_path(path.clone());
        self.state.set_open_error(None);
        let cache = self.cache.clone();
        let profile = self.state.profile;
        let task = cx.spawn(async move |this, cx| {
            let first_cache = cache.clone();
            let first_path = path.clone();
            let first = cx
                .background_executor()
                .spawn(async move {
                    let limits = DecodeLimits::for_profile(profile);
                    let source =
                        codec_bridge::prepare_ingest_source(&first_path, &first_cache, &limits)?;
                    let ingest_path = source.ingest_path.clone();
                    // Reuse a prefetched L1 preview (M1-34) when the ingest cache misses and
                    // the source was not transcoded to an OS codec proxy.
                    let preview = if ingest_path == first_path {
                        cached_preview
                    } else {
                        None
                    };
                    let mut frame = ingest_first_frame_with_preview(
                        &ingest_path,
                        &first_cache,
                        profile,
                        preview,
                    )
                    .map_err(|err| err.to_string())?;
                    apply_os_codec_display(&mut frame, &source);
                    Ok::<_, String>((ingest_path, frame))
                })
                .await;
            match first {
                Ok((_, IngestFirstFrame::Cached { info, prepared })) => {
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch {
                            return;
                        }
                        view.state.install_prepared(*prepared, info);
                        view.invalidate_inspection_caches();
                        view.opening_path = None;
                        view.reveal_selection = true;
                        view.spawn_exif(path.clone(), epoch, cx);
                        cx.notify();
                    })
                    .ok();
                }
                Ok((
                    prep_path,
                    IngestFirstFrame::Preview {
                        info,
                        fingerprint,
                        preview,
                    },
                )) => {
                    let installed = this
                        .update(cx, |view, cx| {
                            if view.open_epoch != epoch {
                                return false;
                            }
                            view.state.show_preview(info.clone(), &preview, &path);
                            view.opening_path = None;
                            view.reveal_selection = true;
                            view.spawn_exif(path.clone(), epoch, cx);
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !installed {
                        return;
                    }
                    let cache = cache.clone();
                    let prep_info = info.clone();
                    let prepared = cx
                        .background_executor()
                        .spawn(async move {
                            cache
                                .prepare(
                                    &prep_path,
                                    &prep_info,
                                    &fingerprint,
                                    Some(&preview),
                                    profile,
                                )
                                .map_err(|err| err.to_string())
                        })
                        .await;
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch {
                            return;
                        }
                        match prepared {
                            Ok(prepared) => {
                                view.state.install_prepared(prepared, info);
                                view.invalidate_inspection_caches();
                                cx.notify();
                            }
                            Err(err) => {
                                view.state.set_open_error(Some(err));
                                view.on_slideshow_decode_error(cx);
                                cx.notify();
                            }
                        }
                    })
                    .ok();
                }
                Err(err) => {
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch {
                            return;
                        }
                        view.opening_path = None;
                        view.state.set_open_error(Some(err));
                        view.on_slideshow_decode_error(cx);
                        cx.notify();
                    })
                    .ok();
                }
            }
        });
        task.detach();
    }

    /// Reads EXIF off the UI thread so it never delays the first frame.
    fn spawn_exif(&mut self, path: PathBuf, epoch: u64, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let exif = cx
                .background_executor()
                .spawn(async move {
                    read_exif(&path)
                        .ok()
                        .flatten()
                        .filter(|data| !data.entries.is_empty())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.open_epoch != epoch {
                    return;
                }
                view.state.set_exif(exif);
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Resets animation playback and drops cached frame proxies on image switch.
    fn reset_animation(&mut self) {
        self.animation = AnimationState::new(0);
        let _ = self.animation_cache.clear();
    }

    /// Reports the frame count of animated sources (GIF/WebP/APNG) via ImageIO.
    #[cfg(target_os = "macos")]
    fn spawn_frame_count(&mut self, path: PathBuf, epoch: u64, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let count = cx
                .background_executor()
                .spawn(async move { macos_imageio::frame_count(&path) })
                .await;
            this.update(cx, |view, cx| {
                if view.open_epoch == epoch {
                    view.animation =
                        AnimationState::new(count.filter(|frames| *frames > 1).unwrap_or(0));
                    cx.notify();
                }
            })
            .ok();
        });
        task.detach();
    }

    /// Shows one bounded animation frame without modifying the source file or
    /// resetting the current viewport (FMT-04).
    #[cfg(target_os = "macos")]
    fn show_animation_frame(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.animation.is_animated() {
            return;
        }
        let index = index.min(self.animation.total() - 1);
        let Some(original) = self
            .state
            .info
            .as_ref()
            .map(|info| PathBuf::from(&info.path))
        else {
            return;
        };
        let cache = self.cache.clone();
        let profile = self.state.profile;
        let epoch = self.open_epoch;
        let display_original = original.clone();
        let known = self.animation_cache.get(index);
        let task = cx.spawn(async move |this, cx| {
            let decode_cache = cache.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let limits = DecodeLimits::for_profile(profile);
                    let source = if let Some(path) = known {
                        codec_bridge::IngestSource {
                            ingest_path: path,
                            original_path: original.clone(),
                            format: codec_bridge::format_label(&original),
                        }
                    } else {
                        codec_bridge::prepare_ingest_source_at(
                            &original,
                            &decode_cache,
                            &limits,
                            index,
                        )?
                    };
                    let first = ingest_first_frame(&source.ingest_path, &decode_cache, profile)
                        .map_err(|err| err.to_string())?;
                    Ok::<_, String>((source, first))
                })
                .await;
            match result {
                Ok((source, IngestFirstFrame::Cached { info, prepared })) => {
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch || !view.animation.is_animated() {
                            return;
                        }
                        let _ = view
                            .animation_cache
                            .insert(index, source.ingest_path.clone());
                        let mut info = info;
                        apply_os_codec_display_info(&mut info, &source);
                        view.state.install_prepared(*prepared, info);
                        view.animation.set_index(index);
                        view.invalidate_inspection_caches();
                        cx.notify();
                    })
                    .ok();
                }
                Ok((
                    source,
                    IngestFirstFrame::Preview {
                        info,
                        fingerprint,
                        preview,
                    },
                )) => {
                    let mut info = info;
                    apply_os_codec_display_info(&mut info, &source);
                    let ingest_path = source.ingest_path.clone();
                    let prep_cache = cache.clone();
                    let installed = this
                        .update(cx, |view, cx| {
                            if view.open_epoch != epoch || !view.animation.is_animated() {
                                return false;
                            }
                            let _ = view.animation_cache.insert(index, ingest_path.clone());
                            view.state
                                .show_preview(info.clone(), &preview, &display_original);
                            view.animation.set_index(index);
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !installed {
                        return;
                    }
                    let prep_info = info.clone();
                    let prepared = cx
                        .background_executor()
                        .spawn(async move {
                            prep_cache
                                .prepare(
                                    &ingest_path,
                                    &prep_info,
                                    &fingerprint,
                                    Some(&preview),
                                    profile,
                                )
                                .map_err(|err| err.to_string())
                        })
                        .await;
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch || !view.animation.is_animated() {
                            return;
                        }
                        match prepared {
                            Ok(prepared) => {
                                view.state.install_prepared(prepared, info);
                                view.invalidate_inspection_caches();
                            }
                            Err(err) => view.state.set_open_error(Some(err)),
                        }
                        cx.notify();
                    })
                    .ok();
                }
                Err(err) => {
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch || !view.animation.is_animated() {
                            return;
                        }
                        view.state.set_open_error(Some(err));
                        cx.notify();
                    })
                    .ok();
                }
            }
        });
        task.detach();
    }

    #[cfg(not(target_os = "macos"))]
    fn show_animation_frame(&mut self, _index: usize, _cx: &mut Context<Self>) {}

    /// Toggles playback and spawns a bounded 100 ms timer task that stops on
    /// pause, image switch or view drop.
    fn toggle_animation(&mut self, cx: &mut Context<Self>) {
        let playing = self.animation.toggle_playing();
        if playing {
            let epoch = self.open_epoch;
            let task = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(PLAYBACK_INTERVAL_MS))
                        .await;
                    let next = this
                        .update(cx, |view, cx| {
                            if view.open_epoch != epoch || !view.animation.playing() {
                                return None;
                            }
                            let next = view.animation.advance_playback();
                            if next.is_some() {
                                view.show_animation_frame(next.unwrap_or(0), cx);
                                cx.notify();
                            }
                            next
                        })
                        .ok()
                        .flatten();
                    if next.is_none() {
                        break;
                    }
                }
            });
            task.detach();
        }
        cx.notify();
    }

    fn step_animation(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(index) = self.animation.step(delta) {
            self.show_animation_frame(index, cx);
            cx.notify();
        }
    }

    /// Clears the OCR panel and cancels any in-flight run when the image changes.
    fn reset_ocr(&mut self) {
        self.ocr_cancel.store(true, Ordering::Relaxed);
        self.ocr_cancel = Arc::new(AtomicBool::new(false));
        self.ocr_epoch = self.ocr_epoch.wrapping_add(1);
        self.ocr = OcrPanelState::Idle;
        self.ocr_scroll = ScrollHandle::new();
        self.reset_retouch();
    }

    /// Cancels any in-flight retouch job and resets the panel for a new image.
    fn reset_retouch(&mut self) {
        if let RetouchPanelState::Running(control) = &self.retouch {
            control.cancel();
        }
        self.retouch_epoch = self.retouch_epoch.wrapping_add(1);
        self.retouch = RetouchPanelState::Idle;
        self.retouch_prompt_focused = false;
        self.reset_agent();
    }

    /// Cancels any in-flight chat-edit plan and resets the panel for a new image.
    fn reset_agent(&mut self) {
        if let AgentPanelState::Running(cancel) = &self.agent {
            cancel.store(true, Ordering::Relaxed);
        }
        self.agent_epoch = self.agent_epoch.wrapping_add(1);
        self.agent = AgentPanelState::Idle;
        self.agent_instruction_focused = false;
        self.reset_upscale();
    }

    /// Cancels any in-flight enhancement run and resets the panel.
    fn reset_upscale(&mut self) {
        if let UpscalePanelState::Running(control) = &self.upscale {
            control.cancel();
        }
        self.upscale_epoch = self.upscale_epoch.wrapping_add(1);
        self.upscale = UpscalePanelState::Idle;
        self.reset_bgremove();
    }

    /// Cancels any in-flight background removal run and resets the panel.
    fn reset_bgremove(&mut self) {
        if let BgRemovePanelState::Running(control) = &self.bgremove {
            control.cancel();
        }
        self.bgremove_epoch = self.bgremove_epoch.wrapping_add(1);
        self.bgremove = BgRemovePanelState::Idle;
    }

    /// Runs the local OCR pack on the current image on the background executor.
    fn start_ocr(&mut self, cx: &mut Context<Self>) {
        if matches!(self.ocr, OcrPanelState::Running) {
            return;
        }
        let Some(path) = self
            .state
            .info
            .as_ref()
            .map(|info| PathBuf::from(&info.path))
        else {
            return;
        };
        self.ocr_epoch = self.ocr_epoch.wrapping_add(1);
        let epoch = self.ocr_epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.ocr_cancel = Arc::clone(&cancel);
        self.ocr = OcrPanelState::Running;
        self.ocr_scroll = ScrollHandle::new();
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { plugins::run_ocr(&path, OCR_TIMEOUT, cancel.as_ref()) })
                .await;
            this.update(cx, |view, cx| {
                if view.ocr_epoch != epoch {
                    return;
                }
                view.ocr = match result {
                    Ok(result) => OcrPanelState::Ready(result),
                    Err(err) => OcrPanelState::Error(err),
                };
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Cancels an in-flight OCR run from the sidebar.
    fn cancel_ocr(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.ocr, OcrPanelState::Running) {
            return;
        }
        self.ocr_cancel.store(true, Ordering::Relaxed);
        self.ocr_cancel = Arc::new(AtomicBool::new(false));
        self.ocr_epoch = self.ocr_epoch.wrapping_add(1);
        self.ocr = OcrPanelState::Idle;
        cx.notify();
    }

    /// Switches the local retouch operation and resets the default prompt (PLUG-03).
    fn set_retouch_mode(&mut self, mode: RetouchMode, cx: &mut Context<Self>) {
        self.retouch_mode = mode;
        self.retouch_prompt = mode.default_prompt().to_string();
        self.retouch_prompt_focused = false;
        cx.notify();
    }

    /// Appends one character to the retouch prompt (bounded, no newlines).
    fn push_retouch_prompt_char(&mut self, ch: char, cx: &mut Context<Self>) {
        if ch.is_control() || self.retouch_prompt.chars().count() >= retouch::MAX_PROMPT_LEN {
            return;
        }
        self.retouch_prompt.push(ch);
        cx.notify();
    }

    /// Removes the last character from the retouch prompt.
    fn pop_retouch_prompt_char(&mut self, cx: &mut Context<Self>) {
        if self.retouch_prompt.pop().is_some() {
            cx.notify();
        }
    }

    /// Runs the local retouch backend on the current image and optional selection.
    ///
    /// The backend receives only a read-only path and writes a new PNG beside the
    /// source; the canvas and source file are never modified (PLUG-03).
    fn start_retouch(&mut self, cx: &mut Context<Self>) {
        if matches!(self.retouch, RetouchPanelState::Running(_)) {
            return;
        }
        let Some(info) = self.state.info.as_ref() else {
            return;
        };
        let image = PathBuf::from(&info.path);
        let rect = self
            .state
            .view_selection()
            .map(|rect| [rect.x, rect.y, rect.w, rect.h]);
        let output = match RetouchRequest::unique_output(&image) {
            Ok(output) => output,
            Err(err) => {
                self.retouch = RetouchPanelState::Error(err);
                cx.notify();
                return;
            }
        };
        let request = RetouchRequest::new(
            self.retouch_mode,
            image,
            rect,
            self.retouch_prompt.clone(),
            output,
            info.width,
            info.height,
        );
        if let Err(err) = retouch::validate_request(&request) {
            self.retouch = RetouchPanelState::Error(err);
            cx.notify();
            return;
        }
        self.retouch_epoch = self.retouch_epoch.wrapping_add(1);
        let epoch = self.retouch_epoch;
        let control = Arc::new(RetouchControl::new());
        self.retouch = RetouchPanelState::Running(Arc::clone(&control));
        self.retouch_prompt_focused = false;
        cx.notify();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(retouch::PROGRESS_POLL_MS))
                    .await;
                let active = this
                    .update(cx, |view, cx| {
                        if view.retouch_epoch != epoch
                            || !matches!(view.retouch, RetouchPanelState::Running(_))
                        {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        });
        poll.detach();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    retouch::run_retouch(&request, retouch::RETOUCH_TIMEOUT, control.as_ref())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.retouch_epoch != epoch {
                    return;
                }
                view.retouch = match result {
                    Ok(output) => {
                        let bytes = std::fs::metadata(&output)
                            .map(|meta| meta.len())
                            .unwrap_or(0);
                        RetouchPanelState::Ready { output, bytes }
                    }
                    Err(err) => RetouchPanelState::Error(err),
                };
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Cancels an in-flight local retouch run from the sidebar.
    fn cancel_retouch(&mut self, cx: &mut Context<Self>) {
        if let RetouchPanelState::Running(control) = &self.retouch {
            control.cancel();
        }
        self.retouch_epoch = self.retouch_epoch.wrapping_add(1);
        self.retouch = RetouchPanelState::Idle;
        cx.notify();
    }

    /// Appends one character to the chat-edit instruction (bounded, no newlines).
    fn push_agent_instruction_char(&mut self, ch: char, cx: &mut Context<Self>) {
        if ch.is_control() || self.agent_instruction.chars().count() >= agent::MAX_INSTRUCTION_LEN {
            return;
        }
        self.agent_instruction.push(ch);
        cx.notify();
    }

    /// Removes the last character from the chat-edit instruction.
    fn pop_agent_instruction_char(&mut self, cx: &mut Context<Self>) {
        if self.agent_instruction.pop().is_some() {
            cx.notify();
        }
    }

    /// Asks a user-supplied local agent for a structured edit plan (PLUG-04).
    fn start_agent(&mut self, cx: &mut Context<Self>) {
        if matches!(self.agent, AgentPanelState::Running(_)) {
            return;
        }
        let Some(info) = self.state.info.as_ref() else {
            return;
        };
        let instruction = self.agent_instruction.trim().to_string();
        if instruction.is_empty() {
            self.agent = AgentPanelState::Error(crate::i18n::tr("请输入改图指令").to_string());
            cx.notify();
            return;
        }
        let request = AgentRequest::new(
            instruction,
            PathBuf::from(&info.path),
            info.width,
            info.height,
            self.state
                .view_selection()
                .map(|rect| [rect.x, rect.y, rect.w, rect.h]),
            self.state.all_edit_ops(),
        );
        self.agent_epoch = self.agent_epoch.wrapping_add(1);
        let epoch = self.agent_epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.agent = AgentPanelState::Running(Arc::clone(&cancel));
        self.agent_instruction_focused = false;
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        agent::run_agent(&request, agent::AGENT_TIMEOUT, cancel.as_ref())
                    })
                    .await;
            this.update(cx, |view, cx| {
                if view.agent_epoch != epoch {
                    return;
                }
                view.agent = match result {
                    Ok(plan) => AgentPanelState::Ready(plan),
                    Err(err) => AgentPanelState::Error(err),
                };
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Cancels an in-flight local agent request.
    fn cancel_agent(&mut self, cx: &mut Context<Self>) {
        if let AgentPanelState::Running(cancel) = &self.agent {
            cancel.store(true, Ordering::Relaxed);
        }
        self.agent_epoch = self.agent_epoch.wrapping_add(1);
        self.agent = AgentPanelState::Idle;
        cx.notify();
    }

    /// Applies a validated edit plan as a single undoable step; retouch actions
    /// are staged into the retouch panel for an explicit second user action.
    fn apply_agent_plan(&mut self, cx: &mut Context<Self>) {
        let AgentPanelState::Ready(plan) = &self.agent else {
            return;
        };
        let mut core_ops = Vec::new();
        let mut staged_retouch: Option<(crate::retouch::RetouchMode, String)> = None;
        for action in &plan.actions {
            match action {
                PlanAction::Core(op) => core_ops.push(*op),
                PlanAction::Retouch { mode, prompt } => {
                    if staged_retouch.is_none() {
                        staged_retouch = Some((*mode, prompt.clone()));
                    }
                }
            }
        }
        if !core_ops.is_empty()
            && let Err(err) = self.state.push_edit_ops(core_ops)
        {
            self.agent = AgentPanelState::Error(err);
            cx.notify();
            return;
        }
        if let Some((mode, prompt)) = staged_retouch {
            self.retouch_mode = mode;
            self.retouch_prompt = prompt;
            self.retouch = RetouchPanelState::Idle;
        }
        self.agent = AgentPanelState::Idle;
        cx.notify();
    }

    /// Selects the enhancement operation (denoise / upscale / deblur).
    fn set_upscale_mode(&mut self, mode: UpscaleMode, cx: &mut Context<Self>) {
        if matches!(self.upscale, UpscalePanelState::Running(_)) {
            return;
        }
        self.upscale_mode = mode;
        cx.notify();
    }

    /// Runs the local enhancement backend on demand; never live per-frame (M4-02).
    fn start_upscale(&mut self, cx: &mut Context<Self>) {
        if matches!(self.upscale, UpscalePanelState::Running(_)) {
            return;
        }
        let Some(info) = self.state.info.as_ref() else {
            return;
        };
        let image = PathBuf::from(&info.path);
        let output = match UpscaleRequest::unique_output(&image, self.upscale_mode) {
            Ok(output) => output,
            Err(err) => {
                self.upscale = UpscalePanelState::Error(err);
                cx.notify();
                return;
            }
        };
        let request =
            UpscaleRequest::new(self.upscale_mode, image, output, info.width, info.height);
        if let Err(err) = upscale::validate_request(&request) {
            self.upscale = UpscalePanelState::Error(err);
            cx.notify();
            return;
        }
        self.upscale_epoch = self.upscale_epoch.wrapping_add(1);
        let epoch = self.upscale_epoch;
        let control = Arc::new(RetouchControl::new());
        self.upscale = UpscalePanelState::Running(Arc::clone(&control));
        cx.notify();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(upscale::PROGRESS_POLL_MS))
                    .await;
                let active = this
                    .update(cx, |view, cx| {
                        if view.upscale_epoch != epoch
                            || !matches!(view.upscale, UpscalePanelState::Running(_))
                        {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        });
        poll.detach();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    upscale::run_upscale(&request, upscale::UPSCALE_TIMEOUT, control.as_ref())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.upscale_epoch != epoch {
                    return;
                }
                view.upscale = match result {
                    Ok((output, metrics)) => UpscalePanelState::Ready { output, metrics },
                    Err(err) => UpscalePanelState::Error(err),
                };
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Cancels an in-flight enhancement run.
    fn cancel_upscale(&mut self, cx: &mut Context<Self>) {
        if let UpscalePanelState::Running(control) = &self.upscale {
            control.cancel();
        }
        self.upscale_epoch = self.upscale_epoch.wrapping_add(1);
        self.upscale = UpscalePanelState::Idle;
        cx.notify();
    }

    /// Selects what replaces the removed background (M4-03).
    fn set_bgremove_fill(&mut self, fill: BackgroundFill, cx: &mut Context<Self>) {
        if matches!(self.bgremove, BgRemovePanelState::Running(_)) {
            return;
        }
        self.bgremove_fill = fill;
        cx.notify();
    }

    /// Runs the local background removal backend on demand; never live per-frame (M4-03).
    fn start_bgremove(&mut self, cx: &mut Context<Self>) {
        if matches!(self.bgremove, BgRemovePanelState::Running(_)) {
            return;
        }
        let Some(info) = self.state.info.as_ref() else {
            return;
        };
        let image = PathBuf::from(&info.path);
        let output = match BgRemoveRequest::unique_output(&image, self.bgremove_fill) {
            Ok(output) => output,
            Err(err) => {
                self.bgremove = BgRemovePanelState::Error(err);
                cx.notify();
                return;
            }
        };
        let request =
            BgRemoveRequest::new(image, output, self.bgremove_fill, info.width, info.height);
        if let Err(err) = bgremove::validate_request(&request) {
            self.bgremove = BgRemovePanelState::Error(err);
            cx.notify();
            return;
        }
        self.bgremove_epoch = self.bgremove_epoch.wrapping_add(1);
        let epoch = self.bgremove_epoch;
        let control = Arc::new(RetouchControl::new());
        self.bgremove = BgRemovePanelState::Running(Arc::clone(&control));
        cx.notify();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(bgremove::PROGRESS_POLL_MS))
                    .await;
                let active = this
                    .update(cx, |view, cx| {
                        if view.bgremove_epoch != epoch
                            || !matches!(view.bgremove, BgRemovePanelState::Running(_))
                        {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
        });
        poll.detach();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    bgremove::run_bgremove(&request, bgremove::BGREMOVE_TIMEOUT, control.as_ref())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.bgremove_epoch != epoch {
                    return;
                }
                view.bgremove = match result {
                    Ok((output, metrics)) => BgRemovePanelState::Ready { output, metrics },
                    Err(err) => BgRemovePanelState::Error(err),
                };
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Cancels an in-flight background removal run.
    fn cancel_bgremove(&mut self, cx: &mut Context<Self>) {
        if let BgRemovePanelState::Running(control) = &self.bgremove {
            control.cancel();
        }
        self.bgremove_epoch = self.bgremove_epoch.wrapping_add(1);
        self.bgremove = BgRemovePanelState::Idle;
        cx.notify();
    }

    /// Re-reads the local pack manifest off the UI thread (no network, no spawn).
    fn refresh_packs(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let discovery = cx
                .background_executor()
                .spawn(async move { plugins::discover_packs() })
                .await;
            this.update(cx, |view, cx| {
                view.packs = discovery;
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Schedules bounded neighbour-ring tile decodes on GPUI's background executor.
    /// `render_dirty` never decodes neighbour tiles synchronously; results are backfilled
    /// into the bounded core cache on the UI thread and stale epochs are discarded (M1-30).
    fn schedule_tile_prefetch(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.state.prefetch_tile_plan() else {
            return;
        };
        let crate::tile_prefetch::TilePrefetchRequest {
            epoch,
            plan,
            dir,
            grid,
        } = request;
        for (tx, ty) in self.tile_prefetch.take_batch(&plan) {
            let dir = dir.clone();
            let task = cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        crate::tile_prefetch::decode_prefetch_tile(&dir, &grid, tx, ty)
                    })
                    .await;
                this.update(cx, |view, _cx| {
                    view.tile_prefetch.finish((tx, ty));
                    if let Ok(tile) = decoded {
                        view.state.backfill_prefetched_tile(epoch, tx, ty, tile);
                    }
                    view.schedule_tile_prefetch(_cx);
                })
                .ok();
            });
            task.detach();
        }
    }

    /// Arms the L1 (150 ms) and L2 (400 ms) dwell timers after navigation. Continuous
    /// navigation resets the clock and bumps the epoch, cancelling in-flight work (M1-34).
    fn arm_neighbour_prefetch_timers(&mut self, cx: &mut Context<Self>) {
        if !self.neighbour_prefetch.policy().enabled {
            return;
        }
        let epoch = self.neighbour_prefetch.epoch();
        for wait in [L1_DWELL, L2_DWELL] {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |view, cx| {
                    if view.neighbour_prefetch.epoch() == epoch
                        && view.neighbour_prefetch.policy().enabled
                    {
                        view.schedule_neighbour_prefetch(cx);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Schedules L1 reduced-preview decodes and L2 ingest-cache warming on the background
    /// executor from the pure `NeighbourPrefetch::plan` (M1-34).
    fn schedule_neighbour_prefetch(&mut self, cx: &mut Context<Self>) {
        if !self.neighbour_prefetch.policy().enabled {
            return;
        }
        let ordered: Vec<PathBuf> = self
            .state
            .strip()
            .map(|strip| {
                (0..strip.len())
                    .filter_map(|index| strip.path(index))
                    .collect()
            })
            .unwrap_or_default();
        if ordered.is_empty() {
            return;
        }
        let current = self
            .state
            .info
            .as_ref()
            .map(|info| PathBuf::from(&info.path))
            .or_else(|| self.state.selected_thumbnail_path());
        // Tier L0: read neighbour metadata from the index at zero decode cost.
        if !self.prefetch_index_attempted {
            self.prefetch_index_attempted = true;
            self.prefetch_index = Index::open(DEFAULT_INDEX_FILE).ok().map(Arc::new);
        }
        if let Some(index) = self
            .prefetch_index
            .as_deref()
            .or(self.wall_index.as_deref())
        {
            self.neighbour_prefetch.l0_probe_neighbours(
                index,
                &ordered,
                current.as_deref(),
                self.neighbour_prefetch.direction(),
            );
        }
        let plan = self
            .neighbour_prefetch
            .plan(&ordered, current.as_deref(), Instant::now());
        if plan.is_empty() {
            return;
        }
        let epoch = plan.epoch;
        let profile = self.state.profile;
        let limits = DecodeLimits::for_profile(profile);

        for path in plan.l1 {
            if !self.neighbour_prefetch.mark_inflight(&path) {
                continue;
            }
            let decode_path = path.clone();
            let task = cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        codec_bridge::thumbnail_rgba(
                            &decode_path,
                            PREFETCH_PREVIEW_MAX_EDGE,
                            limits,
                        )
                    })
                    .await;
                this.update(cx, |view, _cx| match decoded {
                    Ok(image) => {
                        view.neighbour_prefetch
                            .insert_preview(epoch, path.clone(), image);
                    }
                    Err(_) => view.neighbour_prefetch.finish_inflight(epoch, &path),
                })
                .ok();
            });
            task.detach();
        }

        let cache = self.cache.clone();
        for path in plan.l2 {
            if !self.neighbour_prefetch.mark_inflight(&path) {
                continue;
            }
            let warm_path = path.clone();
            let cache = cache.clone();
            let task = cx.spawn(async move |this, cx| {
                let warmed = cx
                    .background_executor()
                    .spawn(async move {
                        let source =
                            codec_bridge::prepare_ingest_source(&warm_path, &cache, &limits)?;
                        // PreparedImage is dropped immediately: only the ingest disk cache
                        // keeps the entry, no decoded image is held in memory.
                        let _ = peekaboo_core::ingest_image(&source.ingest_path, &cache, profile)
                            .map_err(|err| err.to_string())?;
                        Ok::<_, String>(())
                    })
                    .await;
                this.update(cx, |view, _cx| {
                    view.neighbour_prefetch.finish_inflight(epoch, &path);
                    if warmed.is_ok() {
                        view.neighbour_prefetch.record_l2_warm(epoch, &path);
                    }
                })
                .ok();
            });
            task.detach();
        }
    }

    /// Renders and uploads the dirty frame, coalescing rapid pan/zoom updates (M1-22).
    ///
    /// GPUI 0.2.2 `RenderImage` is immutable, so each upload allocates a full
    /// framebuffer copy and replaces the sprite-atlas texture. Rather than doing
    /// that on every pointer event, partial dirty frames inside `UPLOAD_INTERVAL`
    /// are deferred. Core's `render_dirty` keeps `last_frame` at the last painted
    /// viewport, so the eventual render covers the union of every skipped viewport
    /// delta in one pass. Full-frame repaints and the first frame after idle are
    /// never delayed.
    fn paint_dirty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = monotonic_micros();
        if !self.state.needs_render() {
            self.upload_flush_scheduled = false;
            return;
        }
        let fb = &self.state.framebuffer;
        let full_dirty = fb
            .dirty_rect()
            .zip(PixelRect::full(fb.width(), fb.height()))
            .is_some_and(|(dirty, full)| dirty == full);
        // Opt-out for A/B benchmarking of the coalescing path.
        let force = full_dirty || std::env::var_os("PEEKABOO_NO_FRAME_COALESCE").is_some();
        match self.frames.plan(force, now) {
            FrameDecision::RenderNow => {
                self.upload_flush_scheduled = false;
                let started = Instant::now();
                let Some(dirty) = self.state.render_frame() else {
                    return;
                };
                let render = started.elapsed();
                if let Some(report) = self.upload(dirty, window) {
                    self.frames.record_upload(
                        now,
                        started.elapsed(),
                        render,
                        report.upload,
                        report.alloc_bytes,
                        report.dirty_bytes,
                    );
                    // `render_frame` only reports a dirty rect when image tiles were drawn.
                    if self.state.has_image() {
                        self.startup.mark_image_pixels(Instant::now());
                        self.flush_startup_report(Instant::now());
                    }
                }
            }
            FrameDecision::Defer { wait } => {
                self.frames.record_deferred(now);
                self.schedule_upload_flush(wait, cx);
            }
        }
    }

    /// Notifies the view once the current upload interval elapses so a deferred
    /// dirty frame is always flushed, even when input has stopped.
    fn schedule_upload_flush(&mut self, wait: Duration, cx: &mut Context<Self>) {
        if self.upload_flush_scheduled {
            return;
        }
        self.upload_flush_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |view, cx| {
                view.upload_flush_scheduled = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Hands the dirty region of the core framebuffer to GPUI as a `RenderImage`
    /// (RGBA → BGRA byte swap, the channel order GPUI's image cache expects).
    ///
    /// Only rows inside `dirty` are rewritten; the previous frame's BGRA bytes are
    /// the base, which removes the second persistent full-canvas `staging` buffer
    /// that previously sat alongside `self.image`. GPUI 0.2.2 has no partial texture
    /// update API, so the resulting buffer is still a full-frame allocation/upload.
    fn upload(&mut self, dirty: PixelRect, window: &mut Window) -> Option<UploadReport> {
        let started = Instant::now();
        let (width, height) = (
            self.state.framebuffer.width(),
            self.state.framebuffer.height(),
        );
        if width == 0 || height == 0 {
            return None;
        }
        let stride = width as usize * 4;
        let total = stride * height as usize;
        let mut pixels = self
            .image
            .as_ref()
            .and_then(|image| image.as_bytes(0))
            .filter(|bytes| bytes.len() == total)
            .map(|bytes| bytes.to_vec())
            .unwrap_or_else(|| vec![0; total]);
        let fb = self.state.framebuffer.rgba();
        for y in dirty.y0..dirty.y1 {
            let start = y as usize * stride + dirty.x0 as usize * 4;
            let end = y as usize * stride + dirty.x1 as usize * 4;
            let src = &fb[start..end];
            let dst = &mut pixels[start..end];
            for (out, input) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                out[0] = input[2];
                out[1] = input[1];
                out[2] = input[0];
                out[3] = input[3];
            }
        }
        let alloc_bytes = pixels.len() as u64;
        let buffer = match rgba_image_buffer(width, height, pixels) {
            Ok(buffer) => buffer,
            Err(message) => {
                eprintln!("peekaboo-gui: {message}");
                std::process::exit(1);
            }
        };
        let new_image = Arc::new(RenderImage::new(vec![Frame::new(buffer)]));
        // GPUI keeps one GPU texture per RenderImage id; retire older generations
        // before dropping their atlas entries so a cached scene never sees a
        // missing DirectX atlas slot.
        if let Some(old) = self.image.replace(new_image) {
            self.retired_images.push_back(old);
            while self.retired_images.len() > 4 {
                if let Some(retired) = self.retired_images.pop_front() {
                    let _ = window.drop_image(retired);
                }
            }
        }
        Some(UploadReport {
            alloc_bytes,
            dirty_bytes: dirty.width() as u64 * dirty.height() as u64 * 4,
            upload: started.elapsed(),
        })
    }

    /// Synthetic 300 % pan sweep for the opt-in `--bench-pan` harness (M1-22).
    /// Keeps the app in normal render/upload paths so the recorded bytes match
    /// real interactive panning.
    fn start_pan_bench(&mut self, cx: &mut Context<Self>) {
        let Some(secs) = self.bench.pan_secs else {
            return;
        };
        if self.bench_started {
            return;
        }
        self.bench_started = true;
        let task = cx.spawn(async move |this, cx| {
            // Let the first fit render settle before zooming into 300 %.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let started_at = Instant::now();
            this.update(cx, |view, cx| {
                view.bench_started_at = Some(started_at);
                let current = (view.state.zoom_percent().max(1) as f32) / 100.0;
                view.state
                    .zoom_at_pointer((3.0 / current).max(0.01), (0.0, 0.0));
                cx.notify();
            })
            .ok();
            let mut step = 0u32;
            while started_at.elapsed() < Duration::from_secs(secs) {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                this.update(cx, |view, cx| {
                    let dx = if step % 40 < 20 { 8.0 } else { -8.0 };
                    let dy = if (step / 20).is_multiple_of(2) {
                        2.0
                    } else {
                        -2.0
                    };
                    view.state.pan_by(dx, dy);
                    cx.notify();
                })
                .ok();
                step += 1;
            }
            this.update(cx, |view, cx| {
                view.finish_pan_bench(started_at.elapsed());
                cx.quit();
            })
            .ok();
        });
        task.detach();
    }

    /// Synthetic anchored zoom sweep for the opt-in `--bench-zoom` harness (ZOOM-01).
    /// Oscillates exponentially around a fixed off-centre anchor so both the overview
    /// and the sharp tile path are exercised through normal render/upload paths.
    fn start_zoom_bench(&mut self, cx: &mut Context<Self>) {
        let Some(secs) = self.bench.zoom_secs else {
            return;
        };
        if self.bench_started {
            return;
        }
        self.bench_started = true;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let started_at = Instant::now();
            this.update(cx, |view, _cx| {
                view.bench_started_at = Some(started_at);
            })
            .ok();
            let mut step = 0u32;
            while started_at.elapsed() < Duration::from_secs(secs) {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                this.update(cx, |view, cx| {
                    let anchor = (
                        view.canvas_fb_w as f32 / view.canvas_scale.max(0.01) * 0.4,
                        view.canvas_fb_h as f32 / view.canvas_scale.max(0.01) * 0.45,
                    );
                    let factor = if step % 60 < 30 { 1.12 } else { 1.0 / 1.12 };
                    view.state.zoom_at_pointer(factor, anchor);
                    cx.notify();
                })
                .ok();
                step += 1;
            }
            this.update(cx, |view, cx| {
                view.finish_bench(
                    started_at.elapsed(),
                    "synthetic-zoom-anchored",
                    "peekaboo-bench-zoom",
                );
                cx.quit();
            })
            .ok();
        });
        task.detach();
    }

    fn finish_pan_bench(&self, elapsed: Duration) {
        self.finish_bench(elapsed, "synthetic-pan-300pct", "peekaboo-bench-pan");
    }

    fn finish_bench(&self, elapsed: Duration, mode: &'static str, prefix: &'static str) {
        let stats = self.frames.stats(monotonic_micros());
        let report = serde_json::json!({
            "schema_version": 1,
            "mode": mode,
            "coalescing": if std::env::var_os("PEEKABOO_NO_FRAME_COALESCE").is_some() {
                "disabled"
            } else {
                "enabled"
            },
            "elapsed_ms": elapsed.as_millis() as u64,
            "framebuffer": [self.state.framebuffer.width(), self.state.framebuffer.height()],
            "zoom_percent": self.state.zoom_percent(),
            "frames": stats.total_frames,
            "uploads": stats.total_uploads,
            "deferred_frames": stats.total_deferred_frames,
            "alloc_bytes_per_sec": average_per_sec(stats.total_alloc_bytes, elapsed),
            "uploaded_bytes_per_sec": average_per_sec(stats.total_uploaded_bytes, elapsed),
            "dirty_bytes_per_sec": average_per_sec(stats.total_dirty_bytes, elapsed),
            "total_alloc_bytes": stats.total_alloc_bytes,
            "total_uploaded_bytes": stats.total_uploaded_bytes,
            "total_dirty_bytes": stats.total_dirty_bytes,
            "frame_p95_ms": stats.frame_p95_ms,
            "render_p95_ms": stats.render_p95_ms,
            "upload_p95_ms": stats.upload_p95_ms,
            "interval_p95_ms": stats.interval_p95_ms,
            "frame_p99_ms": stats.frame_p99_ms,
            "render_p99_ms": stats.render_p99_ms,
            "upload_p99_ms": stats.upload_p99_ms,
            "interval_p99_ms": stats.interval_p99_ms,
            "hitch_count": stats.hitch_count,
            "window_uploads_per_sec": stats.uploads,
            "window_alloc_bytes_per_sec": stats.alloc_bytes_per_sec,
            "window_uploaded_bytes_per_sec": stats.uploaded_bytes_per_sec,
        });
        let json = report.to_string();
        println!("{prefix} {json}");
        if let Some(out) = &self.bench.out {
            if let Some(parent) = out.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(err) = std::fs::write(out, format!("{json}\n")) {
                eprintln!(
                    "peekaboo-gui: could not write bench report to {}: {err}",
                    out.display()
                );
            }
        }
    }

    fn strip_viewport_width(win_w: f32) -> f32 {
        (win_w - theme::THUMBNAIL_LABEL_WIDTH - theme::THUMBNAIL_PADDING * 2.0 - theme::SPACE_3)
            .max(1.0)
    }

    fn strip_viewport_height(win_h: f32) -> f32 {
        (win_h
            - theme::TITLEBAR_HEIGHT
            - theme::THUMBNAIL_STRIP_HEIGHT * 0.5
            - theme::THUMBNAIL_PADDING * 2.0)
            .max(1.0)
    }

    fn strip_viewport(&self, win_w: f32, win_h: f32) -> f32 {
        if self.state.strip_position().is_vertical() {
            Self::strip_viewport_height(win_h)
        } else {
            Self::strip_viewport_width(win_w)
        }
    }

    fn strip_offset(&self) -> f32 {
        let offset = if self.state.strip_position().is_vertical() {
            self.strip_scroll.offset().y
        } else {
            self.strip_scroll.offset().x
        };
        -offset.to_f64() as f32
    }

    fn strip_extent() -> f32 {
        theme::THUMBNAIL_SIZE + theme::THUMBNAIL_GAP
    }

    /// Bounded 36 px recent-entry thumbnails decoded on the background executor (UX-04).
    /// Only runs while the welcome panel or settings recents are visible; never decodes
    /// full frames on the UI thread.
    fn update_recent_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.recent_thumbs
            .retain(|path, _| self.prefs.recent.contains(path));
        self.pending_recent_thumbs
            .retain(|path| self.prefs.recent.contains(path));
        self.failed_recent_thumbs
            .retain(|path| self.prefs.recent.contains(path));
        let thumb_px = theme::RECENT_THUMBNAIL as u32;
        for path in self.prefs.recent.iter().take(crate::prefs::MAX_RECENT) {
            if self.recent_thumbs.contains_key(path)
                || self.pending_recent_thumbs.contains(path)
                || self.failed_recent_thumbs.contains(path)
            {
                continue;
            }
            if !path.is_file() {
                self.failed_recent_thumbs.insert(path.clone());
                continue;
            }
            self.pending_recent_thumbs.insert(path.clone());
            let path = path.clone();
            let decode_path = path.clone();
            let task = cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        codec_bridge::thumbnail_rgba(
                            &decode_path,
                            thumb_px,
                            DecodeLimits::default(),
                        )
                    })
                    .await;
                this.update(cx, |view, cx| {
                    view.pending_recent_thumbs.remove(&path);
                    let buffer = decoded.ok().and_then(|decoded_image| {
                        let mut buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(
                            decoded_image.width,
                            decoded_image.height,
                            decoded_image.rgba,
                        )?;
                        // GPUI expects BGRA.
                        for pixel in buffer.as_chunks_mut::<4>().0 {
                            pixel.swap(0, 2);
                        }
                        Some(buffer)
                    });
                    match buffer {
                        Some(buffer) => {
                            view.recent_thumbs
                                .insert(path, Arc::new(RenderImage::new(vec![Frame::new(buffer)])));
                            cx.notify();
                        }
                        None => {
                            view.failed_recent_thumbs.insert(path);
                        }
                    }
                })
                .ok();
            });
            task.detach();
        }
    }

    // ---- 2D virtualised thumbnail wall (BRW-01) ---------------------------------

    /// Loads the persistent index once on the background executor (metadata only)
    /// so wall search and grouping use L0/L1 fields without blocking a frame.
    fn ensure_wall_index(&mut self, cx: &mut Context<Self>) {
        if self.wall_index_attempted {
            return;
        }
        self.wall_index_attempted = true;
        let task = cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async {
                    let path = default_cache_root().ok()?.join(DEFAULT_INDEX_FILE);
                    Index::open(path).ok().map(Arc::new)
                })
                .await;
            this.update(cx, |view, cx| {
                if let Some(index) = loaded {
                    view.wall_index = Some(index);
                    if view.prefs.workspace() == Some(Workspace::Wall) {
                        view.sync_wall_source(cx);
                    }
                }
            })
            .ok();
        });
        task.detach();
    }

    /// Rebuilds wall items from the current folder scan + persistent index on a
    /// background thread. No thumbnail is decoded here.
    fn sync_wall_source(&mut self, cx: &mut Context<Self>) {
        self.ensure_wall_index(cx);
        let Some(strip) = self.state.strip() else {
            return;
        };
        let paths: Vec<PathBuf> = (0..strip.len()).filter_map(|i| strip.path(i)).collect();
        let view = self.wall.view;
        let sort = self.wall.sort;
        let query = self.wall.query.clone();
        let anchor = self
            .wall
            .selected_path()
            .map(Path::to_path_buf)
            .or_else(|| self.state.selected_thumbnail_path());
        let index = self.wall_index.clone();
        self.wall_epoch = self.wall_epoch.wrapping_add(1);
        let epoch = self.wall_epoch;
        let task = cx.spawn(async move |this, cx| {
            let built = cx
                .background_executor()
                .spawn(async move {
                    let (source, enriched) = enrich_paths(&paths, index.as_deref());
                    let mut wall = BrowseWall::from_items(
                        source,
                        view,
                        sort,
                        BrowseFilter::default(),
                        query,
                        anchor,
                    );
                    wall.index_enriched = enriched;
                    wall
                })
                .await;
            this.update(cx, |view, cx| {
                if view.wall_epoch != epoch || view.prefs.workspace() != Some(Workspace::Wall) {
                    return;
                }
                view.wall = built;
                view.wall.set_columns(view.wall.columns.max(1));
                if let Some(ctx) = view.wall_context.take() {
                    view.wall.restore(&ctx, 600.0);
                    view.wall_scroll
                        .set_offset(point(px(0.0), px(-view.wall.scroll_px)));
                }
                view.wall.cancel_press();
                view.wall_preview = None;
                view.wall_hold_at = None;
                view.wall_pending.clear();
                view.wall_failed.clear();
                view.wall_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Arms a press on a wall cell. A short click opens the image; holding shows
    /// an enlarged preview instead.
    fn on_wall_press(&mut self, index: usize, cx: &mut Context<Self>) {
        use crate::browse_wall::HOLD_PREVIEW_DELAY;
        let now = Instant::now();
        if !self.wall.press(index, now) {
            return;
        }
        let epoch = self.wall_epoch;
        self.wall_hold_at = Some(now);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(HOLD_PREVIEW_DELAY + Duration::from_millis(24))
                .await;
            this.update(cx, |view, cx| {
                if view.wall_hold_at != Some(now) || view.wall_epoch != epoch {
                    return;
                }
                view.wall_hold_at = None;
                if let Some(path) = view.wall.tick(Instant::now()) {
                    view.spawn_wall_preview(path, cx);
                    cx.notify();
                }
            })
            .ok();
        });
        task.detach();
    }

    /// Finishes a press, opening the full-size image on a short click and saving
    /// the browsing context so `⌥3` restores it later.
    fn on_wall_release(&mut self, window: &Window, cx: &mut Context<Self>) {
        let release = self.wall.release(Instant::now());
        self.wall_hold_at = None;
        if let WallRelease::Open(path) = release {
            self.wall_context = Some(self.wall.context());
            self.apply_workspace(Workspace::Simple, window, cx);
            self.request_open(path, cx);
        } else {
            self.wall_preview = None;
            cx.notify();
        }
    }

    fn cancel_wall_press(&mut self) {
        if self.wall_hold_at.is_some() {
            self.wall.cancel_press();
            self.wall_hold_at = None;
            self.wall_preview = None;
        }
    }

    fn spawn_wall_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.wall_preview_pending.contains(&path) {
            return;
        }
        self.wall_preview_pending.insert(path.clone());
        let epoch = self.wall_epoch;
        let decode_path = path.clone();
        let task = cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    codec_bridge::thumbnail_rgba(
                        &decode_path,
                        WALL_PREVIEW_PX,
                        DecodeLimits::default(),
                    )
                })
                .await;
            this.update(cx, |view, cx| {
                view.wall_preview_pending.remove(&path);
                if view.wall_epoch != epoch
                    || view.wall.preview_path.as_deref() != Some(path.as_path())
                {
                    return;
                }
                if let Ok(image) = decoded
                    && let Some(render) =
                        render_image_from_rgba(image.width, image.height, image.rgba)
                {
                    view.wall_preview = Some((path, render));
                    cx.notify();
                }
            })
            .ok();
        });
        task.detach();
    }

    /// Decodes only the visible window plus overscan and evicts off-screen GPU
    /// textures, keeping wall memory bounded regardless of library size.
    fn update_wall_thumbnails(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        viewport_h: f32,
    ) {
        let range = self.wall.visible_range(viewport_h);
        let keep_lo = range.start.saturating_sub(self.wall.columns * 2);
        let keep_hi = (range.end + self.wall.columns * 2).min(self.wall.model.items.len());
        let keep: HashSet<PathBuf> = self.wall.model.items[keep_lo..keep_hi]
            .iter()
            .map(|item| item.path.clone())
            .collect();
        let stale: Vec<PathBuf> = self
            .wall_thumbs
            .keys()
            .filter(|path| !keep.contains(*path))
            .cloned()
            .collect();
        for path in stale {
            self.wall_thumb_order.retain(|p| p != &path);
            if let Some(old) = self.wall_thumbs.remove(&path) {
                if let Some(n) = self.estimate_thumb_bytes(&old) {
                    self.wall_thumb_bytes = self.wall_thumb_bytes.saturating_sub(n);
                }
                let _ = window.drop_image(old);
            }
        }

        let epoch = self.wall_epoch;
        for index in range {
            let Some(path) = self
                .wall
                .model
                .items
                .get(index)
                .map(|item| item.path.clone())
            else {
                continue;
            };
            if self.wall_thumbs.contains_key(&path)
                || self.wall_pending.contains(&path)
                || self.wall_failed.contains(&(path.clone(), WALL_THUMB_PX))
            {
                continue;
            }
            self.wall_pending.insert(path.clone());
            let task = cx.spawn(async move |this, cx| {
                let decode_path = path.clone();
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        codec_bridge::thumbnail_rgba(
                            &decode_path,
                            WALL_THUMB_PX,
                            DecodeLimits::default(),
                        )
                    })
                    .await;
                this.update(cx, |view, cx| {
                    view.wall_pending.remove(&path);
                    if view.wall_epoch != epoch {
                        return;
                    }
                    match decoded {
                        Ok(image) => {
                            if let Some(render) =
                                render_image_from_rgba(image.width, image.height, image.rgba)
                            {
                                let bytes = view.estimate_thumb_bytes(&render).unwrap_or(0);
                                if bytes <= WALL_THUMB_BUDGET {
                                    while view.wall_thumb_bytes + bytes > WALL_THUMB_BUDGET
                                        && let Some(old_path) = view.wall_thumb_order.pop_front()
                                        && let Some(old) = view.wall_thumbs.remove(&old_path)
                                    {
                                        view.wall_thumb_bytes =
                                            view.wall_thumb_bytes.saturating_sub(
                                                view.estimate_thumb_bytes(&old).unwrap_or(0),
                                            );
                                        cx.drop_image(old, None);
                                    }
                                    view.wall_thumb_order.push_back(path.clone());
                                    view.wall_thumb_bytes += bytes;
                                    view.wall_thumbs.insert(path.clone(), render);
                                } else {
                                    view.wall_failed.insert((path, WALL_THUMB_PX));
                                }
                            } else {
                                view.wall_failed.insert((path, WALL_THUMB_PX));
                            }
                        }
                        Err(_) => {
                            view.wall_failed.insert((path, WALL_THUMB_PX));
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
            task.detach();
        }
    }

    fn estimate_thumb_bytes(&self, render: &RenderImage) -> Option<usize> {
        render.as_bytes(0).map(|bytes| bytes.len())
    }

    /// Renders the 2D virtualised wall: only `visible_range` cells exist in the
    /// element tree, positioned absolutely inside a bounded-height scroll canvas.
    fn browse_wall_pane(&self, cx: &mut Context<Self>, wall_w: f32, wall_h: f32) -> AnyElement {
        let viewport_h = (wall_h - WALL_HEADER_H).max(1.0);
        let range = self.wall.visible_range(viewport_h);
        let content_h = self.wall.content_height(viewport_h);
        let count = self.wall.model.items.len();

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_2))
            .h(px(WALL_HEADER_H))
            .flex_shrink_0()
            .px(px(theme::SPACE_3))
            .bg(rgb(self.palette.bg_panel))
            .border_b_1()
            .border_color(rgb(self.palette.border_subtle));
        header = header.child(
            div()
                .flex_shrink_0()
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(self.palette.text_secondary))
                .child(crate::fmt!("图墙 · {count} 张", count = count)),
        );
        header = header.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_0_5))
                .p(px(theme::SPACE_0_5))
                .rounded_md()
                .bg(rgb(self.palette.bg_control))
                .border_1()
                .border_color(rgb(self.palette.border_subtle))
                .children(BrowseView::ALL.into_iter().enumerate().map(|(idx, view)| {
                    let active = self.wall.view == view;
                    div()
                        .id(("wall-view", idx))
                        .px(px(theme::SPACE_2))
                        .h(px(theme::CONTROL_LG))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(rgb(if active {
                            self.palette.bg_control_active
                        } else {
                            self.palette.bg_control
                        }))
                        .cursor_pointer()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(if active {
                            self.palette.text_primary
                        } else {
                            self.palette.text_secondary
                        }))
                        .hover(|style| style.bg(rgb(self.palette.state_hover)))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                            this.wall.set_view(view, viewport_h);
                            this.wall_scroll
                                .set_offset(point(px(0.0), px(-this.wall.scroll_px)));
                            this.wall_epoch = this.wall_epoch.wrapping_add(1);
                            cx.notify();
                        }))
                        .child(view.label())
                })),
        );
        let clear_viewport_h = viewport_h;
        let search = if self.wall.query.is_empty() {
            div()
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(self.palette.text_tertiary))
                .child(crate::i18n::tr(
                    "直接输入以按文件名 / 目录 / 格式 / 相机搜索…",
                ))
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::SPACE_1))
                .child(
                    div()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_primary))
                        .child(self.wall.query.clone()),
                )
                .child(
                    div()
                        .id("wall-clear-query")
                        .cursor_pointer()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_tertiary))
                        .hover(|style| style.text_color(rgb(self.palette.text_primary)))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                            this.wall.set_query(String::new(), clear_viewport_h);
                            this.wall_scroll.set_offset(point(px(0.0), px(0.0)));
                            cx.notify();
                        }))
                        .child("×"),
                )
        };
        header = header.child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h(px(theme::CONTROL_LG))
                .items_center()
                .px(px(theme::SPACE_2))
                .rounded_sm()
                .bg(rgb(self.palette.bg_app))
                .border_1()
                .border_color(rgb(self.palette.border_subtle))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(search),
        );
        if !self.wall.index_enriched {
            header = header.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(crate::i18n::tr(
                        "L0 元数据 · 可运行 peekaboo index refresh 丰富搜索",
                    )),
            );
        }

        let mut cells: Vec<AnyElement> = Vec::new();
        for index in range {
            let Some(item) = self.wall.model.items.get(index) else {
                continue;
            };
            let (x, y) = self.wall.cell_position(index);
            let image = self.wall_thumbs.get(&item.path).cloned();
            let selected = self.wall.model.selected == Some(index);
            let failed = self
                .wall_failed
                .contains(&(item.path.clone(), WALL_THUMB_PX));
            let thumb: AnyElement = match image {
                Some(image) => div()
                    .size_full()
                    .rounded(px(theme::RADIUS_SM))
                    .overflow_hidden()
                    .child(img(image).size_full().object_fit(ObjectFit::Cover))
                    .into_any_element(),
                None if failed => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::RADIUS_SM))
                    .bg(rgb(self.palette.bg_panel))
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::i18n::tr("无法显示"))
                    .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::RADIUS_SM))
                    .bg(rgb(self.palette.bg_control))
                    .text_size(px(theme::TYPE_BODY))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child("…")
                    .into_any_element(),
            };
            let thumb_h = WALL_CELL_W - 8.0;
            cells.push(
                div()
                    .id(("wall-cell", index))
                    .absolute()
                    .left(px(x + 4.0))
                    .top(px(y + 4.0))
                    .w(px(WALL_CELL_W - 8.0))
                    .h(px(WALL_CELL_H - 8.0))
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .rounded(px(theme::RADIUS_SM))
                    .border_2()
                    .border_color(rgb(if selected {
                        self.palette.accent
                    } else {
                        self.palette.bg_panel
                    }))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.on_wall_press(index, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.on_wall_release(window, cx);
                        }),
                    )
                    .child(div().w_full().h(px(thumb_h)).child(thumb))
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(if selected {
                                self.palette.text_primary
                            } else {
                                self.palette.text_secondary
                            }))
                            .child(item.name().to_string()),
                    )
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(theme::TYPE_MICRO))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(item.caption()),
                    )
                    .into_any_element(),
            );
        }

        let body = div()
            .id("browse-wall-scroll")
            .flex()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&self.wall_scroll)
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(content_h.max(viewport_h)))
                    .children(cells),
            );
        let mut pane = div()
            .relative()
            .flex()
            .flex_col()
            .w(px(wall_w.max(1.0)))
            .h(px(wall_h.max(1.0)))
            .bg(rgb(self.palette.bg_app))
            .child(header)
            .child(body);
        if let Some((path, image)) = &self.wall_preview {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            pane = pane.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0.0, 0.0, 0.0, 0.62))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(theme::SPACE_2))
                            .child(
                                img(image.clone())
                                    .w(px(theme::WELCOME_CONTENT_WIDTH))
                                    .h(px(theme::WELCOME_CONTENT_WIDTH))
                                    .object_fit(ObjectFit::Contain),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_CAPTION))
                                    .text_color(rgb(self.palette.text_primary))
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_MICRO))
                                    .text_color(rgb(self.palette.text_secondary))
                                    .child(crate::i18n::tr("松手关闭预览 · 短按打开原图")),
                            ),
                    ),
            );
        }
        pane.into_any_element()
    }

    /// Loads the folder index in the background, keeps the selected thumbnail visible,
    /// prunes GPU textures for evicted cache entries and starts decodes for the visible
    /// window only. Runs once per rendered frame.
    fn update_thumbnails(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        win_w: f32,
        win_h: f32,
    ) {
        // Any invalidation that cancelled an in-flight scan clears the transient status.
        if self.strip_requested.is_none() && self.scan_status.is_some() {
            self.scan_status = None;
        }
        let scope = self.state.scan_scope();
        let thumb_px = self.state.thumbnail_px();
        let quota = self.state.thumbnail_quota_bytes();
        if let Some(dir) = self.state.folder().map(Path::to_path_buf)
            && self.state.strip().is_none()
            && self.state.strip_error().is_none()
            && self.strip_requested.as_ref() != Some(&(dir.clone(), scope))
        {
            let cached = match scope {
                ScanScope::Library => self.spotlight_cache.get(Instant::now()),
                _ => self.scan_cache.get(&ScanKey::new(&dir, scope)),
            };
            if let Some(cached) = cached {
                // Cache hit: restore without re-enumeration or mdfind. install_strip
                // re-selects the current image, so zoom/pan/canvas are untouched.
                let root = if scope == ScanScope::Library {
                    Path::new("/")
                } else {
                    dir.as_path()
                };
                let mut strip =
                    ThumbnailStrip::from_names(root, cached.names.clone(), thumb_px, quota);
                strip.set_stats(cached.stats);
                strip.sort_by_mode(self.prefs.sort_mode());
                self.state.install_strip(strip);
                self.reveal_selection = true;
                self.strip_requested = None;
                self.scan_status = None;
                self.strip_epoch = self.strip_epoch.wrapping_add(1);
                self.thumb_pipeline.reset_folder();
                cx.notify();
            } else {
                self.strip_requested = Some((dir.clone(), scope));
                self.strip_epoch = self.strip_epoch.wrapping_add(1);
                let epoch = self.strip_epoch;
                self.scan_status = Some(crate::fmt!("正在扫描…{}", scope.label()));
                self.thumb_pipeline.reset_folder();
                let bg_dir = dir.clone();
                let sort_mode = self.prefs.sort_mode();
                let task = cx.spawn(async move |this, cx| {
                    let opened = cx
                        .background_executor()
                        .spawn(async move {
                            match scope {
                                ScanScope::Folder => ThumbnailStrip::open_with(
                                    &bg_dir,
                                    StripScan::Folder,
                                    thumb_px,
                                    quota,
                                )
                                .map_err(|err| err.to_string()),
                                ScanScope::Recursive => ThumbnailStrip::open_with(
                                    &bg_dir,
                                    StripScan::Recursive,
                                    thumb_px,
                                    quota,
                                )
                                .map_err(|err| err.to_string()),
                                ScanScope::Library => Ok(spotlight_images(thumb_px, quota)),
                            }
                        })
                        .await;
                    this.update(cx, |view, cx| {
                        if view.strip_epoch != epoch {
                            return;
                        }
                        view.strip_requested = None;
                        view.scan_status = None;
                        match opened {
                            Ok(mut strip) => {
                                let cached = CachedScan::from_strip(&strip);
                                match scope {
                                    ScanScope::Library => {
                                        view.spotlight_cache.insert(cached, Instant::now());
                                    }
                                    _ => view.scan_cache.insert_if_fresh(
                                        ScanKey::new(&dir, scope),
                                        cached,
                                        epoch,
                                        view.strip_epoch,
                                    ),
                                }
                                strip.sort_by_mode(sort_mode);
                                view.state.install_strip(strip);
                                view.reveal_selection = true;
                            }
                            Err(err) => view.state.mark_strip_error(err),
                        }
                        cx.notify();
                    })
                    .ok();
                });
                task.detach();
            }
        }

        let viewport_len = self.strip_viewport(win_w, win_h);
        let extent = Self::strip_extent();
        let vertical = self.state.strip_position().is_vertical();

        if self.reveal_selection {
            if let Some(strip) = self.state.strip()
                && let Some(index) = strip.selected()
            {
                let offset = self.strip_offset();
                let item_start = index as f32 * extent;
                let item_end = item_start + theme::THUMBNAIL_SIZE;
                let max_scroll = (strip.len() as f32 * extent - viewport_len).max(0.0);
                let target = if item_start < offset {
                    item_start
                } else if item_end > offset + viewport_len {
                    (item_end + theme::THUMBNAIL_GAP - viewport_len).max(0.0)
                } else {
                    offset
                };
                let target = target.clamp(0.0, max_scroll);
                self.strip_scroll.set_offset(if vertical {
                    point(px(0.0), px(-target))
                } else {
                    point(px(-target), px(0.0))
                });
            }
            self.reveal_selection = false;
        }

        let (range, thumb_px) = {
            let Some(strip) = self.state.strip() else {
                return;
            };
            let offset = self.strip_offset();
            (
                strip.visible_range(offset, viewport_len, extent, STRIP_OVERSCAN),
                strip.thumb_px(),
            )
        };
        self.thumb_pipeline.set_limits(thumb_px, quota);
        for old in self.thumb_pipeline.take_evicted() {
            let _ = window.drop_image(old);
        }

        for index in range {
            // Keyed by stable path + decode size, never by strip index: sorting and
            // grouping shift indices, and a size change clears failures for retry.
            let Some(path) = self.state.strip().and_then(|strip| strip.path(index)) else {
                continue;
            };
            let key = ThumbKey::new(path, thumb_px);
            if self.thumb_pipeline.cached(&key).is_some() {
                continue;
            }
            self.thumb_pipeline.enqueue(key);
        }
        self.start_ready_thumbnail_decodes(cx);
    }

    /// Starts up to `MAX_INFLIGHT_THUMB_DECODES` queued decodes on the background executor.
    fn start_ready_thumbnail_decodes(&mut self, cx: &mut Context<Self>) {
        while let Some(key) = self.thumb_pipeline.pop_ready() {
            let epoch = self.strip_epoch;
            let task = cx.spawn(async move |this, cx| {
                let decode_path = key.path.clone();
                let thumb_px = key.thumb_px;
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        codec_bridge::thumbnail_rgba(
                            &decode_path,
                            thumb_px,
                            DecodeLimits::default(),
                        )
                    })
                    .await;
                this.update(cx, |view, cx| {
                    if view.strip_epoch != epoch {
                        return;
                    }
                    let succeeded = match decoded {
                        Ok(image) => {
                            matches!(
                                view.thumb_pipeline.insert_decoded(key.clone(), image),
                                InsertOutcome::Stored
                            )
                        }
                        Err(_) => false,
                    };
                    // A size change is retried on the next frame (insert_decoded returns
                    // StaleSize); a decode that cannot fit the quota becomes an explicit failure.
                    view.thumb_pipeline.finish(&key, succeeded);
                    view.start_ready_thumbnail_decodes(cx);
                    cx.notify();
                })
                .ok();
            });
            task.detach();
        }
    }

    /// Lazily computes an approximate, tile-sampled histogram on the background executor
    /// only when the histogram section is actually visible (sidebar open, non-immersive).
    /// Never delays the first frame or touches tiles for a hidden sidebar (M1-21).
    /// Stale results are discarded via `histogram_epoch`.
    fn update_histogram(&mut self, cx: &mut Context<Self>) {
        let Some((dir, grid, quota)) = self.state.histogram_source() else {
            if self.histogram_requested.is_some() {
                self.histogram_requested = None;
                self.histogram_epoch = self.histogram_epoch.wrapping_add(1);
            }
            return;
        };
        if !self.state.histogram_sidebar_visible() {
            return;
        }
        if self.histogram_requested.as_deref() == Some(dir.as_path())
            && (self.state.histogram.is_some() || self.state.histogram_error().is_some())
        {
            return;
        }
        if self.histogram_requested.as_deref() != Some(dir.as_path()) {
            self.state.clear_histogram_error();
        }
        self.histogram_requested = Some(dir.clone());
        self.histogram_epoch = self.histogram_epoch.wrapping_add(1);
        let epoch = self.histogram_epoch;
        let task = cx.spawn(async move |this, cx| {
            let computed = cx
                .background_executor()
                .spawn(async move {
                    histogram_tiles_sampled(
                        &dir,
                        grid,
                        quota,
                        GUI_HISTOGRAM_MAX_TILES,
                        GUI_HISTOGRAM_STRIDE,
                    )
                    .map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |view, cx| {
                if view.histogram_epoch != epoch {
                    return;
                }
                match computed {
                    Ok(hist) => view.state.set_histogram(hist),
                    Err(message) => view.state.set_histogram_error(message),
                }
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // UXH-03: the release notice is modal; Esc flows through Command::Dismiss.
        if self.release_notice.is_some() && event.keystroke.key != "escape" {
            cx.stop_propagation();
            return;
        }
        let mods = event.keystroke.modifiers;
        let bare_mods = !mods.platform && !mods.control && !mods.alt;
        // The local retouch prompt box captures bare typing while focused (PLUG-03).
        if self.retouch_prompt_focused {
            if event.keystroke.key == "escape" || event.keystroke.key == "enter" {
                self.retouch_prompt_focused = false;
                cx.stop_propagation();
                return;
            }
            if bare_mods && event.keystroke.key == "backspace" {
                self.pop_retouch_prompt_char(cx);
                cx.stop_propagation();
                return;
            }
            if bare_mods
                && let Some(ch) = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .and_then(|s| s.chars().next())
            {
                self.push_retouch_prompt_char(ch, cx);
                cx.stop_propagation();
                return;
            }
        }
        if self.agent_instruction_focused {
            if event.keystroke.key == "escape" || event.keystroke.key == "enter" {
                self.agent_instruction_focused = false;
                cx.stop_propagation();
                return;
            }
            if bare_mods && event.keystroke.key == "backspace" {
                self.pop_agent_instruction_char(cx);
                cx.stop_propagation();
                return;
            }
            if bare_mods
                && let Some(ch) = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .and_then(|s| s.chars().next())
            {
                self.push_agent_instruction_char(ch, cx);
                cx.stop_propagation();
                return;
            }
        }
        // Command palette is modal (UXH-10): arrows move selection, Enter invokes,
        // typing narrows the query, and no viewer shortcut fires behind it.
        if self.palette_open {
            match event.keystroke.key.as_str() {
                "escape" => self.close_palette(cx),
                "enter" => self.run_palette_selection(window, cx),
                "up" => self.move_palette_selection(-1, cx),
                "down" => self.move_palette_selection(1, cx),
                "tab" => {
                    self.close_palette(cx);
                    window.focus_next();
                }
                "backspace" => {
                    self.palette_query.pop();
                    self.palette_selected = 0;
                    cx.notify();
                }
                _ => {
                    if bare_mods
                        && let Some(ch) = event
                            .keystroke
                            .key_char
                            .as_deref()
                            .and_then(|s| s.chars().next())
                        && self.palette_query.chars().count()
                            < crate::command_palette::MAX_QUERY_LEN
                    {
                        self.palette_query.push(ch);
                        self.palette_selected = 0;
                        cx.notify();
                    }
                }
            }
            cx.stop_propagation();
            return;
        }
        // The print layout preview is modal (PRINT-03): Esc closes it, Tab / Shift+Tab
        // traverse its controls, arrows / PageUp / PageDown flip pages and viewer
        // shortcuts never fire behind it.
        if self.print_preview.is_some() {
            if event.keystroke.key == "escape" {
                self.close_print_preview(window, cx);
                return;
            }
            if bare_mods && event.keystroke.key == "tab" {
                if mods.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
                return;
            }
            if bare_mods && !mods.shift {
                match event.keystroke.key.as_str() {
                    "right" | "down" | "pagedown" => self.print_preview_next_page(cx),
                    "left" | "up" | "pageup" => self.print_preview_prev_page(cx),
                    _ => {}
                }
            }
            return;
        }
        // The settings dialog is modal: Esc closes it, Tab / Shift+Tab traverse controls
        // inside the dialog, arrows switch sections and viewer shortcuts never fire
        // behind it (UX-02).
        if self.settings_open {
            let comma = bare_mods
                && (event.keystroke.key == "," || event.keystroke.key_char.as_deref() == Some(","));
            if event.keystroke.key == "escape" || comma {
                self.dismiss_transient(window, cx);
                return;
            }
            if bare_mods && event.keystroke.key == "tab" {
                if mods.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
                return;
            }
            if bare_mods && !mods.shift {
                match event.keystroke.key.as_str() {
                    "down" | "right" => {
                        self.settings_section = self.settings_section.next();
                        cx.notify();
                    }
                    "up" | "left" => {
                        self.settings_section = self.settings_section.prev();
                        cx.notify();
                    }
                    _ => {}
                }
            }
            return;
        }
        // Titlebar overflow menu: Esc closes it, Tab / arrows move between its rows,
        // and Tab never falls through to ToggleSidebar while the menu is open.
        if self.titlebar_overflow_open {
            if event.keystroke.key == "escape" {
                self.dismiss_transient(window, cx);
                return;
            }
            if bare_mods && event.keystroke.key == "tab" {
                if mods.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
                return;
            }
            if bare_mods && (event.keystroke.key == "down" || event.keystroke.key == "up") {
                if event.keystroke.key == "down" {
                    window.focus_next();
                } else {
                    window.focus_prev();
                }
                cx.stop_propagation();
                return;
            }
        }
        // Once a toolbar/sidebar control has focus, Tab / Shift+Tab move between controls;
        // on the bare canvas Tab keeps its documented ToggleSidebar shortcut and Esc
        // returns focus from a control back to the canvas.
        if bare_mods && event.keystroke.key == "tab" && !self.focus_handle.is_focused(window) {
            if mods.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
            return;
        }
        if bare_mods
            && (event.keystroke.key == "?" || event.keystroke.key_char.as_deref() == Some("?"))
        {
            self.toggle_palette(cx);
            return;
        }
        if bare_mods
            && event.keystroke.key == "enter"
            && self.edit_tool == Some(EditTool::Crop)
            && self.edit_selection.is_some()
        {
            self.apply_pending_crop(window, cx);
            return;
        }
        // ⌥1 / ⌥2 / ⌥3 / ⌥T fallback when menu key bindings are not active (e.g. non-macOS menus).
        if mods.alt
            && !mods.platform
            && !mods.control
            && let Some(command) = match event.keystroke.key.as_str() {
                "1" => Some(Command::WorkspaceSimple),
                "2" => Some(Command::WorkspaceBrowse),
                "3" => Some(Command::WorkspaceWall),
                "t" => Some(Command::ToggleSourceTree),
                _ => None,
            }
        {
            self.dispatch(command, window, cx);
            return;
        }
        // In 图墙 the bare keyboard drives the wall: arrows navigate, Enter opens,
        // Esc clears the query or returns to the viewer, and printable keys search.
        if self.prefs.workspace() == Some(Workspace::Wall) && !self.titlebar_overflow_open {
            let viewport_h = 600.0;
            match event.keystroke.key.as_str() {
                "left" | "right" | "up" | "down" if bare_mods => {
                    let delta = match event.keystroke.key.as_str() {
                        "left" => -1,
                        "right" => 1,
                        "up" => -(self.wall.columns as isize),
                        "down" => self.wall.columns as isize,
                        _ => 0,
                    };
                    if self.wall.step(delta, viewport_h).is_some() {
                        self.wall_scroll
                            .set_offset(point(px(0.0), px(-self.wall.scroll_px)));
                        cx.notify();
                    }
                    return;
                }
                "enter" if bare_mods => {
                    if let Some(path) = self.wall.selected_path().map(Path::to_path_buf) {
                        self.wall_context = Some(self.wall.context());
                        self.apply_workspace(Workspace::Simple, window, cx);
                        self.request_open(path, cx);
                    }
                    return;
                }
                "escape" if bare_mods => {
                    if !self.wall.query.is_empty() {
                        self.wall.set_query(String::new(), viewport_h);
                        self.wall_scroll.set_offset(point(px(0.0), px(0.0)));
                    } else {
                        self.cancel_wall_press();
                        self.apply_workspace(Workspace::Simple, window, cx);
                    }
                    cx.notify();
                    return;
                }
                "backspace" if bare_mods => {
                    if !self.wall.query.is_empty() {
                        self.wall.query.pop();
                        self.wall.set_query(self.wall.query.clone(), viewport_h);
                        self.wall_scroll
                            .set_offset(point(px(0.0), px(-self.wall.scroll_px)));
                        cx.notify();
                    }
                    return;
                }
                _ => {}
            }
            if bare_mods
                && !mods.shift
                && let Some(ch) = event.keystroke.key_char.as_deref()
                && ch.len() <= 4
                && self.wall.query.len() < 64
            {
                self.wall.query.push_str(ch);
                self.wall.set_query(self.wall.query.clone(), viewport_h);
                self.wall_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
                return;
            }
        }
        // Slideshow playback owns Space (pause/resume), Esc (exit) and Left/Right (step).
        if self.slideshow.is_active() && bare_mods {
            match event.keystroke.key.as_str() {
                "space" => {
                    self.slideshow.toggle_pause(Instant::now());
                    self.arm_slideshow_timer(cx);
                    cx.notify();
                    return;
                }
                "escape" => {
                    self.stop_slideshow(window, cx);
                    return;
                }
                "left" | "right" => {
                    let delta = if event.keystroke.key == "left" { -1 } else { 1 };
                    if let Some(index) = self.slideshow.step(delta, Instant::now()) {
                        self.open_slideshow_index(index, cx);
                        self.arm_slideshow_timer(cx);
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        // Shift+← / Shift+→ operate the A/B split slider (VIEW-03); plain arrows
        // still pan both sides in synchrony.
        if mods.shift && !mods.platform && !mods.control && !mods.alt {
            match event.keystroke.key.as_str() {
                "left" => {
                    self.dispatch(Command::CompareSplitLeft, window, cx);
                    return;
                }
                "right" => {
                    self.dispatch(Command::CompareSplitRight, window, cx);
                    return;
                }
                _ => {}
            }
        }
        // Right-click context menu: Esc / Tab dismisses without firing viewer
        // shortcuts behind the menu (UXH-08).
        if self.context_menu.is_some() {
            if event.keystroke.key == "escape" || (bare_mods && event.keystroke.key == "tab") {
                self.close_context_menu(cx);
                cx.stop_propagation();
                return;
            }
            self.close_context_menu(cx);
        }
        if let Some(command) = Command::from_bare_key(
            event.keystroke.key.as_str(),
            event.keystroke.key_char.as_deref(),
            mods.platform,
            mods.control,
            mods.alt,
        ) {
            self.titlebar_overflow_open = false;
            self.dispatch(command, window, cx);
        }
    }

    fn on_canvas_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window);
        if let Some(tool) = self.edit_tool {
            if self.state.info.is_none() {
                return;
            }
            if let Some(fb) = self.window_to_fb(event.position, false) {
                self.edit_drag_start = Some(fb);
                if tool == EditTool::Crop {
                    self.edit_selection = None;
                    self.state.set_pending_crop_overlay(None);
                } else {
                    self.edit_selection = None;
                }
                cx.notify();
                return;
            }
            // Click on the surrounding chrome area in edit mode neither pans nor draws.
            return;
        }
        // A/B split slider: grab within 8 logical px of the divider (VIEW-03).
        if self.state.compare_active()
            && self.state.compare_mode() == CompareMode::Split
            && self.state.compare_ready()
        {
            let scale = self.canvas_scale.max(0.01);
            let logical_x = event.position.x.to_f64() as f32 - self.canvas_origin_x;
            let logical_w = self.canvas_fb_w as f32 / scale;
            let divider_x = split_x(self.canvas_fb_w, self.state.compare_split()) as f32 / scale;
            if (logical_x - divider_x).abs() <= 8.0 {
                self.compare_drag = true;
                self.drag_last = None;
                self.state
                    .set_compare_split(split_fraction_from_x(logical_x, logical_w));
                self.paint_dirty(window, cx);
                cx.notify();
                return;
            }
        }
        // Double-click toggles fit ↔ 1:1 (ZOOM-01), anchored at the click point.
        if event.button == MouseButton::Left
            && event.click_count >= 2
            && !event.modifiers.platform
            && !event.modifiers.control
            && !event.modifiers.alt
        {
            let anchor = (
                event.position.x.to_f64() as f32 - self.canvas_origin_x,
                event.position.y.to_f64() as f32 - self.canvas_origin_y,
            );
            if self.state.toggle_fit_actual(anchor) {
                self.drag_last = None;
                self.paint_dirty(window, cx);
                cx.notify();
            }
            return;
        }
        self.drag_last = Some(event.position);
    }

    fn on_window_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_mouse_position = Some(event.position);
        if self.compare_drag {
            let scale = self.canvas_scale.max(0.01);
            let logical_x = event.position.x.to_f64() as f32 - self.canvas_origin_x;
            let logical_w = self.canvas_fb_w as f32 / scale;
            self.state
                .set_compare_split(split_fraction_from_x(logical_x, logical_w));
            self.paint_dirty(window, cx);
            cx.notify();
            return;
        }
        if self.magnifier_on && self.refresh_magnifier() {
            cx.notify();
        }
        // External files leaving the window emit FileDropEvent::Exited with no mouse
        // move; the next ordinary move (unaccompanied by a drag move) clears the highlight.
        if self.drop_active && self.last_drop_move.elapsed() > Duration::from_millis(120) {
            self.drop_active = false;
            cx.notify();
        }
        if self.state.immersive() {
            let y = event.position.y.to_f64() as f32;
            let now = Instant::now();
            if y <= theme::TITLEBAR_HEIGHT + theme::SPACE_3 {
                self.immersive_reveal_hold_until = None;
                if !self.immersive_reveal {
                    self.immersive_reveal = true;
                    cx.notify();
                }
            } else if self.immersive_reveal {
                let expired = self
                    .immersive_reveal_hold_until
                    .is_some_and(|until| now >= until);
                if expired {
                    self.immersive_reveal = false;
                    self.immersive_reveal_hold_until = None;
                    cx.notify();
                } else if self.immersive_reveal_hold_until.is_none() {
                    self.immersive_reveal_hold_until = Some(now + IMMERSIVE_REVEAL_HOLD);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(IMMERSIVE_REVEAL_HOLD).await;
                        this.update(cx, |view, cx| {
                            if view.immersive_reveal
                                && view
                                    .immersive_reveal_hold_until
                                    .is_some_and(|u| Instant::now() >= u)
                            {
                                view.immersive_reveal = false;
                                view.immersive_reveal_hold_until = None;
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
            }
        } else if self.immersive_reveal {
            self.immersive_reveal = false;
            self.immersive_reveal_hold_until = None;
        }
        if self.edit_drag_start.is_some() {
            if let Some(fb) = self.window_to_fb(event.position, true) {
                let sel = self.selection_from_fb_points(self.edit_drag_start.unwrap_or(fb), fb);
                self.edit_selection = sel;
                if self.edit_tool == Some(EditTool::Crop) {
                    self.state.set_pending_crop_overlay(sel);
                }
                cx.notify();
            }
            return;
        }
        let Some(last) = self.drag_last else {
            return;
        };
        self.drag_last = Some(event.position);
        let dx = (event.position.x - last.x).to_f64() as f32;
        let dy = (event.position.y - last.y).to_f64() as f32;
        if self.state.pan_by(dx, dy) {
            cx.notify();
        }
    }

    fn on_window_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compare_drag = false;
        if let Some(start) = self.edit_drag_start.take() {
            let end = self.window_to_fb(event.position, true).unwrap_or(start);
            let selection = self
                .selection_from_fb_points(start, end)
                .filter(|rect| rect.width >= 2 && rect.height >= 2);
            match self.edit_tool {
                Some(EditTool::Mosaic) => {
                    self.edit_selection = None;
                    self.edit_tool = None;
                    match selection {
                        Some(rect) => {
                            let block = self.state.mosaic_block_for(rect);
                            match self.state.add_mosaic(rect, block) {
                                Ok(()) => {
                                    self.edit_message = Some(crate::fmt!(
                                        "已加马赛克 {}×{}（块 {}px · {}档）· 再按 M 继续，文字密码请用 B 黑条",
                                        rect.width,
                                        rect.height,
                                        block,
                                        self.state.mosaic_level().label()
                                    ));
                                }
                                Err(err) => self.edit_message = Some(err),
                            }
                        }
                        None => {
                            self.edit_message = Some(
                                crate::i18n::tr("选区太小，请拖出一个更大的区域再打码").to_string(),
                            );
                        }
                    }
                    self.paint_dirty(window, cx);
                    cx.notify();
                    return;
                }
                Some(EditTool::Redact(color)) => {
                    self.edit_selection = None;
                    // Keep redact tool active so several lines/fields can be covered in a row.
                    match selection {
                        Some(rect) => {
                            let color_name = match color {
                                RedactColor::Black => crate::i18n::tr("黑条"),
                                RedactColor::White => crate::i18n::tr("白条"),
                            };
                            match self.state.add_redact(rect, color) {
                                Ok(()) => {
                                    self.edit_message = Some(crate::fmt!(
                                        "已加{}遮挡 {}×{}（不保留块均值）· 可继续涂下一块，Esc 退出",
                                        color_name,
                                        rect.width,
                                        rect.height
                                    ));
                                }
                                Err(err) => self.edit_message = Some(err),
                            }
                        }
                        None => {
                            self.edit_message = Some(
                                crate::i18n::tr("遮挡区域太小，请拖出一个完整覆盖敏感内容的矩形")
                                    .to_string(),
                            );
                        }
                    }
                    self.paint_dirty(window, cx);
                    cx.notify();
                    return;
                }
                Some(EditTool::Crop) => {
                    self.edit_selection = selection;
                    self.state.set_pending_crop_overlay(selection);
                    // A committed crop drag is the human's shared view selection
                    // (VIEW-05): the agent reads the exact rect via get_view_state.
                    self.state.set_view_selection(selection.map(|rect| {
                        peekaboo_core::viewport::ImageRect::new(
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                        )
                    }));
                    self.edit_message = Some(if selection.is_some() {
                        crate::i18n::tr("选好了：按 Enter 或点「应用裁剪」，Esc 取消重选")
                            .to_string()
                    } else {
                        crate::i18n::tr("在画面上拖拽框选要保留的区域").to_string()
                    });
                    cx.notify();
                    return;
                }
                None => {}
            }
        }
        self.drag_last = None;
    }

    fn on_canvas_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Ctrl-modified wheel is the explicit zoom gesture (and the fallback on
        // platforms without a native pinch bridge, e.g. Linux). Real trackpad
        // pinches are consumed earlier by the native `pinch` bridge and never
        // reach this handler.
        let pinch = event.modifiers.control;
        let (delta_x, delta_y) = match event.delta {
            ScrollDelta::Pixels(p) => (p.x.to_f64() as f32, p.y.to_f64() as f32),
            ScrollDelta::Lines(p) => (p.x, p.y),
        };
        let navigate = match self.state.scroll_mode() {
            ScrollMode::Smart => !pinch && !event.modifiers.platform,
            ScrollMode::Zoom => false,
            ScrollMode::Navigate => !pinch,
        };
        if navigate {
            let step = scroll_navigation_step(
                delta_x,
                delta_y,
                event.delta.precise(),
                &mut self.scroll_accum,
            );
            if step != 0 {
                let now = Instant::now();
                let throttled = self
                    .last_scroll_step
                    .is_some_and(|last| now.duration_since(last) < Duration::from_millis(180));
                if !throttled {
                    self.last_scroll_step = Some(now);
                    self.dispatch(
                        if step > 0 {
                            Command::NextThumbnail
                        } else {
                            Command::PrevThumbnail
                        },
                        window,
                        cx,
                    );
                }
            }
            return;
        }
        self.scroll_accum = 0.0;
        let factor = zoom_factor_from_scroll(delta_y, event.delta.precise(), pinch);
        // ScrollWheelEvent.position is window-relative; translate by the laid-out
        // canvas origin so the image point under the cursor stays fixed even when
        // the folder tree, info sidebar or left thumbnail strip is visible.
        let anchor = (
            event.position.x.to_f64() as f32 - self.canvas_origin_x,
            event.position.y.to_f64() as f32 - self.canvas_origin_y,
        );
        if self.state.zoom_at_pointer(factor, anchor) {
            cx.notify();
        }
    }

    /// Keeps the tree rooted at the opened folder, even when the user navigates into
    /// a subdirectory through the tree; a new unrelated folder rebuilds the root.
    fn sync_source_tree(&mut self) {
        let Some(folder) = self.state.folder().map(Path::to_path_buf) else {
            self.source_tree = None;
            return;
        };
        let needs_rebuild = match &self.source_tree {
            Some(tree) => !folder.starts_with(tree.root_path()),
            None => true,
        };
        if needs_rebuild {
            self.source_tree = Some(SourceTree::new(folder.clone()));
        }
        if let Some(tree) = &mut self.source_tree {
            tree.set_selected(&folder);
        }
    }

    fn toggle_source_tree(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.tree_visible = !self.tree_visible;
        if self.tree_visible {
            self.sync_source_tree();
        }
        // Manual panel toggle after a preset clears the preset highlight (no error).
        self.prefs.workspace = None;
        self.sync_prefs(window);
        cx.notify();
    }

    /// Navigates the browsing scope to a directory chosen in the source tree:
    /// the thumbnail strip re-scans that directory and the canvas opens its first image.
    fn select_tree_dir(&mut self, dir: PathBuf, window: &Window, cx: &mut Context<Self>) {
        if self.state.folder() == Some(dir.as_path()) {
            return;
        }
        self.state.set_folder(&dir);
        self.strip_requested = None;
        self.strip_epoch = self.strip_epoch.wrapping_add(1);
        if let Some(tree) = &mut self.source_tree {
            tree.set_selected(&dir);
        }
        let scan = match self.state.scan_scope() {
            ScanScope::Folder => StripScan::Folder,
            ScanScope::Recursive | ScanScope::Library => StripScan::Recursive,
        };
        if let Some(first) = first_image_in_dir(&dir, scan) {
            self.request_open(first, cx);
        }
        self.sync_prefs(window);
        cx.notify();
    }

    /// Left source-navigation tree (BRW-02): directory entries only, one level loaded
    /// per expansion, per-directory direct image counts, no image decode.
    fn source_tree_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tree) = &self.source_tree else {
            return div().into_any_element();
        };
        let rows: Vec<TreeRow> = tree.visible_rows();
        let selected = tree.selected().to_path_buf();
        let mut items: Vec<AnyElement> = Vec::with_capacity(rows.len());
        for (idx, row) in rows.into_iter().enumerate() {
            let path = row.path.clone();
            let is_selected = path == selected;
            let depth = row.depth;
            let disclosure = if row.has_children {
                div()
                    .id(("tree-disclosure", idx))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(theme::CONTROL_SM))
                    .h(px(theme::CONTROL_SM))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    // Stop the row's pending mouse-down so expanding never changes scope.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        if let Some(tree) = &mut this.source_tree {
                            tree.toggle(&path);
                        }
                        cx.notify();
                    }))
                    .child(if row.expanded { "▾" } else { "▸" })
                    .into_any_element()
            } else {
                div().w(px(theme::CONTROL_SM)).into_any_element()
            };
            let row_path = row.path.clone();
            let ctx_path = row.path.clone();
            items.push(
                div()
                    .id(("tree-row", idx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_1))
                    .h(px(theme::CONTROL_XL))
                    .pl(px(theme::SPACE_2 + depth as f32 * theme::SPACE_3))
                    .pr(px(theme::SPACE_2))
                    .rounded_sm()
                    .bg(rgb(if is_selected {
                        self.palette.bg_control_active
                    } else {
                        self.palette.bg_panel
                    }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_context_menu(
                                ContextMenuTarget::FolderTree,
                                event.position,
                                Some(ctx_path.clone()),
                                cx,
                            );
                        }),
                    )
                    .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                        this.select_tree_dir(row_path.clone(), window, cx);
                    }))
                    .child(disclosure)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(if is_selected {
                                self.palette.text_primary
                            } else {
                                self.palette.text_secondary
                            }))
                            .child(row.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(row.direct_images.to_string()),
                    )
                    .into_any_element(),
            );
        }
        div()
            .w(px(theme::SIDEBAR_INFO_WIDTH))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(self.palette.bg_panel))
            .border_r_1()
            .border_color(rgb(self.palette.border_subtle))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(theme::CONTROL_XL))
                    .px(px(theme::SPACE_3))
                    .border_b_1()
                    .border_color(rgb(self.palette.border_subtle))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr("目录")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::i18n::tr("图片数")),
                    ),
            )
            .child(
                div()
                    .id("source-tree-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(theme::SPACE_1))
                    .children(items),
            )
            .into_any_element()
    }

    /// One-click workspace preset switch in the titlebar (UX-03): 简洁 / 浏览.
    fn workspace_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.prefs.workspace();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_0_5))
            .p(px(theme::SPACE_0_5))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .children(
                Workspace::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(idx, workspace)| {
                        let active = current == Some(workspace);
                        div()
                            .id(("titlebar-workspace", idx))
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(px(theme::CONTROL_LG))
                            .px(px(theme::SPACE_2))
                            .rounded_sm()
                            .bg(rgb(if active {
                                self.palette.bg_control_active
                            } else {
                                self.palette.bg_control
                            }))
                            .cursor_pointer()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(if active {
                                self.palette.text_primary
                            } else {
                                self.palette.text_secondary
                            }))
                            .hover(|style| style.bg(rgb(self.palette.state_hover)))
                            .active(|style| style.bg(rgb(self.palette.state_pressed)))
                            .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                                this.apply_workspace(workspace, window, cx);
                            }))
                            .child(workspace.label())
                    }),
            )
            .into_any_element()
    }

    /// Visible scan-scope switch in the titlebar (OPEN-04): no settings dialog needed
    /// to narrow or widen the folder traversal.
    fn scope_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.state.scan_scope();
        let scopes = [
            (ScanScope::Folder, 0usize),
            (ScanScope::Recursive, 1),
            (ScanScope::Library, 2),
        ];
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_0_5))
            .p(px(theme::SPACE_0_5))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .children(scopes.into_iter().map(|(scope, idx)| {
                let active = scope == current;
                div()
                    .id(("titlebar-scan-scope", idx))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme::CONTROL_LG))
                    .px(px(theme::SPACE_2))
                    .rounded_sm()
                    .bg(rgb(if active {
                        self.palette.bg_control_active
                    } else {
                        self.palette.bg_control
                    }))
                    .cursor_pointer()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(if active {
                        self.palette.text_primary
                    } else {
                        self.palette.text_secondary
                    }))
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .active(|style| style.bg(rgb(self.palette.state_pressed)))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                        this.apply_scan_scope(scope, window, cx);
                    }))
                    .child(scope.label())
            }))
            .into_any_element()
    }

    /// Explicit scan progress / refresh affordance beside the scope switch (UX-07).
    /// While a scan is running it names the scope; in 全盘图库 a persistent 刷新
    /// action re-runs mdfind for newly added images even after the TTL expires.
    fn scan_feedback(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(status) = &self.scan_status {
            return div()
                .flex()
                .items_center()
                .h(px(theme::CONTROL_LG))
                .px(px(theme::SPACE_2))
                .rounded_sm()
                .text_size(px(theme::TYPE_MICRO))
                .text_color(rgb(self.palette.text_secondary))
                .child(status.clone())
                .into_any_element();
        }
        if self.state.scan_scope() == ScanScope::Library {
            if !cfg!(target_os = "macos") {
                return div()
                    .flex()
                    .items_center()
                    .h(px(theme::CONTROL_LG))
                    .px(px(theme::SPACE_2))
                    .rounded_sm()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(crate::i18n::tr("全盘图库仅支持 macOS"))
                    .into_any_element();
            }
            return div()
                .id("titlebar-scan-refresh")
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme::CONTROL_LG))
                .px(px(theme::SPACE_2))
                .rounded_sm()
                .cursor_pointer()
                .text_size(px(theme::TYPE_MICRO))
                .text_color(rgb(self.palette.text_secondary))
                .hover(|style| style.bg(rgb(self.palette.state_hover)))
                .active(|style| style.bg(rgb(self.palette.state_pressed)))
                .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                    this.refresh_scan_cache(cx);
                }))
                .child(if self.spotlight_cache.is_valid(Instant::now()) {
                    crate::i18n::tr("刷新")
                } else {
                    crate::i18n::tr("重新扫描")
                })
                .into_any_element();
        }
        div().into_any_element()
    }

    fn titlebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.state.immersive() && !self.immersive_reveal {
            return div().h(px(0.0)).into_any_element();
        }
        let layout = titlebar_layout(window.viewport_size().width.to_f64() as f32);
        // UX-06: dimensions / format / file size appear once here (the old top-left canvas
        // chip is gone); long folder-scan statistics live in the thumbnail-strip header.
        let position = self
            .state
            .strip()
            .filter(|strip| !strip.is_empty())
            .map(|strip| (strip.selected().map_or(0, |idx| idx + 1), strip.len()));
        let (title, subtitle) = match &self.state.info {
            Some(info) => {
                let size = format_bytes(info.bytes);
                (
                    file_name(&info.path),
                    titlebar_subtitle(
                        Some((
                            info.width,
                            info.height,
                            info.format.as_str(),
                            size.as_str(),
                            self.animation
                                .is_animated()
                                .then_some(self.animation.total()),
                        )),
                        position,
                    ),
                )
            }
            None => (
                crate::i18n::tr("秒看").to_string(),
                titlebar_subtitle(None, position),
            ),
        };
        let mut left = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_3))
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .child(
                div()
                    .min_w(px(0.0))
                    .flex_shrink()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(theme::TYPE_BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(self.palette.text_primary))
                    .child(title),
            );
        if layout.show_subtitle {
            left = left.child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(subtitle),
            );
        }
        let mut right = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(px(theme::SPACE_2));
        if layout.show_workspace_switch {
            right = right.child(self.workspace_switch(cx));
        }
        if layout.show_tree_button {
            right = right.child(self.tree_toggle_button(cx));
        }
        if layout.show_scope_switch {
            right = right.child(self.scope_switch(cx));
        }
        if layout.show_scan_feedback {
            right = right.child(self.scan_feedback(cx));
        }
        right = right.child(self.open_button("titlebar-open", crate::i18n::tr("打开"), false, cx));
        if layout.show_edit_sidebar_button {
            right = right.child(self.edit_sidebar_button(cx));
        }
        if layout.show_info_button {
            right = right.child(self.toolbar_button(
                "toggle-sidebar",
                if self.state.sidebar_visible() {
                    crate::i18n::tr("收起")
                } else {
                    crate::i18n::tr("信息")
                },
                Command::ToggleSidebar,
                cx,
            ));
        }
        right = right.child(self.toolbar_button(
            "toggle-slideshow",
            if self.slideshow.is_active() {
                crate::i18n::tr("停止幻灯片")
            } else {
                crate::i18n::tr("幻灯片")
            },
            Command::ToggleSlideshow,
            cx,
        ));
        right = right.child(self.toolbar_button(
            "open-settings",
            crate::i18n::tr("设置"),
            Command::OpenSettings,
            cx,
        ));
        if layout.show_overflow_button {
            right = right.child(self.overflow_button(cx));
        }
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(theme::TITLEBAR_HEIGHT))
            .flex_shrink_0()
            .bg(rgb(self.palette.bg_panel))
            .border_b_1()
            .border_color(rgb(self.palette.border_subtle))
            .pl(px(if cfg!(target_os = "macos") {
                theme::TRAFFIC_LIGHT_INSET
            } else {
                theme::SPACE_4
            }))
            .pr(px(theme::SPACE_4))
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn tree_toggle_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = div()
            .id("titlebar-tree-toggle")
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(if self.tree_visible {
                self.palette.bg_control_active
            } else {
                self.palette.bg_control
            }))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_primary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(crate::i18n::tr("目录"));
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            |this, window, cx| {
                this.dispatch(Command::ToggleSourceTree, window, cx);
            },
        )
    }

    fn edit_sidebar_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = div()
            .id("open-edit-sidebar")
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(if self.state.sidebar_visible() {
                self.palette.bg_control_active
            } else {
                self.palette.bg_control
            }))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_primary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(crate::i18n::tr("编辑"));
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            |this, window, cx| {
                this.state.set_sidebar_visible(true);
                this.sync_prefs(window);
                cx.notify();
            },
        )
    }

    fn overflow_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.titlebar_overflow_open;
        let button = div()
            .id("titlebar-overflow")
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(if open {
                self.palette.bg_control_active
            } else {
                self.palette.bg_control
            }))
            .border_1()
            .border_color(rgb(if open {
                self.palette.border_strong
            } else {
                self.palette.border_subtle
            }))
            .cursor_pointer()
            .text_size(px(theme::TYPE_BODY))
            .text_color(rgb(self.palette.text_primary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child("⋯");
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            move |this, window, cx| {
                if this.titlebar_overflow_open {
                    this.close_titlebar_overflow(window, cx);
                } else {
                    this.titlebar_overflow_open = true;
                    cx.notify();
                }
            },
        )
    }

    fn close_titlebar_overflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.titlebar_overflow_open = false;
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Opens a native-style context menu at the window-space pointer position (UXH-08).
    fn open_context_menu(
        &mut self,
        target: ContextMenuTarget,
        position: Point<Pixels>,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = Some(ContextMenuState {
            target,
            origin: (position.x.to_f64() as f32, position.y.to_f64() as f32),
            path,
        });
        cx.notify();
    }

    fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Runs a menu entry through the same command handlers as the menu bar and
    /// shortcuts so GUI parity and undo semantics are preserved.
    fn run_context_menu_action(
        &mut self,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .context_menu
            .as_ref()
            .and_then(|menu| menu.path.clone());
        self.close_context_menu(cx);
        match action {
            ContextMenuAction::OpenImageOrFolder => self.open_dialog(false, cx),
            ContextMenuAction::OpenFolderDialog => self.open_dialog(true, cx),
            ContextMenuAction::OpenContainingFolder => self.reveal_path(target.as_deref(), cx),
            ContextMenuAction::CopyImage => self.dispatch(Command::CopyImage, window, cx),
            ContextMenuAction::CopyPath => self.copy_path(target.as_deref(), cx),
            ContextMenuAction::CopyColor => self.dispatch(Command::CopyColor, window, cx),
            ContextMenuAction::AddToCompare => match target {
                Some(path) if path.is_file() => self.start_compare(path, cx),
                _ => self.dispatch(Command::ToggleCompare, window, cx),
            },
            ContextMenuAction::ExportCopy => self.dispatch(Command::ExportEdited, window, cx),
            ContextMenuAction::Print => self.print_current(true, cx),
        }
    }

    /// Transparent backdrop + compact menu positioned beside the pointer, flipped at
    /// window edges so it never covers the whole image (UXH-08).
    fn context_menu_overlay(&self, win_w: f32, win_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = &self.context_menu else {
            return div().into_any_element();
        };
        let has_image = self.state.info.is_some();
        let has_path = menu.path.is_some() || has_image;
        let items = context_menu::items(menu.target, has_image, has_path);
        let height = context_menu::menu_height(&items);
        let (x, y) = context_menu::position(
            menu.origin,
            (context_menu::MENU_WIDTH, height),
            (win_w, win_h),
        );
        let backdrop = div()
            .id("context-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event: &MouseDownEvent, _, cx| {
                    this.close_context_menu(cx);
                }),
            );
        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if item.separator_before {
                rows.push(
                    div()
                        .id(("ctx-sep", index))
                        .h(px(context_menu::SEPARATOR_HEIGHT))
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .h(px(theme::DIVIDER))
                                .w_full()
                                .bg(rgb(self.palette.border_subtle)),
                        )
                        .into_any_element(),
                );
            }
            let action = item.action;
            let label = item.label.to_string();
            let shortcut = crate::state::platform_key_label(item.shortcut);
            let enabled = item.enabled;
            let mut row = div()
                .id(("ctx-item", index))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .h(px(context_menu::ROW_HEIGHT))
                .flex_shrink_0()
                .px(px(theme::SPACE_2))
                .rounded_sm()
                .cursor_pointer()
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(if enabled {
                    self.palette.text_primary
                } else {
                    self.palette.text_tertiary_accessible
                }))
                .child(label)
                .child(
                    div()
                        .text_size(px(theme::TYPE_MICRO))
                        .font_family(theme::FONT_MONO)
                        .text_color(rgb(self.palette.text_tertiary_accessible))
                        .child(shortcut),
                );
            if enabled {
                row = row
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .active(|style| style.bg(rgb(self.palette.state_pressed)))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                        this.run_context_menu_action(action, window, cx);
                    }));
            }
            rows.push(row.into_any_element());
        }
        let panel = div()
            .id("context-menu-panel")
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(context_menu::MENU_WIDTH))
            .p(px(context_menu::MENU_PADDING))
            .occlude()
            .flex()
            .flex_col()
            .rounded_md()
            .bg(rgb(self.palette.bg_panel))
            .border_1()
            .border_color(rgb(self.palette.border_strong))
            .children(rows);
        div()
            .absolute()
            .inset_0()
            .child(backdrop)
            .child(panel)
            .into_any_element()
    }

    /// Toggles the searchable shortcut/command reference (UXH-10).
    fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.print_preview.is_some() || self.settings_open {
            return;
        }
        if self.palette_open {
            self.close_palette(cx);
            return;
        }
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.context_menu = None;
        self.titlebar_overflow_open = false;
        cx.notify();
    }

    fn close_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            self.palette_query.clear();
            self.palette_selected = 0;
            cx.notify();
        }
    }

    /// UXH-03: explicit, user-initiated release lookup. One bounded request is made
    /// only when the person invokes "Check for Updates…" (Help menu / command palette /
    /// ⌥⌘U); no background timer, daemon or automatic network request is scheduled.
    fn explicit_release_lookup(&mut self, cx: &mut Context<Self>) {
        let source = peekaboo_url::release::RELEASE_MANIFEST_URL.to_string();
        self.release_notice = Some(ReleaseNotice::Pending);
        self.palette_open = false;
        self.context_menu = None;
        self.titlebar_overflow_open = false;
        cx.notify();
        let lookup = cx.background_executor().spawn(async move {
            let body = peekaboo_url::fetch_text(&source, &peekaboo_url::manifest_policy())
                .map_err(|e| e.to_string());
            match body {
                Ok(text) => peekaboo_url::parse_manifest(&text, env!("CARGO_PKG_VERSION"), &source)
                    .unwrap_or_else(|e| {
                        peekaboo_url::offline_status(
                            env!("CARGO_PKG_VERSION"),
                            &source,
                            &e.to_string(),
                        )
                    }),
                Err(reason) => {
                    peekaboo_url::offline_status(env!("CARGO_PKG_VERSION"), &source, &reason)
                }
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let status = lookup.await;
            let _ = this.update(cx, |this, cx| {
                this.release_notice = Some(ReleaseNotice::Ready(status));
                cx.notify();
            });
        });
        task.detach();
    }

    fn close_release_notice(&mut self, cx: &mut Context<Self>) {
        if self.release_notice.take().is_some() {
            cx.notify();
        }
    }

    fn release_notice_overlay(&self, win_w: f32, win_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let (panel_w, panel_h) = (460.0_f32, 186.0_f32);
        let backdrop = div()
            .id("release-notice-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, _, cx| {
                    this.close_release_notice(cx);
                }),
            );
        let (headline, detail, url_line) = match &self.release_notice {
            Some(ReleaseNotice::Pending) => (
                crate::i18n::tr("检查更新").to_string(),
                crate::i18n::tr("正在检查发布信息…").to_string(),
                String::new(),
            ),
            Some(ReleaseNotice::Ready(status)) if status.status == "up-to-date" => (
                crate::i18n::tr("检查更新").to_string(),
                crate::fmt!(
                    "已是最新版本（{version}）",
                    version = status.current_version
                ),
                status.release_url.clone(),
            ),
            Some(ReleaseNotice::Ready(status)) if status.status == "update-available" => (
                crate::i18n::tr("检查更新").to_string(),
                crate::fmt!(
                    "发现新版本 {latest}（当前 {current}）",
                    latest = status.latest_version.as_deref().unwrap_or("-"),
                    current = status.current_version
                ),
                status.release_url.clone(),
            ),
            Some(ReleaseNotice::Ready(status)) => (
                crate::i18n::tr("检查更新").to_string(),
                crate::fmt!(
                    "无法获取更新信息（离线）：{reason}",
                    reason = status.message
                ),
                status.release_url.clone(),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        let panel = div()
            .id("release-notice-panel")
            .absolute()
            .left(px(((win_w - panel_w) / 2.0).max(theme::SPACE_2)))
            .top(px(((win_h - panel_h) / 2.0).max(theme::SPACE_2)))
            .w(px(panel_w))
            .h(px(panel_h))
            .occlude()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .p(px(theme::SPACE_3))
            .rounded_md()
            .bg(rgb(self.palette.bg_panel))
            .border_1()
            .border_color(rgb(self.palette.border_strong))
            .child(
                div()
                    .text_size(px(theme::TYPE_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(self.palette.text_primary))
                    .child(headline),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(detail),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(url_line),
            )
            .child(
                div().ml_auto().child(
                    div()
                        .px(px(theme::SPACE_3))
                        .py(px(theme::SPACE_1))
                        .rounded_sm()
                        .bg(rgb(self.palette.bg_control))
                        .child(crate::i18n::tr("关闭"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.close_release_notice(cx);
                            }),
                        ),
                ),
            );
        div().child(backdrop).child(panel).into_any_element()
    }

    fn palette_rows(&self) -> Vec<crate::command_palette::PaletteEntry> {
        crate::command_palette::filter(&crate::command_palette::entries(), &self.palette_query)
    }

    fn move_palette_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.palette_rows().len();
        self.palette_selected = if len == 0 {
            0
        } else {
            (self.palette_selected as isize + delta).rem_euclid(len as isize) as usize
        };
        cx.notify();
    }

    /// Invokes the selected entry through its existing `Command` or native menu action.
    fn run_palette_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.palette_rows();
        let Some(entry) = rows.get(self.palette_selected).copied() else {
            return;
        };
        self.close_palette(cx);
        match entry.action {
            crate::command_palette::PaletteAction::Command(command) => {
                self.dispatch(command, window, cx);
            }
            crate::command_palette::PaletteAction::Menu(factory) => {
                window.dispatch_action(factory(), cx);
            }
        }
    }

    fn palette_overlay(&self, win_w: f32, win_h: f32, cx: &mut Context<Self>) -> AnyElement {
        use crate::command_palette::PaletteGroup;

        let rows = self.palette_rows();
        let column_for = |group: PaletteGroup, cx: &mut Context<Self>| {
            let mut column = div().flex().flex_col().gap(px(theme::SPACE_0_5)).child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(group.label()),
            );
            for (index, entry) in rows
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.group == group)
                .map(|(index, entry)| (index, *entry))
            {
                let selected = index == self.palette_selected;
                column = column.child(
                    div()
                        .id(("palette-row", index))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .h(px(theme::CONTROL_XL))
                        .flex_shrink_0()
                        .px(px(theme::SPACE_2))
                        .rounded_sm()
                        .bg(rgb(if selected {
                            self.palette.bg_control_active
                        } else {
                            self.palette.bg_panel
                        }))
                        .cursor_pointer()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_primary))
                        .hover(|style| style.bg(rgb(self.palette.state_hover)))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                            this.palette_selected = index;
                            this.run_palette_selection(window, cx);
                        }))
                        .child(entry.label.to_string())
                        .child(
                            div()
                                .font_family(theme::FONT_MONO)
                                .text_size(px(theme::TYPE_MICRO))
                                .text_color(rgb(self.palette.text_tertiary_accessible))
                                .child(crate::state::platform_key_label(entry.shortcut)),
                        ),
                );
            }
            column.into_any_element()
        };
        let left = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(column_for(PaletteGroup::Viewing, cx))
            .child(column_for(PaletteGroup::Editing, cx));
        let right = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(column_for(PaletteGroup::Browsing, cx))
            .child(column_for(PaletteGroup::File, cx));
        let (panel_w, panel_h) = (680.0_f32, 560.0_f32);
        let backdrop = div()
            .id("palette-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, _, cx| {
                    this.close_palette(cx);
                }),
            );
        let query = if self.palette_query.is_empty() {
            crate::i18n::tr("搜索命令或快捷键…").to_string()
        } else {
            self.palette_query.clone()
        };
        let empty: AnyElement = if rows.is_empty() {
            div()
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(self.palette.text_tertiary))
                .child(crate::i18n::tr("无匹配命令"))
                .into_any_element()
        } else {
            div().into_any_element()
        };
        let panel = div()
            .id("palette-panel")
            .absolute()
            .left(px(((win_w - panel_w) / 2.0).max(theme::SPACE_2)))
            .top(px(((win_h - panel_h) / 2.0).max(theme::SPACE_2)))
            .w(px(panel_w))
            .h(px(panel_h))
            .occlude()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .p(px(theme::SPACE_3))
            .rounded_md()
            .bg(rgb(self.palette.bg_panel))
            .border_1()
            .border_color(rgb(self.palette.border_strong))
            .child(
                div()
                    .text_size(px(theme::TYPE_BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(self.palette.text_primary))
                    .child(crate::i18n::tr("命令面板")),
            )
            .child(
                div()
                    .h(px(theme::CONTROL_XL))
                    .px(px(theme::SPACE_2))
                    .rounded_sm()
                    .bg(rgb(self.palette.bg_control))
                    .border_1()
                    .border_color(rgb(self.palette.border_subtle))
                    .flex()
                    .items_center()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(if self.palette_query.is_empty() {
                        self.palette.text_tertiary_accessible
                    } else {
                        self.palette.text_primary
                    }))
                    .child(query),
            )
            .child(
                div()
                    .id("palette-list")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_row()
                    .gap(px(theme::SPACE_4))
                    .child(left)
                    .child(right)
                    .child(empty),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(crate::i18n::tr("↑↓ 选择 · Enter 执行 · Esc 关闭")),
            );
        div()
            .absolute()
            .inset_0()
            .child(backdrop)
            .child(panel)
            .into_any_element()
    }

    fn overflow_menu_row(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let mut button = div()
            .id(id)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(theme::CONTROL_XL))
            .px(px(theme::SPACE_2))
            .rounded_sm()
            .bg(rgb(if active {
                self.palette.bg_control_active
            } else {
                self.palette.bg_panel
            }))
            .cursor_pointer()
            .text_size(px(theme::TYPE_BODY))
            .text_color(rgb(self.palette.text_primary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(label);
        if active {
            button = button.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.accent))
                    .child("✓"),
            );
        }
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            on_click,
        )
        .into_any_element()
    }

    fn titlebar_overflow_overlay(
        &self,
        layout: TitlebarLayout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut items: Vec<AnyElement> = Vec::new();
        if !layout.show_workspace_switch {
            let current_workspace = self.prefs.workspace();
            for workspace in Workspace::ALL {
                items.push(self.overflow_menu_row(
                    match workspace {
                        Workspace::Simple => "overflow-workspace-simple",
                        Workspace::Browse => "overflow-workspace-browse",
                        Workspace::Wall => "overflow-workspace-wall",
                    },
                    match workspace {
                        Workspace::Simple => crate::i18n::tr("简洁工作区"),
                        Workspace::Browse => crate::i18n::tr("浏览工作区"),
                        Workspace::Wall => crate::i18n::tr("图墙工作区"),
                    },
                    current_workspace == Some(workspace),
                    cx,
                    move |this, window, cx| {
                        this.close_titlebar_overflow(window, cx);
                        this.apply_workspace(workspace, window, cx);
                    },
                ));
            }
        }
        if !layout.show_tree_button {
            items.push(self.overflow_menu_row(
                "overflow-source-tree",
                if self.tree_visible {
                    crate::i18n::tr("隐藏目录树")
                } else {
                    crate::i18n::tr("显示目录树")
                },
                self.tree_visible,
                cx,
                |this, window, cx| {
                    this.close_titlebar_overflow(window, cx);
                    this.dispatch(Command::ToggleSourceTree, window, cx);
                },
            ));
        }
        if !layout.show_scope_switch {
            let current_scope = self.state.scan_scope();
            for scope in [ScanScope::Folder, ScanScope::Recursive, ScanScope::Library] {
                items.push(self.overflow_menu_row(
                    match scope {
                        ScanScope::Folder => "overflow-scope-folder",
                        ScanScope::Recursive => "overflow-scope-recursive",
                        ScanScope::Library => "overflow-scope-library",
                    },
                    scope.label(),
                    current_scope == scope,
                    cx,
                    move |this, window, cx| {
                        this.close_titlebar_overflow(window, cx);
                        this.apply_scan_scope(scope, window, cx);
                    },
                ));
            }
            if current_scope == ScanScope::Library && cfg!(target_os = "macos") {
                items.push(self.overflow_menu_row(
                    "overflow-refresh-library",
                    crate::i18n::tr("刷新全盘图库"),
                    false,
                    cx,
                    |this, window, cx| {
                        this.close_titlebar_overflow(window, cx);
                        this.refresh_scan_cache(cx);
                    },
                ));
            }
        }
        if !layout.show_info_button {
            items.push(self.overflow_menu_row(
                "overflow-toggle-info",
                if self.state.sidebar_visible() {
                    crate::i18n::tr("收起信息栏")
                } else {
                    crate::i18n::tr("显示信息栏")
                },
                self.state.sidebar_visible(),
                cx,
                |this, window, cx| {
                    this.close_titlebar_overflow(window, cx);
                    this.dispatch(Command::ToggleSidebar, window, cx);
                },
            ));
        }
        let backdrop = div()
            .id("titlebar-overflow-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    this.close_titlebar_overflow(window, cx);
                }),
            );
        let panel = div()
            .id("titlebar-overflow-menu")
            .absolute()
            .top(px(theme::TITLEBAR_HEIGHT - theme::SPACE_0_5))
            .right(px(theme::SPACE_4))
            .w(px(theme::CONTROL_XL * 7.0))
            .occlude()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_1))
            .p(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(self.palette.bg_panel))
            .border_1()
            .border_color(rgb(self.palette.border_strong))
            .children(items);
        div()
            .absolute()
            .inset_0()
            .child(backdrop)
            .child(panel)
            .into_any_element()
    }

    fn animation_button(
        &self,
        id: &'static str,
        label: &'static str,
        action: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_secondary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(label);
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            move |this, _window, cx| action(this, cx),
        )
    }

    fn toolbar_button(
        &self,
        id: &'static str,
        label: &'static str,
        command: Command,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_secondary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .active(|style| style.bg(rgb(self.palette.state_pressed)))
            .child(label);
        focusable_action(
            button,
            !self.settings_open,
            self.palette.accent,
            cx,
            move |this, window, cx| {
                this.dispatch(command, window, cx);
            },
        )
    }

    /// Settings dialog overlay above the whole shell (UX-02): dimmed backdrop plus a
    /// 760×520 dialog with the navigation column and the active section page.
    fn print_preview_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = self.print_preview.as_ref() else {
            return div().into_any_element();
        };
        let settings = preview.settings();
        let page = preview.current_page();
        let page_w = page.page_w;
        let page_h = page.page_h;
        let page_index = preview.page_index();
        let page_count = preview.page_count();
        let included = preview.included_images();
        let skipped = preview.skipped_images();

        let chip = |label: String, selected: bool| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme::CONTROL_MD))
                .px(px(theme::SPACE_3))
                .rounded_md()
                .border_1()
                .border_color(rgb(if selected {
                    self.palette.accent
                } else {
                    self.palette.border_subtle
                }))
                .bg(rgb(if selected {
                    self.palette.bg_control_active
                } else {
                    self.palette.bg_control
                }))
                .cursor_pointer()
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(if selected {
                    self.palette.text_primary
                } else {
                    self.palette.text_secondary
                }))
                .hover(|style| style.bg(rgb(self.palette.state_hover)))
                .child(label)
        };

        let mut controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_2));
        for (index, preset) in crate::print_layout::LayoutPreset::ALL.iter().enumerate() {
            let preset = *preset;
            let button = chip(preset.label().to_string(), settings.preset == preset)
                .id(("print-preview-preset", index));
            controls = controls.child(focusable_action(
                button,
                true,
                self.palette.accent,
                cx,
                move |this, _window, cx| this.print_preview_set_preset(preset, cx),
            ));
        }
        let margins_on = settings.margins;
        controls = controls.child(focusable_action(
            chip(
                crate::fmt!(
                    "页边距：{}",
                    if margins_on {
                        crate::i18n::tr("开")
                    } else {
                        crate::i18n::tr("关")
                    }
                ),
                margins_on,
            )
            .id("print-preview-margins"),
            true,
            self.palette.accent,
            cx,
            move |this, _window, cx| this.print_preview_set_margins(!margins_on, cx),
        ));
        let captions_on = settings.captions;
        controls = controls.child(focusable_action(
            chip(
                crate::fmt!(
                    "文件名：{}",
                    if captions_on {
                        crate::i18n::tr("开")
                    } else {
                        crate::i18n::tr("关")
                    }
                ),
                captions_on,
            )
            .id("print-preview-captions"),
            true,
            self.palette.accent,
            cx,
            move |this, _window, cx| this.print_preview_set_captions(!captions_on, cx),
        ));

        let mut nav = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_2));
        let prev_button =
            chip(crate::i18n::tr("‹ 上一页").to_string(), false).id("print-preview-prev");
        if page_index > 0 {
            nav = nav.child(focusable_action(
                prev_button,
                true,
                self.palette.accent,
                cx,
                |this, _window, cx| this.print_preview_prev_page(cx),
            ));
        } else {
            nav = nav.child(prev_button.opacity(0.4));
        }
        nav = nav.child(
            div()
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(self.palette.text_secondary))
                .child(crate::fmt!("第 {} / {} 页", page_index + 1, page_count)),
        );
        let next_button =
            chip(crate::i18n::tr("下一页 ›").to_string(), false).id("print-preview-next");
        if page_index + 1 < page_count {
            nav = nav.child(focusable_action(
                next_button,
                true,
                self.palette.accent,
                cx,
                |this, _window, cx| this.print_preview_next_page(cx),
            ));
        } else {
            nav = nav.child(next_button.opacity(0.4));
        }

        // Scaled page canvas: the same slot geometry the PDF writer uses, with
        // bounded thumbnails decoded only for the visible page.
        const CANVAS_W: f32 = 520.0;
        let scale = CANVAS_W / page_w as f32;
        let canvas_h = (page_h as f32 * scale).max(80.0);
        let mut page_children: Vec<AnyElement> = Vec::new();
        for slot in &page.slots {
            let rect = slot.image;
            let left = rect.x as f32 * scale;
            let top = (page_h - rect.y - rect.h) as f32 * scale;
            let width = rect.w as f32 * scale;
            let height = rect.h as f32 * scale;
            let mut cell = div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .rounded_sm()
                .bg(rgb(theme::PRINT_SLOT_PLACEHOLDER));
            if let Some(thumb) = self.print_preview_thumbs.get(&slot.image_index) {
                cell = cell.child(
                    img(thumb.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                );
            } else if self.print_preview_failed.contains(&slot.image_index) {
                cell = cell.child(
                    div()
                        .text_size(px(theme::PRINT_FAILED_SIZE))
                        .text_color(rgb(theme::PRINT_FAILED_TEXT))
                        .child(crate::i18n::tr("无法解码")),
                );
            }
            page_children.push(cell.into_any_element());
            if let (Some(strip), Some(caption)) = (slot.caption, preview.caption(slot.image_index))
            {
                let left = strip.x as f32 * scale;
                let top = (page_h - strip.y - strip.h) as f32 * scale;
                let width = strip.w as f32 * scale;
                let height = strip.h as f32 * scale;
                let max_chars = ((width / 5.2).floor() as usize).max(1);
                page_children.push(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .px(px(theme::SPACE_0_5))
                        .text_size(px(theme::PRINT_CAPTION_SIZE))
                        .text_color(rgb(theme::PRINT_CAPTION_TEXT))
                        .child(truncate_label(&caption, max_chars))
                        .into_any_element(),
                );
            }
        }
        let page_canvas = div()
            .relative()
            .w(px(CANVAS_W))
            .h(px(canvas_h))
            .flex_shrink_0()
            .bg(rgb(theme::PRINT_PAPER))
            .border_1()
            .border_color(rgb(theme::PRINT_PAPER_BORDER))
            .overflow_hidden()
            .children(page_children);

        let paper_label = match preview.paper() {
            crate::print_pdf::Paper::A4 => "A4",
            crate::print_pdf::Paper::Letter => "Letter",
        };
        let mut summary = crate::fmt!(
            "{included} 张图片 · {page_count} 页 · 纸张 {paper_label} · {}",
            settings.preset.label(),
            included = included,
            page_count = page_count,
            paper_label = paper_label
        );
        if skipped > 0 {
            summary.push_str(&crate::fmt!(
                " · 已略过 {skipped} 张（上限 {} 张）",
                crate::print_layout::MAX_LAYOUT_IMAGES,
                skipped = skipped
            ));
        }
        let hint = if self.print_render_in_flight {
            crate::i18n::tr("正在生成打印布局…").to_string()
        } else {
            crate::i18n::tr(
                "预览只用有界缩略图；确认后才会生成多页 PDF 并打开打印流程，源文件不会被修改。",
            )
            .to_string()
        };

        let cancel = div()
            .id("print-preview-cancel")
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_MD))
            .px(px(theme::SPACE_4))
            .rounded_md()
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .bg(rgb(self.palette.bg_control))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_primary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .child(crate::i18n::tr("取消"));
        let cancel = focusable_action(cancel, true, self.palette.accent, cx, |this, window, cx| {
            this.close_print_preview(window, cx)
        });
        let print_label = if included > 0 {
            crate::fmt!("打印 {page_count} 页", page_count = page_count)
        } else {
            crate::i18n::tr("打印").to_string()
        };
        let print_button = div()
            .id("print-preview-commit")
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_MD))
            .px(px(theme::SPACE_4))
            .rounded_md()
            .border_1()
            .border_color(rgb(self.palette.accent))
            .bg(rgb(self.palette.accent))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(self.palette.on_accent))
            .hover(|style| style.opacity(0.9))
            .child(print_label);
        let print_button = focusable_action(
            print_button,
            true,
            self.palette.accent,
            cx,
            |this, _window, cx| this.commit_print_preview(cx),
        );

        div()
            .id("print-preview-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0.0, 0.0, 0.0, 0.72))
            .child(
                div()
                    .id("print-preview-dialog")
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_4))
                    .p(px(theme::SPACE_5))
                    .w(px(theme::PRINT_DIALOG_WIDTH))
                    .max_h(px(theme::PRINT_DIALOG_MAX_HEIGHT))
                    .rounded(px(theme::RADIUS_2XL))
                    .bg(rgb(self.palette.bg_app))
                    .border_1()
                    .border_color(rgb(self.palette.border_strong))
                    .overflow_hidden()
                    .on_mouse_down_out(cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                        this.close_print_preview(window, cx)
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(theme::SPACE_0_5))
                                    .child(
                                        div()
                                            .text_size(px(theme::TYPE_HEADING))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(self.palette.text_primary))
                                            .child(crate::i18n::tr("打印预览")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::TYPE_CAPTION))
                                            .text_color(rgb(self.palette.text_secondary))
                                            .child(summary),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_CAPTION))
                                    .text_color(rgb(self.palette.text_secondary))
                                    .child(crate::i18n::tr("关闭 Esc")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_3))
                            .child(controls)
                            .child(nav),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .w_full()
                            .py(px(theme::SPACE_2))
                            .child(page_canvas),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(hint),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(theme::SPACE_2))
                            .child(cancel)
                            .child(print_button),
                    ),
            )
            .into_any_element()
    }

    fn settings_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("settings-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0.0, 0.0, 0.0, 0.72))
            .child(
                div()
                    .id("settings-dialog")
                    .flex()
                    .flex_row()
                    .w(px(theme::SETTINGS_SIZE_W))
                    .h(px(theme::SETTINGS_SIZE_H))
                    .rounded(px(theme::RADIUS_2XL))
                    .bg(rgb(self.palette.bg_app))
                    .border_1()
                    .border_color(rgb(self.palette.border_strong))
                    .overflow_hidden()
                    .on_mouse_down_out(cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                        this.close_settings(window, cx)
                    }))
                    .child(self.settings_nav(cx))
                    .child(self.settings_page(cx)),
            )
            .into_any_element()
    }

    fn settings_close_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = div()
            .id("settings-close")
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_MD))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .border_1()
            .border_color(rgb(self.palette.bg_app))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_secondary))
            .hover(|style| style.bg(rgb(self.palette.state_hover)))
            .child(crate::i18n::tr("关闭 Esc"));
        focusable_action(button, true, self.palette.accent, cx, |this, window, cx| {
            this.close_settings(window, cx);
        })
        .into_any_element()
    }

    fn settings_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let items = SettingsSection::ALL
            .iter()
            .enumerate()
            .map(|(index, section)| {
                let section = *section;
                let selected = self.settings_section == section;
                let mut item = div()
                    .id(("settings-nav", index))
                    .flex()
                    .items_center()
                    .h(px(theme::CONTROL_XL))
                    .px(px(theme::SPACE_3))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if selected {
                        self.palette.bg_control_active
                    } else {
                        self.palette.bg_panel
                    }))
                    .cursor_pointer()
                    .text_size(px(theme::TYPE_BODY))
                    .text_color(rgb(if selected {
                        self.palette.text_primary
                    } else {
                        self.palette.text_secondary
                    }))
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .child(section.label());
                if selected {
                    item = item.bg(rgb(self.palette.bg_control_active));
                }
                focusable_action(
                    item,
                    true,
                    self.palette.accent,
                    cx,
                    move |this, _window, cx| {
                        this.select_settings_section(section, cx);
                    },
                )
            });
        div()
            .flex()
            .flex_col()
            .w(px(theme::SETTINGS_NAV_WIDTH))
            .h_full()
            .flex_shrink_0()
            .gap(px(theme::SPACE_0_5))
            .p(px(theme::SPACE_3))
            .bg(rgb(self.palette.bg_panel))
            .border_r_1()
            .border_color(rgb(self.palette.border_subtle))
            .child(
                div()
                    .px(px(theme::SPACE_2))
                    .py(px(theme::SPACE_2))
                    .text_size(px(theme::TYPE_HEADING))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(self.palette.text_primary))
                    .child(crate::i18n::tr("设置")),
            )
            .children(items)
            .into_any_element()
    }

    fn settings_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let body: Vec<AnyElement> = match self.settings_section {
            SettingsSection::Interface => self.settings_interface(cx),
            SettingsSection::Interaction => self.settings_interaction(cx),
            SettingsSection::Browsing => self.settings_browsing(cx),
            SettingsSection::Recent => self.settings_recent(cx),
            SettingsSection::Associations => self.settings_associations(cx),
            SettingsSection::Cache => self.settings_cache(cx),
            SettingsSection::Print => self.settings_print(cx),
            SettingsSection::About => self.settings_about(cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(theme::TITLEBAR_HEIGHT))
                    .flex_shrink_0()
                    .px(px(theme::SPACE_5))
                    .border_b_1()
                    .border_color(rgb(self.palette.border_subtle))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_HEADING))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(self.palette.text_primary))
                            .child(self.settings_section.title()),
                    )
                    .child(self.settings_close_button(cx)),
            )
            .child(
                div()
                    .id("settings-body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap(px(theme::SPACE_4))
                    .p(px(theme::SPACE_5))
                    .overflow_y_scroll()
                    .children(body),
            )
            .into_any_element()
    }

    fn settings_interface(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            self.settings_card(
                crate::i18n::tr("界面语言"),
                Some(crate::i18n::tr("选择界面显示语言；默认跟随操作系统区域设置，重启后保持。")),
                vec![self.settings_choice_group(
                    "settings-language",
                    settings::languages(),
                    self.prefs.language(),
                    cx,
                    |this, language, window, cx| this.apply_language(language, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("界面外观"),
                Some(crate::i18n::tr("默认跟随系统；无论选浅色还是深色，图片画布背景始终保持深色。")),
                vec![self.settings_choice_group(
                    "settings-appearance",
                    settings::appearances(),
                    self.prefs.appearance(),
                    cx,
                    |this, appearance, window, cx| {
                        this.apply_appearance(appearance, window, cx)
                    },
                )],
            ),
            self.settings_card(
                crate::i18n::tr("缩略图栏"),
                Some(crate::i18n::tr("浏览同文件夹图片的缩略图条。")),
                vec![
                    self.settings_toggle_row(
                        "settings-strip-visible",
                        crate::i18n::tr("显示缩略图栏"),
                        crate::i18n::tr("关闭后只保留画布，按 S 可随时切换"),
                        self.state.strip_visible(),
                        cx,
                        |this, window, cx| this.dispatch(Command::ToggleStrip, window, cx),
                    ),
                    self.settings_choice_group(
                        "settings-strip-position",
                        settings::strip_positions(),
                        self.state.strip_position(),
                        cx,
                        |this, position, window, cx| {
                            this.apply_strip_position(position, window, cx)
                        },
                    ),
                ],
            ),
            self.settings_card(
                crate::i18n::tr("信息栏"),
                Some(crate::i18n::tr("右侧的信息、EXIF、直方图与编辑面板。")),
                vec![self.settings_toggle_row(
                    "settings-sidebar-visible",
                    crate::i18n::tr("显示信息栏"),
                    crate::i18n::tr("关闭后画布占满窗口，按 Tab 可随时切换"),
                    self.state.sidebar_visible(),
                    cx,
                    |this, window, cx| this.dispatch(Command::ToggleSidebar, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("色彩显示"),
                Some(crate::i18n::tr("显示器色彩配置变化时只重建派生图块，原始图块与磁盘缓存保持不变。")),
                vec![
                    self.settings_toggle_row(
                        "settings-always-apply-color",
                        crate::i18n::tr("始终应用显示器色彩转换"),
                        crate::i18n::tr("默认仅对嵌入 ICC 的广色域图片转换；开启后未标记图片也按显示器配置转换"),
                        self.prefs.always_apply_color.unwrap_or(false),
                        cx,
                        |this, _window, cx| {
                            let next = !this.prefs.always_apply_color.unwrap_or(false);
                            this.prefs.always_apply_color = Some(next);
                            this.state.refresh_display_color(Some(next), None);
                            if let Err(err) = this.prefs.save() {
                                eprintln!("peekaboo-gui: could not save color preference: {err}");
                            }
                            cx.notify();
                        },
                    ),
                    self.settings_toggle_row(
                        "settings-hdr-tone-map",
                        crate::i18n::tr("HDR 色调映射到 SDR（默认关闭）"),
                        crate::i18n::tr("仅对 PQ / HLG 标记的图片生效，在派生图块中压缩高光；不支持的传递函数保持原样"),
                        self.prefs.hdr_tone_map.unwrap_or(false),
                        cx,
                        |this, _window, cx| {
                            let next = !this.prefs.hdr_tone_map.unwrap_or(false);
                            this.prefs.hdr_tone_map = Some(next);
                            this.state.refresh_display_color(None, Some(next));
                            if let Err(err) = this.prefs.save() {
                                eprintln!("peekaboo-gui: could not save HDR preference: {err}");
                            }
                            cx.notify();
                        },
                    ),
                    self.settings_choice_group(
                        "settings-rendering-intent",
                        settings::rendering_intents(),
                        self.state.rendering_intent,
                        cx,
                        |this, intent, _window, cx| {
                            this.prefs.rendering_intent = Some(intent.as_str().to_string());
                            this.state.set_rendering_intent(intent);
                            if let Err(err) = this.prefs.save() {
                                eprintln!("peekaboo-gui: could not save rendering intent: {err}");
                            }
                            cx.notify();
                        },
                    ),
                    self.settings_toggle_row(
                        "settings-low-data",
                        crate::i18n::tr("低流量模式（关闭预取）"),
                        crate::i18n::tr("一键关闭相邻图片的预解码与磁盘缓存预热，并立即释放预取配额"),
                        self.prefs.low_data.unwrap_or(false),
                        cx,
                        |this, _window, cx| {
                            let next = !this.prefs.low_data.unwrap_or(false);
                            this.prefs.low_data = Some(next);
                            this.state.low_data = next;
                            this.neighbour_prefetch.set_low_data(next);
                            if let Err(err) = this.prefs.save() {
                                eprintln!("peekaboo-gui: could not save low-data preference: {err}");
                            }
                            cx.notify();
                        },
                    ),
                ],
            ),
            self.settings_card(
                crate::i18n::tr("沉浸全屏"),
                Some(crate::i18n::tr("隐藏标题栏和侧栏，只保留画布。")),
                vec![self.settings_toggle_row(
                    "settings-immersive",
                    crate::i18n::tr("沉浸式全屏"),
                    crate::i18n::tr("进入后把指针移到窗口顶部可临时唤出工具栏"),
                    self.state.immersive(),
                    cx,
                    |this, window, cx| {
                        this.settings_open = false;
                        this.dispatch(Command::ToggleFullscreen, window, cx);
                    },
                )],
            ),
        ]
    }

    fn settings_print(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let layout = self.prefs.print_layout_settings();
        vec![
            self.settings_card(
                crate::i18n::tr("多图打印布局"),
                Some(
                    crate::i18n::tr("按 ⌘⌥P（Windows / Linux 为 Ctrl+Alt+P）打开打印预览：把当前列表中的图片按所选版式排成多页，确认后再打印。每张图片只做有界缩略图解码，源文件只读。"),
                ),
                vec![
                    self.settings_choice_group(
                        "settings-print-layout",
                        settings::print_layouts(),
                        layout.preset,
                        cx,
                        |this, preset, window, cx| this.apply_print_layout(preset, window, cx),
                    ),
                    self.settings_toggle_row(
                        "settings-print-layout-margins",
                        crate::i18n::tr("页边距"),
                        crate::i18n::tr("开启后保留页边距与较宽间距；关闭则无页边距，仅留细缝"),
                        layout.margins,
                        cx,
                        |this, window, cx| {
                            let next = !this.prefs.print_layout_settings().margins;
                            this.apply_print_layout_margins(next, window, cx);
                        },
                    ),
                    self.settings_toggle_row(
                        "settings-print-layout-captions",
                        crate::i18n::tr("文件名说明"),
                        crate::i18n::tr("在每张图片下方预留说明条并打印文件名；非拉丁字符在 PDF 中显示为 ?"),
                        layout.captions,
                        cx,
                        |this, window, cx| {
                            let next = !this.prefs.print_layout_settings().captions;
                            this.apply_print_layout_captions(next, window, cx);
                        },
                    ),
                    self.sidebar_action_scoped(
                        "settings-print-preview",
                        crate::i18n::tr("打开打印预览…"),
                        self.state.info.is_some(),
                        true,
                        cx,
                        |this, window, cx| this.open_print_preview(window, cx),
                    ),
                ],
            ),
        ]
    }

    /// Persists the multi-image print layout preset (PRINT-03).
    fn apply_print_layout(
        &mut self,
        preset: crate::print_layout::LayoutPreset,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.print_layout = Some(preset.token().to_string());
        self.save_print_layout_prefs(cx);
    }

    /// Persists the print layout page-margin toggle (PRINT-03).
    fn apply_print_layout_margins(
        &mut self,
        margins: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.print_layout_margins = Some(margins);
        self.save_print_layout_prefs(cx);
    }

    /// Persists the print layout caption toggle (PRINT-03).
    fn apply_print_layout_captions(
        &mut self,
        captions: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.print_layout_captions = Some(captions);
        self.save_print_layout_prefs(cx);
    }

    fn save_print_layout_prefs(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = self.print_preview.as_mut() {
            preview.set_settings(self.prefs.print_layout_settings());
        }
        if let Err(err) = self.prefs.save() {
            eprintln!("peekaboo-gui: could not save print layout preference: {err}");
        }
        self.request_print_preview_thumbs(cx);
        cx.notify();
    }

    fn settings_interaction(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (zoom_min, zoom_max) = self.state.zoom_bounds_pct();
        vec![
            self.settings_card(
                crate::i18n::tr("滚轮与触控板"),
                Some(crate::i18n::tr("选择滚轮 / 双指滚动在画布上的作用；按 W 可在三种模式间快速切换。双指捏合始终缩放，不受此模式影响。")),
                vec![self.settings_choice_group(
                    "settings-scroll-mode",
                    settings::scroll_modes(),
                    self.state.scroll_mode(),
                    cx,
                    |this, mode, window, cx| this.apply_scroll_mode(mode, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("缩放范围"),
                Some(crate::i18n::tr("设置允许的最小与最大缩放倍率；所有滚轮、捏合与快捷键缩放都限制在此范围内。")),
                vec![
                    self.settings_choice_group(
                        "settings-zoom-min",
                        settings::zoom_min_choices(),
                        zoom_min,
                        cx,
                        |this, min, window, cx| {
                            let (_, max) = this.state.zoom_bounds_pct();
                            this.apply_zoom_bound(min, max, window, cx)
                        },
                    ),
                    self.settings_choice_group(
                        "settings-zoom-max",
                        settings::zoom_max_choices(),
                        zoom_max,
                        cx,
                        |this, max, window, cx| {
                            let (min, _) = this.state.zoom_bounds_pct();
                            this.apply_zoom_bound(min, max, window, cx)
                        },
                    ),
                ],
            ),
            self.settings_card(
                crate::i18n::tr("缩放步进"),
                Some(crate::i18n::tr("按 + / − 时的指数倍率；滚轮、捏合与快捷键缩放都以指针为中心。")),
                vec![self.settings_choice_group(
                    "settings-zoom-step",
                    settings::zoom_step_choices(),
                    (self.state.zoom_step() * 100.0).round() as u32,
                    cx,
                    |this, step, window, cx| this.apply_zoom_step(step, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("手势速查"),
                None,
                vec![
                    self.info_row(crate::i18n::tr("滚轮 / 双指滚动"), crate::i18n::tr("按上方所选模式").to_string()).into_any_element(),
                    self.info_row(crate::i18n::tr("双指捏合"), crate::i18n::tr("以指针为中心连续缩放").to_string()).into_any_element(),
                    self.info_row(
                        crate::i18n::tr("缩放"),
                        crate::i18n::tr("+ / − 键（以指针为中心），或按住修饰键滚动").to_string(),
                    )
                    .into_any_element(),
                    self.info_row(crate::i18n::tr("双击画布"), crate::i18n::tr("适应窗口 ↔ 1:1 实际大小").to_string()).into_any_element(),
                    self.info_row(crate::i18n::tr("上一个缩放"), crate::i18n::tr("0 键（回到最近一次缩放切换前）").to_string())
                        .into_any_element(),
                    self.info_row(crate::i18n::tr("平移"), crate::i18n::tr("拖拽画布，或按方向键").to_string()).into_any_element(),
                    self.info_row(crate::i18n::tr("适应 / 1:1"), crate::i18n::tr("空格 / 1").to_string()).into_any_element(),
                    self.info_row(crate::i18n::tr("动画帧"), crate::i18n::tr("⌥空格 播放/暂停，⌥← / ⌥→ 逐帧").to_string())
                        .into_any_element(),
                ],
            ),
        ]
    }

    fn settings_browsing(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            self.settings_card(
                crate::i18n::tr("扫描范围"),
                Some(crate::i18n::tr("决定缩略图栏列出哪些图片；更改后会重新扫描当前文件夹。")),
                vec![self.settings_choice_group(
                    "settings-scan-scope",
                    settings::scan_scopes(),
                    self.state.scan_scope(),
                    cx,
                    |this, scope, window, cx| this.apply_scan_scope(scope, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("归类方式"),
                Some(crate::i18n::tr("缩略图栏中的排列方式。")),
                vec![self.settings_choice_group(
                    "settings-grouping",
                    settings::groupings(),
                    self.state.grouping(),
                    cx,
                    |this, grouping, window, cx| this.apply_grouping(grouping, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("排序方式"),
                Some(
                    crate::i18n::tr("与 peekaboo list --sort、MCP list_images 共用同一套排序规则（默认自然顺序）。"),
                ),
                vec![self.settings_choice_group(
                    "settings-sort-mode",
                    settings::sort_modes(),
                    self.prefs.sort_mode(),
                    cx,
                    |this, mode, window, cx| this.apply_sort_mode(mode, window, cx),
                )],
            ),
            self.settings_card(
                crate::i18n::tr("幻灯片播放"),
                Some(
                    crate::i18n::tr("按 Y 进入全屏自动播放；空格暂停/继续，←/→ 切换，Esc 退出；窗口失焦或图片解码失败会自动暂停并给出提示。"),
                ),
                vec![
                    self.settings_choice_group(
                        "settings-slideshow-interval",
                        settings::slideshow_intervals(),
                        self.prefs
                            .slideshow_interval_secs
                            .unwrap_or(crate::slideshow::DEFAULT_INTERVAL_SECS),
                        cx,
                        |this, secs, window, cx| {
                            this.apply_slideshow_interval(secs, window, cx)
                        },
                    ),
                    self.settings_toggle_row(
                        "settings-slideshow-loop",
                        crate::i18n::tr("循环播放"),
                        crate::i18n::tr("播完最后一张后回到第一张，不循环则播完自动退出全屏"),
                        self.prefs.slideshow_loop.unwrap_or(true),
                        cx,
                        |this, window, cx| {
                            let next = !this.prefs.slideshow_loop.unwrap_or(true);
                            this.apply_slideshow_loop(next, window, cx);
                        },
                    ),
                    self.settings_toggle_row(
                        "settings-slideshow-random",
                        crate::i18n::tr("随机顺序"),
                        crate::i18n::tr("每轮随机排列且不重复地浏览当前列表"),
                        self.prefs.slideshow_random.unwrap_or(false),
                        cx,
                        |this, window, cx| {
                            let next = !this.prefs.slideshow_random.unwrap_or(false);
                            this.apply_slideshow_random(next, window, cx);
                        },
                    ),
                ],
            ),
        ]
    }

    fn settings_recent(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rows = self.recent_rows(true, cx, crate::prefs::MAX_RECENT);
        let mut children: Vec<AnyElement> = Vec::new();
        if rows.is_empty() {
            children.push(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("还没有最近打开记录"))
                    .into_any_element(),
            );
        } else {
            children.extend(rows);
            children.push(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(self.clear_recent_control(true, cx, "settings-recent-clear"))
                    .into_any_element(),
            );
        }
        if let Some(note) = &self.recent_note {
            children.push(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(note.clone())
                    .into_any_element(),
            );
        }
        vec![self.settings_card(
            crate::i18n::tr("最近打开"),
            Some(crate::i18n::tr(
                "只保存在本机；点击条目打开，点右侧 × 移除单条；失效记录不再自动删除。",
            )),
            children,
        )]
    }

    fn settings_associations(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![self.settings_card(
            crate::i18n::tr("默认查看器"),
            Some(crate::i18n::tr(
                "不会在安装或启动时修改系统默认应用；需要时由系统设置处理。",
            )),
            vec![
                div()
                    .flex()
                    .flex_row()
                    .child(self.sidebar_action_scoped(
                        "settings-default-viewer",
                        crate::i18n::tr("设为默认查看器…"),
                        true,
                        true,
                        cx,
                        |_this, _window, _cx| {
                            let _ = crate::assoc_handoff::open_default_apps_settings();
                        },
                    ))
                    .into_any_element(),
            ],
        )]
    }

    fn settings_cache(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use peekaboo_core::{CacheBudgets, CacheKind, cache_stats};

        let budgets = CacheBudgets::from_env();
        let root = peekaboo_core::cache_root().ok();
        let stats = root
            .as_deref()
            .and_then(|path| cache_stats(path, &budgets).ok());
        let mib = |bytes: u64| format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0));
        let mut usage = Vec::new();
        match stats {
            Some(stats) => {
                usage.push(
                    self.info_row(
                        crate::i18n::tr("缓存目录"),
                        display_path_short(&root.unwrap_or_default()),
                    )
                    .into_any_element(),
                );
                usage.push(
                    self.info_row(
                        crate::i18n::tr("索引"),
                        crate::fmt!(
                            "{} / {} · {} 项",
                            mib(stats.index.bytes),
                            mib(stats.index.cap_bytes),
                            stats.index.entries
                        ),
                    )
                    .into_any_element(),
                );
                usage.push(
                    self.info_row(
                        crate::i18n::tr("缩略图（JPEG）"),
                        crate::fmt!(
                            "{} / {} · {} 项",
                            mib(stats.thumbs.bytes),
                            mib(stats.thumbs.cap_bytes),
                            stats.thumbs.entries
                        ),
                    )
                    .into_any_element(),
                );
                usage.push(
                    self.info_row(
                        crate::i18n::tr("图块与格式代理"),
                        crate::fmt!(
                            "{} / {} · {} 项",
                            mib(stats.tiles.bytes),
                            mib(stats.tiles.cap_bytes),
                            stats.tiles.entries
                        ),
                    )
                    .into_any_element(),
                );
                usage.push(
                    self.info_row(crate::i18n::tr("合计"), mib(stats.total_bytes))
                        .into_any_element(),
                );
            }
            None => usage.push(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("缓存目录不可用"))
                    .into_any_element(),
            ),
        }
        let mut children: Vec<AnyElement> = vec![self.settings_card(
            crate::i18n::tr("缓存占用"),
            Some(crate::i18n::tr("三个目录各自有上限，超出后按最近最少使用清理；图块另有 7 天有效期。删除整个缓存目录也是安全的，不会触碰原图。")),
            usage,
        )];
        children.push(self.settings_card(
            crate::i18n::tr("一键清理"),
            Some(crate::i18n::tr(
                "只清理缓存，不修改、移动或删除任何原始图片。",
            )),
            vec![
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(theme::SPACE_2))
                        .child(self.sidebar_action_scoped(
                            "settings-cache-clear-index",
                            crate::i18n::tr("清空索引"),
                            true,
                            true,
                            cx,
                            |this, _window, cx| this.purge_cache_kind(CacheKind::Index, cx),
                        ))
                        .child(self.sidebar_action_scoped(
                            "settings-cache-clear-thumbs",
                            crate::i18n::tr("清空缩略图"),
                            true,
                            true,
                            cx,
                            |this, _window, cx| this.purge_cache_kind(CacheKind::Thumbs, cx),
                        ))
                        .child(self.sidebar_action_scoped(
                            "settings-cache-clear-tiles",
                            crate::i18n::tr("清空图块"),
                            true,
                            true,
                            cx,
                            |this, _window, cx| this.purge_cache_kind(CacheKind::Tiles, cx),
                        ))
                        .into_any_element(),
                    self.settings_toggle_row(
                        "settings-clear-tiles-on-exit",
                        crate::i18n::tr("退出时清空图块缓存"),
                        crate::i18n::tr(
                            "关闭应用时删除已生成的 512 px 图块和格式代理；原图与索引不受影响",
                        ),
                        self.prefs.clear_tiles_on_exit.unwrap_or(false),
                        cx,
                        |this, _window, cx| {
                            let next = !this.prefs.clear_tiles_on_exit.unwrap_or(false);
                            this.prefs.clear_tiles_on_exit = Some(next);
                            if let Err(err) = this.prefs.save() {
                                eprintln!("peekaboo-gui: could not save cache preference: {err}");
                            }
                            cx.notify();
                        },
                    ),
                ],
        ));
        if let Some(note) = &self.cache_note {
            children.push(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(note.clone())
                    .into_any_element(),
            );
        }
        children
    }

    fn purge_cache_kind(&mut self, kind: peekaboo_core::CacheKind, cx: &mut Context<Self>) {
        let root = match peekaboo_core::cache_root() {
            Ok(root) => root,
            Err(err) => {
                self.cache_note = Some(crate::fmt!("无法定位缓存目录：{err}", err = err));
                cx.notify();
                return;
            }
        };
        self.cache_note = Some(match peekaboo_core::purge_cache(&root, kind) {
            Ok(report) => crate::fmt!(
                "已清理 {}：{} 项，释放 {:.1} MiB",
                kind.label(),
                report.removed,
                report.freed_bytes as f64 / (1024.0 * 1024.0)
            ),
            Err(err) => crate::fmt!("清理 {} 失败：{err}", kind.label(), err = err),
        });
        cx.notify();
    }

    fn settings_about(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config_path = crate::prefs::preferences_path()
            .map(|path| display_path_short(&path))
            .unwrap_or_else(|err| crate::fmt!("不可用：{err}", err = err));
        vec![
            self.settings_card(
                crate::i18n::tr("秒看 Peekaboo"),
                None,
                vec![
                    self.info_row(crate::i18n::tr("版本"), env!("CARGO_PKG_VERSION").to_string()).into_any_element(),
                    self.info_row(crate::i18n::tr("偏好设置文件"), config_path).into_any_element(),
                    self.info_row(crate::i18n::tr("隐私"), crate::i18n::tr("只保存在本机 · 无遥测、无联网").to_string())
                        .into_any_element(),
                ],
            ),
            self.settings_card(
                crate::i18n::tr("恢复默认设置"),
                Some(crate::i18n::tr("恢复缩略图栏、信息栏、滚轮模式、扫描范围、归类方式和窗口位置；不会清除最近打开记录。")),
                vec![
                    div()
                        .flex()
                        .flex_row()
                        .child(self.sidebar_action_scoped(
                            "settings-reset",
                            crate::i18n::tr("恢复默认设置"),
                            true,
                            true,
                            cx,
                            |this, _window, cx| this.reset_view_preferences(cx),
                        ))
                        .into_any_element(),
                ],
            ),
        ]
    }

    /// A settings card: panel surface, hairline border, section title and optional hint.
    fn settings_card(
        &self,
        title: &'static str,
        detail: Option<&'static str>,
        children: Vec<AnyElement>,
    ) -> AnyElement {
        let mut header = div().flex().flex_col().gap(px(theme::SPACE_1)).child(
            div()
                .text_size(px(theme::TYPE_HEADING))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(self.palette.text_primary))
                .child(title),
        );
        if let Some(detail) = detail {
            header = header.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(detail),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .p(px(theme::SPACE_4))
            .rounded(px(theme::RADIUS_LG))
            .bg(rgb(self.palette.bg_panel))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .child(header)
            .children(children)
            .into_any_element()
    }

    fn settings_toggle_row(
        &self,
        id: &'static str,
        label: &'static str,
        detail: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_4))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_0_5))
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(theme::TYPE_BODY))
                            .text_color(rgb(self.palette.text_primary))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(detail),
                    ),
            )
            .child(self.settings_switch(id, on, cx, on_click))
            .into_any_element()
    }

    fn settings_switch(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let switch = div()
            .id(id)
            .relative()
            .w(px(theme::SWITCH_SIZE_W))
            .h(px(theme::SWITCH_SIZE_H))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgb(if on {
                self.palette.accent
            } else {
                self.palette.bg_track
            }))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .top(px(theme::SWITCH_INSET))
                    .left(px(if on {
                        theme::SWITCH_SIZE_W - theme::SWITCH_KNOB - theme::SWITCH_INSET
                    } else {
                        theme::SWITCH_INSET
                    }))
                    .size(px(theme::SWITCH_KNOB))
                    .rounded_full()
                    .bg(rgb(if on {
                        self.palette.on_accent
                    } else {
                        self.palette.text_secondary
                    })),
            );
        focusable_action(switch, true, self.palette.text_primary, cx, on_click).into_any_element()
    }

    fn settings_choice_group<T: Copy + PartialEq + 'static>(
        &self,
        id_prefix: &'static str,
        choices: &'static [settings::Choice<T>],
        current: T,
        cx: &mut Context<Self>,
        on_pick: fn(&mut ShellView, T, &mut Window, &mut Context<ShellView>),
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .children(choices.iter().enumerate().map(|(index, choice)| {
                let value = choice.value;
                self.settings_choice_row(
                    (id_prefix, index),
                    choice.label,
                    choice.detail,
                    value == current,
                    cx,
                    move |this, window, cx| on_pick(this, value, window, cx),
                )
            }))
            .into_any_element()
    }

    fn settings_choice_row(
        &self,
        id: (&'static str, usize),
        label: &'static str,
        detail: &'static str,
        selected: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let mut row = div()
            .id(id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_3))
            .w_full()
            .px(px(theme::SPACE_3))
            .py(px(theme::SPACE_2_5))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(rgb(if selected {
                self.palette.border_strong
            } else {
                self.palette.border_subtle
            }))
            .bg(rgb(if selected {
                self.palette.bg_control_active
            } else {
                self.palette.bg_control
            }))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(self.palette.state_hover)));
        let mut ring = div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(theme::ICON_SM))
            .flex_shrink_0()
            .rounded_full()
            .border_1()
            .border_color(rgb(if selected {
                self.palette.accent
            } else {
                self.palette.border_strong
            }));
        if selected {
            ring = ring.child(
                div()
                    .size(px(theme::STATUS_DOT))
                    .rounded_full()
                    .bg(rgb(self.palette.accent)),
            );
        }
        row = row.child(ring).child(
            div()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_0_5))
                .flex_1()
                .child(
                    div()
                        .text_size(px(theme::TYPE_BODY))
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(rgb(self.palette.text_primary))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_secondary))
                        .child(detail),
                ),
        );
        focusable_action(row, true, self.palette.accent, cx, on_click).into_any_element()
    }

    fn sidebar_action(
        &self,
        id: impl Into<gpui::ElementId>,
        label: impl Into<String>,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        self.sidebar_action_scoped(id, label, enabled, false, cx, on_click)
    }

    fn sidebar_action_scoped(
        &self,
        id: impl Into<gpui::ElementId>,
        label: impl Into<String>,
        enabled: bool,
        in_modal: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let tab_stop = enabled && (in_modal || !self.settings_open);
        let button = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_MD))
            .px(px(theme::SPACE_3))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(self.palette.text_primary))
            .child(label.into());
        if enabled {
            let button = button
                .cursor_pointer()
                .hover(|style| style.bg(rgb(self.palette.state_hover)))
                .active(|style| style.bg(rgb(self.palette.state_pressed)));
            focusable_action(button, tab_stop, self.palette.accent, cx, on_click).into_any_element()
        } else {
            button.opacity(0.5).into_any_element()
        }
    }

    fn ocr_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_image = self.state.info.is_some();
        let running = matches!(self.ocr, OcrPanelState::Running);
        let ocr_quarantine = plugins::ocr_quarantine_reason();
        let ocr_ready = plugins::find_ocr_binary().is_some() && ocr_quarantine.is_none();
        let mut controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "ocr-run",
                if running {
                    crate::i18n::tr("识别中…")
                } else {
                    crate::i18n::tr("提取文字")
                },
                has_image && !running && ocr_ready,
                cx,
                |this, _window, cx| this.start_ocr(cx),
            ));
        if running {
            controls = controls.child(self.sidebar_action(
                "ocr-cancel",
                crate::i18n::tr("取消"),
                true,
                cx,
                |this, _window, cx| this.cancel_ocr(cx),
            ));
        }
        if let OcrPanelState::Ready(result) = &self.ocr {
            let text = result.text.clone();
            controls = controls.child(self.sidebar_action(
                "ocr-copy",
                crate::i18n::tr("复制文字"),
                !text.is_empty(),
                cx,
                move |_this, _window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                },
            ));
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(controls);
        if !has_image {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_BODY))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("未打开图片")),
            );
        } else if let Some(reason) = &ocr_quarantine {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(crate::i18n::tr("本地 OCR 插件已隔离（连续崩溃）")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr(
                                "在终端运行 `peekaboo pack reset ocr` 后点「刷新」重新启用。",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(reason.clone()),
                    ),
            );
        } else if !ocr_ready {
            body = body.child(self.ocr_install_hint_block("ocr-copy-install-hint", cx));
        } else {
            match &self.ocr {
                OcrPanelState::Idle => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(if cfg!(target_os = "macos") {
                                crate::i18n::tr("本地 Apple Vision 识别 · 点击后运行")
                            } else {
                                crate::i18n::tr("本地 Windows OCR 识别 · 点击后运行")
                            }),
                    );
                }
                OcrPanelState::Running => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr("正在识别当前图片…")),
                    );
                }
                OcrPanelState::Ready(result) => {
                    let lines = if result.blocks.is_empty() {
                        result.text.lines().count()
                    } else {
                        result.blocks.len()
                    };
                    body = body
                        .child(
                            div()
                                .text_size(px(theme::TYPE_CAPTION))
                                .font_family(theme::FONT_MONO)
                                .text_color(rgb(self.palette.text_secondary))
                                .child(crate::fmt!(
                                    "识别到 {} 行 · {} 字",
                                    lines,
                                    result.text.chars().count()
                                )),
                        )
                        .child(
                            div()
                                .id("ocr-result-scroll")
                                .w_full()
                                .max_h(px(theme::OCR_RESULT_MAX_HEIGHT))
                                .overflow_y_scroll()
                                .track_scroll(&self.ocr_scroll)
                                .p(px(theme::SPACE_2))
                                .rounded_md()
                                .bg(rgb(self.palette.bg_control))
                                .border_1()
                                .border_color(rgb(self.palette.border_subtle))
                                .child(self.ocr_text_block(result)),
                        );
                }
                OcrPanelState::Error(message) => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_primary))
                            .child(ocr_error_display(message)),
                    );
                }
            }
        }
        body.into_any_element()
    }

    /// Local AI retouch controls (PLUG-03): choose an operation, edit the prompt,
    /// then run a user-supplied local backend on the current image/selection.
    fn retouch_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_image = self.state.info.is_some();
        let running = matches!(self.retouch, RetouchPanelState::Running(_));
        let quarantine = retouch::retouch_quarantine_reason();
        let backend = retouch::find_retouch_binary();
        let ready = backend.is_some() && quarantine.is_none();

        let mut modes = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_1))
            .items_center();
        for mode in RetouchMode::ALL {
            let selected = self.retouch_mode == mode;
            let label = if selected {
                format!("● {}", mode.label())
            } else {
                mode.label().to_string()
            };
            modes = modes.child(self.sidebar_action(
                match mode {
                    RetouchMode::Erase => "retouch-mode-erase",
                    RetouchMode::Inpaint => "retouch-mode-inpaint",
                    RetouchMode::TextEdit => "retouch-mode-text-edit",
                },
                label,
                !running,
                cx,
                move |this, _window, cx| this.set_retouch_mode(mode, cx),
            ));
        }

        let mut controls = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .items_center()
            .child(self.sidebar_action(
                "retouch-run",
                if running {
                    crate::i18n::tr("修复中…")
                } else {
                    crate::i18n::tr("AI 修复")
                },
                has_image && !running && ready,
                cx,
                |this, _window, cx| this.start_retouch(cx),
            ));
        if running {
            controls = controls.child(self.sidebar_action(
                "retouch-cancel",
                crate::i18n::tr("取消"),
                true,
                cx,
                |this, _window, cx| this.cancel_retouch(cx),
            ));
        }

        let prompt_border = if self.retouch_prompt_focused {
            self.palette.focus_ring
        } else {
            self.palette.border_subtle
        };
        let prompt_text = if self.retouch_prompt.is_empty() {
            crate::i18n::tr("点击输入提示词（Enter 确认）").to_string()
        } else {
            self.retouch_prompt.clone()
        };
        let prompt_color = if self.retouch_prompt.is_empty() {
            self.palette.text_tertiary_accessible
        } else {
            self.palette.text_primary
        };
        let prompt_box = div()
            .id("retouch-prompt")
            .w_full()
            .p(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(prompt_border))
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(prompt_color))
            .cursor_pointer()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.retouch_prompt_focused = !this.retouch_prompt_focused;
                cx.notify();
            }))
            .child(prompt_text);

        let selection_label = match self.state.view_selection() {
            Some(rect) => crate::fmt!("选区 {}×{} @ ({}, {})", rect.w, rect.h, rect.x, rect.y),
            None => crate::i18n::tr("未选区（整张图）").to_string(),
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(modes)
            .child(prompt_box)
            .child(controls)
            .child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(selection_label),
            );

        if !has_image {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("未打开图片")),
            );
        } else if let Some(reason) = &quarantine {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(crate::i18n::tr("本地 AI 修复插件已隔离（连续崩溃）")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(reason.clone()),
                    ),
            );
        } else if !ready {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr(
                                "未配置本地 AI 修复后端 · 不联网、不下载模型",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(crate::fmt!(
                                "设置 PEEKABOO_RETOUCH_BIN 指向本地可执行文件，参见 {}",
                                retouch::RETOUCH_INSTALL_HINT
                            )),
                    ),
            );
        } else {
            match &self.retouch {
                RetouchPanelState::Idle => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::i18n::tr(
                                "消除 / 修复 / 改字 · 结果另存为新 PNG，源文件不变",
                            )),
                    );
                }
                RetouchPanelState::Running(control) => {
                    let (percent, stage) = control.snapshot();
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(if stage.is_empty() {
                                crate::fmt!("本地后端运行中… {percent}%", percent = percent)
                            } else {
                                crate::fmt!(
                                    "本地后端运行中… {percent}% · {stage}",
                                    percent = percent,
                                    stage = stage
                                )
                            }),
                    );
                }
                RetouchPanelState::Ready { output, bytes } => {
                    let open_target = output.clone();
                    body = body
                        .child(
                            div()
                                .text_size(px(theme::TYPE_CAPTION))
                                .text_color(rgb(self.palette.status_ok))
                                .child(crate::fmt!(
                                    "已生成 {}（{} KB）",
                                    output
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| output.display().to_string()),
                                    bytes / 1024
                                )),
                        )
                        .child(self.sidebar_action(
                            "retouch-open-result",
                            crate::i18n::tr("打开结果"),
                            true,
                            cx,
                            move |this, _window, cx| this.request_open(open_target.clone(), cx),
                        ));
                }
                RetouchPanelState::Error(message) => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(retouch_error_display(message)),
                    );
                }
            }
        }
        body.into_any_element()
    }

    /// Local AI chat-edit panel (PLUG-04): describe the edit in natural language,
    /// review the validated plan, then apply it as one undoable step.
    fn agent_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_image = self.state.info.is_some();
        let running = matches!(self.agent, AgentPanelState::Running(_));
        let quarantine = agent::agent_quarantine_reason();
        let backend = agent::find_agent_binary();
        let ready = backend.is_some() && quarantine.is_none();

        let instruction_border = if self.agent_instruction_focused {
            self.palette.focus_ring
        } else {
            self.palette.border_subtle
        };
        let instruction_text = if self.agent_instruction.is_empty() {
            crate::i18n::tr("点击输入改图指令（Enter 确认）").to_string()
        } else {
            self.agent_instruction.clone()
        };
        let instruction_color = if self.agent_instruction.is_empty() {
            self.palette.text_tertiary_accessible
        } else {
            self.palette.text_primary
        };
        let instruction_box = div()
            .id("agent-instruction")
            .w_full()
            .p(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(instruction_border))
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(instruction_color))
            .cursor_pointer()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.agent_instruction_focused = !this.agent_instruction_focused;
                cx.notify();
            }))
            .child(instruction_text);

        let mut controls = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .items_center()
            .child(self.sidebar_action(
                "agent-plan",
                if running {
                    crate::i18n::tr("规划中…")
                } else {
                    crate::i18n::tr("生成方案")
                },
                has_image && !running && ready,
                cx,
                |this, _window, cx| this.start_agent(cx),
            ));
        if running {
            controls = controls.child(self.sidebar_action(
                "agent-cancel",
                crate::i18n::tr("取消"),
                true,
                cx,
                |this, _window, cx| this.cancel_agent(cx),
            ));
        }
        if matches!(self.agent, AgentPanelState::Ready(_)) {
            controls = controls.child(self.sidebar_action(
                "agent-apply",
                crate::i18n::tr("应用方案"),
                true,
                cx,
                |this, _window, cx| this.apply_agent_plan(cx),
            ));
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(instruction_box)
            .child(controls);

        if !has_image {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("未打开图片")),
            );
        } else if let Some(reason) = &quarantine {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(crate::i18n::tr("本地 AI 对话插件已隔离（连续崩溃）")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(reason.clone()),
                    ),
            );
        } else if !ready {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr(
                                "未配置本地 AI 对话后端 · 不联网、不下载模型",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(crate::fmt!(
                                "设置 PEEKABOO_AGENT_BIN 指向本地可执行文件，参见 {}",
                                agent::AGENT_INSTALL_HINT
                            )),
                    ),
            );
        } else {
            match &self.agent {
                AgentPanelState::Idle => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::i18n::tr(
                                "自然语言 → 可撤销编辑方案 · 仅调用本地模型",
                            )),
                    );
                }
                AgentPanelState::Running(_) => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr("本地后端正在规划编辑步骤…")),
                    );
                }
                AgentPanelState::Ready(plan) => {
                    let rows = plan.actions.iter().enumerate().map(|(index, action)| {
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(format!("{}. {}", index + 1, action.label()))
                    });
                    body = body
                        .child(
                            div()
                                .text_size(px(theme::TYPE_CAPTION))
                                .text_color(rgb(self.palette.status_ok))
                                .child(plan.explanation.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(theme::SPACE_1))
                                .children(rows),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TYPE_MICRO))
                                .text_color(rgb(self.palette.text_tertiary_accessible))
                                .child(crate::i18n::tr("应用后可一次撤销；导出仍只写新文件")),
                        );
                }
                AgentPanelState::Error(message) => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(agent_error_display(message)),
                    );
                }
            }
        }
        body.into_any_element()
    }

    /// On-demand enhancement controls (M4-02): denoise, upscale or deblur via a
    /// separate local process; progress, cancel and a new PNG output only.
    fn upscale_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_image = self.state.info.is_some();
        let running = matches!(self.upscale, UpscalePanelState::Running(_));
        let quarantine = upscale::upscale_quarantine_reason();
        let backend = upscale::find_upscale_binary();
        let ready = backend.is_some() && quarantine.is_none();

        let mut modes = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_1))
            .items_center();
        for mode in [
            UpscaleMode::Denoise,
            UpscaleMode::Upscale { scale: 2 },
            UpscaleMode::Deblur,
        ] {
            let selected = self.upscale_mode == mode;
            let label = if selected {
                format!(
                    "● {}{}",
                    mode.label(),
                    if mode.scale() > 1 {
                        format!(" {}×", mode.scale())
                    } else {
                        String::new()
                    }
                )
            } else {
                format!(
                    "{}{}",
                    mode.label(),
                    if mode.scale() > 1 {
                        format!(" {}×", mode.scale())
                    } else {
                        String::new()
                    }
                )
            };
            modes = modes.child(self.sidebar_action(
                match mode {
                    UpscaleMode::Denoise => "upscale-mode-denoise",
                    UpscaleMode::Upscale { .. } => "upscale-mode-upscale",
                    UpscaleMode::Deblur => "upscale-mode-deblur",
                },
                label,
                !running,
                cx,
                move |this, _window, cx| this.set_upscale_mode(mode, cx),
            ));
        }

        let mut controls = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .items_center()
            .child(self.sidebar_action(
                "upscale-run",
                if running {
                    crate::i18n::tr("处理中…")
                } else {
                    crate::i18n::tr("开始处理")
                },
                has_image && !running && ready,
                cx,
                |this, _window, cx| this.start_upscale(cx),
            ));
        if running {
            controls = controls.child(self.sidebar_action(
                "upscale-cancel",
                crate::i18n::tr("取消"),
                true,
                cx,
                |this, _window, cx| this.cancel_upscale(cx),
            ));
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(modes)
            .child(controls);

        if !has_image {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("未打开图片")),
            );
        } else if let Some(reason) = &quarantine {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(crate::i18n::tr("本地放大/降噪插件已隔离（连续崩溃）")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(reason.clone()),
                    ),
            );
        } else if !ready {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr("未配置本地放大/降噪后端 · 不联网、不下载模型")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(crate::fmt!(
                                "运行 bash packs/upscale/build.sh，或设置 PEEKABOO_UPSCALE_BIN（参见 {}）",
                                upscale::UPSCALE_INSTALL_HINT
                            )),
                    ),
            );
        } else {
            match &self.upscale {
                UpscalePanelState::Idle => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::i18n::tr(
                                "按需单张处理 · 不承诺实时逐帧放大；结果另存新 PNG",
                            )),
                    );
                }
                UpscalePanelState::Running(control) => {
                    let (percent, stage) = control.snapshot();
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(if stage.is_empty() {
                                crate::fmt!("本地后端处理中… {percent}%", percent = percent)
                            } else {
                                crate::fmt!(
                                    "本地后端处理中… {percent}% · {stage}",
                                    percent = percent,
                                    stage = stage
                                )
                            }),
                    );
                }
                UpscalePanelState::Ready { output, metrics } => {
                    let open_target = output.clone();
                    body = body
                        .child(
                            div()
                                .text_size(px(theme::TYPE_CAPTION))
                                .text_color(rgb(self.palette.status_ok))
                                .child(crate::fmt!(
                                    "已生成 {}（{} ms · {}）",
                                    output
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| output.display().to_string()),
                                    metrics.wall_ms,
                                    if metrics.gpu { "GPU" } else { "CPU" }
                                )),
                        )
                        .child(self.sidebar_action(
                            "upscale-open-result",
                            crate::i18n::tr("打开结果"),
                            true,
                            cx,
                            move |this, _window, cx| this.request_open(open_target.clone(), cx),
                        ));
                }
                UpscalePanelState::Error(message) => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(upscale_error_display(message)),
                    );
                }
            }
        }
        body.into_any_element()
    }

    /// On-demand background removal controls (M4-03): transparent / white / black
    /// replacement via a separate local process; progress, cancel and a new PNG output only.
    fn bgremove_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_image = self.state.info.is_some();
        let running = matches!(self.bgremove, BgRemovePanelState::Running(_));
        let quarantine = bgremove::bgremove_quarantine_reason();
        let backend = bgremove::find_bgremove_binary();
        let ready = backend.is_some() && quarantine.is_none();

        let mut fills = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_1))
            .items_center();
        for fill in [
            BackgroundFill::Transparent,
            BackgroundFill::White,
            BackgroundFill::Black,
        ] {
            let selected = self.bgremove_fill == fill;
            let label = if selected {
                format!("● {}", fill.label())
            } else {
                fill.label().to_string()
            };
            fills = fills.child(self.sidebar_action(
                match fill {
                    BackgroundFill::Transparent => "bgremove-fill-transparent",
                    BackgroundFill::White => "bgremove-fill-white",
                    BackgroundFill::Black => "bgremove-fill-black",
                },
                label,
                !running,
                cx,
                move |this, _window, cx| this.set_bgremove_fill(fill, cx),
            ));
        }

        let mut controls = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .items_center()
            .child(self.sidebar_action(
                "bgremove-run",
                if running {
                    crate::i18n::tr("处理中…")
                } else {
                    crate::i18n::tr("去除背景")
                },
                has_image && !running && ready,
                cx,
                |this, _window, cx| this.start_bgremove(cx),
            ));
        if running {
            controls = controls.child(self.sidebar_action(
                "bgremove-cancel",
                crate::i18n::tr("取消"),
                true,
                cx,
                |this, _window, cx| this.cancel_bgremove(cx),
            ));
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(fills)
            .child(controls);

        if !has_image {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("未打开图片")),
            );
        } else if let Some(reason) = &quarantine {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(crate::i18n::tr("本地去除背景插件已隔离（连续崩溃）")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(reason.clone()),
                    ),
            );
        } else if !ready {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_1))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr("未配置本地去除背景后端 · 不联网、不下载模型")),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(crate::fmt!(
                                "运行 bash packs/bgremove-rembg/build.sh（rembg U2-Net，全平台）或 bash packs/bgremove/build.sh（macOS），或设置 PEEKABOO_BGREMOVE_BIN（参见 {}）",
                                bgremove::BGREMOVE_INSTALL_HINT
                            )),
                    ),
            );
        } else {
            match &self.bgremove {
                BgRemovePanelState::Idle => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::i18n::tr(
                                "按需单张处理 · 不承诺实时逐帧抠图；结果另存新 PNG",
                            )),
                    );
                }
                BgRemovePanelState::Running(control) => {
                    let (percent, stage) = control.snapshot();
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(if stage.is_empty() {
                                crate::fmt!("本地后端处理中… {percent}%", percent = percent)
                            } else {
                                crate::fmt!(
                                    "本地后端处理中… {percent}% · {stage}",
                                    percent = percent,
                                    stage = stage
                                )
                            }),
                    );
                }
                BgRemovePanelState::Ready { output, metrics } => {
                    let open_target = output.clone();
                    body = body
                        .child(
                            div()
                                .text_size(px(theme::TYPE_CAPTION))
                                .text_color(rgb(self.palette.status_ok))
                                .child(crate::fmt!(
                                    "已生成 {}（{} ms · {}）",
                                    output
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| output.display().to_string()),
                                    metrics.wall_ms,
                                    if metrics.gpu { "GPU" } else { "CPU" }
                                )),
                        )
                        .child(self.sidebar_action(
                            "bgremove-open-result",
                            crate::i18n::tr("打开结果"),
                            true,
                            cx,
                            move |this, _window, cx| this.request_open(open_target.clone(), cx),
                        ));
                }
                BgRemovePanelState::Error(message) => {
                    body = body.child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.status_warn))
                            .child(bgremove_error_display(message)),
                    );
                }
            }
        }
        body.into_any_element()
    }

    /// User-facing guidance when the optional OCR sidecar pack is missing. Instead of
    /// dumping a bare shell command into a tiny caption, explains that viewing is
    /// unaffected and offers a one-click copy of the source build command.
    fn ocr_install_hint_block(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let label = ocr_install_copy_label(self.plugin_hint_copied_at, Instant::now());
        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .p(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::i18n::tr(
                        "本地 OCR 插件未安装 · 识别完全离线，图片不上传",
                    )),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr(
                        "在源码根目录运行构建脚本即可安装，无需联网下载",
                    )),
            )
            .child(div().flex().justify_end().child(self.sidebar_action(
                id,
                label,
                true,
                cx,
                |this, _window, cx| this.copy_ocr_install_hint(cx),
            )))
            .into_any_element()
    }

    fn copy_ocr_install_hint(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(
            plugins::OCR_INSTALL_HINT.to_string(),
        ));
        self.plugin_hint_copied_at = Some(Instant::now());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            this.update(cx, |view, cx| {
                if let Some(at) = view.plugin_hint_copied_at
                    && at.elapsed() >= Duration::from_secs(3)
                {
                    view.plugin_hint_copied_at = None;
                    cx.notify();
                }
            })
            .ok();
        });
        task.detach();
    }

    fn packs_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap(px(theme::SPACE_2)).child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .child(self.sidebar_action(
                    "packs-refresh",
                    crate::i18n::tr("刷新"),
                    true,
                    cx,
                    |this, _window, cx| this.refresh_packs(cx),
                )),
        );
        if let Some(warning) = &self.packs.warning {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(warning.clone()),
            );
        }
        if self.packs.packs.is_empty() {
            body = body
                .child(
                    div()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_tertiary_accessible))
                        .child(crate::i18n::tr(
                            "未安装本地扩展插件 · 看图、浏览与编辑不依赖插件，均可正常使用",
                        )),
                )
                .child(self.ocr_install_hint_block("packs-copy-install-hint", cx));
        } else {
            let rows = self.packs.packs.iter().map(|pack| {
                let (status, status_color) = if pack.available {
                    (crate::i18n::tr("可用"), self.palette.status_ok)
                } else if pack.quarantined {
                    (crate::i18n::tr("已隔离"), self.palette.status_warn)
                } else {
                    (crate::i18n::tr("不可用"), self.palette.text_tertiary)
                };
                let mut row = div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_0_5))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_BODY))
                                    .text_color(rgb(self.palette.text_primary))
                                    .child(format!("{} {}", pack.name, pack.version)),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_CAPTION))
                                    .text_color(rgb(status_color))
                                    .child(status),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(pack.description.clone()),
                    );
                if let Some(reason) = &pack.reason {
                    row = row.child(
                        div()
                            .text_size(px(theme::TYPE_MICRO))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(reason.clone()),
                    );
                }
                row
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .children(rows),
            );
        }
        body.into_any_element()
    }

    fn toggle_edit_tool(&mut self, tool: EditTool, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.info.is_none() {
            self.edit_message = Some(crate::i18n::tr("先打开一张图片再编辑").to_string());
            cx.notify();
            return;
        }
        self.focus_handle.focus(window);
        if self.edit_tool == Some(tool) {
            self.cancel_edit_tool(cx);
            return;
        }
        self.edit_tool = Some(tool);
        self.edit_selection = None;
        self.edit_drag_start = None;
        self.state.set_pending_crop_overlay(None);
        self.edit_message = Some(match tool {
            EditTool::Crop => crate::i18n::tr("裁剪：在图片上拖拽框选保留区域").to_string(),
            EditTool::Mosaic => crate::fmt!(
                "马赛克（{}档）：拖拽打码，按 U 换粗细；文字密码建议用 B 黑条遮挡",
                self.state.mosaic_level().label()
            ),
            EditTool::Redact(RedactColor::Black) => crate::i18n::tr(
                "黑条遮挡（防 AI 猜测）：拖拽框住密码/号码/人脸，松手生效，可连续涂多块",
            )
            .to_string(),
            EditTool::Redact(RedactColor::White) => {
                crate::i18n::tr("白条遮挡：拖拽框住敏感区域，松手生效，可连续涂多块").to_string()
            }
        });
        cx.notify();
    }

    fn cancel_edit_tool(&mut self, cx: &mut Context<Self>) {
        self.edit_tool = None;
        self.edit_selection = None;
        self.edit_drag_start = None;
        self.state.set_pending_crop_overlay(None);
        // Ending a drag interaction also ends the human's shared view selection
        // (VIEW-05); an agent-selected rectangle is dismissed the same way.
        self.state.set_view_selection(None);
        self.edit_message = None;
        cx.notify();
    }

    /// Commits one geometric op to the non-destructive edit stack (UXH-05).
    /// Any validation failure leaves the current canvas and undo history untouched.
    fn commit_edit_op(
        &mut self,
        op: peekaboo_core::EditOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.state.push_edit_ops(vec![op]) {
            Ok(()) => {
                self.edit_message = None;
                self.paint_dirty(window, cx);
            }
            Err(err) => {
                self.edit_message = Some(err);
            }
        }
        cx.notify();
    }

    /// Starts the stdio control channel (VIEW-05): a reader thread pulls
    /// newline-delimited JSON requests from stdin and hands them to the UI
    /// thread through a smol channel. No daemon, no network listener; the
    /// channel lives and dies with this window.
    fn spawn_control_channel(&self, cx: &mut Context<Self>) {
        let (tx, rx) = smol::channel::unbounded::<String>();
        let reader = std::thread::Builder::new()
            .name("peekaboo-control-stdin".into())
            .spawn(move || {
                use std::io::BufRead;
                let stdin = std::io::stdin();
                for line in stdin.lock().lines() {
                    match line {
                        Ok(line) => {
                            if tx.send_blocking(line).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        if reader.is_err() {
            eprintln!("peekaboo-gui: could not start the stdio control reader");
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(line) = rx.recv().await else {
                    break;
                };
                let Ok(quit) = this.update(cx, |view, cx| view.handle_control_line(&line, cx))
                else {
                    break;
                };
                if quit {
                    let _ = cx.update(|app: &mut App| app.quit());
                    break;
                }
            }
        })
        .detach();
    }

    /// Handles one control-channel line (VIEW-05): applies the request to the
    /// shell state, writes exactly one JSON response line to stdout (flushed
    /// immediately so piped agents see it at once) and reports `shutdown`.
    fn handle_control_line(&mut self, line: &str, cx: &mut Context<Self>) -> bool {
        match crate::control::handle_line(&mut self.state, &self.control, line) {
            crate::control::ControlOutcome::Silent => false,
            crate::control::ControlOutcome::Reply(response) => {
                write_control_response(&response);
                cx.notify();
                false
            }
            crate::control::ControlOutcome::ReplyAndQuit(response) => {
                write_control_response(&response);
                true
            }
        }
    }

    /// Esc semantics: peel back one transient layer at a time (settings dialog, shortcut
    /// hint, active edit tool / pending crop, immersive fullscreen), otherwise return
    /// keyboard focus from a focused button to the canvas without quitting.
    fn dismiss_transient(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.release_notice.is_some() {
            self.close_release_notice(cx);
            return;
        }
        if self.palette_open {
            self.close_palette(cx);
            return;
        }
        if self.print_preview.is_some() {
            self.close_print_preview(window, cx);
            return;
        }
        if self.settings_open {
            self.close_settings(window, cx);
            return;
        }
        if self.context_menu.is_some() {
            self.close_context_menu(cx);
            self.focus_handle.focus(window);
            return;
        }
        if self.titlebar_overflow_open {
            self.titlebar_overflow_open = false;
            self.focus_handle.focus(window);
            cx.notify();
            return;
        }
        if self.shortcuts_hint_active() {
            self.shortcuts_hint_until = None;
            cx.notify();
            return;
        }
        if self.edit_tool.is_some() || self.state.pending_crop_overlay.is_some() {
            self.cancel_edit_tool(cx);
            return;
        }
        if self.state.compare_active() {
            self.clear_compare_state();
            self.paint_dirty(window, cx);
            cx.notify();
            return;
        }
        if self.magnifier_on || self.minimap_on {
            self.magnifier_on = false;
            self.minimap_on = false;
            cx.notify();
            return;
        }
        if self.state.immersive() {
            window.toggle_fullscreen();
            self.state.set_immersive(false);
            self.immersive_reveal = false;
            self.immersive_reveal_hold_until = None;
            self.immersive_toggle_at = Some(Instant::now());
            cx.notify();
            return;
        }
        if !self.focus_handle.is_focused(window) {
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    fn apply_pending_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
        let Some(rect) = self.edit_selection else {
            self.edit_message =
                Some(crate::i18n::tr("请先在画面上拖拽框选要保留的区域").to_string());
            cx.notify();
            return;
        };
        match self.state.add_crop(rect) {
            Ok(()) => {
                self.state.set_pending_crop_overlay(None);
                self.state.focus_crop_region(rect);
                self.edit_selection = None;
                self.edit_tool = None;
                self.edit_message = Some(crate::fmt!(
                    "已裁剪为 {}×{}（原图未改，可撤销）",
                    rect.width,
                    rect.height
                ));
            }
            Err(err) => self.edit_message = Some(err),
        }
        self.paint_dirty(window, cx);
        cx.notify();
    }

    // ---- Multi-image print layouts (PRINT-03) ----

    /// Opens the print layout preview for the images in the current list
    /// (folder / collection strip, or the single open image when no list exists).
    fn open_print_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let candidates: Vec<PathBuf> = match self.state.strip() {
            Some(strip) => (0..strip.len()).filter_map(|i| strip.path(i)).collect(),
            None => self
                .state
                .info
                .as_ref()
                .map(|info| vec![PathBuf::from(&info.path)])
                .unwrap_or_default(),
        };
        let paths = crate::print_layout::layout_candidate_paths(candidates);
        let paper = crate::print_pdf::Paper::from_env();
        let settings = self.prefs.print_layout_settings();
        let Some(preview) = crate::print_preview::PrintPreview::new(paths, settings, paper) else {
            self.edit_message = Some(crate::i18n::tr("未打开图片，无法生成打印预览").to_string());
            cx.notify();
            return;
        };
        self.settings_open = false;
        self.titlebar_overflow_open = false;
        self.print_preview = Some(preview);
        self.print_preview_thumbs.clear();
        self.print_preview_pending.clear();
        self.print_preview_failed.clear();
        self.focus_handle.focus(window);
        self.request_print_preview_thumbs(cx);
        cx.notify();
    }

    fn clear_print_preview(&mut self) {
        self.print_preview = None;
        self.print_preview_thumbs.clear();
        self.print_preview_pending.clear();
        self.print_preview_failed.clear();
    }

    fn close_print_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.print_preview.is_some() {
            self.clear_print_preview();
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    fn print_preview_next_page(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = self.print_preview.as_mut()
            && preview.next_page()
        {
            self.request_print_preview_thumbs(cx);
            cx.notify();
        }
    }

    fn print_preview_prev_page(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = self.print_preview.as_mut()
            && preview.prev_page()
        {
            self.request_print_preview_thumbs(cx);
            cx.notify();
        }
    }

    fn print_preview_set_preset(
        &mut self,
        preset: crate::print_layout::LayoutPreset,
        cx: &mut Context<Self>,
    ) {
        self.prefs.print_layout = Some(preset.token().to_string());
        self.save_print_layout_prefs(cx);
    }

    fn print_preview_set_margins(&mut self, margins: bool, cx: &mut Context<Self>) {
        self.prefs.print_layout_margins = Some(margins);
        self.save_print_layout_prefs(cx);
    }

    fn print_preview_set_captions(&mut self, captions: bool, cx: &mut Context<Self>) {
        self.prefs.print_layout_captions = Some(captions);
        self.save_print_layout_prefs(cx);
    }

    /// Decodes bounded thumbnails for the slots on the visible preview page only
    /// (at most one page of images, each through `codec_bridge::thumbnail_rgba`).
    fn request_print_preview_thumbs(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.print_preview.as_ref() else {
            return;
        };
        let slots = preview.current_page().slots.clone();
        let limits = DecodeLimits::for_profile(self.state.profile);
        for slot in slots {
            let index = slot.image_index;
            if self.print_preview_thumbs.contains_key(&index)
                || self.print_preview_pending.contains(&index)
                || self.print_preview_failed.contains(&index)
            {
                continue;
            }
            let Some(path) = preview.path(index).cloned() else {
                continue;
            };
            let target = crate::print_layout::slot_thumb_px(&slot.image);
            self.print_preview_pending.insert(index);
            let task = cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move { codec_bridge::thumbnail_rgba(&path, target, limits) })
                    .await;
                this.update(cx, |view, cx| {
                    view.print_preview_pending.remove(&index);
                    let buffer = decoded.ok().and_then(|decoded_image| {
                        let mut buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(
                            decoded_image.width,
                            decoded_image.height,
                            decoded_image.rgba,
                        )?;
                        // GPUI expects BGRA.
                        for pixel in buffer.as_chunks_mut::<4>().0 {
                            pixel.swap(0, 2);
                        }
                        Some(buffer)
                    });
                    match buffer {
                        Some(buffer) => {
                            view.print_preview_thumbs.insert(
                                index,
                                Arc::new(RenderImage::new(vec![Frame::new(buffer)])),
                            );
                        }
                        None => {
                            view.print_preview_failed.insert(index);
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
            task.detach();
        }
    }

    /// Renders the layout PDF on the background executor and then opens the
    /// platform print flow for it (PRINT-03). The preview closes immediately and
    /// the temporary PDF is removed once the print flow returns.
    fn commit_print_preview(&mut self, cx: &mut Context<Self>) {
        if self.print_render_in_flight {
            return;
        }
        let Some(preview) = self.print_preview.as_ref() else {
            return;
        };
        let paths = preview.paths().to_vec();
        let settings = preview.settings();
        let paper = preview.paper();
        let original = self
            .state
            .info
            .as_ref()
            .map(|info| PathBuf::from(&info.path))
            .or_else(|| paths.first().cloned())
            .unwrap_or_default();
        let limits = DecodeLimits::for_profile(self.state.profile);
        self.print_render_in_flight = true;
        self.edit_message = Some(crate::i18n::tr("正在生成打印布局…").to_string());
        self.clear_print_preview();
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let rendered = cx
                .background_executor()
                .spawn(async move {
                    crate::print_layout::render_layout_pdf_file(&paths, &settings, paper, limits)
                })
                .await;
            this.update(cx, |view, cx| {
                view.print_render_in_flight = false;
                match rendered {
                    Ok(file) => {
                        let outcome =
                            crate::platform_print::run_layout_print(&file.path, &original);
                        let mut notes: Vec<String> = Vec::new();
                        if file.failed > 0 {
                            notes.push(crate::fmt!("{} 张图片无法解码，已留灰块占位", file.failed));
                        }
                        if file.skipped > 0 {
                            notes.push(crate::fmt!(
                                "仅包含前 {} 张，共 {} 张",
                                file.included,
                                file.included + file.skipped
                            ));
                        }
                        let mut message = outcome.message;
                        if !notes.is_empty() {
                            let note = notes.join("；");
                            message = Some(match message {
                                Some(existing) => format!("{existing}（{note}）"),
                                None => note,
                            });
                        }
                        if let Some(message) = message {
                            view.edit_message = Some(message);
                        }
                        // Dropping the guard removes the temporary layout PDF.
                        drop(file);
                    }
                    Err(err) => {
                        view.edit_message = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }

    /// Opens the host print panel or print-to-PDF flow for the current image
    /// (PRINT-01 / PRINT-02). Native JPEG/PNG and codec proxy PNGs are printed
    /// directly by path; when edits are active a bounded temporary PNG is
    /// composed and removed on return. The source image is never modified.
    fn print_current(&mut self, fit: bool, cx: &mut Context<Self>) {
        if self.state.info.is_none() {
            self.edit_message = Some(crate::i18n::tr("未打开图片").to_string());
            cx.notify();
            return;
        }
        let source = match crate::print_source::prepare_print_source(&self.state, &self.cache) {
            Ok(source) => source,
            Err(err) => {
                self.edit_message = Some(err);
                cx.notify();
                return;
            }
        };
        let info = self.state.info.as_ref().expect("checked above");
        let title = file_name(&info.path);
        let request = crate::print_source::PrintRequest {
            path: &source.path,
            original_path: Path::new(&info.path),
            title: &title,
            width: info.width,
            height: info.height,
            fit,
        };
        let outcome = crate::platform_print::run_print(&request);
        if let Some(message) = outcome.message {
            self.edit_message = Some(message);
        }
        cx.notify();
    }

    fn export_edited(&mut self, cx: &mut Context<Self>) {
        if self.export_in_flight {
            return;
        }
        let job = self.state.export_edit_job();
        let (tiles_dir, grid, ops, source_path) = match job {
            Ok(job) => job,
            Err(err) => {
                self.edit_message = Some(err);
                cx.notify();
                return;
            }
        };
        self.export_in_flight = true;
        self.edit_message = Some(crate::i18n::tr("正在导出编辑副本…").to_string());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    edit_export::export_edited_copy(
                        &tiles_dir,
                        grid,
                        &ops,
                        &source_path,
                        edit_export::MAX_EXPORT_BYTES,
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.export_in_flight = false;
                view.edit_message = Some(match result {
                    Ok(exported) => {
                        view.refresh_strip_after_export();
                        crate::fmt!(
                            "已导出 {}（{}×{}），原图未改",
                            exported.path.display(),
                            exported.width,
                            exported.height
                        )
                    }
                    Err(err) => crate::fmt!("导出失败：{err}", err = err),
                });
                cx.notify();
            });
        });
        task.detach();
    }

    fn refresh_strip_after_export(&mut self) {
        if self.state.folder().is_some() {
            self.scan_cache.clear();
            self.state.invalidate_strip();
            self.strip_requested = None;
            self.strip_epoch = self.strip_epoch.wrapping_add(1);
        }
    }

    /// Copies the composed image (including active edits) to the OS clipboard as PNG
    /// (UXH-09). Only called from an explicit user action; no file is written.
    fn copy_image(&mut self, cx: &mut Context<Self>) {
        let (tiles_dir, grid, ops, _source_path) = match self.state.export_edit_job() {
            Ok(job) => job,
            Err(err) => {
                self.edit_message = Some(err);
                cx.notify();
                return;
            }
        };
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let edited = peekaboo_core::compose_from_tiles(
                        &tiles_dir,
                        grid,
                        &ops,
                        crate::clipboard::MAX_CLIPBOARD_IMAGE_BYTES,
                    )
                    .map_err(|err| crate::fmt!("无法合成编辑结果：{err}", err = err))?;
                    crate::clipboard::clipboard_image(&edited)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.edit_message = Some(match result {
                    Ok(image) => {
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                        crate::i18n::tr("已复制图片到剪贴板").to_string()
                    }
                    Err(err) => crate::fmt!("无法复制图片：{err}", err = err),
                });
                cx.notify();
            });
        });
        task.detach();
    }

    /// Copies the absolute path of `target` (or the opened image) to the clipboard.
    fn copy_path(&mut self, target: Option<&Path>, cx: &mut Context<Self>) {
        let path = target.map(Path::to_path_buf).or_else(|| {
            self.state
                .info
                .as_ref()
                .map(|info| PathBuf::from(&info.path))
        });
        let Some(path) = path else {
            self.edit_message = Some(crate::i18n::tr("未打开图片").to_string());
            cx.notify();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(
            path.to_string_lossy().into_owned(),
        ));
        self.edit_message = Some(crate::i18n::tr("已复制路径到剪贴板").to_string());
        cx.notify();
    }

    /// Samples the source pixel under the pointer (or the magnifier centre) and copies
    /// `#rrggbb` to the clipboard. No clipboard write happens when no pixel is available.
    fn copy_color(&mut self, cx: &mut Context<Self>) {
        let sampled = self.last_mouse_position.and_then(|pos| {
            let (fx, fy) = self.window_to_fb(pos, false)?;
            let (sx, sy) = self.state.source_pixel_at_fb(
                fx,
                fy,
                self.canvas_fb_w,
                self.canvas_fb_h,
                self.canvas_scale.max(0.01),
            )?;
            self.state
                .sample_pixels(sx, sy, 1, None)
                .and_then(|grid| grid.pixel_at(sx, sy))
        });
        let sampled = sampled.or_else(|| {
            let (cx, cy) = self.magnifier_center?;
            self.magnifier_grid.as_ref()?.pixel_at(cx, cy)
        });
        let Some([r, g, b, _]) = sampled else {
            self.edit_message = Some(crate::i18n::tr("请先移动鼠标到图片上以采样颜色").to_string());
            cx.notify();
            return;
        };
        let hex = crate::clipboard::color_hex(r, g, b);
        cx.write_to_clipboard(ClipboardItem::new_string(hex.clone()));
        self.edit_message = Some(hex);
        cx.notify();
    }

    /// Reveals `target` (or the opened image / folder) in the OS file manager.
    fn reveal_path(&mut self, target: Option<&Path>, cx: &mut Context<Self>) {
        let path = target.map(Path::to_path_buf).or_else(|| {
            self.state
                .info
                .as_ref()
                .map(|info| PathBuf::from(&info.path))
                .or_else(|| self.state.folder().map(Path::to_path_buf))
        });
        let Some(path) = path else {
            self.edit_message = Some(crate::i18n::tr("未打开图片").to_string());
            cx.notify();
            return;
        };
        let (program, args) = crate::clipboard::reveal_command(&path);
        self.edit_message = Some(
            match std::process::Command::new(program).args(args).spawn() {
                Ok(_) => crate::i18n::tr("在文件管理器中显示").to_string(),
                Err(err) => crate::fmt!("无法在文件管理器中显示：{err}", err = err),
            },
        );
        cx.notify();
    }

    /// Canvas-local logical zoom anchor from the last pointer position, falling back
    /// to the canvas centre. Shared by wheel, pinch and keyboard zoom (ZOOM-01).
    fn canvas_anchor(&self) -> (f32, f32) {
        let canvas_w = self.canvas_fb_w as f32 / self.canvas_scale.max(0.01);
        let canvas_h = self.canvas_fb_h as f32 / self.canvas_scale.max(0.01);
        match self.last_mouse_position {
            Some(pos) => (
                pos.x.to_f64() as f32 - self.canvas_origin_x,
                pos.y.to_f64() as f32 - self.canvas_origin_y,
            ),
            None => (canvas_w * 0.5, canvas_h * 0.5),
        }
    }

    /// Window point → framebuffer physical point. When `clamp_to_canvas` is false, returns
    /// `None` if the pointer is outside the canvas rectangle.
    fn window_to_fb(&self, position: Point<Pixels>, clamp_to_canvas: bool) -> Option<(f32, f32)> {
        let lx = position.x.to_f64() as f32 - self.canvas_origin_x;
        let ly = position.y.to_f64() as f32 - self.canvas_origin_y;
        let scale = self.canvas_scale.max(0.01);
        let w = self.canvas_fb_w as f32 / scale;
        let h = self.canvas_fb_h as f32 / scale;
        if !clamp_to_canvas && (lx < 0.0 || ly < 0.0 || lx > w || ly > h) {
            return None;
        }
        if self.canvas_fb_w == 0 || self.canvas_fb_h == 0 {
            return None;
        }
        Some((
            (lx * scale).clamp(0.0, self.canvas_fb_w as f32),
            (ly * scale).clamp(0.0, self.canvas_fb_h as f32),
        ))
    }

    /// Two framebuffer points → axis-aligned source-image pixel rect (clamped, non-empty).
    fn selection_from_fb_points(&self, a: (f32, f32), b: (f32, f32)) -> Option<EditRect> {
        let info = self.state.info.as_ref()?;
        let (x, y, width, height) = self.state.viewport.fb_drag_to_image_rect(
            a,
            b,
            self.canvas_fb_w,
            self.canvas_fb_h,
            self.canvas_scale.max(0.01),
            (info.width, info.height),
        )?;
        Some(EditRect {
            x,
            y,
            width,
            height,
        })
    }

    /// Active selection outline in canvas-local logical pixels `(x, y, w, h)`.
    /// The live edit-drag rectangle wins; otherwise the shared view selection
    /// (agent `set_selection`, VIEW-05) is outlined so the agent's selection is
    /// visible in the window.
    fn selection_logical_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let rect = self.edit_selection.or_else(|| {
            self.state.view_selection().map(|rect| EditRect {
                x: rect.x,
                y: rect.y,
                width: rect.w,
                height: rect.h,
            })
        })?;
        if rect.width == 0 || rect.height == 0 {
            return None;
        }
        let (min_x, min_y, max_x, max_y) = self.state.viewport.image_rect_to_fb_bounds(
            (rect.x, rect.y, rect.width, rect.height),
            self.canvas_fb_w,
            self.canvas_fb_h,
            self.canvas_scale.max(0.01),
        );
        let sf = self.canvas_scale.max(0.01);
        Some((
            min_x / sf,
            min_y / sf,
            (max_x - min_x) / sf,
            (max_y - min_y) / sf,
        ))
    }

    /// Clickable recent file/folder rows shared by the welcome state and settings (UX-04).
    fn recent_rows(&self, in_modal: bool, cx: &mut Context<Self>, limit: usize) -> Vec<AnyElement> {
        let now = SystemTime::now();
        let home = welcome::home_dir();
        self.prefs
            .recent
            .iter()
            .take(limit)
            .enumerate()
            .map(|(index, path)| {
                let path = path.clone();
                let opened_at = self.prefs.recent_opened_time(&path);
                let label = welcome::recent_row_label(&path, opened_at, now, home.as_deref());
                let thumb: AnyElement = match self.recent_thumbs.get(&path) {
                    Some(image) => img(image.clone())
                        .w(px(theme::RECENT_THUMBNAIL))
                        .h(px(theme::RECENT_THUMBNAIL))
                        .rounded_sm()
                        .into_any_element(),
                    None => div()
                        .w(px(theme::RECENT_THUMBNAIL))
                        .h(px(theme::RECENT_THUMBNAIL))
                        .flex_shrink_0()
                        .rounded_sm()
                        .bg(rgb(self.palette.bg_panel))
                        .border_1()
                        .border_color(rgb(self.palette.border_subtle))
                        .into_any_element(),
                };
                let remove_path = path.clone();
                let tab_stop = in_modal || !self.settings_open;
                let open_button = div()
                    .id(("recent-open", index))
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(theme::SPACE_2))
                    .h(px(theme::RECENT_ROW_HEIGHT))
                    .px(px(theme::SPACE_2))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_control))
                    .border_1()
                    .border_color(rgb(if label.missing {
                        self.palette.border_strong
                    } else {
                        self.palette.border_subtle
                    }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .active(|style| style.bg(rgb(self.palette.state_pressed)))
                    .child(thumb)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.0))
                            .flex_1()
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(theme::TYPE_CAPTION))
                                    .text_color(rgb(if label.missing {
                                        self.palette.text_secondary
                                    } else {
                                        self.palette.text_primary
                                    }))
                                    .child(label.name),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(theme::TYPE_MICRO))
                                    .text_color(rgb(self.palette.text_tertiary_accessible))
                                    .child(label.subtitle),
                            ),
                    );
                let open_button = focusable_action(
                    open_button,
                    tab_stop,
                    self.palette.accent,
                    cx,
                    move |this, window, cx| {
                        this.settings_open = false;
                        this.focus_handle.focus(window);
                        this.confirm_clear_recent = false;
                        this.handle_open_paths(vec![path.clone()], cx);
                    },
                );
                let remove_button = div()
                    .id(("recent-remove", index))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(theme::CONTROL_XS))
                    .h(px(theme::RECENT_ROW_HEIGHT))
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(self.palette.bg_app))
                    .cursor_pointer()
                    .text_size(px(theme::TYPE_BODY))
                    .text_color(rgb(self.palette.text_tertiary))
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .active(|style| style.bg(rgb(self.palette.state_pressed)))
                    .child("×");
                let remove_button = focusable_action(
                    remove_button,
                    tab_stop,
                    self.palette.accent,
                    cx,
                    move |this, _window, cx| {
                        this.remove_recent_entry(&remove_path, cx);
                    },
                );
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_1))
                    .w_full()
                    .child(open_button)
                    .child(remove_button)
                    .into_any_element()
            })
            .collect()
    }

    fn recent_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .children(self.recent_rows(false, cx, crate::prefs::MAX_RECENT));
        if self.prefs.recent.is_empty() {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr("还没有最近打开记录")),
            );
        } else {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(self.clear_recent_control(false, cx, "recent-clear")),
            );
        }
        if let Some(note) = &self.recent_note {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(note.clone()),
            );
        }
        body.into_any_element()
    }

    /// One row of the explicit non-destructive edit workbench (UXH-05).
    fn edit_op_row(
        &self,
        index: usize,
        entry: crate::state::EditEntry,
        len: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = crate::fmt!("第 {index} 步", index = index + 1);
        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_1))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(if entry.enabled {
                        self.palette.text_primary
                    } else {
                        self.palette.text_tertiary_accessible
                    }))
                    .child(format!("{label} · {}", edit_entry_label(entry.op))),
            )
            .child(self.sidebar_action(
                ("edit-op-up", index),
                crate::i18n::tr("上移"),
                index > 0,
                cx,
                move |this, window, cx| {
                    if this.state.move_edit_entry(index, -1) {
                        this.paint_dirty(window, cx);
                        cx.notify();
                    }
                },
            ))
            .child(self.sidebar_action(
                ("edit-op-down", index),
                crate::i18n::tr("下移"),
                index + 1 < len,
                cx,
                move |this, window, cx| {
                    if this.state.move_edit_entry(index, 1) {
                        this.paint_dirty(window, cx);
                        cx.notify();
                    }
                },
            ))
            .child(self.sidebar_action(
                ("edit-op-toggle", index),
                if entry.enabled {
                    crate::i18n::tr("隐藏")
                } else {
                    crate::i18n::tr("显示")
                },
                true,
                cx,
                move |this, window, cx| {
                    if this.state.toggle_edit_entry(index) {
                        this.paint_dirty(window, cx);
                        cx.notify();
                    }
                },
            ))
            .child(self.sidebar_action(
                ("edit-op-remove", index),
                crate::i18n::tr("删除"),
                true,
                cx,
                move |this, window, cx| {
                    if this.state.remove_edit_entry(index) {
                        this.paint_dirty(window, cx);
                        cx.notify();
                    }
                },
            ));
        row.into_any_element()
    }

    fn edit_section_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_image = self.state.info.is_some();
        let crop_active = self.edit_tool == Some(EditTool::Crop);
        let has_selection = self.edit_selection.is_some() && crop_active;
        let black_active = self.edit_tool == Some(EditTool::Redact(RedactColor::Black));
        let white_active = self.edit_tool == Some(EditTool::Redact(RedactColor::White));
        let adjust = self.state.edit_adjust();
        let row1 = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-crop",
                if crop_active {
                    crate::i18n::tr("退出裁剪")
                } else {
                    crate::i18n::tr("裁剪 C")
                },
                has_image,
                cx,
                |this, window, cx| this.dispatch(Command::EditCrop, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-mosaic",
                if self.edit_tool == Some(EditTool::Mosaic) {
                    crate::i18n::tr("退出打码")
                } else {
                    crate::i18n::tr("马赛克 M")
                },
                has_image,
                cx,
                |this, window, cx| this.dispatch(Command::EditMosaic, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-export",
                if self.export_in_flight {
                    crate::i18n::tr("导出中…")
                } else {
                    crate::i18n::tr("导出副本")
                },
                has_image && !self.export_in_flight,
                cx,
                |this, _window, cx| this.export_edited(cx),
            ));
        let row_redact = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-redact-black",
                if black_active {
                    crate::i18n::tr("黑条遮挡中…")
                } else {
                    crate::i18n::tr("黑条 B")
                },
                has_image,
                cx,
                |this, window, cx| this.dispatch(Command::EditRedact, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-redact-white",
                if white_active {
                    crate::i18n::tr("白条遮挡中…")
                } else {
                    crate::i18n::tr("白条 ⇧B")
                },
                has_image,
                cx,
                |this, window, cx| this.dispatch(Command::EditRedactWhite, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-mosaic-level",
                crate::fmt!("粗细:{}", self.state.mosaic_level().label()),
                true,
                cx,
                |this, window, cx| this.dispatch(Command::CycleMosaicLevel, window, cx),
            ));
        let row2 = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-bright-down",
                crate::i18n::tr("亮度 −"),
                has_image && adjust.brightness > -100,
                cx,
                |this, window, cx| this.dispatch(Command::BrightnessDown, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-bright-up",
                crate::i18n::tr("亮度 +"),
                has_image && adjust.brightness < 100,
                cx,
                |this, window, cx| this.dispatch(Command::BrightnessUp, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-grayscale",
                if adjust.grayscale {
                    crate::i18n::tr("彩色 T")
                } else {
                    crate::i18n::tr("灰度 T")
                },
                has_image,
                cx,
                |this, window, cx| this.dispatch(Command::ToggleGrayscale, window, cx),
            ));
        let row_contrast = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-contrast-down",
                crate::i18n::tr("对比 −"),
                has_image && adjust.contrast > -100,
                cx,
                |this, window, cx| this.dispatch(Command::ContrastDown, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-contrast-up",
                crate::i18n::tr("对比 +"),
                has_image && adjust.contrast < 100,
                cx,
                |this, window, cx| this.dispatch(Command::ContrastUp, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-clear",
                crate::i18n::tr("清除 X"),
                self.state.edits_active(),
                cx,
                |this, window, cx| this.dispatch(Command::ClearEdits, window, cx),
            ));
        let mut row3 = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-undo",
                crate::fmt!("撤销 {}Z", primary_mod_label()),
                self.state.can_undo_edit(),
                cx,
                |this, window, cx| this.dispatch(Command::UndoEdit, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-redo",
                crate::fmt!("重做 {}Z", shift_primary_mod_label()),
                self.state.can_redo_edit(),
                cx,
                |this, window, cx| this.dispatch(Command::RedoEdit, window, cx),
            ));
        if has_selection {
            row3 = row3.child(self.sidebar_action(
                "edit-apply-crop",
                crate::i18n::tr("应用裁剪"),
                true,
                cx,
                |this, window, cx| this.apply_pending_crop(window, cx),
            ));
        }
        if self.edit_tool.is_some() {
            row3 = row3.child(self.sidebar_action(
                "edit-cancel-tool",
                crate::i18n::tr("取消 Esc"),
                true,
                cx,
                |this, _window, cx| this.cancel_edit_tool(cx),
            ));
        }
        let row_view = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-rotate",
                crate::i18n::tr("旋转 R"),
                has_image,
                cx,
                |this, window, cx| this.dispatch(Command::RotateCw, window, cx),
            ))
            .child(self.sidebar_action(
                "edit-shortcut-hint",
                crate::i18n::tr("快捷键 ?"),
                true,
                cx,
                |this, _window, cx| this.toggle_palette(cx),
            ));
        let mode_row = div()
            .flex()
            .flex_row()
            .gap(px(theme::SPACE_2))
            .child(self.sidebar_action(
                "edit-mode-toggle",
                if self.edit_mode {
                    crate::i18n::tr("退出编辑模式")
                } else {
                    crate::i18n::tr("进入编辑模式")
                },
                true,
                cx,
                |this, window, cx| this.dispatch(Command::ToggleEditMode, window, cx),
            ));
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(mode_row)
            .child(row1)
            .child(row_redact)
            .child(row2)
            .child(row_contrast)
            .child(row3)
            .child(row_view);
        if self.edit_mode {
            let geometry_row = div()
                .flex()
                .flex_row()
                .gap(px(theme::SPACE_2))
                .child(self.sidebar_action(
                    "edit-geometry-rotate-cw",
                    crate::i18n::tr("旋转 90°"),
                    has_image,
                    cx,
                    |this, window, cx| this.dispatch(Command::EditRotateCw, window, cx),
                ))
                .child(self.sidebar_action(
                    "edit-geometry-rotate-ccw",
                    crate::i18n::tr("逆时针 90°"),
                    has_image,
                    cx,
                    |this, window, cx| this.dispatch(Command::EditRotateCcw, window, cx),
                ))
                .child(self.sidebar_action(
                    "edit-geometry-flip-h",
                    crate::i18n::tr("水平镜像"),
                    has_image,
                    cx,
                    |this, window, cx| this.dispatch(Command::EditFlipH, window, cx),
                ))
                .child(self.sidebar_action(
                    "edit-geometry-flip-v",
                    crate::i18n::tr("垂直镜像"),
                    has_image,
                    cx,
                    |this, window, cx| this.dispatch(Command::EditFlipV, window, cx),
                ));
            let entries = self.state.edit_entries();
            let len = entries.len();
            let mut workbench = div().flex().flex_col().gap(px(theme::SPACE_1)).child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(self.palette.text_primary))
                    .child(crate::i18n::tr("编辑栈")),
            );
            if len == 0 {
                workbench = workbench.child(
                    div()
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_tertiary_accessible))
                        .child(crate::i18n::tr("无编辑操作")),
                );
            } else {
                for (index, entry) in entries.iter().enumerate() {
                    workbench = workbench.child(self.edit_op_row(index, *entry, len, cx));
                }
            }
            body = body.child(geometry_row).child(workbench).child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(crate::i18n::tr(
                        "编辑栈按从上到下顺序应用：可重排、隐藏或删除任一项，撤销/重做覆盖整个栈",
                    )),
            );
        }
        if has_image {
            let crop_info = self
                .state
                .last_crop()
                .map(|rect| crate::fmt!(" · 裁剪后 {}×{}", rect.width, rect.height))
                .unwrap_or_default();
            let retained = if self.state.edits_active() {
                crate::i18n::tr(" · 未导出，切图自动保留")
            } else {
                ""
            };
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::fmt!(
                        "亮度 {:+} · 对比度 {:+} · 已编辑 {} 项{}{}",
                        adjust.brightness,
                        adjust.contrast,
                        self.state.edit_op_count(),
                        crop_info,
                        retained
                    )),
            );
        }
        if let Some(message) = &self.edit_message {
            body = body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_primary))
                    .child(message.clone()),
            );
        }
        body.child(
            div()
                .text_size(px(theme::TYPE_MICRO))
                .text_color(rgb(self.palette.text_tertiary_accessible))
                .child(crate::i18n::tr(
                    "黑/白条遮挡不泄露块均值，防模型/OCR 猜测；文字、密码、二维码优先用黑条",
                )),
        )
        .child(
            div()
                .text_size(px(theme::TYPE_MICRO))
                .text_color(rgb(self.palette.text_tertiary_accessible))
                .child(crate::i18n::tr(
                    "非破坏性编辑 · 导出为新文件（…-edited.png/jpg），不覆盖原图",
                )),
        )
        .into_any_element()
    }

    /// High-contrast floating edit toolbar on the canvas so light editing is reachable
    /// without first opening the sidebar.
    /// Non-blocking error strip at the top-centre of the canvas (M1-24).
    /// Shows tile decode failures (with a one-click retry) and histogram failures.
    fn error_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let render_msg = self.state.render_error_summary();
        let hist_msg = self.state.histogram_error().map(str::to_string);
        if render_msg.is_none() && hist_msg.is_none() {
            return None;
        }
        let mut column = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::SPACE_1));
        if let Some(message) = render_msg {
            column = column.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .px(px(theme::SPACE_3))
                    .py(px(theme::SPACE_1_5))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_panel))
                    .border_1()
                    .border_color(rgb(self.palette.hist_red))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_primary))
                    .child(message)
                    .child(self.sidebar_action(
                        "retry-render-errors",
                        crate::i18n::tr("重试"),
                        true,
                        cx,
                        |this, _window, cx| {
                            this.state.retry_render();
                            cx.notify();
                        },
                    )),
            );
        }
        if let Some(message) = hist_msg {
            column = column.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .px(px(theme::SPACE_3))
                    .py(px(theme::SPACE_1_5))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_panel))
                    .border_1()
                    .border_color(rgb(self.palette.hist_red))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_primary))
                    .child(crate::fmt!("直方图生成失败：{message}", message = message))
                    .child(self.sidebar_action(
                        "retry-histogram",
                        crate::i18n::tr("重试"),
                        true,
                        cx,
                        |this, _window, cx| {
                            this.state.clear_histogram_error();
                            this.histogram_requested = None;
                            this.histogram_epoch = this.histogram_epoch.wrapping_add(1);
                            cx.notify();
                        },
                    )),
            );
        }
        Some(
            div()
                .absolute()
                .top(px(theme::CANVAS_OVERLAY_INSET))
                .left(px(0.0))
                .right(px(0.0))
                .flex()
                .justify_center()
                .child(column)
                .into_any_element(),
        )
    }

    /// Product-grade welcome / empty state (UX-04): bounded panel, primary and
    /// secondary CTAs, visible drop target, 36 px visual recents and concrete
    /// recovery guidance. Never shows CLI flags or `0 / 0` strip counters.
    fn welcome_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let guidance = self.state.open_error().map(welcome::open_error_guidance);
        let title = guidance
            .as_ref()
            .map(|g| g.title)
            .unwrap_or(crate::i18n::tr("秒看"));
        let descriptions: Vec<String> = match &guidance {
            Some(g) => vec![g.reason.clone(), g.action.to_string()],
            None => vec![crate::i18n::tr("清晰、轻量地查看图片").to_string()],
        };
        let has_recents = !self.prefs.recent.is_empty();
        let mut panel = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::SPACE_2))
            .max_w(px(theme::DROP_ZONE_SIZE_W))
            .w_full()
            .p(px(theme::SPACE_4))
            .rounded_lg()
            .bg(if self.drop_active {
                rgb(self.palette.state_hover)
            } else {
                rgb(self.palette.bg_panel)
            })
            .border_1()
            .border_color(if self.drop_active {
                rgb(self.palette.accent)
            } else {
                rgb(self.palette.border_subtle)
            })
            .child(
                div()
                    .text_size(px(theme::TYPE_TITLE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(self.palette.text_primary))
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(theme::WELCOME_CONTENT_WIDTH))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(theme::SPACE_1))
                    .children(descriptions.into_iter().map(|line| {
                        div()
                            .text_size(px(theme::TYPE_BODY))
                            .text_color(rgb(self.palette.text_tertiary_accessible))
                            .child(line)
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .mt(px(theme::SPACE_2))
                    .child(self.welcome_primary_button(
                        "empty-open-files",
                        crate::i18n::tr("打开图片…"),
                        false,
                        cx,
                    ))
                    .child(self.open_button(
                        "empty-open-folder",
                        crate::i18n::tr("打开文件夹…"),
                        true,
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(if self.drop_active {
                        rgb(self.palette.text_primary)
                    } else {
                        rgb(self.palette.text_tertiary_accessible)
                    })
                    .child(if self.drop_active {
                        crate::i18n::tr("松开即可打开图片或文件夹")
                    } else {
                        welcome::welcome_hint(has_recents)
                    }),
            );
        if has_recents {
            panel = panel
                .child(
                    div()
                        .mt(px(theme::SPACE_3))
                        .w(px(theme::WELCOME_CONTENT_WIDTH))
                        .max_w(px(theme::DROP_ZONE_SIZE_W))
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_secondary))
                        .child(crate::i18n::tr("最近打开")),
                )
                .child(
                    div()
                        .w(px(theme::WELCOME_CONTENT_WIDTH))
                        .max_w(px(theme::DROP_ZONE_SIZE_W))
                        .flex()
                        .flex_col()
                        .gap(px(theme::SPACE_1))
                        .children(self.recent_rows(false, cx, 5)),
                )
                .child(self.clear_recent_control(false, cx, "recent-clear-welcome"));
            if let Some(note) = &self.recent_note {
                panel = panel.child(
                    div()
                        .text_size(px(theme::TYPE_MICRO))
                        .text_color(rgb(self.palette.text_secondary))
                        .child(note.clone()),
                );
            }
        }
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(panel)
            .into_any_element()
    }

    fn canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay_plan = OverlayInputs {
            immersive: self.state.immersive(),
            immersive_reveal: self.immersive_reveal,
            workspace: self.prefs.workspace(),
            has_image: self.state.info.is_some(),
            preview_only: self.state.is_preview_only(),
            has_error: self.state.render_error_summary().is_some()
                || self.state.histogram_error().is_some(),
            edit_tool_active: self.edit_tool.is_some(),
            shortcut_hint_active: self.shortcuts_hint_active(),
        }
        .plan();
        let inspect_visible = overlay_plan.chrome_visible;
        let minimap_visible = inspect_visible
            && self.minimap_on
            && self.state.info.is_some()
            && self.minimap_image.is_some();
        let content: AnyElement = match &self.image {
            Some(image) => div()
                .size_full()
                .child(img(image.clone()).size_full().object_fit(ObjectFit::Fill))
                .into_any_element(),
            None => self.welcome_panel(cx),
        };

        let mut canvas = div()
            .relative()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .bg(rgb(self.palette.bg_canvas))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_canvas_mouse_down))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let path = this
                        .state
                        .info
                        .as_ref()
                        .map(|info| PathBuf::from(&info.path));
                    this.open_context_menu(ContextMenuTarget::Canvas, event.position, path, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(Self::on_canvas_scroll_wheel))
            .child(self.canvas_bounds_probe(cx))
            .child(content);

        if overlay_plan.preview_badge {
            canvas = canvas.child(
                div()
                    .absolute()
                    .top(px(theme::CANVAS_OVERLAY_INSET))
                    .right(px(theme::CANVAS_OVERLAY_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(theme::CONTROL_MD))
                    .px(px(theme::SPACE_3))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_panel))
                    .border_1()
                    .border_color(rgb(self.palette.border_subtle))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::i18n::tr("预览 · 正在准备高清瓦片…")),
            );
        }

        if overlay_plan.zoom_pill && self.animation.is_animated() {
            canvas = canvas.child(
                div()
                    .id("canvas-animation-pill")
                    .absolute()
                    .bottom(px(theme::CANVAS_OVERLAY_INSET
                        + theme::CONTROL_LG
                        + theme::SPACE_2))
                    .right(px(theme::CANVAS_OVERLAY_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_1))
                    .p(px(theme::SPACE_1))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_control_active))
                    .border_1()
                    .border_color(rgb(self.palette.border_strong))
                    .child(self.animation_button(
                        "anim-prev",
                        "◀",
                        |this, cx| this.step_animation(-1, cx),
                        cx,
                    ))
                    .child(self.animation_button(
                        "anim-toggle",
                        if self.animation.playing() {
                            "⏸"
                        } else {
                            "▶"
                        },
                        |this, cx| this.toggle_animation(cx),
                        cx,
                    ))
                    .child(self.animation_button(
                        "anim-next",
                        "▶",
                        |this, cx| this.step_animation(1, cx),
                        cx,
                    ))
                    .child(
                        div()
                            .min_w(px(theme::ZOOM_VALUE_WIDTH))
                            .text_center()
                            .text_size(px(theme::TYPE_CAPTION))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(self.palette.text_primary))
                            .child(format!(
                                "{} / {}",
                                self.animation.frame_number(),
                                self.animation.total()
                            )),
                    ),
            );
        }

        if overlay_plan.zoom_pill {
            canvas = canvas.child(
                div()
                    .id("canvas-zoom-pill")
                    .absolute()
                    .bottom(px(theme::CANVAS_OVERLAY_INSET))
                    .right(px(theme::CANVAS_OVERLAY_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_1))
                    .p(px(theme::SPACE_1))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_control_active))
                    .border_1()
                    .border_color(rgb(self.palette.border_strong))
                    .child(
                        div()
                            .pl(px(theme::SPACE_1))
                            .pr(px(theme::SPACE_1))
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::i18n::tr("缩放")),
                    )
                    .child(self.toolbar_button("zoom-out", "−", Command::ZoomOut, cx))
                    .child(
                        div()
                            .min_w(px(theme::ZOOM_VALUE_WIDTH))
                            .text_center()
                            .text_size(px(theme::TYPE_CAPTION))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(self.palette.text_primary))
                            .child(format!("{}%", self.state.zoom_percent())),
                    )
                    .child(self.toolbar_button("zoom-in", "+", Command::ZoomIn, cx))
                    .child(self.toolbar_button("zoom-actual", "1:1", Command::ActualSize, cx))
                    .child(self.toolbar_button(
                        "zoom-fit",
                        crate::i18n::tr("适应"),
                        Command::Fit,
                        cx,
                    )),
            );
        }

        // BRW-04: slideshow status / pause feedback, visible even in immersive fullscreen.
        if self.slideshow.is_active() {
            let text =
                self.slideshow
                    .message
                    .clone()
                    .unwrap_or_else(|| match self.slideshow.playback() {
                        crate::slideshow::PlaybackState::Playing => crate::fmt!(
                            "幻灯片 · {} 秒/张 · 空格暂停 · ←/→ 切换 · Esc 退出",
                            self.slideshow.options.interval_secs
                        ),
                        _ => match self.slideshow.pause_reason() {
                            Some(crate::slideshow::PauseReason::Blur) => {
                                crate::i18n::tr("幻灯片已暂停（窗口失焦） · 空格继续 · Esc 退出")
                                    .to_string()
                            }
                            Some(crate::slideshow::PauseReason::DecodeError) => {
                                crate::i18n::tr("幻灯片已暂停（解码失败） · 空格继续 · Esc 退出")
                                    .to_string()
                            }
                            _ => crate::i18n::tr("幻灯片已暂停 · 空格继续 · Esc 退出").to_string(),
                        },
                    });
            canvas = canvas.child(
                div()
                    .id("canvas-slideshow-pill")
                    .absolute()
                    .top(px(theme::CANVAS_OVERLAY_INSET))
                    .right(px(theme::CANVAS_OVERLAY_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .p(px(theme::SPACE_2))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_control_active))
                    .border_1()
                    .border_color(rgb(self.palette.border_strong))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_primary))
                            .child(text),
                    ),
            );
        }

        // VIEW-02: magnifier panel — source pixels at 10 logical px per pixel with a
        // 1 px grid and centre outline, plus the hovered coordinate and RGBA readout.
        if inspect_visible
            && self.magnifier_on
            && let (Some(grid), Some((_, image))) = (&self.magnifier_grid, &self.magnifier_image)
        {
            let cell = MAGNIFIER_CELL_LOGICAL as f32;
            let w = grid.width as f32 * cell;
            let h = grid.height as f32 * cell;
            let (cx, cy) = self.magnifier_center.unwrap_or((grid.x, grid.y));
            let mut panel = div()
                .id("canvas-magnifier")
                .absolute()
                .top(px(theme::CANVAS_OVERLAY_INSET))
                .left(px(theme::CANVAS_OVERLAY_INSET))
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_1))
                .p(px(theme::SPACE_2))
                .rounded_md()
                .bg(rgb(self.palette.bg_panel))
                .border_1()
                .border_color(rgb(self.palette.border_subtle))
                .child(
                    img(image.clone())
                        .w(px(w))
                        .h(px(h))
                        .object_fit(ObjectFit::Fill),
                );
            if let Some([r, g, b, a]) = grid.pixel_at(cx, cy) {
                panel = panel.child(
                    div()
                        .font_family(theme::FONT_MONO)
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_secondary))
                        .child(format!("({cx}, {cy}) · #{r:02x}{g:02x}{b:02x}")),
                );
                panel = panel.child(
                    div()
                        .font_family(theme::FONT_MONO)
                        .text_size(px(theme::TYPE_CAPTION))
                        .text_color(rgb(self.palette.text_tertiary_accessible))
                        .child(format!("RGBA {r}, {g}, {b}, {a}")),
                );
            }
            canvas = canvas.child(panel);
        }

        // VIEW-02: minimap panel — bounded overview raster with the viewport rectangle;
        // clicking jumps the viewport to that source-image point.
        if minimap_visible
            && let (Some(info), Some((_, _, image))) = (&self.state.info, &self.minimap_image)
        {
            let layout = minimap_layout(info.width, info.height, MINIMAP_BOX_W, MINIMAP_BOX_H);
            let (vx, vy, vw, vh) = layout.viewport_rect(
                &self.state.viewport,
                self.canvas_fb_w,
                self.canvas_fb_h,
                self.canvas_scale.max(0.01),
            );
            canvas = canvas.child(
                div()
                    .id("canvas-minimap")
                    .absolute()
                    .bottom(px(theme::CANVAS_OVERLAY_INSET))
                    .left(px(theme::CANVAS_OVERLAY_INSET))
                    .w(px(MINIMAP_BOX_W))
                    .h(px(MINIMAP_BOX_H))
                    .rounded_md()
                    .bg(rgb(self.palette.bg_panel))
                    .border_1()
                    .border_color(rgb(self.palette.border_subtle))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_minimap_mouse_down))
                    .child(
                        div()
                            .absolute()
                            .left(px(layout.image_x))
                            .top(px(layout.image_y))
                            .w(px(layout.image_w))
                            .h(px(layout.image_h))
                            .child(img(image.clone()).size_full().object_fit(ObjectFit::Fill)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(vx))
                            .top(px(vy))
                            .w(px(vw))
                            .h(px(vh))
                            .border_1()
                            .border_color(rgb(self.palette.accent)),
                    ),
            );
        }

        // VIEW-03: A/B comparison badge, split slider handle and keyboard hint.
        if inspect_visible && (self.state.compare_active() || self.compare_error.is_some()) {
            let config = self.state.compare_config();
            let label = if let Some(err) = &self.compare_error {
                crate::fmt!("A/B 对比：{err}", err = err)
            } else if self.compare_pending.is_some() || !self.state.compare_ready() {
                crate::i18n::tr("A/B 对比 · 正在载入 B…").to_string()
            } else {
                let mut text = crate::fmt!("A/B 对比 · 左 A 右 B · {}", config.mode.label());
                if let Some(b_info) = self.state.compare_info() {
                    let a_dims = self
                        .state
                        .info
                        .as_ref()
                        .map(|info| (info.width, info.height));
                    if a_dims != Some((b_info.width, b_info.height)) {
                        text.push_str(&crate::fmt!(
                            " · 尺寸 {}×{} / {}×{}",
                            a_dims.map_or(0, |d| d.0),
                            a_dims.map_or(0, |d| d.1),
                            b_info.width,
                            b_info.height
                        ));
                    }
                }
                if config.mode == CompareMode::Split {
                    text.push_str(&format!(" {}%", (config.split * 100.0).round() as i32));
                }
                if config.diff {
                    if let Some(summary) = &self.compare_diff_summary {
                        text.push_str(&format!(" · {}", summary.label()));
                    } else if let Some(err) = &self.compare_diff_error {
                        text.push_str(&crate::fmt!(" · 差异统计失败：{err}", err = err));
                    } else {
                        text.push_str(crate::i18n::tr(" · 正在统计差异…"));
                    }
                } else {
                    text.push_str(crate::i18n::tr(" · D 差异高亮"));
                }
                text
            };
            canvas = canvas.child(
                div()
                    .absolute()
                    .top(px(theme::CANVAS_OVERLAY_INSET))
                    .left(px(0.0))
                    .right(px(0.0))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::SPACE_2))
                            .h(px(theme::CONTROL_MD))
                            .px(px(theme::SPACE_3))
                            .rounded_md()
                            .bg(rgb(self.palette.bg_panel))
                            .border_1()
                            .border_color(rgb(self.palette.border_strong))
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(label)
                            .child(
                                div()
                                    .text_color(rgb(self.palette.text_tertiary_accessible))
                                    .child(crate::i18n::tr("⇧D 布局 · ⇧←/→ 分割线 · A 退出")),
                            ),
                    ),
            );
            if self.state.compare_active()
                && config.mode == CompareMode::Split
                && self.compare_error.is_none()
            {
                let scale = self.canvas_scale.max(0.01);
                let logical_h = self.canvas_fb_h as f32 / scale;
                let x = split_x(self.canvas_fb_w, config.split) as f32 / scale;
                canvas = canvas
                    .child(
                        div()
                            .absolute()
                            .left(px(x - theme::COMPARE_SPLIT_LINE_WIDTH * 0.5))
                            .top(px(0.0))
                            .w(px(theme::COMPARE_SPLIT_LINE_WIDTH))
                            .h(px(logical_h))
                            .bg(rgb(self.palette.accent)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(x - theme::COMPARE_SPLIT_HANDLE_W * 0.5))
                            .top(px(
                                ((logical_h - theme::COMPARE_SPLIT_HANDLE_H) * 0.5).max(0.0)
                            ))
                            .w(px(theme::COMPARE_SPLIT_HANDLE_W))
                            .h(px(theme::COMPARE_SPLIT_HANDLE_H))
                            .rounded_full()
                            .bg(rgb(self.palette.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.bg_canvas))
                            .child("↔"),
                    );
            }
        }

        // VIEW-02: channel badge so an isolated channel is never mistaken for a broken image.
        if inspect_visible && self.state.channel().is_isolated() {
            canvas = canvas.child(
                div()
                    .absolute()
                    .bottom(px(theme::CANVAS_OVERLAY_INSET))
                    .left(px(0.0))
                    .right(px(0.0))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .h(px(theme::CONTROL_MD))
                            .px(px(theme::SPACE_3))
                            .rounded_md()
                            .bg(rgb(self.palette.bg_panel))
                            .border_1()
                            .border_color(rgb(self.palette.border_strong))
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_secondary))
                            .child(crate::fmt!(
                                "通道 · {}（V 切换）",
                                self.state.channel().label()
                            )),
                    ),
            );
        }

        if matches!(self.edit_tool, Some(EditTool::Mosaic | EditTool::Redact(_)))
            && let Some((x, y, w, h)) = self.selection_logical_bounds()
        {
            canvas = canvas.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .border_2()
                    .border_color(rgb(self.palette.accent)),
            );
        }

        if overlay_plan.shortcut_hint {
            let undo_hint = crate::fmt!("{}Z 撤销", primary_mod_label());
            let hint = match self.edit_tool {
                Some(EditTool::Crop) => crate::fmt!(
                    "裁剪：在图片上拖拽框选 · Enter / 点「应用裁剪」确认 · Esc 取消 · {undo_hint}", undo_hint = undo_hint),
                Some(EditTool::Mosaic) => crate::fmt!(
                    "马赛克（{}档 · U 换粗细）：拖拽区域松手打码 · 文字/密码请改用 B 黑条遮挡 · Esc 退出",
                    self.state.mosaic_level().label()
                ),
                Some(EditTool::Redact(RedactColor::Black)) => crate::fmt!(
                    "黑条遮挡：拖拽盖住敏感区域松手即生效（可连续涂多块）· Esc 退出 · {undo_hint}", undo_hint = undo_hint),
                Some(EditTool::Redact(RedactColor::White)) => crate::fmt!(
                    "白条遮挡：拖拽盖住敏感区域松手即生效（可连续涂多块）· Esc 退出 · {undo_hint}", undo_hint = undo_hint),
                None => crate::i18n::tr("空格适应 · 1 原尺寸 · R 旋转 · C 裁剪 · M 马赛克 · B 黑条 · L 放大镜 · O 小地图 · V 通道 · A 对比 · Tab 详情 · Esc 隐藏提示")
                    .to_string(),
            };
            let hint_left = if minimap_visible {
                theme::CANVAS_OVERLAY_INSET + MINIMAP_BOX_W + theme::SPACE_3
            } else {
                theme::CANVAS_OVERLAY_INSET
            };
            canvas = canvas.child(
                div()
                    .absolute()
                    .bottom(px(theme::CANVAS_OVERLAY_INSET))
                    .left(px(hint_left))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary_accessible))
                    .child(hint),
            );
        }
        if overlay_plan.error_strip {
            canvas = canvas.children(self.error_strip(cx));
        }
        canvas
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let info_body: AnyElement = match &self.state.info {
            Some(info) => {
                // Render from the canonical Image Info Schema v1 object shared with CLI,
                // MCP and index L1 (INF-09); fall back to the in-memory header summary for
                // synthetic or proxy paths that cannot be re-inspected.
                let v1 = sidebar_info_v1(info);
                let (width, height) = v1
                    .as_ref()
                    .map(|v| (v.width(), v.height()))
                    .unwrap_or((info.width, info.height));
                let format = v1
                    .as_ref()
                    .map(|v| v.format.clone())
                    .unwrap_or_else(|| info.format.clone());
                let bytes = v1
                    .as_ref()
                    .map(|v| v.fingerprint.size)
                    .unwrap_or(info.bytes);
                let color = v1
                    .as_ref()
                    .map(ImageInfoV1::color_type)
                    .unwrap_or_else(|| info.color_type.clone());
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .child(self.info_row(crate::i18n::tr("尺寸"), format!("{width} × {height}")))
                    .child(self.info_row(crate::i18n::tr("格式"), format))
                    .child(self.info_row(crate::i18n::tr("大小"), format_bytes(bytes)))
                    .child(self.info_row(crate::i18n::tr("色彩"), color));
                if let Some(v1) = &v1 {
                    if let Some(bits) = v1.color.bits_per_channel {
                        body = body.child(
                            self.info_row(crate::i18n::tr("位深"), format!("{bits} bit/ch")),
                        );
                    }
                    if v1.color.icc_present == Some(true) {
                        body = body.child(self.info_row(
                            crate::i18n::tr("色彩空间"),
                            format!(
                                "{}{}{}",
                                v1.color.space.as_deref().unwrap_or("ICC"),
                                if v1.color.wide_gamut == Some(true) {
                                    crate::i18n::tr(" · 广色域")
                                } else {
                                    ""
                                },
                                if v1.color.hdr == Some(true) {
                                    " · HDR"
                                } else {
                                    ""
                                }
                            ),
                        ));
                        if let Some(name) = &v1.color.icc_name {
                            body = body.child(self.info_row("ICC", name.clone()));
                        }
                        if let Some(transfer) = &v1.color.transfer {
                            body = body.child(
                                self.info_row(crate::i18n::tr("传递函数"), transfer.clone()),
                            );
                        }
                    }
                    if let Some(orientation) = v1.orientation {
                        body = body.child(
                            self.info_row(crate::i18n::tr("方向"), format!("EXIF {orientation}")),
                        );
                    }
                }
                if self.animation.is_animated() {
                    body = body.child(self.info_row(
                        crate::i18n::tr("动画"),
                        crate::fmt!(
                            "{} / {} 帧（⌥空格 播放/暂停，⌥←/→ 逐帧）",
                            self.animation.frame_number(),
                            self.animation.total()
                        ),
                    ));
                }
                body.into_any_element()
            }
            None => div()
                .text_size(px(theme::TYPE_BODY))
                .text_color(rgb(self.palette.text_tertiary_accessible))
                .child(crate::i18n::tr("未打开图片"))
                .into_any_element(),
        };

        let budget = &self.state.budget;
        let mut budget_body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_METRIC))
                            .font_family(theme::FONT_MONO)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(self.palette.text_primary))
                            .child(format!("{:.1} MB", self.state.framebuffer_mb())),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::fmt!("上限 {} MB", budget.total_mb)),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::fmt!(
                        "瓦片缓存 {} MB · 缩略图缓存 {} MB",
                        budget.tile_cache_mb,
                        budget.thumbnail_cache_mb
                    )),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::fmt!(
                        "解码缓冲 {} MB · 界面外壳 {} MB",
                        budget.decode_buffers_mb,
                        budget.ui_shell_mb
                    )),
            );
        if let Some(stats) = self.state.thumbnail_cache_stats() {
            budget_body = budget_body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(crate::fmt!(
                        "缩略图已缓存 {} 张 · {:.1} / {} MB",
                        stats.entries,
                        stats.used_bytes as f64 / (1024.0 * 1024.0),
                        stats.quota_bytes / (1024 * 1024)
                    )),
            );
        }

        let all_shortcuts = shortcuts();
        let shortcut_rows = all_shortcuts.iter().map(|shortcut| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(theme::TYPE_BODY))
                        .text_color(rgb(self.palette.text_secondary))
                        .child(shortcut.label),
                )
                .child(self.keycap(platform_key_label(shortcut.key)))
        });

        let settings_body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(crate::i18n::tr(
                        "缩略图栏、信息栏、滚轮模式、扫描范围、文件关联和恢复默认都在设置里。",
                    )),
            )
            .child(self.sidebar_action(
                "sidebar-open-settings",
                crate::i18n::tr("打开设置… ,"),
                true,
                cx,
                |this, window, cx| this.toggle_settings(window, cx),
            ));

        let mut sections: Vec<AnyElement> = vec![
            self.section(crate::i18n::tr("编辑"), self.edit_section_body(cx))
                .into_any_element(),
            self.section(crate::i18n::tr("最近打开"), self.recent_section_body(cx))
                .into_any_element(),
            self.section(crate::i18n::tr("设置"), settings_body)
                .into_any_element(),
            self.section(crate::i18n::tr("图像信息"), info_body)
                .into_any_element(),
        ];
        if let Some(exif) = self.state.exif() {
            let rows = exif
                .entries
                .iter()
                .take(12)
                .map(|entry| self.info_row(entry.name.clone(), entry.value.clone()));
            sections.push(
                self.section(
                    "EXIF",
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme::SPACE_2))
                        .children(rows),
                )
                .into_any_element(),
            );
        }
        if let Some(hist) = &self.state.histogram {
            sections.push(
                self.section(crate::i18n::tr("直方图"), self.histogram_body(hist))
                    .into_any_element(),
            );
        } else if let Some(err) = self.state.histogram_error() {
            sections.push(
                self.section(
                    crate::i18n::tr("直方图"),
                    self.info_row(crate::i18n::tr("错误"), err.to_string()),
                )
                .into_any_element(),
            );
        }
        if self.state.show_debug() {
            sections.push(
                self.section(crate::i18n::tr("内存预算"), budget_body)
                    .into_any_element(),
            );
        }
        sections.push(
            self.section(crate::i18n::tr("文字识别"), self.ocr_section_body(cx))
                .into_any_element(),
        );
        sections.push(
            self.section(crate::i18n::tr("AI 修复"), self.retouch_section_body(cx))
                .into_any_element(),
        );
        sections.push(
            self.section(crate::i18n::tr("AI 对话改图"), self.agent_section_body(cx))
                .into_any_element(),
        );
        sections.push(
            self.section(
                crate::i18n::tr("放大 / 降噪"),
                self.upscale_section_body(cx),
            )
            .into_any_element(),
        );
        sections.push(
            self.section(crate::i18n::tr("去除背景"), self.bgremove_section_body(cx))
                .into_any_element(),
        );
        sections.push(
            self.section(crate::i18n::tr("本地插件"), self.packs_section_body(cx))
                .into_any_element(),
        );
        sections.push(
            self.section(
                crate::i18n::tr("快捷键"),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .children(shortcut_rows),
            )
            .into_any_element(),
        );

        div()
            .flex()
            .flex_col()
            .w(px(theme::SIDEBAR_INFO_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(self.palette.bg_panel))
            .border_l_1()
            .border_color(rgb(self.palette.border_subtle))
            .pt(px(theme::SPACE_4))
            .px(px(theme::SPACE_4))
            .pb(px(theme::SPACE_3))
            .gap(px(theme::SPACE_3))
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_5))
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.sidebar_scroll)
                    .children(sections),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .size(px(theme::STATUS_DOT))
                            .rounded_full()
                            .bg(rgb(self.palette.status_ok)),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(crate::i18n::tr("原图只读 · 修改导出为副本")),
                    ),
            )
    }

    fn thumbnail_strip(&self, cx: &mut Context<Self>, win_w: f32, win_h: f32) -> impl IntoElement {
        let strip = self.state.strip();
        let stats = strip.map(|strip| strip.stats()).unwrap_or_default();
        let (count, empty_hint): (String, Option<String>) = match strip {
            Some(strip) if !strip.is_empty() => (
                match strip.selected() {
                    Some(index) => format!("{} / {}", index + 1, strip.len()),
                    None => format!("0 / {}", strip.len()),
                },
                None,
            ),
            Some(_) => ("0 / 0".to_string(), None),
            None if self.state.strip_error().is_some() => (
                "0 / 0".to_string(),
                self.state
                    .strip_error()
                    .map(|err| crate::fmt!("无法读取文件夹：{err}", err = err)),
            ),
            None if self.scan_status.is_some() => ("0 / 0".to_string(), self.scan_status.clone()),
            None if self.state.folder().is_some() => (
                "0 / 0".to_string(),
                Some(crate::i18n::tr("读取文件夹…").to_string()),
            ),
            None => (
                "0 / 0".to_string(),
                Some(crate::i18n::tr("打开文件夹后，这里会显示其中的图片").to_string()),
            ),
        };

        let vertical = self.state.strip_position().is_vertical();
        // UX-06: long folder-scan statistics moved out of the titlebar to the strip header.
        let scan_summary_el: AnyElement = if !vertical && stats.images > 0 {
            div()
                .max_w(px(theme::THUMBNAIL_LABEL_WIDTH * 3.0))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(theme::TYPE_MICRO))
                .text_color(rgb(self.palette.text_tertiary))
                .child(strip_scan_summary(stats, self.state.scan_scope()))
                .into_any_element()
        } else {
            div().into_any_element()
        };
        let mut label = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_1))
            .w(px(theme::THUMBNAIL_LABEL_WIDTH))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(crate::i18n::tr("缩略图")),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(count),
            );
        if self.thumb_pipeline.failed_len() > 0 {
            label = label.child(
                div()
                    .id("thumb-retry-failed")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme::CONTROL_XS))
                    .rounded_sm()
                    .bg(rgb(self.palette.bg_control))
                    .border_1()
                    .border_color(rgb(self.palette.border_strong))
                    .cursor_pointer()
                    .text_size(px(theme::TYPE_MICRO))
                    .text_color(rgb(self.palette.text_primary))
                    .hover(|style| style.bg(rgb(self.palette.state_hover)))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.retry_failed_thumbnails(cx);
                    }))
                    .child(crate::fmt!("重试失败 {}", self.thumb_pipeline.failed_len())),
            );
        }

        let viewport_len = self.strip_viewport(win_w, win_h);
        let extent = Self::strip_extent();
        let offset = self.strip_offset();
        let body: AnyElement = match strip {
            Some(strip) if !strip.is_empty() => {
                let range = strip.visible_range(offset, viewport_len, extent, STRIP_OVERSCAN);
                let total_len = strip.len() as f32 * extent;
                let selected = strip.selected();
                let cross_center = (theme::THUMBNAIL_STRIP_HEIGHT - theme::THUMBNAIL_SIZE) / 2.0;
                let thumb_px = strip.thumb_px();
                let mut items: Vec<AnyElement> = Vec::new();
                for index in range.clone() {
                    let image = strip
                        .path(index)
                        .and_then(|path| self.thumb_pipeline.peek(&ThumbKey::new(path, thumb_px)));
                    let is_selected = selected == Some(index);
                    let is_failed = image.is_none()
                        && strip.path(index).is_some_and(|path| {
                            self.thumb_pipeline
                                .is_failed(&ThumbKey::new(path, thumb_px))
                        });
                    let thumb: AnyElement = match image {
                        Some(image) => div()
                            .size_full()
                            .rounded(px(theme::RADIUS_SM))
                            .overflow_hidden()
                            .child(img(image).size_full().object_fit(ObjectFit::Cover))
                            .into_any_element(),
                        None if is_failed => div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme::RADIUS_SM))
                            .bg(rgb(self.palette.bg_panel))
                            .text_color(rgb(self.palette.text_primary))
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("!"),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TYPE_MICRO))
                                    .text_color(rgb(self.palette.text_secondary))
                                    .child(crate::i18n::tr("失败")),
                            )
                            .into_any_element(),
                        None => div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme::RADIUS_SM))
                            .bg(rgb(self.palette.bg_control))
                            .text_size(px(theme::TYPE_BODY))
                            .text_color(rgb(self.palette.text_tertiary))
                            .child("…")
                            .into_any_element(),
                    };
                    let mut item = div()
                        .id(("thumb", index))
                        .absolute()
                        .size(px(theme::THUMBNAIL_SIZE))
                        .rounded(px(theme::RADIUS_SM))
                        .border_2()
                        .border_color(rgb(if is_selected {
                            self.palette.accent
                        } else if is_failed {
                            self.palette.border_strong
                        } else {
                            self.palette.bg_panel
                        }))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                            if this.state.select_thumbnail(index) {
                                if let Some(path) = this.state.selected_thumbnail_path() {
                                    this.request_open(path, cx);
                                }
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                let path = this.state.strip().and_then(|strip| strip.path(index));
                                this.open_context_menu(
                                    ContextMenuTarget::ThumbnailStrip,
                                    event.position,
                                    path,
                                    cx,
                                );
                            }),
                        )
                        .child(thumb);
                    item = if vertical {
                        item.top(px(index as f32 * extent)).left(px(cross_center))
                    } else {
                        item.left(px(index as f32 * extent)).top(px(cross_center))
                    };
                    items.push(item.into_any_element());
                }
                if self.state.grouping() == Grouping::ByFolder {
                    let groups = strip.folder_groups();
                    if groups.len() > 1 {
                        for group in groups {
                            let start = group.range.start;
                            if start < range.start || start >= range.end {
                                continue;
                            }
                            let pos = start as f32 * extent;
                            let marker: AnyElement = if vertical {
                                div()
                                    .absolute()
                                    .top(px(pos))
                                    .left(px(theme::SPACE_2))
                                    .w(px(theme::THUMBNAIL_STRIP_HEIGHT
                                        - theme::THUMBNAIL_PADDING * 2.0))
                                    .h(px(theme::DIVIDER))
                                    .bg(rgb(self.palette.border_strong))
                                    .into_any_element()
                            } else {
                                let label = if group.folder.is_empty() {
                                    crate::i18n::tr("根目录").to_string()
                                } else {
                                    group.folder.clone()
                                };
                                div()
                                    .absolute()
                                    .left(px(pos))
                                    .top(px(theme::SPACE_0_5))
                                    .max_w(px(extent * 2.0))
                                    .overflow_hidden()
                                    .text_size(px(theme::TYPE_MICRO))
                                    .text_color(rgb(self.palette.text_secondary))
                                    .child(label)
                                    .into_any_element()
                            };
                            items.push(marker);
                        }
                    }
                }
                let inner = if vertical {
                    div()
                        .relative()
                        .w_full()
                        .h(px(total_len.max(viewport_len)))
                        .flex_shrink_0()
                        .children(items)
                } else {
                    div()
                        .relative()
                        .h_full()
                        .w(px(total_len.max(viewport_len)))
                        .flex_shrink_0()
                        .children(items)
                };
                let mut scroll = div()
                    .id("thumbnail-strip-scroll")
                    .flex()
                    .flex_1()
                    .track_scroll(&self.strip_scroll);
                scroll = if vertical {
                    scroll
                        .flex_col()
                        .w_full()
                        .h_full()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                } else {
                    scroll
                        .flex_row()
                        .h_full()
                        .min_w(px(0.0))
                        .overflow_x_scroll()
                };
                scroll.child(inner).into_any_element()
            }
            _ => {
                let (hint, action) = scan_explanation(
                    self.state.scan_scope(),
                    stats,
                    self.state.folder().is_some(),
                );
                let mut empty = div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(theme::SPACE_2))
                    .min_w(px(0.0))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(empty_hint.unwrap_or(hint));
                if let Some((label, target)) = action {
                    empty = empty.child(
                        div()
                            .id("strip-include-subfolders")
                            .cursor_pointer()
                            .px(px(theme::SPACE_3))
                            .py(px(theme::SPACE_1))
                            .rounded_md()
                            .bg(rgb(self.palette.bg_control_active))
                            .border_1()
                            .border_color(rgb(self.palette.border_subtle))
                            .text_color(rgb(self.palette.text_primary))
                            .hover(|style| style.bg(rgb(self.palette.state_hover)))
                            .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                                this.apply_scan_scope(target, window, cx);
                            }))
                            .child(label),
                    );
                }
                empty.into_any_element()
            }
        };

        let mut strip_div = div()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_3))
            .flex_shrink_0()
            .bg(rgb(self.palette.bg_panel))
            .border_color(rgb(self.palette.border_subtle))
            .p(px(theme::THUMBNAIL_PADDING))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let path = this.state.selected_thumbnail_path().or_else(|| {
                        this.state
                            .info
                            .as_ref()
                            .map(|info| PathBuf::from(&info.path))
                    });
                    this.open_context_menu(
                        ContextMenuTarget::ThumbnailStrip,
                        event.position,
                        path,
                        cx,
                    );
                }),
            )
            .child(label)
            .child(body)
            .child(scan_summary_el);
        strip_div = if vertical {
            strip_div
                .flex_col()
                .w(px(theme::THUMBNAIL_STRIP_HEIGHT))
                .h_full()
                .border_r_1()
        } else {
            strip_div
                .flex_row()
                .w_full()
                .h(px(theme::THUMBNAIL_STRIP_HEIGHT))
                .border_t_1()
        };
        strip_div
    }
}

impl Drop for ShellView {
    fn drop(&mut self) {
        self.ocr_cancel.store(true, Ordering::Relaxed);
        if self.prefs.clear_tiles_on_exit.unwrap_or(false) {
            let _ = peekaboo_core::purge_cache(self.cache.root(), peekaboo_core::CacheKind::Tiles);
        }
        let _ = self.cache.remove_ephemeral();
    }
}

/// First supported image directly inside `dir` (sorted by name), if any.
fn first_image_in_dir(dir: &Path, scan: StripScan) -> Option<PathBuf> {
    // Reuse the same directory enumeration as the thumbnail strip so the first opened
    // image always matches the strip's first entry (OPEN-04). No image is decoded here.
    ThumbnailStrip::open_with(dir, scan, 1, 1)
        .ok()
        .and_then(|strip| strip.path(0))
}

/// Keeps the original path and format label when an OS-codec proxy was ingested, so the
/// title, sidebar, EXIF and strip selection all refer to the user's file, not the proxy.
fn apply_os_codec_display(frame: &mut IngestFirstFrame, source: &codec_bridge::IngestSource) {
    let info = match frame {
        IngestFirstFrame::Cached { info, .. } => info,
        IngestFirstFrame::Preview { info, .. } => info,
    };
    apply_os_codec_display_info(info, source);
}

fn apply_os_codec_display_info(
    info: &mut peekaboo_core::ImageInfo,
    source: &codec_bridge::IngestSource,
) {
    if source.format.is_empty() {
        return;
    }
    info.path = source.original_path.display().to_string();
    info.format = source.format.clone();
}

/// Compares two paths by canonical form when possible, falling back to equality.
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Returns all images indexed by macOS Spotlight, without walking the disk ourselves.
/// Uses the OS index so TCC-protected folders are covered by the user's existing
/// Spotlight settings and no background indexing or permissions prompt is needed.
fn spotlight_images(thumb_px: u32, quota_bytes: usize) -> ThumbnailStrip {
    let root = Path::new("/");
    #[cfg(target_os = "macos")]
    {
        use peekaboo_core::is_supported_image_name;
        use std::process::Command;
        let paths = Command::new("/usr/bin/mdfind")
            .arg("kMDItemContentTypeTree == \"public.image\"")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(PathBuf::from)
                    .filter(|path| {
                        path.is_file()
                            && path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(is_supported_image_name)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        ThumbnailStrip::from_paths(root, paths, thumb_px, quota_bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        ThumbnailStrip::from_paths(root, Vec::new(), thumb_px, quota_bytes)
    }
}

/// Converts a `file://` URL (as delivered by macOS LaunchServices) into a local path.
/// Percent-encoded bytes are decoded so spaces and non-ASCII filenames work.
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path_part = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path_part.len());
    let mut chars = path_part.as_bytes().iter().copied();
    while let Some(byte) = chars.next() {
        if byte == b'%' {
            let hi = chars.next()?;
            let lo = chars.next()?;
            let hex = |c: u8| (c as char).to_digit(16);
            bytes.push(((hex(hi)? << 4) | hex(lo)?) as u8);
        } else {
            bytes.push(byte);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Layout hints shared by `Render::render` and the post-layout sync (M1-28).
/// Only the framebuffer dimensions are derived from the laid-out canvas bounds;
/// these estimates are used for element-tree hints and the first frame.
struct LayoutInputs {
    win_w: f32,
    win_h: f32,
    immersive: bool,
    strip_visible: bool,
    strip_position: StripPosition,
    tree_w: f32,
    canvas_w_estimate: f32,
    canvas_h_estimate: f32,
    wall_visible: bool,
}

impl ShellView {
    /// Pure layout hint computation (no uploads, resize or spawned tasks).
    fn layout_inputs(&self, window: &Window) -> LayoutInputs {
        let viewport = window.viewport_size();
        let win_w = viewport.width.to_f64() as f32;
        let win_h = viewport.height.to_f64() as f32;
        let immersive = self.state.immersive();
        let titlebar_h = if immersive && !self.immersive_reveal {
            0.0
        } else {
            theme::TITLEBAR_HEIGHT
        };
        // UX-04: the welcome state is a clean panel; hide the `0 / 0` strip until an image opens.
        let strip_visible = self.state.strip_visible() && !immersive && self.image.is_some();
        let strip_position = self.state.strip_position();
        let strip_side = if strip_visible && strip_position.is_vertical() {
            theme::THUMBNAIL_STRIP_HEIGHT
        } else {
            0.0
        };
        let strip_bottom = if strip_visible && !strip_position.is_vertical() {
            theme::THUMBNAIL_STRIP_HEIGHT
        } else {
            0.0
        };
        let tree_w = if self.tree_visible && !immersive && self.source_tree.is_some() {
            theme::SIDEBAR_INFO_WIDTH
        } else {
            0.0
        };
        let sidebar_w = if self.state.sidebar_visible() && !immersive {
            theme::SIDEBAR_INFO_WIDTH
        } else {
            0.0
        };
        let canvas_w_estimate = (win_w - tree_w - sidebar_w - strip_side).max(1.0);
        let canvas_h_estimate = (win_h - titlebar_h - strip_bottom).max(1.0);
        let wall_visible = self.prefs.workspace() == Some(Workspace::Wall) && !immersive;
        LayoutInputs {
            win_w,
            win_h,
            immersive,
            strip_visible,
            strip_position,
            tree_w,
            canvas_w_estimate,
            canvas_h_estimate,
            wall_visible,
        }
    }

    /// A zero-paint GPUI element that observes the canvas element's real laid-out
    /// bounds during prepaint and schedules the frame sync at the end of the cycle.
    /// This keeps `Render::render` free of framebuffer resizes, texture uploads and
    /// background tasks (M1-28).
    fn canvas_bounds_probe(&self, cx: &Context<Self>) -> AnyElement {
        let seen = self.canvas_layout_seen.clone();
        let entity_id = cx.entity_id();
        canvas(
            move |bounds, window, cx| {
                let layout = CanvasLayout::from_bounds(bounds, window.scale_factor());
                let changed = match seen.lock() {
                    Ok(mut guard) if *guard != Some(layout) => {
                        *guard = Some(layout);
                        true
                    }
                    _ => false,
                };
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    if let Some(handle) = handle.downcast::<ShellView>() {
                        handle
                            .update(cx, |this, window, cx| {
                                this.after_layout(layout, window, cx);
                            })
                            .ok();
                    }
                });
                if changed {
                    // Wake the effect cycle on the first layout and on resize so
                    // the deferred sync runs even without pointer/keyboard input.
                    cx.notify(entity_id);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .into_any_element()
    }

    /// Runs once per frame after Taffy has laid out the canvas element. Owns all
    /// framebuffer sizing, GPU uploads, thumbnail/histogram work and task spawns
    /// that used to live directly inside `Render::render` (M1-28).
    fn after_layout(&mut self, layout: CanvasLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_pending_magnify();
        if let Some(queue) = &self.os_open_paths {
            let paths = std::mem::take(&mut *queue.lock().expect("os open queue lock"));
            if let Some(path) = paths.into_iter().last()
                && path.is_file()
            {
                if self.state.folder().is_none()
                    && let Some(parent) = parent_dir(&path).canonicalize().ok()
                {
                    self.state.set_folder(&parent);
                }
                self.state.set_pending_open(path);
            }
        }
        if let Some(path) = self.state.take_pending_open() {
            self.request_open(path, cx);
        }
        self.start_initial_prepared(window, cx);
        if self.compare_launch.path.is_some()
            && self.state.has_image()
            && !self.state.compare_active()
            && self.compare_pending.is_none()
            && let Some(path) = self.compare_launch.path.take()
        {
            self.start_compare(path, cx);
        }
        self.ensure_compare_summary(cx);
        // Sync immersive state when fullscreen was toggled outside our shortcuts
        // (green traffic light / macOS Esc), ignoring transient animation frames.
        if let Some(toggled_at) = self.immersive_toggle_at
            && toggled_at.elapsed() > Duration::from_millis(1200)
        {
            self.immersive_toggle_at = None;
        }
        if self.immersive_toggle_at.is_none() && window.is_fullscreen() != self.state.immersive() {
            self.state.set_immersive(window.is_fullscreen());
            self.immersive_reveal = false;
            self.immersive_reveal_hold_until = None;
        }
        if self.tree_visible && !self.state.immersive() {
            self.sync_source_tree();
        } else {
            self.source_tree = None;
        }
        let inputs = self.layout_inputs(window);
        let (fb_w, fb_h) = layout.framebuffer_size();
        self.canvas_layout = Some(layout);
        self.canvas_origin_x = layout.origin_x;
        self.canvas_origin_y = layout.origin_y;
        self.canvas_scale = layout.scale;
        self.canvas_fb_w = fb_w;
        self.canvas_fb_h = fb_h;
        self.state.set_canvas(fb_w, fb_h, layout.scale);
        self.paint_dirty(window, cx);
        self.schedule_tile_prefetch(cx);
        self.schedule_neighbour_prefetch(cx);
        self.refresh_magnifier();
        self.ensure_magnifier_image();
        self.ensure_minimap_image();
        self.startup.mark_first_render(Instant::now());
        self.flush_startup_report(Instant::now());
        self.start_pan_bench(cx);
        self.start_zoom_bench(cx);
        if self.image.is_none() || self.settings_open {
            self.update_recent_thumbnails(cx);
        }
        self.update_thumbnails(window, cx, inputs.win_w, inputs.win_h);
        if inputs.wall_visible {
            let canvas_w = self
                .canvas_layout
                .map_or(inputs.canvas_w_estimate, |l| l.width_px);
            let wall_viewport_h = layout.wall_viewport_height(WALL_HEADER_H);
            self.wall
                .set_columns(peekaboo_core::columns_for_width(canvas_w, WALL_CELL_W));
            let max_scroll = (self.wall.content_height(wall_viewport_h) - wall_viewport_h).max(0.0);
            self.wall.scroll_px = (-self.wall_scroll.offset().y.to_f64() as f32)
                .max(0.0)
                .min(max_scroll);
            self.update_wall_thumbnails(window, cx, wall_viewport_h);
        }
        self.update_histogram(cx);
        if self.state.sidebar_visible() && !inputs.immersive && !self.packs_loaded {
            self.packs_loaded = true;
            self.refresh_packs(cx);
        }
    }
}

impl ShellView {
    fn ocr_text_block(&self, result: &plugins::OcrResult) -> AnyElement {
        if result.text.is_empty() {
            return div()
                .text_size(px(theme::TYPE_BODY))
                .text_color(rgb(self.palette.text_tertiary))
                .child(crate::i18n::tr("未识别到文字"))
                .into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_0_5))
            .children(result.text.lines().map(|line| {
                div()
                    .text_size(px(theme::TYPE_BODY))
                    .text_color(rgb(self.palette.text_primary))
                    .child(line.to_string())
            }))
            .into_any_element()
    }
    fn section(&self, title: &'static str, body: impl IntoElement) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(title),
            )
            .child(body)
    }

    /// Four 32-bucket channel rows (R/G/B/Y) scaled to the largest bucket, plus the
    /// sampled-pixel count and peak tile-cache residency from the core histogram.
    fn histogram_body(&self, hist: &Histogram) -> impl IntoElement {
        const BUCKETS: usize = 32;
        let (red, green, blue, luma) = hist.buckets(BUCKETS);
        let peak = [&red, &green, &blue, &luma]
            .into_iter()
            .flatten()
            .copied()
            .max()
            .unwrap_or(1)
            .max(1);
        let rows = [
            ("R", &red, self.palette.hist_red),
            ("G", &green, self.palette.hist_green),
            ("B", &blue, self.palette.hist_blue),
            ("Y", &luma, self.palette.hist_luma),
        ];
        let chart = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_1))
            .children(rows.into_iter().map(|(label, values, color)| {
                let bars = values.iter().map(|&count| {
                    let height = theme::HISTOGRAM_BAR_HEIGHT * count as f32 / peak as f32;
                    div()
                        .flex_1()
                        .h(px(height.max(theme::HISTOGRAM_BAR_GAP)))
                        .bg(rgb(color))
                });
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(theme::HISTOGRAM_BAR_GAP))
                    .h(px(theme::HISTOGRAM_BAR_HEIGHT))
                    .child(
                        div()
                            .w(px(theme::TYPE_MICRO_LINE_HEIGHT))
                            .text_size(px(theme::TYPE_MICRO))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(self.palette.text_tertiary))
                            .child(label),
                    )
                    .children(bars)
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(chart)
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(self.palette.text_tertiary))
                    .child(if hist.approximate {
                        crate::fmt!(
                            "抽样 {} 像素 · 峰值 {:.1} MB",
                            hist.sampled_pixels,
                            hist.peak_bytes as f64 / (1024.0 * 1024.0)
                        )
                    } else {
                        crate::fmt!(
                            "{} 像素 · 峰值 {:.1} MB",
                            hist.sampled_pixels,
                            hist.peak_bytes as f64 / (1024.0 * 1024.0)
                        )
                    }),
            )
    }
    fn info_row(&self, label: impl Into<String>, value: String) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(theme::TYPE_BODY))
                    .text_color(rgb(self.palette.text_secondary))
                    .child(label.into()),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_BODY))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(self.palette.text_primary))
                    .child(value),
            )
    }
    fn keycap(&self, key: impl Into<String>) -> impl IntoElement {
        let key: String = key.into();
        div()
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_XS))
            .flex_shrink_0()
            .px(px(theme::SPACE_2))
            .rounded_sm()
            .bg(rgb(self.palette.bg_control))
            .border_1()
            .border_color(rgb(self.palette.border_subtle))
            .text_size(px(theme::TYPE_MICRO))
            .font_family(theme::FONT_MONO)
            .text_color(rgb(self.palette.text_secondary))
            .child(key)
    }
}

impl Render for ShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.tree_visible && !self.state.immersive() {
            self.sync_source_tree();
        } else {
            self.source_tree = None;
        }
        let inputs = self.layout_inputs(window);
        let strip_visible = inputs.strip_visible;
        let strip_position = inputs.strip_position;
        let win_w = inputs.win_w;
        let win_h = inputs.win_h;
        let canvas_w = self
            .canvas_layout
            .map_or(inputs.canvas_w_estimate, |l| l.width_px);
        let canvas_h = self
            .canvas_layout
            .map_or(inputs.canvas_h_estimate, |l| l.height_px);

        let mut row_children: Vec<AnyElement> = Vec::new();
        if inputs.tree_w > 0.0 {
            row_children.push(self.source_tree_sidebar(cx).into_any_element());
        }
        if inputs.strip_visible && inputs.strip_position == StripPosition::Left {
            row_children.push(
                self.thumbnail_strip(cx, inputs.win_w, inputs.win_h)
                    .into_any_element(),
            );
        }
        if inputs.wall_visible {
            row_children.push(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(self.canvas_bounds_probe(cx))
                    .child(self.browse_wall_pane(cx, canvas_w, canvas_h))
                    .into_any_element(),
            );
        } else {
            row_children.push(self.canvas(cx).into_any_element());
        }
        if self.state.sidebar_visible() && !inputs.immersive {
            row_children.push(self.sidebar(cx).into_any_element());
        }
        if inputs.strip_visible && inputs.strip_position == StripPosition::Right {
            row_children.push(
                self.thumbnail_strip(cx, inputs.win_w, inputs.win_h)
                    .into_any_element(),
            );
        }

        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(self.palette.bg_app))
            .font_family(theme::FONT_UI)
            .track_focus(&self.focus_handle)
            .on_action::<MenuOpen>(cx.listener(|this, _, _, cx| this.open_dialog(false, cx)))
            .on_action::<MenuOpenFolder>(cx.listener(|this, _, _, cx| this.open_dialog(true, cx)))
            .on_action::<MenuExportCopy>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ExportEdited, window, cx);
            }))
            .on_action::<MenuCopyImage>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::CopyImage, window, cx);
            }))
            .on_action::<MenuCopyPath>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::CopyPath, window, cx);
            }))
            .on_action::<MenuCopyColor>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::CopyColor, window, cx);
            }))
            .on_action::<MenuRevealInFinder>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::OpenContainingFolder, window, cx);
            }))
            .on_action::<MenuPrint>(cx.listener(|this, _, _, cx| this.print_current(true, cx)))
            .on_action::<MenuPrintActualSize>(
                cx.listener(|this, _, _, cx| this.print_current(false, cx)),
            )
            .on_action::<MenuPrintLayout>(cx.listener(|this, _, window, cx| {
                this.open_print_preview(window, cx);
            }))
            .on_action::<MenuCloseWindow>(cx.listener(|this, _, window, _cx| {
                this.sync_prefs(window);
                window.remove_window();
            }))
            .on_action::<MenuQuit>(cx.listener(|this, _, window, cx| {
                this.sync_prefs(window);
                cx.quit();
            }))
            .on_action::<MenuHide>(cx.listener(|_, _, _, cx| cx.hide()))
            .on_action::<MenuUndo>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::UndoEdit, window, cx);
            }))
            .on_action::<MenuRedo>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::RedoEdit, window, cx);
            }))
            .on_action::<MenuCrop>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::EditCrop, window, cx);
            }))
            .on_action::<MenuMosaic>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::EditMosaic, window, cx);
            }))
            .on_action::<MenuRedact>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::EditRedact, window, cx);
            }))
            .on_action::<MenuClearEdits>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ClearEdits, window, cx);
            }))
            .on_action::<MenuZoomIn>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ZoomIn, window, cx);
            }))
            .on_action::<MenuZoomOut>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ZoomOut, window, cx);
            }))
            .on_action::<MenuFit>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::Fit, window, cx);
            }))
            .on_action::<MenuActualSize>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ActualSize, window, cx);
            }))
            .on_action::<MenuRotate>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::RotateCw, window, cx);
            }))
            .on_action::<MenuPrevImage>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::PrevThumbnail, window, cx);
            }))
            .on_action::<MenuNextImage>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::NextThumbnail, window, cx);
            }))
            .on_action::<MenuToggleInfo>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ToggleSidebar, window, cx);
            }))
            .on_action::<MenuToggleStrip>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ToggleStrip, window, cx);
            }))
            .on_action::<MenuOpenSettings>(cx.listener(|this, _, window, cx| {
                this.toggle_settings(window, cx);
            }))
            .on_action::<MenuWorkspaceSimple>(cx.listener(|this, _, window, cx| {
                this.apply_workspace(Workspace::Simple, window, cx);
            }))
            .on_action::<MenuWorkspaceBrowse>(cx.listener(|this, _, window, cx| {
                this.apply_workspace(Workspace::Browse, window, cx);
            }))
            .on_action::<MenuWorkspaceWall>(cx.listener(|this, _, window, cx| {
                this.apply_workspace(Workspace::Wall, window, cx);
            }))
            .on_action::<MenuToggleSourceTree>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ToggleSourceTree, window, cx);
            }))
            .on_action::<MenuAnimationToggle>(cx.listener(|this, _, _, cx| {
                this.toggle_animation(cx);
            }))
            .on_action::<MenuAnimationPrev>(cx.listener(|this, _, _, cx| {
                this.step_animation(-1, cx);
            }))
            .on_action::<MenuAnimationNext>(cx.listener(|this, _, _, cx| {
                this.step_animation(1, cx);
            }))
            .on_action::<MenuMinimize>(cx.listener(|_, _, window, _| window.minimize_window()))
            .on_action::<MenuFullscreen>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ToggleFullscreen, window, cx);
            }))
            .on_action::<MenuToggleSlideshow>(cx.listener(|this, _, window, cx| {
                this.dispatch(Command::ToggleSlideshow, window, cx);
            }))
            .on_action::<MenuOpenPalette>(cx.listener(|this, _, _, cx| {
                this.toggle_palette(cx);
            }))
            .on_action::<MenuCheckRelease>(cx.listener(|this, _, _, cx| {
                this.explicit_release_lookup(cx);
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_drag_move::<ExternalPaths>(cx.listener(|this, _event, _window, cx| {
                if !this.drop_active {
                    this.drop_active = true;
                    cx.notify();
                }
                this.last_drop_move = Instant::now();
            }))
            .on_drop::<ExternalPaths>(cx.listener(Self::on_file_drop))
            .on_mouse_move(cx.listener(Self::on_window_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.cancel_wall_press();
                    this.on_window_mouse_up(event, window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.cancel_wall_press();
                    this.on_window_mouse_up(event, window, cx);
                }),
            )
            .child(self.titlebar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .children(row_children),
            );
        if strip_visible && !strip_position.is_vertical() {
            root = root.child(self.thumbnail_strip(cx, win_w, win_h));
        }
        if self.release_notice.is_some() {
            root = root.child(self.release_notice_overlay(win_w, win_h, cx));
        } else if self.palette_open {
            self.context_menu = None;
            self.titlebar_overflow_open = false;
            root = root.child(self.palette_overlay(win_w, win_h, cx));
        } else if self.context_menu.is_some() {
            self.titlebar_overflow_open = false;
            root = root.child(self.context_menu_overlay(win_w, win_h, cx));
        } else if self.titlebar_overflow_open
            && !self.settings_open
            && titlebar_layout(win_w).show_overflow_button
        {
            root = root.child(self.titlebar_overflow_overlay(titlebar_layout(win_w), cx));
        } else if self.titlebar_overflow_open {
            self.titlebar_overflow_open = false;
        }
        if self.settings_open {
            root = root.child(self.settings_overlay(cx));
        }
        if self.print_preview.is_some() {
            root = root.child(self.print_preview_overlay(cx));
        }
        root
    }
}

/// Reads the canonical Image Info Schema v1 object for the GUI info sidebar (INF-09).
/// Returns `None` for synthetic or proxy paths that cannot be re-inspected from disk.
fn sidebar_info_v1(info: &peekaboo_core::ImageInfo) -> Option<ImageInfoV1> {
    peekaboo_core::image_info_v1(Path::new(&info.path)).ok()
}

/// True for an unmodified Enter / Space press used to activate a focused control.
fn is_activation_key(event: &KeyDownEvent) -> bool {
    let mods = event.keystroke.modifiers;
    !mods.platform
        && !mods.control
        && !mods.alt
        && !mods.shift
        && matches!(event.keystroke.key.as_str(), "enter" | "space")
}

/// Wires a stateful `div` button so mouse click and keyboard Enter/Space share the
/// same handler. When `tab_stop` is true it also joins the Tab order with a visible
/// accent focus ring and stops Enter/Space propagation so canvas shortcuts (Space =
/// fit, Enter = apply crop) never fire underneath a focused button.
/// Which titlebar controls stay inline at a given window width; everything hidden
/// is reachable through the `⋯` overflow menu so the file title is never squeezed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TitlebarLayout {
    show_workspace_switch: bool,
    show_tree_button: bool,
    show_scope_switch: bool,
    show_scan_feedback: bool,
    show_edit_sidebar_button: bool,
    show_info_button: bool,
    show_subtitle: bool,
    show_overflow_button: bool,
}

fn titlebar_layout(viewport_w: f32) -> TitlebarLayout {
    if viewport_w >= 1180.0 {
        TitlebarLayout {
            show_workspace_switch: true,
            show_tree_button: true,
            show_scope_switch: true,
            show_scan_feedback: true,
            show_edit_sidebar_button: true,
            show_info_button: true,
            show_subtitle: true,
            show_overflow_button: false,
        }
    } else if viewport_w >= 960.0 {
        TitlebarLayout {
            show_workspace_switch: true,
            show_tree_button: true,
            show_scope_switch: false,
            show_scan_feedback: false,
            show_edit_sidebar_button: true,
            show_info_button: true,
            show_subtitle: true,
            show_overflow_button: true,
        }
    } else {
        TitlebarLayout {
            show_workspace_switch: false,
            show_tree_button: false,
            show_scope_switch: false,
            show_scan_feedback: false,
            show_edit_sidebar_button: false,
            show_info_button: false,
            show_subtitle: viewport_w >= 680.0,
            show_overflow_button: true,
        }
    }
}

fn ocr_install_copy_label(copied_at: Option<Instant>, now: Instant) -> &'static str {
    match copied_at {
        Some(at) if now.saturating_duration_since(at) < Duration::from_secs(3) => {
            crate::i18n::tr("已复制构建命令")
        }
        _ => crate::i18n::tr("复制构建命令"),
    }
}

fn ocr_error_display(message: &str) -> String {
    if message.contains("quarantined") {
        crate::i18n::tr("本地 OCR 插件已隔离（连续崩溃），在终端运行 `peekaboo pack reset ocr` 后点「刷新」重试。")
            .to_string()
    } else if message.contains("not installed") {
        crate::i18n::tr(
            "本地 OCR 插件未安装，暂时无法提取文字。可在下方「本地插件」页复制构建命令安装。",
        )
        .to_string()
    } else if message.contains("missing or not executable") {
        crate::i18n::tr("本地 OCR 插件文件缺失或不可执行，请在「本地插件」页点击「刷新」重新检查。")
            .to_string()
    } else {
        message.to_string()
    }
}

/// User-facing guidance for local retouch failures (PLUG-03).
fn retouch_error_display(message: &str) -> String {
    if message.contains("quarantined") {
        crate::i18n::tr(
            "本地 AI 修复插件已隔离（连续崩溃），可运行 `peekaboo pack reset retouch` 后重试。",
        )
        .to_string()
    } else if message.contains("is not installed") {
        crate::i18n::tr("未配置本地 AI 修复后端。设置 PEEKABOO_RETOUCH_BIN 指向本地可执行文件即可使用，不联网、不下载模型。")
            .to_string()
    } else if message.contains("missing or not executable") {
        crate::i18n::tr(
            "本地 AI 修复后端不存在或不可执行，请检查 PEEKABOO_RETOUCH_BIN 路径后重试。",
        )
        .to_string()
    } else if message.contains("timed out") {
        crate::i18n::tr("本地 AI 修复超时，已终止后端进程；原图和画布未改动。").to_string()
    } else if message.contains("cancelled") {
        crate::i18n::tr("已取消本地 AI 修复；原图和画布未改动。").to_string()
    } else {
        message.to_string()
    }
}

/// User-facing guidance for local chat-edit failures (PLUG-04).
fn agent_error_display(message: &str) -> String {
    if message.contains("quarantined") {
        crate::i18n::tr(
            "本地 AI 对话插件已隔离（连续崩溃），可运行 `peekaboo pack reset agent` 后重试。",
        )
        .to_string()
    } else if message.contains("is not installed") {
        crate::i18n::tr("未配置本地 AI 对话后端。设置 PEEKABOO_AGENT_BIN 指向本地模型可执行文件即可使用，不联网、不下载模型。")
            .to_string()
    } else if message.contains("missing or not executable") {
        crate::i18n::tr("本地 AI 对话后端不存在或不可执行，请检查 PEEKABOO_AGENT_BIN 路径后重试。")
            .to_string()
    } else if message.contains("timed out") {
        crate::i18n::tr("本地 AI 对话规划超时，已终止后端进程；画布未改动。").to_string()
    } else if message.contains("cancelled") {
        crate::i18n::tr("已取消本地 AI 对话规划；画布未改动。").to_string()
    } else {
        message.to_string()
    }
}

/// User-facing guidance for local background removal failures (M4-03).
fn bgremove_error_display(message: &str) -> String {
    if message.contains("quarantined") {
        crate::i18n::tr(
            "本地去除背景插件已隔离（连续崩溃），可运行 `peekaboo pack reset bgremove` 后重试。",
        )
        .to_string()
    } else if message.contains("is not installed") {
        crate::i18n::tr("未配置本地去除背景后端。运行 `bash packs/bgremove-rembg/build.sh`（rembg U2-Net，全平台）或 `bash packs/bgremove/build.sh`（macOS），或设置 PEEKABOO_BGREMOVE_BIN，不联网、不下载模型。")
            .to_string()
    } else if message.contains("missing or not executable") {
        crate::i18n::tr(
            "本地去除背景后端不存在或不可执行，请检查 PEEKABOO_BGREMOVE_BIN 路径后重试。",
        )
        .to_string()
    } else if message.contains("timed out") {
        crate::i18n::tr("本地去除背景超时，已终止后端进程；原图和画布未改动。").to_string()
    } else if message.contains("cancelled") {
        crate::i18n::tr("已取消本地去除背景；原图和画布未改动。").to_string()
    } else {
        message.to_string()
    }
}

/// User-facing guidance for local enhancement failures (M4-02).
fn upscale_error_display(message: &str) -> String {
    if message.contains("quarantined") {
        crate::i18n::tr(
            "本地放大/降噪插件已隔离（连续崩溃），可运行 `peekaboo pack reset upscale` 后重试。",
        )
        .to_string()
    } else if message.contains("is not installed") {
        crate::i18n::tr("未配置本地放大/降噪后端。运行 `bash packs/upscale/build.sh` 或设置 PEEKABOO_UPSCALE_BIN，不联网、不下载模型。")
            .to_string()
    } else if message.contains("missing or not executable") {
        crate::i18n::tr(
            "本地放大/降噪后端不存在或不可执行，请检查 PEEKABOO_UPSCALE_BIN 路径后重试。",
        )
        .to_string()
    } else if message.contains("timed out") {
        crate::i18n::tr("本地放大/降噪超时，已终止后端进程；原图和画布未改动。").to_string()
    } else if message.contains("cancelled") {
        crate::i18n::tr("已取消本地放大/降噪；原图和画布未改动。").to_string()
    } else {
        message.to_string()
    }
}

/// Truncates a caption to `max_chars` characters for the preview strip.
fn truncate_label(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

/// Localised short label for one workbench entry (UXH-05).
fn edit_entry_label(op: peekaboo_core::EditOp) -> String {
    use peekaboo_core::{EditFlipAxis, EditOp, RedactColor};
    match op {
        EditOp::Crop { width, height, .. } => {
            crate::fmt!("裁剪 {width}×{height}", width = width, height = height)
        }
        EditOp::Adjust {
            brightness,
            contrast,
            grayscale,
        } => crate::fmt!(
            "调整（亮度 {brightness} / 对比 {contrast} / 灰度 {grayscale}）",
            brightness = brightness,
            contrast = contrast,
            grayscale = grayscale
        ),
        EditOp::Mosaic { block, .. } => crate::fmt!("马赛克（{block}px）", block = block),
        EditOp::Redact { color, .. } => crate::fmt!(
            "遮挡（{}）",
            match color {
                RedactColor::Black => crate::i18n::tr("黑色"),
                RedactColor::White => crate::i18n::tr("白色"),
            }
        ),
        EditOp::Rotate { degrees } => crate::fmt!("旋转 {degrees}°", degrees = degrees),
        EditOp::Flip { axis } => match axis {
            EditFlipAxis::Horizontal => crate::i18n::tr("水平翻转").to_string(),
            EditFlipAxis::Vertical => crate::i18n::tr("垂直翻转").to_string(),
        },
    }
}

fn focusable_action(
    el: gpui::Stateful<gpui::Div>,
    tab_stop: bool,
    focus_color: u32,
    cx: &mut Context<ShellView>,
    action: impl Fn(&mut ShellView, &mut Window, &mut Context<ShellView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let action = std::rc::Rc::new(action);
    let click_action = action.clone();
    let mut el = el.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
        click_action(this, window, cx);
    }));
    if tab_stop {
        el = el
            .tab_index(0)
            .focus(move |style| style.border_color(rgb(focus_color)));
        el = el.on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if is_activation_key(event) {
                cx.stop_propagation();
                action(this, window, cx);
            }
        }));
    }
    el
}

/// Shortens a path under `$HOME` to `~/…` for compact display in the settings dialog.
fn display_path_short(path: &Path) -> String {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix(Path::new(&home))
    {
        return format!("~/{}", rest.to_string_lossy().replace('\\', "/"));
    }
    path.display().to_string()
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let value = bytes as f64;
    if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Builds an RGBA frame buffer without panicking under `panic = "abort"` (M1-24).
fn rgba_image_buffer(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> Result<ImageBuffer<Rgba<u8>, Vec<u8>>, String> {
    let expected = width as usize * height as usize * 4;
    ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixels).ok_or_else(|| {
        format!("framebuffer size mismatch: {width}x{height} expects {expected} RGBA bytes")
    })
}

/// Result of one full-canvas GPUI upload (M1-22).
struct UploadReport {
    /// Bytes allocated for the new `RenderImage` and uploaded to the sprite atlas.
    alloc_bytes: u64,
    /// Bytes of the core framebuffer actually rewritten (dirty rect area × 4).
    dirty_bytes: u64,
    upload: Duration,
}

/// Monotonic microsecond clock relative to process start, for [`FrameCoalescer`].
fn monotonic_micros() -> u128 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let epoch = *EPOCH.get_or_init(Instant::now);
    Instant::now().saturating_duration_since(epoch).as_micros()
}

/// Human-readable explanation of an empty folder scan plus an optional one-click fix (OPEN-04).
fn scan_explanation(
    scope: ScanScope,
    stats: StripScanStats,
    has_folder: bool,
) -> (String, Option<(String, ScanScope)>) {
    if !has_folder {
        return (
            crate::i18n::tr("打开文件夹后，这里会显示其中的图片").to_string(),
            None,
        );
    }
    let mut parts = vec![crate::i18n::tr("此文件夹没有支持的图片").to_string()];
    let mut action = None;
    if scope == ScanScope::Folder && stats.subfolders > 0 {
        parts.push(crate::fmt!("另有 {} 个子文件夹未扫描", stats.subfolders));
        action = Some((
            crate::i18n::tr("包含子文件夹").to_string(),
            ScanScope::Recursive,
        ));
    }
    if stats.skipped_unsupported > 0 {
        parts.push(crate::fmt!(
            "{} 个文件因格式不支持未显示",
            stats.skipped_unsupported
        ));
    }
    if stats.unreadable_dirs > 0 {
        parts.push(crate::fmt!("{} 个目录无法读取", stats.unreadable_dirs));
    }
    (parts.join(" · "), action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_between(start: &str, end: &str) -> &'static str {
        let src = include_str!("shell.rs");
        let from = src.find(start).expect("start marker present");
        let rest = &src[from..];
        let to = rest.find(end).unwrap_or(rest.len());
        &rest[..to]
    }

    #[test]
    fn shell_view_render_has_no_framebuffer_resize_upload_or_task_dispatch() {
        // M1-28: all side effects live in `after_layout`, scheduled by the
        // laid-out canvas bounds probe. Keep `Render::render` declarative.
        let render = source_between("impl Render for ShellView {", "fn sync_prefs(");
        for forbidden in [
            "self.state.set_canvas(",
            "self.paint_dirty(",
            "self.upload(",
            "cx.spawn(",
            "self.update_thumbnails(",
            "self.update_histogram(",
            "self.start_pan_bench(",
            "self.start_zoom_bench(",
        ] {
            assert!(
                !render.contains(forbidden),
                "Render::render must not call {forbidden}"
            );
        }
        assert!(render.contains("self.canvas_bounds_probe(cx)"));
    }

    #[test]
    fn sidebar_scrolls_vertically_to_keep_all_sections_reachable() {
        // M1-28: short windows must still reach the memory-budget and shortcut
        // sections through the sidebar's vertical scroll container.
        let sidebar = source_between(
            "    fn sidebar(&self, cx: &mut Context<Self>)",
            "    fn thumbnail_strip(",
        );
        assert!(sidebar.contains("overflow_y_scroll()"));
        assert!(sidebar.contains("track_scroll(&self.sidebar_scroll)"));
        assert!(sidebar.contains("\"内存预算\""));
        assert!(sidebar.contains("\"快捷键\""));
    }

    #[test]
    fn system_menus_and_shortcuts_are_well_formed() {
        let menus = app_menus();
        assert_eq!(menus.len(), 6);
        assert_eq!(menus[0].name.as_ref(), "Peekaboo");
        let window_menu_title = if cfg!(target_os = "macos") {
            "Window"
        } else {
            crate::i18n::tr("窗口")
        };
        assert!(menus.iter().any(|m| m.name.as_ref() == window_menu_title));
        assert!(menus.iter().all(|m| !m.items.is_empty()));
        assert!(menus[0].items.iter().any(|item| matches!(
            item,
            MenuItem::Action { name, .. } if name.as_ref() == crate::i18n::tr("设置…")
        )));
        let bindings = menu_key_bindings();
        // KeyBinding::new panics on malformed syntax, so reaching here validates them all.
        assert!(bindings.len() >= 18);
        let action_count: usize = menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .map(|item| {
                if matches!(item, MenuItem::Action { .. }) {
                    1
                } else {
                    0
                }
            })
            .sum();
        assert!(
            action_count >= 20,
            "expected full menu coverage, got {action_count}"
        );
        // Workspace presets bind ⌥1 / ⌥2 without stealing ⌘1 (MenuActualSize).
        assert!(bindings.len() >= 20);
        assert!(menus[4].items.iter().any(|item| matches!(
            item,
            MenuItem::Action { name, .. } if name.as_ref() == crate::i18n::tr("简洁工作区")
        )));
    }

    #[test]
    fn titlebar_layout_folds_low_frequency_controls_without_stranding_them() {
        let full = titlebar_layout(1440.0);
        assert!(!full.show_overflow_button && full.show_scope_switch && full.show_subtitle);

        let compact = titlebar_layout(1080.0);
        assert!(compact.show_overflow_button);
        assert!(!compact.show_scope_switch && !compact.show_scan_feedback);
        assert!(compact.show_workspace_switch && compact.show_subtitle);

        let narrow = titlebar_layout(820.0);
        assert!(narrow.show_overflow_button && narrow.show_subtitle);
        assert!(!narrow.show_workspace_switch && !narrow.show_info_button);

        let tiny = titlebar_layout(520.0);
        assert!(tiny.show_overflow_button && !tiny.show_subtitle);
        assert!(!tiny.show_workspace_switch && !tiny.show_scope_switch);

        for w in [320.0, 680.0, 959.0, 960.0, 1179.0, 1180.0] {
            let layout = titlebar_layout(w);
            if layout.show_overflow_button {
                assert!(
                    !layout.show_scope_switch || !layout.show_workspace_switch,
                    "overflow must carry collapsed controls at {w}px"
                );
            }
        }
    }

    #[test]
    fn ocr_plugin_copy_feedback_and_error_messages_are_user_friendly() {
        let now = Instant::now();
        assert_eq!(
            ocr_install_copy_label(None, now),
            crate::i18n::tr("复制构建命令")
        );
        assert_eq!(
            ocr_install_copy_label(Some(now), now + Duration::from_millis(2900)),
            crate::i18n::tr("已复制构建命令")
        );
        assert_eq!(
            ocr_install_copy_label(Some(now), now + Duration::from_secs(3)),
            crate::i18n::tr("复制构建命令")
        );

        let missing = plugins::run_ocr_with_binary(
            None,
            Path::new("a.png"),
            Duration::from_secs(1),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(missing.contains("not installed"));
        assert!(crate::i18n::contains_any(
            &ocr_error_display(&missing),
            "本地 OCR 插件未安装",
            "local OCR pack is not installed"
        ));
        assert!(crate::i18n::contains_any(
            &ocr_error_display("OCR pack 'ocr' binary 'x' is missing or not executable"),
            "重新检查",
            "Refresh"
        ));
        assert_eq!(ocr_error_display("timeout after 10s"), "timeout after 10s");
    }

    #[test]
    fn retouch_error_display_and_mode_labels_are_user_friendly() {
        assert_eq!(RetouchMode::Erase.as_str(), "erase");
        assert_eq!(RetouchMode::Inpaint.as_str(), "inpaint");
        assert_eq!(RetouchMode::TextEdit.as_str(), "text_edit");
        assert_eq!(RetouchMode::ALL.len(), 3);
        assert!(!RetouchMode::Erase.default_prompt().is_empty());

        assert!(crate::i18n::contains_any(
            &retouch_error_display("local retouch backend 'retouch' is not installed"),
            "不联网",
            "no network"
        ));
        assert!(
            retouch_error_display("retouch quarantined: crashed 3 times")
                .contains("pack reset retouch")
        );
        assert!(crate::i18n::contains_any(
            &retouch_error_display("retouch timed out after 180000 ms"),
            "原图和画布未改动",
            "unchanged"
        ));
        assert_eq!(
            retouch_error_display("custom backend error"),
            "custom backend error"
        );
    }

    #[test]
    fn agent_error_display_is_user_friendly() {
        assert!(crate::i18n::contains_any(
            &agent_error_display("local agent backend 'agent' is not installed"),
            "不联网",
            "no network"
        ));
        assert!(
            agent_error_display("agent quarantined: crashed 3 times").contains("pack reset agent")
        );
        assert!(crate::i18n::contains_any(
            &agent_error_display("agent timed out after 120000 ms"),
            "画布未改动",
            "unchanged"
        ));
        assert_eq!(
            agent_error_display("invalid edit plan: bad op"),
            "invalid edit plan: bad op"
        );
    }

    #[test]
    fn bgremove_error_display_is_user_friendly() {
        assert!(
            bgremove_error_display("local background removal backend 'bgremove' is not installed")
                .contains("packs/bgremove/build.sh")
        );
        assert!(
            bgremove_error_display("bgremove quarantined: crashed 3 times")
                .contains("pack reset bgremove")
        );
        assert!(crate::i18n::contains_any(
            &bgremove_error_display("background removal timed out after 180000 ms"),
            "原图和画布未改动",
            "unchanged"
        ));
        assert_eq!(
            bgremove_error_display("custom backend error"),
            "custom backend error"
        );
    }

    #[test]
    fn upscale_error_display_is_user_friendly() {
        assert!(
            upscale_error_display("local enhancement backend 'upscale' is not installed")
                .contains("packs/upscale/build.sh")
        );
        assert!(
            upscale_error_display("upscale quarantined: crashed 3 times")
                .contains("pack reset upscale")
        );
        assert!(crate::i18n::contains_any(
            &upscale_error_display("enhancement timed out after 180000 ms"),
            "原图和画布未改动",
            "unchanged"
        ));
        assert_eq!(
            upscale_error_display("custom backend error"),
            "custom backend error"
        );
    }

    #[test]
    fn rgba_image_buffer_rejects_mismatched_length_without_panicking() {
        assert!(rgba_image_buffer(4, 4, vec![0; 64]).is_ok());
        let err = rgba_image_buffer(4, 4, vec![0; 10]).unwrap_err();
        assert!(err.contains("size mismatch"), "{err}");
    }

    #[test]
    fn file_url_to_path_decodes_percent_escapes_and_rejects_non_file_urls() {
        assert_eq!(
            file_url_to_path("file:///tmp/my%20photo%20%E4%B8%AD.png"),
            Some(PathBuf::from("/tmp/my photo 中.png"))
        );
        assert_eq!(file_url_to_path("https://example.com/a.png"), None);
        assert_eq!(file_url_to_path("file://localhost"), None);
    }

    #[test]
    fn display_path_short_abbreviates_home_and_keeps_other_paths() {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .unwrap_or_else(|| "/home/test".into());
        let inside = Path::new(&home).join("Library").join("preferences.json");
        assert_eq!(
            display_path_short(&inside),
            "~/Library/preferences.json".to_string()
        );
        assert_eq!(
            display_path_short(Path::new("/opt/peekaboo/preferences.json")),
            "/opt/peekaboo/preferences.json"
        );
    }

    #[test]
    fn first_image_in_dir_picks_sorted_supported_image_and_skips_others() {
        let dir = std::env::temp_dir().join(format!("peekaboo-first-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join("b.png"), b"x").unwrap();
        std::fs::write(dir.join("A.heic"), b"x").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("0.png"), b"x").unwrap();
        assert_eq!(
            first_image_in_dir(&dir, StripScan::Folder),
            Some(dir.join("A.heic"))
        );
        assert_eq!(
            first_image_in_dir(&dir, StripScan::Recursive),
            Some(dir.join("A.heic"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(first_image_in_dir(&dir, StripScan::Folder), None);
        assert_eq!(first_image_in_dir(&dir, StripScan::Recursive), None);
    }

    #[test]
    fn folder_with_only_subfolder_images_opens_recursively() {
        let dir =
            std::env::temp_dir().join(format!("peekaboo-nested-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("photo.jpg"), b"x").unwrap();
        assert_eq!(first_image_in_dir(&dir, StripScan::Folder), None);
        assert_eq!(
            first_image_in_dir(&dir, StripScan::Recursive),
            Some(dir.join("sub").join("photo.jpg"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scan_explanation_offers_one_click_fix_and_counts_skipped_files() {
        let stats = StripScanStats {
            images: 0,
            folders: 0,
            subfolders: 3,
            skipped_unsupported: 2,
            unreadable_dirs: 1,
        };
        let (text, action) = scan_explanation(ScanScope::Folder, stats, true);
        assert!(
            text.contains(&crate::fmt!("另有 {} 个子文件夹未扫描", 3)),
            "{text}"
        );
        assert!(
            text.contains(&crate::fmt!("{} 个文件因格式不支持未显示", 2)),
            "{text}"
        );
        assert!(
            text.contains(&crate::fmt!("{} 个目录无法读取", 1)),
            "{text}"
        );
        assert_eq!(
            action,
            Some((
                crate::i18n::tr("包含子文件夹").to_string(),
                ScanScope::Recursive
            ))
        );

        let (text, action) = scan_explanation(ScanScope::Recursive, stats, true);
        assert!(!text.contains("子文件夹未扫描"), "{text}");
        assert_eq!(action, None);

        let (text, action) = scan_explanation(ScanScope::Folder, stats, false);
        assert!(
            crate::i18n::contains_any(&text, "打开文件夹后", "Open a folder"),
            "{text}"
        );
        assert_eq!(action, None);
    }

    #[test]
    fn print_shortcuts_and_file_menu_items_are_registered() {
        use gpui::Keystroke;

        let bindings = menu_key_bindings();
        let print_key = Keystroke::parse("secondary-p").expect("print keystroke");
        let actual_key = Keystroke::parse("secondary-shift-p").expect("actual-size keystroke");
        let layout_key = Keystroke::parse("secondary-alt-p").expect("layout keystroke");
        assert!(bindings.iter().any(|b| {
            b.action().name().ends_with("MenuPrint")
                && b.match_keystrokes(std::slice::from_ref(&print_key)) == Some(false)
        }));
        assert!(bindings.iter().any(|b| {
            b.action().name().ends_with("MenuPrintActualSize")
                && b.match_keystrokes(std::slice::from_ref(&actual_key)) == Some(false)
        }));
        assert!(bindings.iter().any(|b| {
            b.action().name().ends_with("MenuPrintLayout")
                && b.match_keystrokes(std::slice::from_ref(&layout_key)) == Some(false)
        }));

        let file_menu = app_menus()
            .into_iter()
            .find(|menu| menu.name == crate::i18n::tr("文件"))
            .expect("file menu");
        let labels: Vec<String> = file_menu
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        assert!(
            labels
                .iter()
                .any(|label| label.contains(crate::i18n::tr("打印…"))),
            "{labels:?}"
        );
        assert!(
            labels
                .iter()
                .any(|label| label.contains(crate::i18n::tr("按实际大小打印…"))),
            "{labels:?}"
        );
        assert!(
            labels
                .iter()
                .any(|label| label.contains(crate::i18n::tr("打印布局…"))),
            "{labels:?}"
        );
    }

    #[test]
    fn preview_caption_truncation_keeps_short_labels_and_marks_long_ones() {
        assert_eq!(truncate_label("photo.jpg", 12), "photo.jpg");
        assert_eq!(
            truncate_label("a-very-long-photo-name.jpg", 10),
            "a-very-..."
        );
        assert_eq!(truncate_label("abcdef", 3), "abc");
        assert_eq!(truncate_label("abcdef", 0), "");
    }

    #[test]
    fn explicit_release_lookup_is_a_discoverable_user_action_only() {
        let help = super::app_menus()
            .into_iter()
            .find(|menu| menu.name == crate::i18n::tr("帮助"))
            .expect("Help menu");
        assert!(help.items.iter().any(|item| matches!(
            item,
            gpui::MenuItem::Action { action, .. } if action.name().ends_with("MenuCheckRelease")
        )));
        assert!(
            super::menu_key_bindings()
                .iter()
                .any(|binding| binding.action().name().ends_with("MenuCheckRelease"))
        );
        assert!(
            crate::command_palette::entries()
                .iter()
                .any(|entry| entry.label == crate::i18n::tr("检查更新…"))
        );
    }
}
