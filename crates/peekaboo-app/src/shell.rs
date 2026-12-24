//! GPUI shell: window, toolbar, info sidebar and discoverable shortcuts.
//!
//! The shell is a view layer only. It owns the core [`Framebuffer`] and core [`Viewport`]
//! (through [`ShellState`]), paints the framebuffer through a GPUI `RenderImage`, and
//! forwards key presses and toolbar clicks to core viewport operations.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Application, Bounds, ClickEvent, Context, FocusHandle, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels,
    Point, Render, RenderImage, ScrollDelta, ScrollHandle, ScrollWheelEvent, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, img, point, prelude::*, px, rgb, size,
};
use image::{Frame, ImageBuffer, Rgba};
use peekaboo_core::{
    DecodeLimits, Histogram, IngestCache, IngestFirstFrame, PixelRect, Profile, ThumbnailStrip,
    histogram_tiles, ingest_first_frame, read_exif, thumbnail_rgba,
};

use crate::parent_dir;
use crate::state::{Command, SHORTCUTS, ShellState, zoom_factor_from_scroll};
use crate::theme;

/// Thumbnails rendered beyond the visible strip window on each side.
const STRIP_OVERSCAN: usize = 2;

/// Launches the GPUI shell, optionally opening a prepared tile directory, a folder strip
/// and/or a source image file.
pub fn run(
    profile: Profile,
    cache_dir: Option<PathBuf>,
    folder: Option<PathBuf>,
    open_path: Option<PathBuf>,
    no_cache: bool,
    debug: bool,
) -> Result<(), Box<dyn Error>> {
    let mut state = ShellState::new(profile);
    if debug {
        state.set_show_debug(true);
    }
    if let Some(dir) = &cache_dir {
        state.open_prepared(dir)?;
    }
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

        let bounds = Bounds::centered(
            None,
            size(px(theme::WINDOW_DEFAULT_W), px(theme::WINDOW_DEFAULT_H)),
            cx,
        );
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("秒看 — Peekaboo".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            },
            |window, cx| {
                let os_open = Arc::clone(&os_open_paths);
                cx.new(|cx| {
                    let mut view = ShellView::new(state, cache, cx);
                    view.os_open_paths = Some(os_open);
                    view.focus_handle.focus(window);
                    view
                })
            },
        )
        .expect("open window");
        cx.activate(true);
    });
    Ok(())
}

struct ShellView {
    state: ShellState,
    cache: IngestCache,
    /// Bumped for every requested image open so stale async results are ignored.
    open_epoch: u64,
    /// Source file currently being opened (prevents duplicate background work).
    opening_path: Option<PathBuf>,
    image: Option<Arc<RenderImage>>,
    /// BGRA staging frame handed to GPUI; only the dirty rows are rewritten per upload.
    staging: Vec<u8>,
    strip_scroll: ScrollHandle,
    /// GPU textures for cached strip thumbnails, keyed by core cache entry key.
    thumb_images: HashMap<u64, Arc<RenderImage>>,
    /// Strip indices with a background decode in flight.
    pending_thumbs: HashSet<usize>,
    /// Strip indices whose decode failed or did not fit the cache (no retry loop).
    failed_thumbs: HashSet<usize>,
    /// Folder for which a scan is already in flight (prevents duplicate scans).
    strip_requested: Option<PathBuf>,
    /// Bumped for every new folder scan so stale async results are ignored.
    strip_epoch: u64,
    /// Prepared tile directory whose histogram is in flight (or already computed).
    histogram_requested: Option<PathBuf>,
    /// Bumped for every opened image so stale histogram results are ignored.
    histogram_epoch: u64,
    /// Scroll the selected thumbnail into view on the next frame.
    reveal_selection: bool,
    /// Window coordinates of the last mouse-down while dragging the canvas.
    drag_last: Option<Point<Pixels>>,
    /// Paths delivered via macOS LaunchServices / OS file association (`open -a`, Finder).
    os_open_paths: Option<Arc<std::sync::Mutex<Vec<PathBuf>>>>,
    focus_handle: FocusHandle,
}

