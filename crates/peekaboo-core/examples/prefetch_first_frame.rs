//! Headless first-frame timing harness for layered neighbour prefetch (M1-34).
//!
//! Simulates dwelling on image A, then pressing next into prefetched neighbour B on a
//! deterministic 50 MP JPEG baseline. Measures the cold path (no prefetch) against the
//! L1+L2 prefetched path (reduced preview in `PrefetchBucket` + warmed ingest disk cache)
//! and prints JSON.
//!
//! ```text
//! cargo run --release -p peekaboo-core --example prefetch_first_frame -- \
//!     target/fixtures/synthetic50mp.jpg --runs 5 --out target/fixtures/m1-34-prefetch.json
//! ```

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use peekaboo_core::{
    DecodeLimits, IngestCache, PREFETCH_PREVIEW_MAX_EDGE, PrefetchBucket, PrefetchPolicy, Profile,
    ingest_first_frame_with_preview, ingest_image, thumbnail_rgba,
};

struct Args {
    source: PathBuf,
    runs: usize,
    out: Option<PathBuf>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let source = PathBuf::from(args.next().ok_or("missing SOURCE JPEG argument")?);
    let mut parsed = Args {
        source,
        runs: 5,
        out: None,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--runs" => parsed.runs = value()?.parse().map_err(|_| "bad --runs")?,
            "--out" => parsed.out = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if parsed.runs == 0 {
        return Err("--runs must be at least 1".to_string());
    }
    Ok(parsed)
}

fn copy_with_distinct_mtime(
    source: &Path,
    dest: &Path,
    offset_secs: u64,
) -> Result<(), Box<dyn Error>> {
    fs::copy(source, dest)?;
    let stamp = SystemTime::now() + Duration::from_secs(offset_secs);
    fs::File::options()
        .write(true)
        .open(dest)?
        .set_modified(stamp)?;
    Ok(())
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

/// Time from deciding to open `path` until a `PreparedImage` (first frame + tiles) is ready.
fn press_next(
    path: &Path,
    cache: &IngestCache,
    profile: Profile,
    preview: Option<peekaboo_core::ThumbnailImage>,
) -> Result<f64, Box<dyn Error>> {
    let start = Instant::now();
    match ingest_first_frame_with_preview(path, cache, profile, preview)? {
        peekaboo_core::IngestFirstFrame::Cached { prepared, .. } => {
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            drop(prepared);
            Ok(elapsed)
        }
        peekaboo_core::IngestFirstFrame::Preview {
            info,
            fingerprint,
            preview,
        } => {
            let prepared = cache.prepare(path, &info, &fingerprint, Some(&preview), profile)?;
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            drop(prepared);
            Ok(elapsed)
        }
    }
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
    let limits = DecodeLimits::for_profile(profile);
    let policy = PrefetchPolicy::for_profile(profile);
    let temp = std::env::temp_dir().join(format!(
        "peekaboo-m1-34-{}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir_all(&temp)?;
    let paths: Vec<PathBuf> = (0..3)
        .map(|i| temp.join(format!("neighbour-{i}.jpg")))
        .collect();
    for (i, path) in paths.iter().enumerate() {
        copy_with_distinct_mtime(&args.source, path, i as u64 + 1)?;
    }

    let mut cold_ms = Vec::new();
    let mut prefetched_ms = Vec::new();
    let mut bucket_bytes = 0_usize;

    for run in 0..args.runs {
        let cache_root = temp.join(format!("cache-{run}"));
        let cache = IngestCache::new(&cache_root);
        // A is the currently open image.
        let _ = ingest_image(&paths[0], &cache, profile)?;

        // Cold press-next into B: no prefetch at all.
        let cold = press_next(&paths[1], &cache, profile, None)?;
        cold_ms.push(cold);

        // Clear cache by starting a fresh ingest root for the dwell + next sequence.
        let dwell_cache = IngestCache::new(temp.join(format!("dwell-{run}")));
        let _ = ingest_image(&paths[0], &dwell_cache, profile)?;

        // Tier L1: reduced previews for the two neighbours ahead in the travel direction.
        let mut bucket = PrefetchBucket::new(policy.bucket_bytes());
        for path in &paths[1..3] {
            let preview = thumbnail_rgba(path, PREFETCH_PREVIEW_MAX_EDGE, limits)?;
            bucket.insert(path.clone(), preview);
        }
        // Tier L2: warm the ingest disk cache for the immediate +/-1 neighbours, then
        // drop the decoded PreparedImage immediately.
        let _ = ingest_image(&paths[1], &dwell_cache, profile)?;
        bucket_bytes = bucket.used_bytes();

        let prefetched = press_next(
            &paths[1],
            &dwell_cache,
            profile,
            bucket.get(&paths[1]).cloned(),
        )?;
        prefetched_ms.push(prefetched);
    }

    let cold_median = median(&cold_ms);
    let prefetched_median = median(&prefetched_ms);
    let report = serde_json::json!({
        "requirement": "M1-34",
        "profile": "default",
        "source": args.source.display().to_string(),
        "source_bytes": fs::metadata(&args.source)?.len(),
        "runs": args.runs,
        "gate_ms": 80.0,
        "cold_press_next_ms": {
            "median": (cold_median * 1000.0).round() / 1000.0,
            "runs": cold_ms.iter().map(|v| (v * 1000.0).round() / 1000.0).collect::<Vec<_>>(),
        },
        "prefetched_press_next_ms": {
            "median": (prefetched_median * 1000.0).round() / 1000.0,
            "runs": prefetched_ms.iter().map(|v| (v * 1000.0).round() / 1000.0).collect::<Vec<_>>(),
            "gate_pass": prefetched_median < 80.0,
        },
        "l1_bucket_bytes": bucket_bytes,
        "l1_bucket_cap_bytes": policy.bucket_bytes(),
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
