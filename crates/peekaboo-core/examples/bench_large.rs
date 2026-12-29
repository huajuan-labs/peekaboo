//! Headless >100 MP benchmark harness (BENCH-05).
//!
//! Measures, on a very large source image (the deterministic 12000x9000 = 108 MP fixture
//! from `benches/gen_fixture.py`):
//!
//! * cold first frame: [`ingest_first_frame`] (inspect + content fingerprint + reduced
//!   preview decode) with a fresh ingest cache per run;
//! * tile preparation: [`IngestCache::prepare`] (streamed tiles + overview PNG);
//! * core pan (300 %) and anchored zoom render p50 / p95 / p99 through
//!   [`PreparedImage::render_dirty`].
//!
//! Pair with `benches/large_image.py` to also record process peak RSS and the GUI first
//! pixel, footprint and GUI frame p95 / p99.
//!
//! ```text
//! cargo run --release -p peekaboo-core --locked --example bench_large -- \
//!     target/fixtures/12000x9000.png --runs 3 --secs 3 \
//!     --out docs/benchmarks/bench-05-core.json
//! ```

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use peekaboo_core::viewport::{MAX_ZOOM, MIN_ZOOM};
use peekaboo_core::{
    Framebuffer, IngestCache, IngestFirstFrame, PreparedImage, Profile, SourceFingerprint,
    ThumbnailImage, Viewport, ingest_first_frame,
};

const SCALE_FACTOR: f32 = 2.0;
const CANVAS_LOGICAL: (f32, f32) = (1440.0, 856.0);

struct Args {
    source: PathBuf,
    runs: usize,
    secs: u64,
    out: Option<PathBuf>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let source = PathBuf::from(args.next().ok_or("missing SOURCE image argument")?);
    let mut parsed = Args {
        source,
        runs: 3,
        secs: 3,
        out: None,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--runs" => parsed.runs = value()?.parse().map_err(|_| "bad --runs")?,
            "--secs" => parsed.secs = value()?.parse().map_err(|_| "bad --secs")?,
            "--out" => parsed.out = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if parsed.runs == 0 {
        return Err("--runs must be at least 1".to_string());
    }
    if parsed.secs == 0 {
        return Err("--secs must be at least 1".to_string());
    }
    Ok(parsed)
}

fn median(values: &[f64]) -> f64 {
    let mut ordered = values.to_vec();
    ordered.sort_by(|a, b| a.total_cmp(b));
    let mid = ordered.len() / 2;
    if ordered.len() % 2 == 1 {
        ordered[mid]
    } else {
        (ordered[mid - 1] + ordered[mid]) / 2.0
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

struct RenderTimings {
    steps: u32,
    overview_steps: u32,
    max_resident_tiles: usize,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
}

impl RenderTimings {
    fn from_samples(
        mut durations: Vec<f64>,
        steps: u32,
        overview_steps: u32,
        max_resident_tiles: usize,
    ) -> Self {
        durations.sort_by(|a, b| a.total_cmp(b));
        Self {
            steps,
            overview_steps,
            max_resident_tiles,
            p50_ms: round3(percentile(&durations, 0.50)),
            p95_ms: round3(percentile(&durations, 0.95)),
            p99_ms: round3(percentile(&durations, 0.99)),
            max_ms: round3(durations.last().copied().unwrap_or(0.0)),
        }
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "steps": self.steps,
            "overview_steps": self.overview_steps,
            "max_resident_tiles": self.max_resident_tiles,
            "render_p50_ms": self.p50_ms,
            "render_p95_ms": self.p95_ms,
            "render_p99_ms": self.p99_ms,
            "render_max_ms": self.max_ms,
        })
    }
}

/// Synthetic 300 % pan sweep mirroring the GUI `--bench-pan` driver (M1-22) without a window.
fn run_pan(
    prepared: &mut PreparedImage,
    fb: &mut Framebuffer,
    secs: u64,
) -> Result<RenderTimings, Box<dyn Error>> {
    let grid = prepared.grid();
    let (fb_w, fb_h) = (fb.width(), fb.height());
    let mut viewport = Viewport::new(grid.image_w, grid.image_h);
    viewport.fit_bounded(
        grid.image_w,
        grid.image_h,
        fb_w,
        fb_h,
        SCALE_FACTOR,
        (MIN_ZOOM, MAX_ZOOM),
    );
    // Let the fit view settle, then jump to 300 % like the GUI pan driver.
    prepared.render_dirty(fb, &viewport, SCALE_FACTOR);
    fb.take_dirty_rect();
    let current = viewport.zoom.max(0.01);
    viewport.zoom_at(3.0 / current, None, CANVAS_LOGICAL, MIN_ZOOM, MAX_ZOOM);

    let started = Instant::now();
    let mut durations = Vec::new();
    let mut step = 0_u32;
    let mut max_resident = 0_usize;
    while started.elapsed().as_secs() < secs {
        let dx = if step % 40 < 20 { 8.0 } else { -8.0 };
        let dy = if (step / 20).is_multiple_of(2) {
            2.0
        } else {
            -2.0
        };
        viewport.pan_by(dx, dy);
        let t0 = Instant::now();
        let report = prepared.render_dirty(fb, &viewport, SCALE_FACTOR);
        durations.push(t0.elapsed().as_secs_f64() * 1000.0);
        max_resident = max_resident.max(report.resident_tiles);
        fb.take_dirty_rect();
        step += 1;
    }
    Ok(RenderTimings::from_samples(
        durations,
        step,
        0,
        max_resident,
    ))
}

/// Anchored exponential zoom sweep mirroring the GUI `--bench-zoom` driver (ZOOM-01).
fn run_zoom(
    prepared: &mut PreparedImage,
    fb: &mut Framebuffer,
    secs: u64,
) -> Result<RenderTimings, Box<dyn Error>> {
    let grid = prepared.grid();
    let (fb_w, fb_h) = (fb.width(), fb.height());
    let mut viewport = Viewport::new(grid.image_w, grid.image_h);
    viewport.fit_bounded(
        grid.image_w,
        grid.image_h,
        fb_w,
        fb_h,
        SCALE_FACTOR,
        (MIN_ZOOM, MAX_ZOOM),
    );
    prepared.render_dirty(fb, &viewport, SCALE_FACTOR);
    fb.take_dirty_rect();
    let anchor = (CANVAS_LOGICAL.0 * 0.4, CANVAS_LOGICAL.1 * 0.45);

    let started = Instant::now();
    let mut durations = Vec::new();
    let mut step = 0_u32;
    let mut overview_steps = 0_u32;
    let mut max_resident = 0_usize;
    while started.elapsed().as_secs() < secs {
        let factor = if step % 60 < 30 { 1.12 } else { 1.0 / 1.12 };
        viewport.zoom_at(factor, Some(anchor), CANVAS_LOGICAL, MIN_ZOOM, MAX_ZOOM);
        let t0 = Instant::now();
        let report = prepared.render_dirty(fb, &viewport, SCALE_FACTOR);
        durations.push(t0.elapsed().as_secs_f64() * 1000.0);
        overview_steps += u32::from(report.overview_used);
        max_resident = max_resident.max(report.resident_tiles);
        fb.take_dirty_rect();
        step += 1;
    }
    Ok(RenderTimings::from_samples(
        durations,
        step,
        overview_steps,
        max_resident,
    ))
}

struct ColdPreview {
    cache: IngestCache,
    info: peekaboo_core::ImageInfo,
    fingerprint: SourceFingerprint,
    preview: ThumbnailImage,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    let profile = Profile::Default;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temp = std::env::temp_dir().join(format!("peekaboo-bench-large-{stamp}"));
    fs::create_dir_all(&temp)?;

