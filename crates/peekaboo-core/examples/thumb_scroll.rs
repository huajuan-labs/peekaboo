//! Headless 100k-thumbnail scroll harness.
//!
//! Sweeps a horizontal thumbnail strip across an entire folder, decoding only the visible
//! window through the same scaled-JPEG path the viewer uses and caching under the profile
//! quota. Prints JSON statistics; run under `/usr/bin/time -l` for peak RSS/footprint.
//!
//! ```text
//! cargo run --release -p peekaboo-core --example thumb_scroll -- DIR \
//!     [--frames 600] [--quota-mb 12] [--thumb-px 144] [--viewport 1440] [--extent 82]
//! ```

use std::error::Error;
use std::path::PathBuf;

use peekaboo_core::{DecodeLimits, ThumbnailStrip, thumbnail_rgba};

struct Args {
    dir: PathBuf,
    frames: usize,
    quota_mb: usize,
    thumb_px: u32,
    viewport: f32,
    extent: f32,
    overscan: usize,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let dir = args.next().ok_or("missing DIR argument")?;
    let mut parsed = Args {
        dir: PathBuf::from(dir),
        frames: 600,
        quota_mb: 12,
        thumb_px: 144,
        viewport: 1440.0,
        extent: 82.0,
        overscan: 2,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--frames" => parsed.frames = value()?.parse().map_err(|_| "bad --frames")?,
            "--quota-mb" => parsed.quota_mb = value()?.parse().map_err(|_| "bad --quota-mb")?,
            "--thumb-px" => parsed.thumb_px = value()?.parse().map_err(|_| "bad --thumb-px")?,
            "--viewport" => parsed.viewport = value()?.parse().map_err(|_| "bad --viewport")?,
            "--extent" => parsed.extent = value()?.parse().map_err(|_| "bad --extent")?,
            "--overscan" => parsed.overscan = value()?.parse().map_err(|_| "bad --overscan")?,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if parsed.frames < 2 {
        return Err("--frames must be at least 2".to_string());
    }
    Ok(parsed)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    let quota_bytes = args.quota_mb * 1024 * 1024;
    let mut strip = ThumbnailStrip::open(&args.dir, args.thumb_px, quota_bytes)?;
    let entries = strip.len();
    let total = entries as f32 * args.extent;
    let max_scroll = (total - args.viewport).max(0.0);
    let mut decodes = 0_u64;
    let mut failures = 0_u64;
    let mut peak_used = 0_usize;
    let mut peak_entries = 0_usize;
    let mut peak_visible = 0_usize;

    for frame in 0..args.frames {
        let scroll = max_scroll * frame as f32 / (args.frames - 1) as f32;
        let range = strip.visible_range(scroll, args.viewport, args.extent, args.overscan);
        peak_visible = peak_visible.max(range.len());
        for index in range {
            if strip.entry_key(index).is_some() {
                let _ = strip.cached(index);
                continue;
            }
            let Some(path) = strip.path(index) else {
                continue;
            };
            match thumbnail_rgba(&path, args.thumb_px, DecodeLimits::default()) {
                Ok(image) => {
                    decodes += 1;
                    if strip.store_thumbnail(index, image).is_none() {
                        failures += 1;
                    }
                }
                Err(_) => failures += 1,
            }
        }
        let stats = strip.cache_stats();
        peak_used = peak_used.max(stats.used_bytes);
        peak_entries = peak_entries.max(stats.entries);
    }

    let stats = strip.cache_stats();
    let summary = serde_json::json!({
        "entries": entries,
        "frames": args.frames,
        "decodes": decodes,
        "failures": failures,
        "thumb_px": args.thumb_px,
        "quota_bytes": quota_bytes,
        "peak_cache_used_bytes": peak_used,
        "peak_cache_entries": peak_entries,
        "peak_visible": peak_visible,
        "evictions": stats.evictions,
        "stores": stats.stores,
        "schema_version": 1
    });
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}
