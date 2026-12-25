//! `peekaboo scan <ROOT>...` — layered offline scan of user-named roots.
//!
//! Read-only and foreground only: no filesystem watcher, no daemon, no default root.
//! L0 lists directory entries without opening files, L1 reads one bounded header buffer
//! per file (format, dimensions, colour type, key EXIF; no pixels), and L2 (opt-in)
//! decodes thumbnails under the selected memory profile. The CLI emits one JSON object
//! containing the merged `entries` and the `stats` summary.

use std::error::Error;
use std::path::PathBuf;

use serde::Serialize;

use crate::{emit, resolve_profile};

/// Raw `peekaboo scan` flags before validation.
pub(crate) struct ScanRequest {
    pub roots: Vec<PathBuf>,
    pub layers: String,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub no_default_excludes: bool,
    pub no_recursive: bool,
    pub threads: Option<usize>,
    pub queue_capacity: Option<usize>,
    pub thumb_workers: Option<usize>,
    pub thumb_size: u32,
    pub profile: Option<String>,
    pub pretty: bool,
}

/// Runs the scan and prints `{"roots", "entries", "stats", "schema_version"}`.
pub(crate) fn run_scan(request: ScanRequest, compact: bool) -> Result<(), Box<dyn Error>> {
    let layers = peekaboo_core::parse_layers(&request.layers)?;
    let profile = resolve_profile(request.profile)?;
    let roots_display: Vec<String> = request
        .roots
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect();
    let mut options = peekaboo_core::ScanOptions {
        roots: request.roots,
        layers,
        include: request.include,
        exclude: request.exclude,
        skip_default_excludes: !request.no_default_excludes,
        recursive: !request.no_recursive,
        thumb_size: request.thumb_size,
        profile,
        ..peekaboo_core::ScanOptions::default()
    };
    if let Some(threads) = request.threads {
        options.threads = threads;
    }
    if let Some(capacity) = request.queue_capacity {
        options.queue_capacity = capacity;
    }
    if let Some(workers) = request.thumb_workers {
        options.thumb_workers = workers;
    }
    let report = peekaboo_core::scan_report(options)?;
    #[derive(Serialize)]
    struct ScanOutput<'a> {
        roots: &'a [String],
        entries: &'a [peekaboo_core::ScanEntry],
        stats: &'a peekaboo_core::ScanStats,
    }
    let output = ScanOutput {
        roots: &roots_display,
        entries: &report.entries,
        stats: &report.stats,
    };
    emit(&output, request.pretty && !compact);
    Ok(())
}