impl ShellView {
    fn new(state: ShellState, cache: IngestCache, cx: &mut Context<Self>) -> Self {
        Self {
            state,
            cache,
            open_epoch: 0,
            opening_path: None,
            image: None,
            staging: Vec::new(),
            strip_scroll: ScrollHandle::new(),
            thumb_images: HashMap::new(),
            pending_thumbs: HashSet::new(),
            failed_thumbs: HashSet::new(),
            strip_requested: None,
            strip_epoch: 0,
            histogram_requested: None,
            histogram_epoch: 0,
            reveal_selection: false,
            drag_last: None,
            os_open_paths: None,
            focus_handle: cx.focus_handle(),
        }
    }

    fn dispatch(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if command == Command::Quit {
            cx.quit();
            return;
        }
        if self.state.apply(command) {
            if matches!(command, Command::PrevThumbnail | Command::NextThumbnail) {
                self.reveal_selection = true;
                if let Some(path) = self.state.selected_thumbnail_path() {
                    self.request_open(path, cx);
                }
            }
            if self.state.needs_render()
                && let Some(dirty) = self.state.render_frame()
            {
                self.upload(dirty, window);
            }
            cx.notify();
        }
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
        self.open_epoch = self.open_epoch.wrapping_add(1);
        let epoch = self.open_epoch;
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
                    ingest_first_frame(&first_path, &first_cache, profile)
                        .map_err(|err| err.to_string())
                })
                .await;
            match first {
                Ok(IngestFirstFrame::Cached { info, prepared }) => {
                    this.update(cx, |view, cx| {
                        if view.open_epoch != epoch {
                            return;
                        }
                        view.state.install_prepared(*prepared, info);
                        view.opening_path = None;
                        view.reveal_selection = true;
                        view.spawn_exif(path.clone(), epoch, cx);
                        cx.notify();
                    })
                    .ok();
                }
                Ok(IngestFirstFrame::Preview {
                    info,
                    fingerprint,
                    preview,
                }) => {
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
                    let prep_path = path.clone();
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
                                cx.notify();
                            }
                            Err(err) => {
                                view.state.set_open_error(Some(err));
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

    /// Hands the dirty region of the core framebuffer to GPUI as a `RenderImage`
    /// (RGBA → BGRA byte swap, the channel order GPUI's image cache expects).
    ///
    /// Only rows inside `dirty` are converted; idle frames never reach this function.
    /// GPUI 0.2.2 `RenderImage` is immutable (no partial texture update), so the staged
    /// frame is cloned into a fresh image and the previous texture is dropped.
    fn upload(&mut self, dirty: PixelRect, window: &mut Window) {
        let (width, height) = (
            self.state.framebuffer.width(),
            self.state.framebuffer.height(),
        );
        if width == 0 || height == 0 {
            return;
        }
        let stride = width as usize * 4;
        let total = stride * height as usize;
        if self.staging.len() != total {
            self.staging.resize(total, 0);
        }
        let fb = self.state.framebuffer.rgba();
        for y in dirty.y0..dirty.y1 {
            let start = y as usize * stride + dirty.x0 as usize * 4;
            let end = y as usize * stride + dirty.x1 as usize * 4;
            let dst = &mut self.staging[start..end];
            dst.copy_from_slice(&fb[start..end]);
            for px in dst.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        let pixels = self.staging.clone();
        let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixels)
            .expect("framebuffer size matches dimensions");
        let new_image = Arc::new(RenderImage::new(vec![Frame::new(buffer)]));
        // GPUI keeps one GPU texture per RenderImage id; drop the previous frame's entry.
        if let Some(old) = self.image.replace(new_image) {
            let _ = window.drop_image(old);
        }
    }

    fn strip_viewport_width(win_w: f32) -> f32 {
        (win_w - theme::THUMBNAIL_LABEL_WIDTH - theme::THUMBNAIL_PADDING * 2.0 - theme::SPACE_3)
            .max(1.0)
    }

    fn strip_extent() -> f32 {
        theme::THUMBNAIL_SIZE + theme::THUMBNAIL_GAP
    }

    /// Loads the folder index in the background, keeps the selected thumbnail visible,
    /// prunes GPU textures for evicted cache entries and starts decodes for the visible
    /// window only. Runs once per rendered frame.
    fn update_thumbnails(&mut self, window: &mut Window, cx: &mut Context<Self>, win_w: f32) {
        if let Some(dir) = self.state.folder().map(Path::to_path_buf)
            && self.state.strip().is_none()
            && !self.state.strip_error()
            && self.strip_requested.as_deref() != Some(dir.as_path())
        {
            self.strip_requested = Some(dir.clone());
            self.strip_epoch = self.strip_epoch.wrapping_add(1);
            let epoch = self.strip_epoch;
            self.pending_thumbs.clear();
            self.failed_thumbs.clear();
            let px = self.state.thumbnail_px();
            let quota = self.state.thumbnail_quota_bytes();
            let task = cx.spawn(async move |this, cx| {
                let opened = cx
                    .background_executor()
                    .spawn(async move {
                        ThumbnailStrip::open(&dir, px, quota).map_err(|err| err.to_string())
                    })
                    .await;
                this.update(cx, |view, cx| {
                    if view.strip_epoch != epoch {
                        return;
                    }
                    view.strip_requested = None;
                    match opened {
                        Ok(strip) => {
                            view.state.install_strip(strip);
                            view.reveal_selection = true;
                        }
                        Err(_) => view.state.mark_strip_error(),
                    }
                    cx.notify();
                })
                .ok();
            });
            task.detach();
        }

        let viewport_w = Self::strip_viewport_width(win_w);
        let extent = Self::strip_extent();

        if self.reveal_selection {
            if let Some(strip) = self.state.strip()
                && let Some(index) = strip.selected()
            {
                let offset = -self.strip_scroll.offset().x.to_f64() as f32;
                let item_left = index as f32 * extent;
                let item_right = item_left + theme::THUMBNAIL_SIZE;
                let max_scroll = (strip.len() as f32 * extent - viewport_w).max(0.0);
                let target = if item_left < offset {
                    item_left
                } else if item_right > offset + viewport_w {
                    (item_right + theme::THUMBNAIL_GAP - viewport_w).max(0.0)
                } else {
                    offset
                };
                self.strip_scroll
                    .set_offset(point(px(-target.clamp(0.0, max_scroll)), px(0.0)));
            }
            self.reveal_selection = false;
        }

        // GPUI textures follow core cache entries; evicted or cleared entries drop theirs.
        let live: HashSet<u64> = self
            .state
            .strip()
            .map(|strip| strip.live_keys().into_iter().collect())
            .unwrap_or_default();
        let stale: Vec<u64> = self
            .thumb_images
            .keys()
            .copied()
            .filter(|key| !live.contains(key))
            .collect();
        for key in stale {
            if let Some(old) = self.thumb_images.remove(&key) {
                let _ = window.drop_image(old);
            }
        }

        let (range, thumb_px) = {
            let Some(strip) = self.state.strip() else {
                return;
            };
            let offset = -self.strip_scroll.offset().x.to_f64() as f32;
            (
                strip.visible_range(offset, viewport_w, extent, STRIP_OVERSCAN),
                strip.thumb_px(),
            )
        };

        for index in range {
            if let Some(key) = self.state.strip().and_then(|strip| strip.entry_key(index)) {
                if !self.thumb_images.contains_key(&key) {
                    let cached = self.state.strip_mut().and_then(|strip| {
                        strip.cached(index).map(|(key, image)| {
                            (key, image.width, image.height, image.rgba.clone())
                        })
                    });
                    if let Some((key, width, height, mut pixels)) = cached {
                        for pixel in pixels.as_chunks_mut::<4>().0 {
                            pixel.swap(0, 2);
                        }
                        if let Some(buffer) =
                            ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixels)
                        {
                            self.thumb_images
                                .insert(key, Arc::new(RenderImage::new(vec![Frame::new(buffer)])));
                        }
                    }
                }
                continue;
            }
            if self.pending_thumbs.contains(&index) || self.failed_thumbs.contains(&index) {
                continue;
            }
            let Some(path) = self.state.strip().and_then(|strip| strip.path(index)) else {
                continue;
            };
            self.pending_thumbs.insert(index);
            let epoch = self.strip_epoch;
            let task = cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        thumbnail_rgba(&path, thumb_px, DecodeLimits::default())
                            .map_err(|err| err.to_string())
                    })
                    .await;
                this.update(cx, |view, cx| {
                    if view.strip_epoch != epoch {
                        return;
                    }
                    view.pending_thumbs.remove(&index);
                    match decoded {
                        Ok(image) => {
                            let stored = view.state.strip_mut().and_then(|strip| {
                                (strip.thumb_px() == thumb_px)
                                    .then(|| strip.store_thumbnail(index, image))
                                    .flatten()
                            });
                            if stored.is_none() {
                                // A size change is retried on the next frame; a decode that
                                // cannot fit the quota is not.
                                if view
                                    .state
                                    .strip()
                                    .is_some_and(|strip| strip.thumb_px() == thumb_px)
                                {
                                    view.failed_thumbs.insert(index);
                                }
                            }
                        }
                        Err(_) => {
                            view.failed_thumbs.insert(index);
                        }
                    }
                    cx.notify();
                })
                .ok();
            });
            task.detach();
        }
    }

    /// Computes the histogram from prepared tiles on the background executor so a large
    /// image never delays its first frame. Stale results are discarded via `histogram_epoch`.
    fn update_histogram(&mut self, cx: &mut Context<Self>) {
        let Some((dir, grid, quota)) = self.state.histogram_source() else {
            if self.histogram_requested.is_some() {
                self.histogram_requested = None;
                self.histogram_epoch = self.histogram_epoch.wrapping_add(1);
            }
            return;
        };
        if self.histogram_requested.as_deref() == Some(dir.as_path())
            && self.state.histogram.is_some()
        {
            return;
        }
        self.histogram_requested = Some(dir.clone());
        self.histogram_epoch = self.histogram_epoch.wrapping_add(1);
        let epoch = self.histogram_epoch;
        let task = cx.spawn(async move |this, cx| {
            let computed = cx
                .background_executor()
                .spawn(
                    async move { histogram_tiles(&dir, grid, quota, 1).map_err(|e| e.to_string()) },
                )
                .await;
            this.update(cx, |view, cx| {
                if view.histogram_epoch != epoch {
                    return;
                }
                if let Ok(hist) = computed {
                    view.state.set_histogram(hist);
                    cx.notify();
                }
            })
            .ok();
        });
        task.detach();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let command = Command::from_key(event.keystroke.key.as_str()).or_else(|| {
            event
                .keystroke
                .key_char
                .as_deref()
                .and_then(Command::from_key)
        });
        if let Some(command) = command {
            self.dispatch(command, window, cx);
        }
    }

    fn on_canvas_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window);
        self.drag_last = Some(event.position);
    }

    fn on_window_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.drag_last = None;
    }

    fn on_canvas_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta_y = match event.delta {
            ScrollDelta::Pixels(p) => p.y.to_f64() as f32,
            ScrollDelta::Lines(p) => p.y,
        };
        // macOS delivers trackpad magnification as a ctrl-modified scroll wheel event.
        let pinch = event.modifiers.control;
        let factor = zoom_factor_from_scroll(delta_y, event.delta.precise(), pinch);
        let anchor = (
            event.position.x.to_f64() as f32,
            (event.position.y - px(theme::TITLEBAR_HEIGHT)).to_f64() as f32,
        );
        if self.state.zoom_at_pointer(factor, anchor) {
            cx.notify();
        }
    }

    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, subtitle) = match &self.state.info {
            Some(info) => (
                file_name(&info.path),
                format!("{} × {} · {}", info.width, info.height, info.format),
            ),
            None => ("秒看".to_string(), "未打开图片".to_string()),
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(theme::TITLEBAR_HEIGHT))
            .flex_shrink_0()
            .bg(rgb(theme::BG_PANEL))
            .border_b_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .pl(px(theme::TRAFFIC_LIGHT_INSET))
            .pr(px(theme::SPACE_4))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_3))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(self.toolbar_button("fit", "适应", Command::Fit, cx))
                    .child(self.toolbar_button("actual", "1:1", Command::ActualSize, cx))
                    .child(self.toolbar_button("zoom-out", "−", Command::ZoomOut, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(theme::ZOOM_VALUE_WIDTH))
                            .text_size(px(theme::TYPE_CAPTION))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{}%", self.state.zoom_percent())),
                    )
                    .child(self.toolbar_button("zoom-in", "+", Command::ZoomIn, cx))
                    .child(self.toolbar_button("rotate", "旋转", Command::RotateCw, cx))
                    .child(self.toolbar_button(
                        "toggle-sidebar",
                        if self.state.sidebar_visible() {
                            "收起信息"
                        } else {
                            "信息"
                        },
                        Command::ToggleSidebar,
                        cx,
                    )),
            )
    }

    fn toolbar_button(
        &self,
        id: &'static str,
        label: &'static str,
        command: Command,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(theme::BG_CONTROL))
            .border_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(theme::TEXT_SECONDARY))
            .hover(|style| style.bg(rgb(theme::STATE_HOVER)))
            .active(|style| style.bg(rgb(theme::STATE_PRESSED)))
            .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                this.dispatch(command, window, cx);
            }))
            .child(label)
    }

    fn canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement =
            match &self.image {
                Some(image) => div()
                    .size_full()
                    .child(img(image.clone()).size_full().object_fit(ObjectFit::Fill))
                    .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_TITLE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(if self.state.open_error().is_some() {
                                "无法打开图片"
                            } else {
                                "秒看"
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(420.0))
                            .text_size(px(theme::TYPE_BODY))
                            .text_color(rgb(theme::TEXT_TERTIARY_ACCESSIBLE))
                            .child(self.state.open_error().map(str::to_string).unwrap_or_else(
                                || "没有打开图片 — 使用 peekaboo view <图片> 打开".to_string(),
                            )),
                    )
                    .into_any_element(),
            };

        let mut canvas = div()
            .relative()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .bg(rgb(theme::BG_CANVAS))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_canvas_mouse_down))
            .on_scroll_wheel(cx.listener(Self::on_canvas_scroll_wheel))
            .child(content);

        if let Some(info) = &self.state.info {
            canvas = canvas.child(
                div()
                    .absolute()
                    .top(px(theme::CANVAS_OVERLAY_INSET))
                    .left(px(theme::CANVAS_OVERLAY_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(theme::CONTROL_MD))
                    .px(px(theme::SPACE_3))
                    .rounded_md()
                    .bg(rgb(theme::BG_PANEL))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "{} × {} · {} · {}",
                        info.width,
                        info.height,
                        info.format,
                        format_bytes(info.bytes)
                    )),
            );
        }
        if self.state.is_preview_only() {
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
                    .bg(rgb(theme::BG_PANEL))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child("预览 · 正在准备高清瓦片…"),
            );
        }

        canvas.child(
            div()
                .absolute()
                .bottom(px(theme::CANVAS_OVERLAY_INSET))
                .left(px(theme::CANVAS_OVERLAY_INSET))
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(theme::TEXT_TERTIARY_ACCESSIBLE))
                .child("拖拽平移 · 滚轮/捏合缩放 · 方向键平移 · [ ] 缩略图 · 空格 适应 · 1 实际大小 · R 旋转 · Esc 关闭"),
        )
    }

    fn sidebar(&self) -> impl IntoElement {
        let info_body: AnyElement = match &self.state.info {
            Some(info) => div()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_2))
                .child(info_row(
                    "尺寸",
                    format!("{} × {}", info.width, info.height),
                ))
                .child(info_row("格式", info.format.clone()))
                .child(info_row("大小", format_bytes(info.bytes)))
                .child(info_row("色彩", info.color_type.clone()))
                .into_any_element(),
            None => div()
                .text_size(px(theme::TYPE_BODY))
                .text_color(rgb(theme::TEXT_TERTIARY_ACCESSIBLE))
                .child("未打开图片")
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
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{:.1} MB", self.state.framebuffer_mb())),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(theme::TEXT_TERTIARY))
                            .child(format!("上限 {} MB", budget.total_mb)),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "瓦片缓存 {} MB · 缩略图缓存 {} MB",
                        budget.tile_cache_mb, budget.thumbnail_cache_mb
                    )),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "解码缓冲 {} MB · 界面外壳 {} MB",
                        budget.decode_buffers_mb, budget.ui_shell_mb
                    )),
            );
        if let Some(stats) = self.state.thumbnail_cache_stats() {
            budget_body = budget_body.child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(theme::TEXT_TERTIARY))
                    .child(format!(
                        "缩略图已缓存 {} 张 · {:.1} / {} MB",
                        stats.entries,
                        stats.used_bytes as f64 / (1024.0 * 1024.0),
                        stats.quota_bytes / (1024 * 1024)
                    )),
            );
        }

        let shortcut_rows = SHORTCUTS.iter().map(|shortcut| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(theme::TYPE_BODY))
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(shortcut.label),
                )
                .child(keycap(shortcut.key))
        });

        let mut sections: Vec<AnyElement> = vec![section("图像信息", info_body).into_any_element()];
        if let Some(exif) = self.state.exif() {
            let rows = exif
                .entries
                .iter()
                .take(12)
                .map(|entry| info_row(entry.name.clone(), entry.value.clone()));
            sections.push(
                section(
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
            sections.push(section("直方图", histogram_body(hist)).into_any_element());
        }
        if self.state.show_debug() {
            sections.push(section("内存预算", budget_body).into_any_element());
        }
        sections.push(
            section(
                "快捷键",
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
            .bg(rgb(theme::BG_PANEL))
            .border_l_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .p(px(theme::SPACE_4))
            .gap(px(theme::SPACE_5))
            .children(sections)
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .size(px(theme::STATUS_DOT))
                            .rounded_full()
                            .bg(rgb(theme::STATUS_OK)),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(theme::TEXT_TERTIARY))
                            .child("只读模式 · AI 侧车未启用"),
                    ),
            )
    }

    fn thumbnail_strip(&self, cx: &mut Context<Self>, win_w: f32) -> impl IntoElement {
        let strip = self.state.strip();
        let (count, empty_hint) = match strip {
            Some(strip) if !strip.is_empty() => (
                match strip.selected() {
                    Some(index) => format!("{} / {}", index + 1, strip.len()),
                    None => format!("0 / {}", strip.len()),
                },
                None,
            ),
            Some(_) => ("0 / 0".to_string(), None),
            None if self.state.strip_error() => ("0 / 0".to_string(), Some("无法读取文件夹")),
            None if self.state.folder().is_some() => ("0 / 0".to_string(), Some("读取文件夹…")),
            None => (
                "0 / 0".to_string(),
                Some("使用 --folder DIR 打开图片文件夹"),
            ),
        };

        let label = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_1))
            .w(px(theme::THUMBNAIL_LABEL_WIDTH))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(theme::TEXT_TERTIARY))
                    .child("缩略图"),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(theme::TEXT_TERTIARY))
                    .child(count),
            );

        let viewport_w = Self::strip_viewport_width(win_w);
        let extent = Self::strip_extent();
        let body: AnyElement = match strip {
            Some(strip) if !strip.is_empty() => {
                let offset = -self.strip_scroll.offset().x.to_f64() as f32;
                let range = strip.visible_range(offset, viewport_w, extent, STRIP_OVERSCAN);
                let total_w = strip.len() as f32 * extent;
                let selected = strip.selected();
                let mut items: Vec<AnyElement> = Vec::new();
                for index in range {
                    let image = strip
                        .entry_key(index)
                        .and_then(|key| self.thumb_images.get(&key).cloned());
                    let is_selected = selected == Some(index);
                    let thumb: AnyElement = match image {
                        Some(image) => div()
                            .size_full()
                            .rounded(px(theme::RADIUS_SM))
                            .overflow_hidden()
                            .child(img(image).size_full().object_fit(ObjectFit::Cover))
                            .into_any_element(),
                        None => div()
                            .size_full()
                            .rounded(px(theme::RADIUS_SM))
                            .bg(rgb(theme::BG_CONTROL))
                            .into_any_element(),
                    };
                    items.push(
                        div()
                            .id(("thumb", index))
                            .absolute()
                            .left(px(index as f32 * extent))
                            .top(px(
                                (theme::THUMBNAIL_STRIP_HEIGHT - theme::THUMBNAIL_SIZE) / 2.0
                            ))
                            .size(px(theme::THUMBNAIL_SIZE))
                            .rounded(px(theme::RADIUS_SM))
                            .border_2()
                            .border_color(rgb(if is_selected {
                                theme::ACCENT
                            } else {
                                theme::BG_PANEL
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
                            .child(thumb)
                            .into_any_element(),
                    );
                }
                div()
                    .id("thumbnail-strip-scroll")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .h_full()
                    .min_w(px(0.0))
                    .overflow_x_scroll()
                    .track_scroll(&self.strip_scroll)
                    .child(
                        div()
                            .relative()
                            .h_full()
                            .w(px(total_w.max(viewport_w)))
                            .flex_shrink_0()
                            .children(items),
                    )
                    .into_any_element()
            }
            _ => div()
                .flex()
                .flex_1()
                .h_full()
                .items_center()
                .min_w(px(0.0))
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(theme::TEXT_TERTIARY))
                .child(empty_hint.unwrap_or("没有图片"))
                .into_any_element(),
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::SPACE_3))
            .w_full()
            .h(px(theme::THUMBNAIL_STRIP_HEIGHT))
            .flex_shrink_0()
            .bg(rgb(theme::BG_PANEL))
            .border_t_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .px(px(theme::THUMBNAIL_PADDING))
            .child(label)
            .child(body)
    }
}

