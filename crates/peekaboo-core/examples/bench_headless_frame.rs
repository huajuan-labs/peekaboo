//! Headless pan / zoom frame benchmark (BENCH-07).
//!
//! Runs the same synthetic 300 % pan and anchored zoom drivers as the GUI
//! `--bench-pan` / `--bench-zoom` harnesses, but directly through
//! `PreparedImage::render_dirty` with no window system. This gives Linux hosts
//! (including Xvfb runners with no display-link or window manager) real frame
//! p50 / p95 / p99 and hitch counts for a 50 MP or >100 MP prepared tile fixture
//! instead of a false `frames: 0` pass.
//!
//! ```text
//! cargo run --release -p peekaboo-core --locked --example bench_headless_frame -- \
//!     --cache-dir target/fixtures/prepared50mp --mode pan --secs 3 --runs 3 \
//!     --out docs/benchmarks/bench-07-linux-pan.json
//! ```

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use peekaboo_core::viewport::{MAX_ZOOM, MIN_ZOOM};
use peekaboo_core::{Budget, Framebuffer, PreparedImage, Profile, Viewport};

const SCALE_FACTOR: f32 = 2.0;
const CANVAS_LOGICAL: (f32, f32) = (1440.0, 856.0);
const HITCH_THRESHOLD_MS: f64 = 33.0;

struct Args {
    cache_dir: PathBuf,
    mode: String,
    secs: u64,
    runs: usize,
    out: Option<PathBuf>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        cache_dir: PathBuf::new(),
        mode: "pan".to_string(),
        secs: 3,
        runs: 3,
        out: None,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--cache-dir" => parsed.cache_dir = PathBuf::from(value()?),
            "--mode" => parsed.mode = value()?,
            "--secs" => parsed.secs = value()?.parse().map_err(|_| "bad --secs")?,
            "--runs" => parsed.runs = value()?.parse().map_err(|_| "bad --runs")?,
            "--out" => parsed.out = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if parsed.cache_dir.as_os_str().is_empty() {
        return Err("--cache-dir is required".to_string());
    }
    if parsed.mode != "pan" && parsed.mode != "zoom" {
        return Err("--mode must be pan or zoom".to_string());
    }
    if parsed.secs == 0 || parsed.runs == 0 {
        return Err("--secs and --runs must be at least 1".to_string());
    }
    Ok(parsed)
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

struct Sweep {
    steps: u32,
    overview_steps: u32,
    max_resident_tiles: usize,
    frame_p50_ms: f64,
    frame_p95_ms: f64,
    frame_p99_ms: f64,
    frame_max_ms: f64,
    hitch_count: u64,
}

fn sweep(
    prepared: &mut PreparedImage,
    fb: &mut Framebuffer,
    mode: &str,
    secs: u64,
) -> Result<Sweep, Box<dyn Error>> {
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
    if mode == "pan" {
        let current = viewport.zoom.max(0.01);
        viewport.zoom_at(3.0 / current, None, CANVAS_LOGICAL, MIN_ZOOM, MAX_ZOOM);
    }
    let anchor = (CANVAS_LOGICAL.0 * 0.4, CANVAS_LOGICAL.1 * 0.45);

    let started = Instant::now();
    let mut durations = Vec::new();
    let mut steps = 0_u32;
    let mut overview_steps = 0_u32;
    let mut max_resident = 0_usize;
    let mut hitch_count = 0_u64;
    let mut last_step = started;
    while started.elapsed().as_secs() < secs {
        if mode == "pan" {
            let dx = if steps % 40 < 20 { 8.0 } else { -8.0 };
            let dy = if (steps / 20).is_multiple_of(2) {
                2.0
            } else {
                -2.0
            };
            viewport.pan_by(dx, dy);
        } else {
            let factor = if steps % 60 < 30 { 1.12 } else { 1.0 / 1.12 };
            viewport.zoom_at(factor, Some(anchor), CANVAS_LOGICAL, MIN_ZOOM, MAX_ZOOM);
        }
        let t0 = Instant::now();
        let report = prepared.render_dirty(fb, &viewport, SCALE_FACTOR);
        durations.push(t0.elapsed().as_secs_f64() * 1000.0);
        overview_steps += u32::from(report.overview_used);
        max_resident = max_resident.max(report.resident_tiles);
        fb.take_dirty_rect();
        if steps > 0 && last_step.elapsed().as_secs_f64() * 1000.0 > HITCH_THRESHOLD_MS {
            hitch_count += 1;
        }
        last_step = Instant::now();
        steps += 1;
    }
    durations.sort_by(|a, b| a.total_cmp(b));
    Ok(Sweep {
        steps,
        overview_steps,
        max_resident_tiles: max_resident,
        frame_p50_ms: round3(percentile(&durations, 0.50)),
        frame_p95_ms: round3(percentile(&durations, 0.95)),
        frame_p99_ms: round3(percentile(&durations, 0.99)),
        frame_max_ms: round3(durations.last().copied().unwrap_or(0.0)),
        hitch_count,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    let quota = Budget::for_profile(Profile::Default).tile_cache_mb as usize * 1024 * 1024;
    let fb_w = (CANVAS_LOGICAL.0 * SCALE_FACTOR).round() as u32;
    let fb_h = (CANVAS_LOGICAL.1 * SCALE_FACTOR).round() as u32;
    let mut runs_detail = Vec::new();
    for _ in 0..args.runs {
        let mut prepared = PreparedImage::open(&args.cache_dir, quota)?;
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let result = sweep(&mut prepared, &mut fb, &args.mode, args.secs)?;
        runs_detail.push(serde_json::json!({
            "steps": result.steps,
            "overview_steps": result.overview_steps,
            "max_resident_tiles": result.max_resident_tiles,
            "frame_p50_ms": result.frame_p50_ms,
            "frame_p95_ms": result.frame_p95_ms,
            "frame_p99_ms": result.frame_p99_ms,
            "frame_max_ms": result.frame_max_ms,
            "hitch_count": result.hitch_count,
        }));
    }
    let p95 = |key: &str| -> f64 {
        let mut values: Vec<f64> = runs_detail
            .iter()
            .map(|run| run[key].as_f64().unwrap_or(0.0))
            .collect();
        values.sort_by(|a, b| a.total_cmp(b));
        let mid = values.len() / 2;
        if values.len() % 2 == 1 {
            values[mid]
        } else {
            (values[mid - 1] + values[mid]) / 2.0
        }
    };
    let report = serde_json::json!({
        "schema_version": 1,
        "requirement": "BENCH-07",
        "path": "headless-core-render",
        "mode": if args.mode == "pan" { "headless-core-pan-300pct" } else { "headless-core-zoom-anchored" },
        "cache_dir": args.cache_dir.display().to_string(),
        "framebuffer": [fb_w, fb_h],
        "scale_factor": SCALE_FACTOR,
        "runs": args.runs,
        "secs": args.secs,
        "hitch_threshold_ms": HITCH_THRESHOLD_MS,
        "median_frame_p95_ms": round3(p95("frame_p95_ms")),
        "median_frame_p99_ms": round3(p95("frame_p99_ms")),
        "hitch_count": runs_detail.iter().map(|run| run["hitch_count"].as_u64().unwrap_or(0)).sum::<u64>(),
        "total_steps": runs_detail.iter().map(|run| run["steps"].as_u64().unwrap_or(0)).sum::<u64>(),
        "runs_detail": runs_detail,
    });
    let text = serde_json::to_string_pretty(&report)?;
    println!("{text}");
    if let Some(out) = args.out {
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(out, format!("{text}\n"))?;
    }
    Ok(())
}
