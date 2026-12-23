// M0.5b GPUI viewer spike: the M0.5 canvas / tile cache / viewport code ported to GPUI.
//
// The software renderer paints into our own RGBA framebuffer (`SoftwareCanvas`); the
// GPUI shell only displays that framebuffer (`RenderImage` -> `img()`) and forwards
// input. CLI mirrors the CPUI spike so the same assets and benchmark commands work.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, RenderImage, ScrollDelta, ScrollWheelEvent, Window,
    WindowBounds, WindowOptions, div, img, point, prelude::*, px, size,
};
use image::{Frame, ImageBuffer, Rgba};
use m05b_gpui::canvas::{DEFAULT_CACHE_QUOTA_BYTES, SoftwareCanvas, TileCache};
use m05b_gpui::prep::{self, Manifest};
use m05b_gpui::viewport::Viewport;
use serde::Serialize;

#[derive(Debug, Clone)]
struct CliArgs {
    gen_jpeg: Option<PathBuf>,
    width: u32,
    height: u32,
    prepare: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    bench: bool,
    pattern: bool,
    fullscreen: bool,
    frames: usize,
    warmup: usize,
    zoom: f32,
    out: PathBuf,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            gen_jpeg: None,
            width: 8688,
            height: 5792,
            prepare: None,
            cache_dir: None,
            bench: false,
            pattern: false,
            fullscreen: false,
            frames: 600,
            warmup: 30,
            zoom: 3.0,
            out: PathBuf::from("m05b-bench.json"),
        }
    }
}