impl Drop for ShellView {
    fn drop(&mut self) {
        let _ = self.cache.remove_ephemeral();
    }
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

/// Converts a `file://` URL (as delivered by macOS LaunchServices) into a local path.
/// Percent-encoded bytes are decoded so spaces and non-ASCII filenames work.
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path_part = match rest.find('/') {
        Some(idx) => &rest[idx..],
        None => return None,
    };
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

impl Render for ShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let scale = window.scale_factor();
        let viewport = window.viewport_size();
        let win_w = viewport.width.to_f64() as f32;
        let win_h = viewport.height.to_f64() as f32;
        let sidebar_w = if self.state.sidebar_visible() {
            theme::SIDEBAR_INFO_WIDTH
        } else {
            0.0
        };
        let canvas_w = (win_w - sidebar_w).max(1.0);
        let canvas_h = (win_h - theme::TITLEBAR_HEIGHT - theme::THUMBNAIL_STRIP_HEIGHT).max(1.0);
        let fb_w = (canvas_w * scale).round().max(1.0) as u32;
        let fb_h = (canvas_h * scale).round().max(1.0) as u32;
        self.state.set_canvas(fb_w, fb_h, scale);
        if self.state.needs_render()
            && let Some(dirty) = self.state.render_frame()
        {
            self.upload(dirty, window);
        }
        self.update_thumbnails(window, cx, win_w);
        self.update_histogram(cx);

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BG_APP))
            .font_family(theme::FONT_UI)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::on_window_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_window_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_window_mouse_up))
            .child(self.titlebar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .child(self.canvas(cx))
                    .child(if self.state.sidebar_visible() {
                        self.sidebar().into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            )
            .child(self.thumbnail_strip(cx, win_w))
    }
}

