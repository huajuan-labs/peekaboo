mod canvas;
mod prep;
mod viewport;

use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

use canvas::{DEFAULT_CACHE_QUOTA_BYTES, SoftwareCanvas, TileCache};
use cpui::{App, Frame, Key, Options, Rect, Sizing, Ui};
use serde::Serialize;
use viewport::Viewport;

const TAG_CANVAS: u32 = 1;

#[derive(Debug)]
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
            out: PathBuf::from("m05-bench.json"),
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
                    "m05-cpui spike\n\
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
    cpui_version: &'static str,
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
    paint_ms_p50: f64,
    paint_ms_p95: f64,
    frame_interval_ms_p50: f64,
    frame_interval_ms_p95: f64,
    first_ui_ms: f64,
    first_paint_ms: f64,
    cache_quota_mb: f64,
    cache_peak_mb: f64,
    cache_evictions: u64,
    cache_hits: u64,
    cache_misses: u64,
    overview_mb: f64,
}

fn iw_of(m: &Option<prep::Manifest>) -> u32 {
    m.as_ref().map_or(4096, |m| m.image_w)
}

fn ih_of(m: &Option<prep::Manifest>) -> u32 {
    m.as_ref().map_or(3072, |m| m.image_h)
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

struct SpikeApp {
    start: Instant,
    args: CliArgs,
    viewport: Viewport,
    canvas: SoftwareCanvas,
    manifest: Option<prep::Manifest>,
    overview_rgba: Option<Vec<u8>>,
    cache: Option<TileCache>,
    revision: u64,
    dirty: bool,
    upload_needed: bool,
    last_rendered: Option<(u32, u32, Viewport, f32)>,
    zoom_initialized: bool,
    first_ui_ms: f64,
    first_paint_ms: Option<f64>,
    scale_factor: f32,
    last_rect: Rect,
    last_ptr: Option<(f32, f32)>,
    dragging: bool,
    bench_step: usize,
    frame_intervals_ms: Vec<f64>,
    render_ms: Vec<f64>,
    paint_ms: Vec<f64>,
    last_measured_start: Option<Instant>,
    finished: bool,
}

impl SpikeApp {
    fn load(args: CliArgs, start: Instant) -> Result<Self, Box<dyn Error>> {
        if let Some(dir) = &args.cache_dir {
            let manifest = prep::Manifest::load(dir)?;
            let overview = image::open(dir.join(&manifest.overview_file))?
                .into_rgba8()
                .into_vec();
            let vp = Viewport::new(manifest.image_w, manifest.image_h);
            let cache = TileCache::new(dir.clone(), DEFAULT_CACHE_QUOTA_BYTES);
            let mut app = Self::empty(args, vp, start);
            app.manifest = Some(manifest);
            app.overview_rgba = Some(overview);
            app.cache = Some(cache);
            return Ok(app);
        }
        let vp = Viewport::new(4096, 3072);
        Ok(Self::empty(args, vp, start))
    }

    fn empty(args: CliArgs, viewport: Viewport, start: Instant) -> Self {
        Self {
            start,
            args,
            viewport,
            canvas: SoftwareCanvas::new(),
            manifest: None,
            overview_rgba: None,
            cache: None,
            revision: 1,
            dirty: true,
            upload_needed: true,
            last_rendered: None,
            zoom_initialized: false,
            first_ui_ms: 0.0,
            first_paint_ms: None,
            scale_factor: 1.0,
            last_rect: Rect::new(0.0, 0.0, 1600.0, 1000.0),
            last_ptr: None,
            dragging: false,
            bench_step: 0,
            frame_intervals_ms: Vec::new(),
            render_ms: Vec::new(),
            paint_ms: Vec::new(),
            last_measured_start: None,
            finished: false,
        }
    }

    fn fit_zoom(&self) -> f32 {
        if let Some(m) = &self.manifest {
            self.viewport.fit_zoom(
                m.image_w,
                m.image_h,
                self.last_rect.w.max(1.0) as u32,
                self.last_rect.h.max(1.0) as u32,
                self.scale_factor,
            )
        } else {
            1.0
        }
    }

    fn render_now(&mut self) -> Result<f64, Box<dyn Error>> {
        let fw = self.last_rect.w.max(1.0);
        let fh = self.last_rect.h.max(1.0);
        let fb_w = (fw * self.scale_factor).round() as u32;
        let fb_h = (fh * self.scale_factor).round() as u32;
        // Unchanged frame: no re-render and no upload.
        let key = (fb_w, fb_h, self.viewport, self.scale_factor);
        if self.last_rendered == Some(key) {
            return Ok(0.0);
        }
        let t0 = Instant::now();
        if let (Some(m), Some(ov), Some(cache)) =
            (&self.manifest, &self.overview_rgba, &mut self.cache)
        {
            self.canvas.render_image(
                (fb_w, fb_h),
                &self.viewport,
                self.scale_factor,
                m,
                ov,
                cache,
            )?;
        } else {
            self.canvas
                .render_pattern(fb_w, fb_h, &self.viewport, self.scale_factor);
        }
        self.last_rendered = Some(key);
        self.upload_needed = true;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }

    fn write_report(&self, bench_mode: bool) -> Result<(), Box<dyn Error>> {
        let mut r = self.render_ms.clone();
        r.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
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

        let mut paints = self.paint_ms.clone();
        paints.sort_by(|a, b| a.partial_cmp(b).unwrap());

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
            cpui_version: "0.4.3",
            os: format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
            arch: std::env::consts::ARCH.to_string(),
            source_file: source,
            image_w: iw,
            image_h: ih,
            scale_factor: self.scale_factor,
            canvas_w: self.canvas.width(),
            canvas_h: self.canvas.height(),
            zoom_logical: self.viewport.zoom,
            pixels_per_image: self.viewport.pixels_per_image(self.scale_factor),
            warmup_frames: self.args.warmup,
            measured_frames: self.render_ms.len(),
            render_ms_p50: percentile(&r, 50.0),
            render_ms_p95: percentile(&r, 95.0),
            render_ms_p99: percentile(&r, 99.0),
            render_ms_max: r.last().copied().unwrap_or(0.0),
            paint_ms_p50: percentile(&paints, 50.0),
            paint_ms_p95: percentile(&paints, 95.0),
            frame_interval_ms_p50: percentile(&intervals, 50.0),
            frame_interval_ms_p95: percentile(&intervals, 95.0),
            first_ui_ms: self.first_ui_ms,
            first_paint_ms: self.first_paint_ms.unwrap_or(0.0),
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

    fn handle_input(&mut self, ui: &Ui<'_>, rect: Rect, hovered: bool) {
        let (iw, ih) = self
            .manifest
            .as_ref()
            .map(|m| (m.image_w, m.image_h))
            .unwrap_or((4096, 3072));
        let input = ui.input();
        if input.pressed && hovered {
            self.dragging = true;
            self.last_ptr = input.pointer;
        }
        if input.released {
            self.dragging = false;
        }
        if self.dragging
            && input.down
            && let (Some((px, py)), Some((lx, ly))) = (input.pointer, self.last_ptr)
        {
            self.viewport.pan_by(px - lx, py - ly);
            self.viewport.clamp_center(iw, ih);
            self.dirty = true;
        }
        self.last_ptr = input.pointer;

        if hovered && input.scroll.abs() > 0.001 {
            let factor: f32 = if input.scroll > 0.0 { 1.15 } else { 1.0 / 1.15 };
            let steps = (input.scroll.abs().ln_1p() * 2.0).max(1.0);
            let combined = factor.powf(steps * input.scroll.signum());
            self.viewport.zoom_at(combined, 0.03, 4.0);
            let new_zoom = self.viewport.zoom;
            if let Some((px, py)) = input.pointer {
                let local_x = px - rect.x - rect.w * 0.5;
                let local_y = py - rect.y - rect.h * 0.5;
                let anchor_x = self.viewport.center_x + local_x / self.viewport.zoom;
                let anchor_y = self.viewport.center_y + local_y / self.viewport.zoom;
                self.viewport.zoom = new_zoom;
                self.viewport.center_x = anchor_x - local_x / new_zoom;
                self.viewport.center_y = anchor_y - local_y / new_zoom;
                self.viewport.clamp_center(iw, ih);
                self.dirty = true;
            }
        }

        let key_pan = 40.0;
        if ui.key_pressed(Key::Left) {
            self.viewport.pan_by(key_pan, 0.0);
            self.dirty = true;
        }
        if ui.key_pressed(Key::Right) {
            self.viewport.pan_by(-key_pan, 0.0);
            self.dirty = true;
        }
        if ui.key_pressed(Key::Up) {
            self.viewport.pan_by(0.0, key_pan);
            self.dirty = true;
        }
        if ui.key_pressed(Key::Down) {
            self.viewport.pan_by(0.0, -key_pan);
            self.dirty = true;
        }
        if ui.key_pressed(Key::F1) {
            self.viewport.zoom = self.fit_zoom();
            self.dirty = true;
        }
        if ui.key_pressed(Key::F2) {
            self.viewport.zoom = 3.0;
            self.dirty = true;
        }
        self.viewport.clamp_center(iw, ih);
    }
}

impl App for SpikeApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.first_ui_ms == 0.0 {
            self.first_ui_ms = self.start.elapsed().as_secs_f64() * 1000.0;
        }
        self.scale_factor = ui.scale_factor();

        let title = if let Some(m) = &self.manifest {
            format!(
                "Peekaboo M0.5 CPUI spike | {}x{} | zoom {:.1}% | F1 fit, F2 300%, drag/scroll/arrows, Esc quit",
                m.image_w,
                m.image_h,
                self.viewport.zoom * 100.0
            )
        } else {
            "Peekaboo M0.5 CPUI spike - synthetic pattern | drag/scroll/arrows, Esc quit"
                .to_string()
        };
        ui.row().w_fill().px(10).py(6).children(|ui| {
            ui.text(title).muted();
        });

        let response = ui
            .custom_area(TAG_CANVAS, Sizing::FILL, Sizing::FILL)
            .opaque()
            .focusable()
            .revision(self.revision)
            .response();
        let rect = response.rect();
        if (rect.w - self.last_rect.w).abs() > 0.5 || (rect.h - self.last_rect.h).abs() > 0.5 {
            self.last_rect = rect;
            self.dirty = true;
        }
        if !self.zoom_initialized && !self.args.bench && rect.w >= 200.0 && rect.h >= 200.0 {
            self.viewport.zoom = self.viewport.fit_zoom(
                iw_of(&self.manifest),
                ih_of(&self.manifest),
                rect.w as u32,
                rect.h as u32,
                self.scale_factor,
            );
            self.zoom_initialized = true;
            self.dirty = true;
        }

        if ui.key_pressed(Key::Escape) {
            ui.quit();
            return;
        }

        if self.args.bench {
            let total_bench = self.args.warmup + self.args.frames;
            if self.bench_step == 0 {
                self.viewport.zoom = self.args.zoom;
            }
            if self.bench_step >= self.args.warmup {
                let idx = (self.bench_step - self.args.warmup) as f32;
                self.viewport.zoom = self.args.zoom;
                self.viewport.center_x = 4344.0 + 3600.0 * (idx * 0.012).sin();
                self.viewport.center_y = 2896.0 + 1900.0 * (idx * 0.008).cos();
                let now = Instant::now();
                if let Some(prev) = self.last_measured_start {
                    self.frame_intervals_ms
                        .push(now.duration_since(prev).as_secs_f64() * 1000.0);
                }
                self.last_measured_start = Some(now);
                let ms = self.render_now().unwrap_or(0.0);
                self.render_ms.push(ms);
            } else {
                let _ = self.render_now();
            }
            self.revision += 1;
            self.bench_step += 1;
            ui.request_repaint();

            if self.bench_step >= total_bench && !self.finished {
                self.finished = true;
                if let Err(err) = self.write_report(true) {
                    eprintln!("failed to write report: {err}");
                }
                ui.quit();
            }
            return;
        }

        self.handle_input(ui, rect, response.hovered());
        if self.dirty {
            let _ = self.render_now();
            self.dirty = false;
            self.revision += 1;
        }
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if tag != TAG_CANVAS {
            return;
        }
        if self.first_paint_ms.is_none() {
            self.first_paint_ms = Some(self.start.elapsed().as_secs_f64() * 1000.0);
        }
        let paint_start = Instant::now();
        if self.upload_needed && self.canvas.width() > 0 && self.canvas.height() > 0 {
            frame.pixels(
                (rect.x, rect.y),
                self.canvas.width(),
                self.canvas.height(),
                &self.canvas.rgba,
                rect,
            );
            self.upload_needed = false;
        }
        if self.args.bench && self.bench_step > self.args.warmup {
            self.paint_ms
                .push(paint_start.elapsed().as_secs_f64() * 1000.0);
        }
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
            .unwrap_or_else(|| PathBuf::from("target/m05-cache"));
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
    let bench = args.bench;
    let fullscreen = args.fullscreen || bench;
    let app = SpikeApp::load(args, start)?;
    let options = Options::new("Peekaboo M0.5 CPUI spike")
        .size(1600, 1000)
        .centered()
        .fullscreen(fullscreen);
    cpui::run(options, app)?;
    Ok(())
}
