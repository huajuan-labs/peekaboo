//! Deterministic headless anchored-zoom benchmark for the core streaming renderer (ZOOM-01).
//!
//! Exercises the exact `Viewport::zoom_at` + `PreparedImage::render_dirty` path used by the
//! GUI, without a display server. Useful when the GUI benchmark cannot run (e.g. locked
//! macOS screen) and for reproducible regression checks across platforms.
//!
//! Usage: bench_zoom <PREPARED_DIR> [SECS] [--fb WxH] [--anchor fx,fy]
//! Prints one `peekaboo-zoom-core <json>` line with step p95 render time.

use std::path::PathBuf;
use std::time::Instant;

use peekaboo_core::viewport::{MAX_ZOOM, MIN_ZOOM};
use peekaboo_core::{Framebuffer, PreparedImage, Viewport};

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().ok_or("expected <PREPARED_DIR> [SECS]")?);
    let secs = args
        .next()
        .map(|s| s.parse::<u64>())
        .transpose()?
        .unwrap_or(3);
    let mut fb_logical = (1440_u32, 856_u32);
    let mut anchor_frac = (0.4_f32, 0.45_f32);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fb" => {
                let value = args.next().ok_or("--fb needs WxH")?;
                let (w, h) = value
                    .split_once('x')
                    .ok_or("--fb expects WxH, e.g. 1440x856")?;
                fb_logical = (w.parse()?, h.parse()?);
            }
            "--anchor" => {
                let value = args.next().ok_or("--anchor needs fx,fy")?;
                let (x, y) = value
                    .split_once(',')
                    .ok_or("--anchor expects fx,fy, e.g. 0.4,0.45")?;
                anchor_frac = (x.parse()?, y.parse()?);
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    if secs == 0 || fb_logical.0 == 0 || fb_logical.1 == 0 {
        return Err("SECS and framebuffer dimensions must be positive".into());
    }

    let scale_factor = 2.0_f32;
    let (fb_w, fb_h) = (
        (fb_logical.0 as f32 * scale_factor).round() as u32,
        (fb_logical.1 as f32 * scale_factor).round() as u32,
    );
    let mut prepared = PreparedImage::open(&dir, 512 * 1024 * 1024)?;
    let grid = prepared.grid();
    let mut fb = Framebuffer::new(fb_w, fb_h);
    let mut vp = Viewport::new(grid.image_w, grid.image_h);
    vp.fit_bounded(
        grid.image_w,
        grid.image_h,
        fb_w,
        fb_h,
        scale_factor,
        (MIN_ZOOM, MAX_ZOOM),
    );
    let anchor = (
        fb_logical.0 as f32 * anchor_frac.0,
        fb_logical.1 as f32 * anchor_frac.1,
    );
    let canvas_logical = (fb_logical.0 as f32, fb_logical.1 as f32);

    // Warm the first view so the measured loop captures steady interactive zooming.
    prepared.render_dirty(&mut fb, &vp, scale_factor);
    fb.take_dirty_rect();

    let started = Instant::now();
    let mut durations_ms = Vec::new();
    let mut step = 0_u32;
    let mut overview_steps = 0_u32;
    let mut max_resident = 0_usize;
    while started.elapsed().as_secs() < secs {
        let factor = if step % 60 < 30 { 1.12 } else { 1.0 / 1.12 };
        vp.zoom_at(factor, Some(anchor), canvas_logical, MIN_ZOOM, MAX_ZOOM);
        let t0 = Instant::now();
        let report = prepared.render_dirty(&mut fb, &vp, scale_factor);
        let step_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if std::env::var_os("PEEKABOO_ZOOM_BENCH_VERBOSE").is_some() && step_ms > 16.0 {
            eprintln!(
                "step {step}: {step_ms:.2} ms zoom={:.3} overview={} drawn={} resident={}",
                vp.zoom, report.overview_used, report.drawn_tiles, report.resident_tiles
            );
        }
        durations_ms.push(step_ms);
        overview_steps += u32::from(report.overview_used);
        max_resident = max_resident.max(report.resident_tiles);
        fb.take_dirty_rect();
        step += 1;
    }
    durations_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let elapsed = started.elapsed();
    let p95 = percentile(&durations_ms, 0.95);
    let report = serde_json::json!({
        "schema_version": 1,
        "mode": "core-anchored-zoom",
        "prepared_dir": dir.display().to_string(),
        "image": [grid.image_w, grid.image_h],
        "framebuffer": [fb_w, fb_h],
        "scale_factor": scale_factor,
        "zoom_percent": (vp.zoom * 100.0).round() as u32,
        "steps": step,
        "overview_steps": overview_steps,
        "max_resident_tiles": max_resident,
        "elapsed_ms": elapsed.as_millis() as u64,
        "render_p95_ms": p95,
        "render_p50_ms": percentile(&durations_ms, 0.50),
        "render_max_ms": durations_ms.last().copied().unwrap_or(0.0),
        "gate_max_render_p95_ms": 16.0,
        "gate_pass": step > 0 && p95 <= 16.0,
    });
    println!("peekaboo-zoom-core {report}");
    Ok(())
}