fn parse_args() -> Result<CliArgs, Box<dyn Error>> {
    let mut a = CliArgs::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut next = || {
            it.next()
                .ok_or_else(|| format!("missing value after {arg}"))
        };
        match arg.as_str() {
            "--gen-jpeg" => a.gen_jpeg = Some(PathBuf::from(next()?)),
            "--width" => a.width = next()?.parse()?,
            "--height" => a.height = next()?.parse()?,
            "--prepare" => a.prepare = Some(PathBuf::from(next()?)),
            "--cache-dir" => a.cache_dir = Some(PathBuf::from(next()?)),
            "--bench" => a.bench = true,
            "--pattern" => a.pattern = true,
            "--fullscreen" => a.fullscreen = true,
            "--frames" => a.frames = next()?.parse()?,
            "--warmup" => a.warmup = next()?.parse()?,
            "--zoom" => a.zoom = next()?.parse()?,
            "--out" => a.out = PathBuf::from(next()?),
            "--help" | "-h" => {
                println!(
                    "gpui_viewer spike (M0.5b)\n\
                     --gen-jpeg PATH [--width W] [--height H]\n\
                     --prepare JPEG --cache-dir DIR\n\
                     [--cache-dir DIR | --pattern] [--bench] [--fullscreen] [--frames N] [--warmup N] [--zoom Z] [--out JSON]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    Ok(a)
}

#[derive(Debug, Serialize)]
struct BenchReport {
    kind: &'static str,
    shell: &'static str,
    gpui_version: &'static str,
    os: String,
    arch: String,
    source_file: Option<String>,
    image_w: u32,
    image_h: u32,
    scale_factor: f32,
    canvas_w: u32,
    canvas_h: u32,
    zoom_logical: f32,
    pixels_per_image: f32,
    warmup_frames: usize,
    measured_frames: usize,
    render_ms_p50: f64,
    render_ms_p95: f64,
    render_ms_p99: f64,
    render_ms_max: f64,
    upload_ms_p50: f64,
    upload_ms_p95: f64,
    frame_interval_ms_p50: f64,
    frame_interval_ms_p95: f64,
    first_frame_ms: f64,
    cache_quota_mb: f64,
    cache_peak_mb: f64,
    cache_evictions: u64,
    cache_hits: u64,
    cache_misses: u64,
    overview_mb: f64,
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

struct Viewer {
    start: Instant,
    args: CliArgs,
    viewport: Viewport,
    canvas: SoftwareCanvas,
    manifest: Option<Manifest>,
    overview_rgba: Option<Vec<u8>>,
    cache: Option<TileCache>,
    image: Option<Arc<RenderImage>>,
    focus_handle: FocusHandle,
    scale_factor: f32,
    viewport_logical: (f32, f32),
    last_fb: (u32, u32),
    dirty: bool,
    zoom_initialized: bool,
    dragging: bool,
    last_ptr: Option<(f32, f32)>,
    bench_step: usize,
    render_ms: Vec<f64>,
    upload_ms: Vec<f64>,
    frame_intervals_ms: Vec<f64>,
    last_measured_start: Option<Instant>,
    first_frame_ms: Option<f64>,
    finished: bool,
}

impl Viewer {
    fn new(args: CliArgs, start: Instant, cx: &mut Context<Self>) -> Result<Self, Box<dyn Error>> {
        let (manifest, overview_rgba, cache, viewport) = if let Some(dir) = &args.cache_dir {
            let manifest = Manifest::load(dir)?;
            let overview = image::open(dir.join(&manifest.overview_file))?
                .into_rgba8()
                .into_vec();
            let vp = Viewport::new(manifest.image_w, manifest.image_h);
            let cache = TileCache::new(dir.clone(), DEFAULT_CACHE_QUOTA_BYTES);
            (Some(manifest), Some(overview), Some(cache), vp)
        } else {
            (None, None, None, Viewport::new(4096, 3072))
        };
        Ok(Self {
            start,
            args,
            viewport,
            canvas: SoftwareCanvas::new(),
            manifest,
            overview_rgba,
            cache,
            image: None,
            focus_handle: cx.focus_handle(),
            scale_factor: 1.0,
            viewport_logical: (1280.0, 800.0),
            last_fb: (0, 0),
            dirty: true,
            zoom_initialized: false,
            dragging: false,
            last_ptr: None,
            bench_step: 0,
            render_ms: Vec::new(),
            upload_ms: Vec::new(),
            frame_intervals_ms: Vec::new(),
            last_measured_start: None,
            first_frame_ms: None,
            finished: false,
        })
    }

    fn image_dims(&self) -> (u32, u32) {
        self.manifest
            .as_ref()
            .map_or((4096, 3072), |m| (m.image_w, m.image_h))
    }

    fn fit_zoom(&self) -> f32 {
        let (iw, ih) = self.image_dims();
        self.viewport.fit_zoom(
            iw,
            ih,
            self.last_fb.0.max(1),
            self.last_fb.1.max(1),
            self.scale_factor,
        )
    }

    fn clamp_center(&mut self) {
        let (iw, ih) = self.image_dims();
        self.viewport.clamp_center(iw, ih);
    }

    /// Paints one frame with our software renderer into the framebuffer. Returns ms.
    fn render_now(&mut self, fb_w: u32, fb_h: u32) -> f64 {
        let t0 = Instant::now();
        if let (Some(m), Some(ov), Some(cache)) =
            (&self.manifest, &self.overview_rgba, &mut self.cache)
        {
            let _ = self.canvas.render_image(
                (fb_w, fb_h),
                &self.viewport,
                self.scale_factor,
                m,
                ov,
                cache,
            );
        } else {
            self.canvas
                .render_pattern(fb_w, fb_h, &self.viewport, self.scale_factor);
        }
        self.last_fb = (fb_w, fb_h);
        t0.elapsed().as_secs_f64() * 1000.0
    }

    /// Hands the framebuffer to GPUI as a `RenderImage` (RGBA -> BGRA byte swap, which is
    /// the order GPUI's image cache expects).
    fn upload_frame(&mut self, window: &mut Window) {
        if self.canvas.width() == 0 || self.canvas.height() == 0 {
            return;
        }
        let t0 = Instant::now();
        let (w, h, mut rgba) = self.canvas.take_frame();
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(w, h, rgba)
            .expect("framebuffer size matches dimensions");
        let new_image = Arc::new(RenderImage::new(vec![Frame::new(buffer)]));
        // GPUI keeps one GPU texture per RenderImage id in the window's sprite atlas;
        // drop the previous frame's entry or every frame leaks a full-size texture.
        if let Some(old) = self.image.replace(new_image) {
            let _ = window.drop_image(old);
        }
        if self.args.bench {
            self.upload_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }

    fn bench_frame(&mut self, fb_w: u32, fb_h: u32, window: &mut Window, cx: &mut Context<Self>) {
        let total = self.args.warmup + self.args.frames;
        let (iw, ih) = self.image_dims();
        if self.bench_step == 0 {
            self.viewport.zoom = self.args.zoom;
        }
        if self.bench_step >= self.args.warmup {
            let idx = (self.bench_step - self.args.warmup) as f32;
            self.viewport.zoom = self.args.zoom;
            // Same pan path as the CPUI spike (fractions of the image dimensions).
            self.viewport.center_x = iw as f32 * 0.5 + iw as f32 * 0.4142 * (idx * 0.012).sin();
            self.viewport.center_y = ih as f32 * 0.5 + ih as f32 * 0.3280 * (idx * 0.008).cos();
            let now = Instant::now();
            if let Some(prev) = self.last_measured_start {
                self.frame_intervals_ms
                    .push(now.duration_since(prev).as_secs_f64() * 1000.0);
            }
            self.last_measured_start = Some(now);
            let ms = self.render_now(fb_w, fb_h);
            self.upload_frame(window);
            self.render_ms.push(ms);
        } else {
            let _ = self.render_now(fb_w, fb_h);
            self.upload_frame(window);
        }
        self.bench_step += 1;
        if self.bench_step >= total {
            if !self.finished {
                self.finished = true;
                if let Err(err) = self.write_report(true) {
                    eprintln!("failed to write report: {err}");
                }
                cx.quit();
            }
        } else {
            // Keep the frame loop running: GPUI draws the next animation frame and
            // notifies this view, which calls render() again.
            window.request_animation_frame();
        }
    }

    fn write_report(&self, bench_mode: bool) -> Result<(), Box<dyn Error>> {
        let mut r = self.render_ms.clone();
        r.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut u = self.upload_ms.clone();
        u.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut intervals = self.frame_intervals_ms.clone();
        intervals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        let (iw, ih, source) = self
            .manifest
            .as_ref()
            .map(|m| (m.image_w, m.image_h, Some(m.source_file.clone())))
            .unwrap_or((4096, 3072, None));
        let cache_mb = self.cache.as_ref().map_or(0.0, |c| c.peak_mb());
        let ov_mb = self
            .overview_rgba
            .as_ref()
            .map_or(0.0, |v| v.len() as f64 / (1024.0 * 1024.0));

        let report = BenchReport {
            kind: if bench_mode {
                if self.args.pattern {
                    "pattern-pan-bench"
                } else {
                    "image-pan-bench"
                }
            } else {
                "manual"
            },
            shell: "gpui",
            gpui_version: "0.2.2",
            os: format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
            arch: std::env::consts::ARCH.to_string(),
            source_file: source,
            image_w: iw,
            image_h: ih,
            scale_factor: self.scale_factor,
            canvas_w: self.last_fb.0,
            canvas_h: self.last_fb.1,
            zoom_logical: self.viewport.zoom,
            pixels_per_image: self.viewport.pixels_per_image(self.scale_factor),
            warmup_frames: self.args.warmup,
            measured_frames: self.render_ms.len(),
            render_ms_p50: percentile(&r, 50.0),
            render_ms_p95: percentile(&r, 95.0),
            render_ms_p99: percentile(&r, 99.0),
            render_ms_max: r.last().copied().unwrap_or(0.0),
            upload_ms_p50: percentile(&u, 50.0),
            upload_ms_p95: percentile(&u, 95.0),
            frame_interval_ms_p50: percentile(&intervals, 50.0),
            frame_interval_ms_p95: percentile(&intervals, 95.0),
            first_frame_ms: self.first_frame_ms.unwrap_or(0.0),
            cache_quota_mb: DEFAULT_CACHE_QUOTA_BYTES as f64 / (1024.0 * 1024.0),
            cache_peak_mb: cache_mb,
            cache_evictions: self.cache.as_ref().map_or(0, |c| c.evictions),
            cache_hits: self.cache.as_ref().map_or(0, |c| c.hits),
            cache_misses: self.cache.as_ref().map_or(0, |c| c.misses),
            overview_mb: ov_mb,
        };
        if let Some(parent) = self.args.out.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.args.out, serde_json::to_string_pretty(&report)?)?;
        eprintln!("report written to {}", self.args.out.display());
        Ok(())
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragging = true;
        self.last_ptr = Some((
            event.position.x.to_f64() as f32,
            event.position.y.to_f64() as f32,
        ));
        cx.notify();
    }

    fn on_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.dragging = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pos = (
            event.position.x.to_f64() as f32,
            event.position.y.to_f64() as f32,
        );
        if self.dragging
            && event.pressed_button == Some(MouseButton::Left)
            && let Some((lx, ly)) = self.last_ptr
        {
            self.viewport.pan_by(pos.0 - lx, pos.1 - ly);
            self.clamp_center();
            self.dirty = true;
            cx.notify();
        }
        self.last_ptr = Some(pos);
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dy = match event.delta {
            ScrollDelta::Pixels(p) => p.y.to_f64() as f32 / 40.0,
            ScrollDelta::Lines(p) => p.y,
        };
        if dy.abs() < 0.001 {
            return;
        }
        let factor: f32 = if dy > 0.0 { 1.15 } else { 1.0 / 1.15 };
        let steps = (dy.abs().ln_1p() * 2.0).max(1.0);
        let old_zoom = self.viewport.zoom;
        let new_zoom = (old_zoom * factor.powf(steps * dy.signum())).clamp(0.03, 4.0);
        let local_x = event.position.x.to_f64() as f32 - self.viewport_logical.0 * 0.5;
        let local_y = event.position.y.to_f64() as f32 - self.viewport_logical.1 * 0.5;
        let anchor_x = self.viewport.center_x + local_x / old_zoom;
        let anchor_y = self.viewport.center_y + local_y / old_zoom;
        self.viewport.zoom = new_zoom;
        self.viewport.center_x = anchor_x - local_x / new_zoom;
        self.viewport.center_y = anchor_y - local_y / new_zoom;
        self.clamp_center();
        self.dirty = true;
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let pan = 40.0;
        match event.keystroke.key.as_ref() {
            "escape" => cx.quit(),
            "left" => {
                self.viewport.pan_by(pan, 0.0);
                self.dirty = true;
                cx.notify();
            }
            "right" => {
                self.viewport.pan_by(-pan, 0.0);
                self.dirty = true;
                cx.notify();
            }
            "up" => {
                self.viewport.pan_by(0.0, pan);
                self.dirty = true;
                cx.notify();
            }
            "down" => {
                self.viewport.pan_by(0.0, -pan);
                self.dirty = true;
                cx.notify();
            }
            "f1" => {
                self.viewport.zoom = self.fit_zoom();
                self.dirty = true;
                cx.notify();
            }
            "f2" => {
                self.viewport.zoom = 3.0;
                self.dirty = true;
                cx.notify();
            }
            _ => {}
        }
        self.clamp_center();
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.first_frame_ms.is_none() {
            self.first_frame_ms = Some(self.start.elapsed().as_secs_f64() * 1000.0);
        }
        let scale = window.scale_factor();
        let vp_size = window.viewport_size();
        let logical_w = vp_size.width.to_f64() as f32;
        let logical_h = vp_size.height.to_f64() as f32;
        let fb_w = (logical_w * scale).round().max(1.0) as u32;
        let fb_h = (logical_h * scale).round().max(1.0) as u32;
        self.scale_factor = scale;
        self.viewport_logical = (logical_w, logical_h);

        if self.args.bench {
            self.bench_frame(fb_w, fb_h, window, cx);
        } else {
            if self.last_fb != (fb_w, fb_h) {
                self.last_fb = (fb_w, fb_h);
                self.dirty = true;
            }
            // Fit only once the laid-out canvas has a real size (frame-1 rect can be
            // tiny; fitting there clamps to 0.02 and sticks — the CPUI spike's bug #1).
            if !self.zoom_initialized && logical_w >= 200.0 && logical_h >= 200.0 {
                self.viewport.zoom = self.fit_zoom();
                self.zoom_initialized = true;
                self.dirty = true;
            }
            if self.dirty {
                let _ = self.render_now(fb_w, fb_h);
                self.upload_frame(window);
                self.dirty = false;
            }
        }

        let content = match &self.image {
            Some(image) => div()
                .size_full()
                .child(img(image.clone()).size_full().object_fit(ObjectFit::Fill)),
            None => div().size_full(),
        };

        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(content)
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = parse_args()?;
    if let Some(jpeg) = &args.gen_jpeg {
        prep::generate_synthetic_jpeg(jpeg, args.width, args.height, 85)?;
        println!("generated synthetic JPEG: {}", jpeg.display());
        return Ok(());
    }
    if let Some(jpeg) = &args.prepare {
        let dir = args
            .cache_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("target/m05b-cache"));
        let m = prep::prepare_tiles(jpeg, &dir)?;
        println!(
            "prepared {}x{} tiles in {} (overview {}x{})",
            m.image_w,
            m.image_h,
            dir.display(),
            m.overview_w,
            m.overview_h
        );
        return Ok(());
    }

    let start = Instant::now();
    let full = args.fullscreen || args.bench;
    let viewer_args = args.clone();
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // Full-display path: GPUI 0.2.2 always creates titled windows and
        // toggle_fullscreen() does not enter macOS full screen here, so a titlebar-less
        // window covering the whole display is the closest borderless equivalent.
        let (window_bounds, titlebar) = if full {
            let display = cx.primary_display().map(|d| d.bounds()).unwrap_or_else(|| {
                Bounds::new(point(px(0.0), px(0.0)), size(px(1512.0), px(982.0)))
            });
            (WindowBounds::Windowed(display), None)
        } else {
            (
                WindowBounds::Windowed(Bounds::centered(None, size(px(1280.0), px(800.0)), cx)),
                Some(gpui::TitlebarOptions {
                    title: Some("Peekaboo M0.5b GPUI spike".into()),
                    ..Default::default()
                }),
            )
        };
        let args = viewer_args.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                titlebar,
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let viewer = Viewer::new(args, start, cx).expect("viewer init");
                    viewer.focus_handle.focus(window);
                    viewer
                })
            },
        )
        .unwrap();
        cx.activate(true);
    });
    Ok(())
}
