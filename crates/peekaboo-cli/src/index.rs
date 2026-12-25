//! `peekaboo index refresh` / `stats` — explicit foreground index maintenance (IDX-02).
//!
//! The index is a rebuildable cache in the platform cache directory. No watcher, no
//! daemon, no network, no user file is ever modified, moved or renamed.

use std::error::Error;
use std::path::PathBuf;

use serde::Serialize;

use crate::emit;

/// Raw flags for `peekaboo index refresh`.
pub(crate) struct RefreshRequest {
    pub roots: Vec<PathBuf>,
    pub index: Option<PathBuf>,
    pub layers: String,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub no_default_excludes: bool,
    pub no_recursive: bool,
    pub threads: Option<usize>,
    pub queue_capacity: Option<usize>,
    pub profile: Option<String>,
    pub compact: bool,
    pub pretty: bool,
}

pub(crate) fn index_path(explicit: Option<PathBuf>) -> Result<PathBuf, Box<dyn Error>> {
    match explicit {
        Some(path) => Ok(path),
        None => Ok(peekaboo_core::default_cache_root()?.join(peekaboo_core::DEFAULT_INDEX_FILE)),
    }
}

pub(crate) fn run_refresh(request: RefreshRequest, compact: bool) -> Result<(), Box<dyn Error>> {
    let path = index_path(request.index)?;
    let layers = peekaboo_core::parse_layers(&request.layers)?;
    let profile = crate::resolve_profile(request.profile)?;
    let mut options = peekaboo_core::ScanOptions {
        roots: request.roots,
        layers,
        include: request.include,
        exclude: request.exclude,
        skip_default_excludes: !request.no_default_excludes,
        recursive: !request.no_recursive,
        profile,
        ..peekaboo_core::ScanOptions::default()
    };
    if let Some(threads) = request.threads {
        options.threads = threads;
    }
    if let Some(capacity) = request.queue_capacity {
        options.queue_capacity = capacity;
    }
    let mut index = peekaboo_core::Index::open(&path)?;
    if request.compact {
        index.compact();
    }
    let refresh = index.refresh(&options)?;
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        schema_version: u32,
        live: usize,
        tombstones: usize,
        #[serde(flatten)]
        refresh: &'a peekaboo_core::IndexRefresh,
    }
    emit(
        &Output {
            index: &path,
            schema_version: peekaboo_core::INDEX_SCHEMA_VERSION,
            live: index.live().count(),
            tombstones: index.tombstones().count(),
            refresh: &refresh,
        },
        request.pretty && !compact,
    );
    Ok(())
}

pub(crate) fn run_stats(
    index: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let path = index_path(index)?;
    let index = peekaboo_core::Index::open(&path)?;
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        schema_version: u32,
        format: &'a str,
        roots: &'a [PathBuf],
        live: usize,
        tombstones: usize,
        bytes: u64,
    }
    emit(
        &Output {
            index: &path,
            schema_version: peekaboo_core::INDEX_SCHEMA_VERSION,
            format: peekaboo_core::INDEX_FORMAT,
            roots: index.roots(),
            live: index.live().count(),
            tombstones: index.tombstones().count(),
            bytes: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
        },
        pretty && !compact,
    );
    Ok(())
}