    let mut cold_ms = Vec::new();
    let mut cold_preview: Option<ColdPreview> = None;
    let mut image_size = (0_u32, 0_u32);
    let mut preview_size = (0_u32, 0_u32);
    for run in 0..args.runs {
        let cache = IngestCache::new(temp.join(format!("cold-{run}")));
        let started = Instant::now();
        let first = ingest_first_frame(&args.source, &cache, profile)?;
        cold_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        match first {
            IngestFirstFrame::Cached { info, prepared } => {
                // A cold run must not hit a cache entry; record it honestly if it does.
                image_size = (info.width, info.height);
                drop(prepared);
            }
            IngestFirstFrame::Preview {
                info,
                fingerprint,
                preview,
            } => {
                image_size = (info.width, info.height);
                preview_size = (preview.width, preview.height);
                cold_preview = Some(ColdPreview {
                    cache,
                    info,
                    fingerprint,
                    preview,
                });
            }
        }
    }

    let cold = cold_preview.ok_or("cold runs never produced a preview")?;
    let prepare_started = Instant::now();
    let mut prepared = cold.cache.prepare(
        &args.source,
        &cold.info,
        &cold.fingerprint,
        Some(&cold.preview),
        profile,
    )?;
    let prepare_ms = prepare_started.elapsed().as_secs_f64() * 1000.0;

    let grid = prepared.grid();
    let (fb_w, fb_h) = (
        (CANVAS_LOGICAL.0 * SCALE_FACTOR).round() as u32,
        (CANVAS_LOGICAL.1 * SCALE_FACTOR).round() as u32,
    );
    let mut fb = Framebuffer::new(fb_w, fb_h);
    let pan = run_pan(&mut prepared, &mut fb, args.secs)?;
    let zoom = run_zoom(&mut prepared, &mut fb, args.secs)?;
    let overview_size = prepared.overview().map(|(_, size)| size);

    let report = serde_json::json!({
        "schema_version": 1,
        "requirement": "BENCH-05",
        "mode": "core-large-image",
        "profile": "default",
        "source": args.source.display().to_string(),
        "source_bytes": fs::metadata(&args.source)?.len(),
        "image": [image_size.0, image_size.1],
        "megapixels": round3(f64::from(image_size.0) * f64::from(image_size.1) / 1_000_000.0),
        "tile_grid": [grid.tile_count_x(), grid.tile_count_y()],
        "preview": [preview_size.0, preview_size.1],
        "overview": overview_size.map(|(w, h)| serde_json::json!([w, h])),
        "framebuffer": [fb_w, fb_h],
        "scale_factor": SCALE_FACTOR,
        "runs": args.runs,
        "secs": args.secs,
        "cold_first_frame_ms": {
            "median": round3(median(&cold_ms)),
            "runs": cold_ms.iter().map(|v| round3(*v)).collect::<Vec<_>>(),
        },
        "prepare_ms": round3(prepare_ms),
        "pan": pan.to_json(),
        "zoom": zoom.to_json(),
    });
    let text = serde_json::to_string_pretty(&report)?;
    println!("{text}");
    if let Some(out) = args.out {
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(out, format!("{text}\n"))?;
    }
    let _ = fs::remove_dir_all(&temp);
    Ok(())
}