fn section(title: &'static str, body: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .text_size(px(theme::TYPE_CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(theme::TEXT_TERTIARY))
                .child(title),
        )
        .child(body)
}

/// Four 32-bucket channel rows (R/G/B/Y) scaled to the largest bucket, plus the
/// sampled-pixel count and peak tile-cache residency from the core histogram.
fn histogram_body(hist: &Histogram) -> impl IntoElement {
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
        ("R", &red, theme::HIST_RED),
        ("G", &green, theme::HIST_GREEN),
        ("B", &blue, theme::HIST_BLUE),
        ("Y", &luma, theme::HIST_LUMA),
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
                        .text_color(rgb(theme::TEXT_TERTIARY))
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
                .text_color(rgb(theme::TEXT_TERTIARY))
                .child(format!(
                    "{} 像素 · 峰值 {:.1} MB",
                    hist.sampled_pixels,
                    hist.peak_bytes as f64 / (1024.0 * 1024.0)
                )),
        )
}

fn info_row(label: impl Into<String>, value: String) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(theme::TYPE_BODY))
                .text_color(rgb(theme::TEXT_SECONDARY))
                .child(label.into()),
        )
        .child(
            div()
                .text_size(px(theme::TYPE_BODY))
                .font_family(theme::FONT_MONO)
                .text_color(rgb(theme::TEXT_PRIMARY))
                .child(value),
        )
}

fn keycap(key: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(theme::CONTROL_XS))
        .px(px(theme::SPACE_2))
        .rounded_sm()
        .bg(rgb(theme::BG_CONTROL))
        .border_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .text_size(px(theme::TYPE_MICRO))
        .font_family(theme::FONT_MONO)
        .text_color(rgb(theme::TEXT_SECONDARY))
        .child(key)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_to_path_decodes_percent_escapes_and_rejects_non_file_urls() {
        assert_eq!(
            file_url_to_path("file:///tmp/my%20photo%20%E4%B8%AD.png"),
            Some(PathBuf::from("/tmp/my photo 中.png"))
        );
        assert_eq!(file_url_to_path("https://example.com/a.png"), None);
        assert_eq!(file_url_to_path("file://localhost"), None);
    }
}
