//! Layered offline scan (VIEWING §9.1): L0 directory entries, L1 header metadata,
//! L2 thumbnails.
//!
//! The scan is offline, read-only and **the user names the roots** — there is no
//! whole-disk default, no filesystem watcher and no daemon. Traversal runs on std threads
//! connected by bounded `mpsc::sync_channel`s, so results stream out while the scan is
//! still running and memory stays bounded:
//!
//! - **L0** enumerates directory entries only (no file is opened) and yields `path`,
//!   `size` and `mtime_ns`.
//! - **L1** opens each file once, reads one bounded header buffer (at most
//!   [`L1_HEADER_BYTES`]) and extracts format (magic via [`crate::formats::sniff_format`]
//!   and the header reader), display dimensions, colour type and key EXIF
//!   (capture time, camera, orientation). No pixel data is decoded.
//! - **L2** decodes thumbnails (`thumbnail_rgba`) on a bounded worker pool. Every decode
//!   holds a [`Category::ThumbnailCache`] reservation in a [`QuotaManager`] for the active
//!   [`Profile`], and `DecodeLimits::for_profile` caps the decoder. JPEG uses the reduced
//!   IDCT path; PNG still decodes fully — the one documented exception to hard rule 1.
//!
//! Each layer is independently selectable and re-runnable (`ScanOptions::layers`), and
//! [`LayeredScan::resume`] skips work whose `(path, size, mtime_ns)` fingerprint already
//! has that layer's result. A lower layer never waits for a higher one: L0 events are
//! emitted before the entry is queued for L1/L2, and L1 and L2 consume separate bounded
//! queues in parallel.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Instant, UNIX_EPOCH};

use image::{ImageDecoder, ImageReader};
use serde::{Deserialize, Serialize};

use crate::decode::{DecodeError, DecodeLimits, inspect_limited};
use crate::exif::{self, ExifData, Orientation, display_dimensions};
use crate::formats;
use crate::info_schema::{ImageInfoV1, image_info_v1_from_parts, image_info_v1_limited};
use crate::quota::{Category, QuotaManager};
use crate::strip::is_supported_image_name;
use crate::thumb::{ThumbnailImage, thumbnail_rgba};
use crate::{Profile, color_name};

/// Bytes read from the front of each file at L1. One bounded buffer per file; files whose
/// header fits are never reopened.
pub const L1_HEADER_BYTES: usize = 128 * 1024;

/// Largest accepted `--thumb-size` for L2.
pub const MAX_THUMB_SIZE: u32 = 1024;

/// One scan layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanLayer {
    /// Directory entries only: no file is opened.
    L0,
    /// One bounded header buffer per file: format, dimensions, colour type, key EXIF.
    L1,
    /// Thumbnails on a bounded queue under the active memory profile.
    L2,
}

impl ScanLayer {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "l0" => Some(ScanLayer::L0),
            "l1" => Some(ScanLayer::L1),
            "l2" => Some(ScanLayer::L2),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ScanLayer::L0 => "l0",
            ScanLayer::L1 => "l1",
            ScanLayer::L2 => "l2",
        }
    }
}

/// Parses a comma-separated layer list such as `l0,l1,l2`. Unknown names and an empty
/// list fail with an `invalid_argument` [`ScanError`].
pub fn parse_layers(spec: &str) -> Result<Vec<ScanLayer>, ScanError> {
    let mut layers = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let layer = ScanLayer::parse(part).ok_or_else(|| {
            ScanError::InvalidOption(format!("unknown layer '{part}' (expected l0, l1 or l2)"))
        })?;
        if !layers.contains(&layer) {
            layers.push(layer);
        }
    }
    if layers.is_empty() {
        return Err(ScanError::NoLayers);
    }
    Ok(layers)
}

/// Lowercased directory names that are recycle bins; skipped by default.
const RECYCLE_DIR_NAMES: &[&str] = &[
    "$recycle.bin",
    "$recycler",
    "recycler",
    "recycled",
    ".trash",
    ".trashes",
    "#recycle",
];

/// Lowercased system directories skipped by default (in addition to hidden names).
const SYSTEM_DIR_NAMES: &[&str] = &[
    "system volume information",
    "lost+found",
    ".spotlight-v100",
    ".fseventsd",
    ".documentrevisions-v100",
    ".temporaryitems",
];

fn is_recycle_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    RECYCLE_DIR_NAMES.contains(&lower.as_str())
}

fn is_system_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SYSTEM_DIR_NAMES.contains(&lower.as_str())
}

fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.')
}

/// Scan configuration. `layers` defaults to L0 + L1 (cheap and header-only); L2 is opt-in
/// because it decodes pixels. `roots` must be non-empty; there is no default root.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// User-named root directories. Never defaulted.
    pub roots: Vec<PathBuf>,
    /// Layers to run. L0 discovery always happens; this selects which layers do work and
    /// emit events. L1 and L2 do not depend on each other.
    pub layers: Vec<ScanLayer>,
    /// Include patterns (wildcards `*` / `?`, case-insensitive, matched against the file
    /// name and the root-relative `/`-separated path). Empty means include everything.
    pub include: Vec<String>,
    /// Exclude patterns with the same matching rules; matching directories are pruned.
    pub exclude: Vec<String>,
    /// Skip hidden names, recycle bins and system directories (default `true`).
    pub skip_default_excludes: bool,
    /// Recurse into subdirectories (default `true`).
    pub recursive: bool,
    /// Traversal and L1 worker threads (default at most 4).
    pub threads: usize,
    /// Capacity of each bounded channel between layers (default 64).
    pub queue_capacity: usize,
    /// L2 worker threads (default 2), further clamped by the thumbnail quota.
    pub thumb_workers: usize,
    /// Longest edge of decoded L2 thumbnails in pixels (default 128, max 1024).
    pub thumb_size: u32,
    /// Memory profile governing L1 limits and L2 quotas.
    pub profile: Profile,
    /// Ignore `resume` state and redo every requested layer.
    pub force: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        let threads = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        Self {
            roots: Vec::new(),
            layers: vec![ScanLayer::L0, ScanLayer::L1],
            include: Vec::new(),
            exclude: Vec::new(),
            skip_default_excludes: true,
            recursive: true,
            threads,
            queue_capacity: 64,
            thumb_workers: 2,
            thumb_size: 128,
            profile: Profile::Default,
            force: false,
        }
    }
}

/// Why a layered scan could not start. Codes follow the CLI error contract.
#[derive(Debug)]
pub enum ScanError {
    /// No roots were named.
    NoRoots,
    /// The layer list was empty.
    NoLayers,
    /// An option value was out of range or unknown.
    InvalidOption(String),
    /// A named root exists but is not a directory.
    RootNotDirectory(PathBuf),
    /// A named root could not be inspected.
    RootIo { path: PathBuf, message: String },
    /// A worker thread could not be spawned.
    ThreadSpawn(String),
}

impl ScanError {
    /// Stable machine-readable code used by the CLI error payload.
    pub fn code(&self) -> &'static str {
        match self {
            ScanError::NoRoots
            | ScanError::NoLayers
            | ScanError::InvalidOption(_)
            | ScanError::RootNotDirectory(_) => "invalid_argument",
            ScanError::RootIo { .. } => "io_error",
            ScanError::ThreadSpawn(_) => "error",
        }
    }
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScanError::NoRoots => {
                write!(
                    f,
                    "at least one root directory is required (roots are always given by the user)"
                )
            }
            ScanError::NoLayers => write!(f, "at least one layer is required (l0, l1 or l2)"),
            ScanError::InvalidOption(message) => f.write_str(message),
            ScanError::RootNotDirectory(path) => {
                write!(f, "root is not a directory: {}", path.display())
            }
            ScanError::RootIo { path, message } => {
                write!(f, "cannot read root {}: {message}", path.display())
            }
            ScanError::ThreadSpawn(message) => write!(f, "cannot spawn scan worker: {message}"),
        }
    }
}

impl std::error::Error for ScanError {}

/// L0 result: directory-entry metadata only (no file was opened).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct L0Entry {
    /// File size on disk in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the UNIX epoch (`0` when unavailable).
    pub mtime_ns: u64,
}

/// Key EXIF fields surfaced at L1 (VIEWING §9.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExifSummary {
    /// `DateTimeOriginal` (falling back to `DateTime`) as stored in the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Raw EXIF Orientation value (1..=8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<u8>,
}

/// L1 result: header-only metadata. No pixel data was decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1Entry {
    /// Format name from the header reader (`Png`, `Jpeg`) or the magic sniffer
    /// (`HEIC`, `AVIF`, `JPEG XL`, `RAW`). Empty when the header could not be read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exif: Option<ExifSummary>,
    /// True when the file belongs to an optional family (HEIC / AVIF / JPEG XL / RAW)
    /// that needs an external decoder; `format` names the family and dimensions are absent.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    /// Header read error; the scan continues with the next file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Canonical Image Info Schema v1 record, identical to CLI `info` / MCP `image_info`.
    /// Boxed to keep `ScanEvent::L1` small on the bounded scan channels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info_v1: Option<Box<ImageInfoV1>>,
}

impl L1Entry {
    fn failed(message: String) -> Self {
        Self {
            format: String::new(),
            width: None,
            height: None,
            color_type: None,
            exif: None,
            optional: false,
            error: Some(message),
            info_v1: None,
        }
    }
}

/// L2 result: a decoded thumbnail. The RGBA pixels are carried in memory on the event
/// (bounded by the queue capacity and the thumbnail quota) and are not serialized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct L2Entry {
    pub width: u32,
    pub height: u32,
    /// Number of RGBA bytes in `thumbnail` (`width * height * 4`); `0` on error.
    pub bytes: usize,
    #[serde(skip)]
    pub thumbnail: Option<ThumbnailImage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl L2Entry {
    fn failed(message: String) -> Self {
        Self {
            width: 0,
            height: 0,
            bytes: 0,
            thumbnail: None,
            error: Some(message),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn serialize_path<S>(path: &Path, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&path.to_string_lossy())
}

/// Streaming scan event. This is the serialized form; note `Stats` is always last.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "layer", rename_all = "lowercase")]
pub enum ScanEvent {
    L0 {
        #[serde(serialize_with = "serialize_path")]
        path: PathBuf,
        entry: L0Entry,
    },
    L1 {
        #[serde(serialize_with = "serialize_path")]
        path: PathBuf,
        size: u64,
        mtime_ns: u64,
        entry: L1Entry,
    },
    L2 {
        #[serde(serialize_with = "serialize_path")]
        path: PathBuf,
        size: u64,
        mtime_ns: u64,
        entry: L2Entry,
    },
    Stats {
        stats: ScanStats,
    },
}

/// Counts of entries skipped during traversal, by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SkipStats {
    /// Hidden names (leading `.`), including hidden directories.
    pub hidden: u64,
    /// Named system directories (`System Volume Information`, `lost+found`, …).
    pub system_dir: u64,
    /// Recycle-bin directories (`$RECYCLE.BIN`, `.Trash`, `#recycle`, …).
    pub recycle_dir: u64,
    /// Matched an exclude pattern (files or pruned directories).
    pub excluded: u64,
    /// Did not match the non-empty include list.
    pub not_included: u64,
    /// File extension outside the supported image list (no file was opened).
    pub unsupported_extension: u64,
    /// Symbolic links (never followed, so traversal cannot loop).
    pub symlink: u64,
    /// Subdirectories not entered because recursion was disabled.
    pub not_recursive: u64,
    /// Sockets, FIFOs, devices and other non-regular entries.
    pub other: u64,
    /// Entries or directories that could not be read.
    pub unreadable: u64,
    /// Names that are not valid UTF-8.
    pub invalid_name: u64,
}

/// Wall-clock milliseconds per layer, measured from scan start until that layer finished.
/// A layer that was not requested reports `0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct LayerElapsed {
    pub l0: u64,
    pub l1: u64,
    pub l2: u64,
    pub total: u64,
}

/// Scan statistics, serializable to JSON. Field names are part of the CLI contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanStats {
    pub profile: Profile,
    pub layers: Vec<ScanLayer>,
    /// Supported image files discovered at L0.
    pub files: u64,
    /// Sum of the discovered file sizes in bytes.
    pub bytes: u64,
    /// Directories enumerated (including the roots).
    pub dirs: u64,
    pub skipped: SkipStats,
    /// L1 results reused from the resume report instead of re-read.
    pub resumed_l1: u64,
    /// L2 results reused from the resume report instead of re-decoded.
    pub resumed_l2: u64,
    /// Files whose L1 header could not be read (the scan continued).
    pub l1_errors: u64,
    /// Files whose L2 thumbnail could not be decoded (the scan continued).
    pub l2_errors: u64,
    pub elapsed_ms: LayerElapsed,
}

impl Default for ScanStats {
    fn default() -> Self {
        Self {
            profile: Profile::Default,
            layers: Vec::new(),
            files: 0,
            bytes: 0,
            dirs: 0,
            skipped: SkipStats::default(),
            resumed_l1: 0,
            resumed_l2: 0,
            l1_errors: 0,
            l2_errors: 0,
            elapsed_ms: LayerElapsed::default(),
        }
    }
}

/// One file with the results of the layers that ran, merged by path.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ScanEntry {
    #[serde(serialize_with = "serialize_path")]
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l1: Option<L1Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l2: Option<L2Entry>,
}

/// Finished scan: entries sorted by path plus statistics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ScanReport {
    pub entries: Vec<ScanEntry>,
    pub stats: ScanStats,
}

impl ScanReport {
    /// Merges a stream of events into a deterministic report (entries sorted by path).
    pub fn from_events<I>(events: I) -> Self
    where
        I: IntoIterator<Item = ScanEvent>,
    {
        let mut index: HashMap<PathBuf, usize> = HashMap::new();
        let mut entries: Vec<ScanEntry> = Vec::new();
        let mut stats = ScanStats::default();
        fn slot(
            entries: &mut Vec<ScanEntry>,
            index: &mut HashMap<PathBuf, usize>,
            path: &Path,
        ) -> usize {
            if let Some(&idx) = index.get(path) {
                return idx;
            }
            let idx = entries.len();
            entries.push(ScanEntry {
                path: path.to_path_buf(),
                ..ScanEntry::default()
            });
            index.insert(path.to_path_buf(), idx);
            idx
        }
        for event in events {
            match event {
                ScanEvent::L0 { path, entry } => {
                    let idx = slot(&mut entries, &mut index, &path);
                    entries[idx].size = entry.size;
                    entries[idx].mtime_ns = entry.mtime_ns;
                }
                ScanEvent::L1 {
                    path,
                    size,
                    mtime_ns,
                    entry,
                } => {
                    let idx = slot(&mut entries, &mut index, &path);
                    entries[idx].size = size;
                    entries[idx].mtime_ns = mtime_ns;
                    entries[idx].l1 = Some(entry);
                }
                ScanEvent::L2 {
                    path,
                    size,
                    mtime_ns,
                    entry,
                } => {
                    let idx = slot(&mut entries, &mut index, &path);
                    entries[idx].size = size;
                    entries[idx].mtime_ns = mtime_ns;
                    entries[idx].l2 = Some(entry);
                }
                ScanEvent::Stats { stats: final_stats } => stats = final_stats,
            }
        }
        entries.sort_by(|a, b| crate::sort::natural_path_compare(&a.path, &b.path));
        Self { entries, stats }
    }
}

/// Runs a fresh layered scan and collects it into a report.
pub fn scan_report(options: ScanOptions) -> Result<ScanReport, ScanError> {
    Ok(ScanReport::from_events(LayeredScan::new(options)?))
}

/// A running layered scan. Iterating yields events as they complete and ends with exactly
/// one [`ScanEvent::Stats`] after every worker has joined. All work happens on foreground
/// std threads owned by this value; dropping it early stops the workers.
#[derive(Debug)]
pub struct LayeredScan {
    rx: Option<Receiver<ScanEvent>>,
    coordinator: Option<JoinHandle<()>>,
}

impl LayeredScan {
    /// Starts a fresh scan. Re-calling is always allowed: a scan holds no state on disk.
    pub fn new(options: ScanOptions) -> Result<Self, ScanError> {
        Self::spawn(options, None)
    }

    /// Resumes from a previous report: entries whose `(path, size, mtime_ns)` fingerprint
    /// matches reuse the previous layer result instead of re-reading or re-decoding it.
    /// Pass `force: true` in the options to redo everything.
    pub fn resume(options: ScanOptions, previous: &ScanReport) -> Result<Self, ScanError> {
        Self::spawn(options, Some(previous))
    }

    /// Consumes the stream into a merged, path-sorted report.
    pub fn collect_report(self) -> ScanReport {
        ScanReport::from_events(self)
    }

    fn spawn(options: ScanOptions, previous: Option<&ScanReport>) -> Result<Self, ScanError> {
        validate_options(&options)?;
        let start = Instant::now();

        let mut layers = options.layers.clone();
        layers.sort_by_key(|layer| match layer {
            ScanLayer::L0 => 0,
            ScanLayer::L1 => 1,
            ScanLayer::L2 => 2,
        });
        layers.dedup();
        let want_l0 = layers.contains(&ScanLayer::L0);
        let want_l1 = layers.contains(&ScanLayer::L1);
        let want_l2 = layers.contains(&ScanLayer::L2);

        let capacity = options.queue_capacity;
        let (tx_out, rx_out) = mpsc::sync_channel::<ScanEvent>(capacity);

        let prior: HashMap<PathBuf, ScanEntry> = if options.force {
            HashMap::new()
        } else {
            previous
                .map(|report| {
                    report
                        .entries
                        .iter()
                        .map(|entry| (entry.path.clone(), entry.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let prior = Arc::new(prior);

        // Bounded work channels feeding L1 and L2. L2 is fed directly from L0 discovery
        // so it never waits on L1.
        let (l1_tx, l1_rx) = if want_l1 {
            let (tx, rx) = mpsc::sync_channel::<FileTask>(capacity);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (l2_tx, l2_rx) = if want_l2 {
            let (tx, rx) = mpsc::sync_channel::<FileTask>(capacity);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        let mut l1_handles: Vec<JoinHandle<LayerWorkerStats>> = Vec::new();
        if let Some(rx) = l1_rx {
            let shared = Arc::new(Mutex::new(rx));
            let limits = DecodeLimits::for_profile(options.profile);
            for _ in 0..options.threads {
                let rx = Arc::clone(&shared);
                let tx = tx_out.clone();
                let handle = thread::Builder::new()
                    .name("peekaboo-scan-l1".to_string())
                    .spawn(move || l1_worker(&rx, &tx, limits))
                    .map_err(|err| ScanError::ThreadSpawn(err.to_string()))?;
                l1_handles.push(handle);
            }
        }

        let mut l2_handles: Vec<JoinHandle<LayerWorkerStats>> = Vec::new();
        if let Some(rx) = l2_rx {
            let shared = Arc::new(Mutex::new(rx));
            let reserve_bytes = thumb_reservation_bytes(options.thumb_size);
            let cap = QuotaManager::new(options.profile).cap_bytes(Category::ThumbnailCache);
            let fit_workers = (cap / reserve_bytes.max(1)).max(1);
            let workers = options.thumb_workers.min(fit_workers).max(1);
            for _ in 0..workers {
                let rx = Arc::clone(&shared);
                let tx = tx_out.clone();
                let profile = options.profile;
                let thumb_size = options.thumb_size;
                let handle = thread::Builder::new()
                    .name("peekaboo-scan-l2".to_string())
                    .spawn(move || l2_worker(&rx, &tx, profile, thumb_size))
                    .map_err(|err| ScanError::ThreadSpawn(err.to_string()))?;
                l2_handles.push(handle);
            }
        }

        let roots: Vec<DirTask> = options
            .roots
            .iter()
            .map(|root| DirTask {
                dir: root.clone(),
                root: root.clone(),
            })
            .collect();
        let queue = Arc::new(DirQueue::new(roots, capacity));
        let config = TraversalConfig {
            want_l0,
            want_l1,
            want_l2,
            include: options.include.clone(),
            exclude: options.exclude.clone(),
            skip_default_excludes: options.skip_default_excludes,
            recursive: options.recursive,
            force: options.force,
        };

        let mut traversal_handles: Vec<JoinHandle<TraversalStats>> = Vec::new();
        for _ in 0..options.threads {
            let queue = Arc::clone(&queue);
            let tx = tx_out.clone();
            let l1 = l1_tx.clone();
            let l2 = l2_tx.clone();
            let prior = Arc::clone(&prior);
            let config = config.clone();
            let handle = thread::Builder::new()
                .name("peekaboo-scan-l0".to_string())
                .spawn(move || {
                    traversal_worker(&queue, &tx, l1.as_ref(), l2.as_ref(), &prior, &config)
                })
                .map_err(|err| ScanError::ThreadSpawn(err.to_string()))?;
            traversal_handles.push(handle);
        }
        // Only the workers and the coordinator may keep senders alive, so the work
        // channels close as soon as traversal (L1) or the L1/L2 handoff finishes.
        drop(l1_tx);
        drop(l2_tx);

        let profile = options.profile;
        let coordinator = thread::Builder::new()
            .name("peekaboo-scan-coordinator".to_string())
            .spawn(move || {
                run_coordinator(
                    start,
                    traversal_handles,
                    l1_handles,
                    l2_handles,
                    tx_out,
                    profile,
                    layers,
                );
            })
            .map_err(|err| ScanError::ThreadSpawn(err.to_string()))?;

        Ok(Self {
            rx: Some(rx_out),
            coordinator: Some(coordinator),
        })
    }
}

impl Iterator for LayeredScan {
    type Item = ScanEvent;

    fn next(&mut self) -> Option<ScanEvent> {
        let event = {
            let rx = self.rx.as_ref()?;
            rx.recv().ok()
        };
        if event.is_none() {
            self.rx = None;
            if let Some(handle) = self.coordinator.take() {
                let _ = handle.join();
            }
        }
        event
    }
}

impl Drop for LayeredScan {
    fn drop(&mut self) {
        // Drop the receiver first so blocked sends fail and workers unwind promptly.
        self.rx = None;
        if let Some(handle) = self.coordinator.take() {
            let _ = handle.join();
        }
    }
}

fn validate_options(options: &ScanOptions) -> Result<(), ScanError> {
    if options.roots.is_empty() {
        return Err(ScanError::NoRoots);
    }
    if options.layers.is_empty() {
        return Err(ScanError::NoLayers);
    }
    if options.threads == 0 {
        return Err(ScanError::InvalidOption(
            "threads must be at least 1".to_string(),
        ));
    }
    if options.queue_capacity == 0 {
        return Err(ScanError::InvalidOption(
            "queue capacity must be at least 1".to_string(),
        ));
    }
    if options.thumb_workers == 0 {
        return Err(ScanError::InvalidOption(
            "thumb workers must be at least 1".to_string(),
        ));
    }
    if options.thumb_size == 0 || options.thumb_size > MAX_THUMB_SIZE {
        return Err(ScanError::InvalidOption(format!(
            "thumb size must be between 1 and {MAX_THUMB_SIZE}"
        )));
    }
    for root in &options.roots {
        let metadata = std::fs::metadata(root).map_err(|err| ScanError::RootIo {
            path: root.clone(),
            message: err.to_string(),
        })?;
        if !metadata.is_dir() {
            return Err(ScanError::RootNotDirectory(root.clone()));
        }
    }
    Ok(())
}

fn thumb_reservation_bytes(thumb_size: u32) -> usize {
    (thumb_size as usize)
        .saturating_mul(thumb_size as usize)
        .saturating_mul(4)
        .max(1)
}

/// Work item handed from L0 discovery to L1 / L2.
#[derive(Debug, Clone)]
struct FileTask {
    path: PathBuf,
    size: u64,
    mtime_ns: u64,
}

#[derive(Debug, Clone)]
struct DirTask {
    dir: PathBuf,
    root: PathBuf,
}

#[derive(Debug, Clone)]
struct TraversalConfig {
    want_l0: bool,
    want_l1: bool,
    want_l2: bool,
    include: Vec<String>,
    exclude: Vec<String>,
    skip_default_excludes: bool,
    recursive: bool,
    force: bool,
}

#[derive(Debug, Default)]
struct TraversalStats {
    files: u64,
    bytes: u64,
    dirs: u64,
    skipped: SkipStats,
    resumed_l1: u64,
    resumed_l2: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct LayerWorkerStats {
    errors: u64,
}

/// Bounded, shared directory task queue. `pending` counts queued, in-flight and deferred
/// tasks; `push` never blocks (overflow stays in the worker's local stack) so workers
/// cannot deadlock when every thread discovers subdirectories at once.
struct DirQueue {
    state: Mutex<DirQueueState>,
    available: Condvar,
    capacity: usize,
}

struct DirQueueState {
    queue: VecDeque<DirTask>,
    pending: usize,
    closed: bool,
}

impl DirQueue {
    fn new(tasks: Vec<DirTask>, capacity: usize) -> Self {
        let pending = tasks.len();
        Self {
            state: Mutex::new(DirQueueState {
                queue: tasks.into(),
                pending,
                closed: pending == 0,
            }),
            available: Condvar::new(),
            capacity: capacity.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, DirQueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, task: DirTask, local: &mut Vec<DirTask>) {
        let mut state = self.lock();
        state.pending += 1;
        if state.queue.len() < self.capacity && !state.closed {
            state.queue.push_back(task);
            self.available.notify_one();
        } else {
            drop(state);
            local.push(task);
        }
    }

    fn pop(&self, local: &mut Vec<DirTask>) -> Option<DirTask> {
        if let Some(task) = local.pop() {
            return Some(task);
        }
        let mut state = self.lock();
        loop {
            if let Some(task) = state.queue.pop_front() {
                return Some(task);
            }
            if state.closed {
                return None;
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Marks one in-flight task finished; closes the queue when nothing is left.
    fn done(&self) {
        let mut state = self.lock();
        state.pending = state.pending.saturating_sub(1);
        if state.pending == 0 {
            state.closed = true;
            self.available.notify_all();
        }
    }

    /// Stops all workers (used when the event consumer went away).
    fn abort(&self) {
        let mut state = self.lock();
        state.pending = 0;
        state.closed = true;
        state.queue.clear();
        self.available.notify_all();
    }
}

fn traversal_worker(
    queue: &DirQueue,
    tx: &SyncSender<ScanEvent>,
    l1_tx: Option<&SyncSender<FileTask>>,
    l2_tx: Option<&SyncSender<FileTask>>,
    prior: &HashMap<PathBuf, ScanEntry>,
    config: &TraversalConfig,
) -> TraversalStats {
    let mut stats = TraversalStats::default();
    let mut local: Vec<DirTask> = Vec::new();
    while let Some(task) = queue.pop(&mut local) {
        let entries = match std::fs::read_dir(&task.dir) {
            Ok(entries) => entries,
            Err(_) => {
                stats.skipped.unreadable += 1;
                queue.done();
                continue;
            }
        };
        stats.dirs += 1;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    stats.skipped.unreadable += 1;
                    continue;
                }
            };
            let name = match entry.file_name().into_string() {
                Ok(name) => name,
                Err(_) => {
                    stats.skipped.invalid_name += 1;
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    stats.skipped.unreadable += 1;
                    continue;
                }
            };
            if file_type.is_symlink() {
                stats.skipped.symlink += 1;
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(&task.root).unwrap_or(&path);
            let relative = relative.to_string_lossy().replace('\\', "/");
            if file_type.is_dir() {
                if config.skip_default_excludes {
                    if is_recycle_name(&name) {
                        stats.skipped.recycle_dir += 1;
                        continue;
                    }
                    if is_system_name(&name) {
                        stats.skipped.system_dir += 1;
                        continue;
                    }
                    if is_hidden_name(&name) {
                        stats.skipped.hidden += 1;
                        continue;
                    }
                }
                if matches_any(&config.exclude, &name, &relative) {
                    stats.skipped.excluded += 1;
                    continue;
                }
                if !config.recursive {
                    stats.skipped.not_recursive += 1;
                    continue;
                }
                queue.push(
                    DirTask {
                        dir: path,
                        root: task.root.clone(),
                    },
                    &mut local,
                );
                continue;
            }
            if !file_type.is_file() {
                stats.skipped.other += 1;
                continue;
            }
            if config.skip_default_excludes && is_hidden_name(&name) {
                stats.skipped.hidden += 1;
                continue;
            }
            if crate::batch::is_staging_name(&name) {
                // Batch staging files are never images, even when hidden names are scanned.
                stats.skipped.hidden += 1;
                continue;
            }
            if matches_any(&config.exclude, &name, &relative) {
                stats.skipped.excluded += 1;
                continue;
            }
            if !is_supported_image_name(&name) {
                stats.skipped.unsupported_extension += 1;
                continue;
            }
            if !config.include.is_empty() && !matches_any(&config.include, &name, &relative) {
                stats.skipped.not_included += 1;
                continue;
            }
            // `DirEntry::metadata` reads stat information without opening the file.
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => {
                    stats.skipped.unreadable += 1;
                    continue;
                }
            };
            let size = metadata.len();
            let mtime_ns = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
                .unwrap_or(0);
            stats.files += 1;
            stats.bytes = stats.bytes.saturating_add(size);

            if config.want_l0
                && tx
                    .send(ScanEvent::L0 {
                        path: path.clone(),
                        entry: L0Entry { size, mtime_ns },
                    })
                    .is_err()
            {
                queue.done();
                queue.abort();
                return stats;
            }

            let previous = if config.force {
                None
            } else {
                prior
                    .get(&path)
                    .filter(|entry| entry.size == size && entry.mtime_ns == mtime_ns)
            };

            if config.want_l1 {
                if let Some(entry) = previous.and_then(|entry| entry.l1.clone()) {
                    stats.resumed_l1 += 1;
                    if tx
                        .send(ScanEvent::L1 {
                            path: path.clone(),
                            size,
                            mtime_ns,
                            entry,
                        })
                        .is_err()
                    {
                        queue.done();
                        queue.abort();
                        return stats;
                    }
                } else if let Some(sender) = l1_tx
                    && sender
                        .send(FileTask {
                            path: path.clone(),
                            size,
                            mtime_ns,
                        })
                        .is_err()
                {
                    queue.done();
                    queue.abort();
                    return stats;
                }
            }

            if config.want_l2 {
                if let Some(entry) = previous.and_then(|entry| entry.l2.clone()) {
                    stats.resumed_l2 += 1;
                    if tx
                        .send(ScanEvent::L2 {
                            path: path.clone(),
                            size,
                            mtime_ns,
                            entry,
                        })
                        .is_err()
                    {
                        queue.done();
                        queue.abort();
                        return stats;
                    }
                } else if let Some(sender) = l2_tx
                    && sender
                        .send(FileTask {
                            path,
                            size,
                            mtime_ns,
                        })
                        .is_err()
                {
                    queue.done();
                    queue.abort();
                    return stats;
                }
            }
        }
        queue.done();
    }
    stats
}

fn recv_task(rx: &Arc<Mutex<Receiver<FileTask>>>) -> Option<FileTask> {
    let guard = rx.lock().unwrap_or_else(PoisonError::into_inner);
    guard.recv().ok()
}

fn l1_worker(
    rx: &Arc<Mutex<Receiver<FileTask>>>,
    tx: &SyncSender<ScanEvent>,
    limits: DecodeLimits,
) -> LayerWorkerStats {
    let mut stats = LayerWorkerStats::default();
    let mut header = Vec::with_capacity(L1_HEADER_BYTES);
    while let Some(task) = recv_task(rx) {
        match read_l1(&task.path, &mut header, limits, task.size, task.mtime_ns) {
            Ok(entry) => {
                if tx
                    .send(ScanEvent::L1 {
                        path: task.path,
                        size: task.size,
                        mtime_ns: task.mtime_ns,
                        entry,
                    })
                    .is_err()
                {
                    break;
                }
            }
            Err(message) => {
                stats.errors += 1;
                if tx
                    .send(ScanEvent::L1 {
                        path: task.path,
                        size: task.size,
                        mtime_ns: task.mtime_ns,
                        entry: L1Entry::failed(message),
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    stats
}

fn l2_worker(
    rx: &Arc<Mutex<Receiver<FileTask>>>,
    tx: &SyncSender<ScanEvent>,
    profile: Profile,
    thumb_size: u32,
) -> LayerWorkerStats {
    let mut stats = LayerWorkerStats::default();
    let limits = DecodeLimits::for_profile(profile);
    let quota = QuotaManager::new(profile);
    let reserve_bytes = thumb_reservation_bytes(thumb_size);
    while let Some(task) = recv_task(rx) {
        let entry = match quota.reserve(Category::ThumbnailCache, reserve_bytes) {
            Ok(_reservation) => match thumbnail_rgba(&task.path, thumb_size, limits) {
                Ok(image) => L2Entry {
                    width: image.width,
                    height: image.height,
                    bytes: image.bytes(),
                    thumbnail: Some(image),
                    error: None,
                },
                Err(err) => {
                    stats.errors += 1;
                    L2Entry::failed(err.to_string())
                }
            },
            Err(err) => {
                stats.errors += 1;
                L2Entry::failed(format!("quota: {err}"))
            }
        };
        if tx
            .send(ScanEvent::L2 {
                path: task.path,
                size: task.size,
                mtime_ns: task.mtime_ns,
                entry,
            })
            .is_err()
        {
            break;
        }
    }
    stats
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

fn run_coordinator(
    start: Instant,
    traversal_handles: Vec<JoinHandle<TraversalStats>>,
    l1_handles: Vec<JoinHandle<LayerWorkerStats>>,
    l2_handles: Vec<JoinHandle<LayerWorkerStats>>,
    tx: SyncSender<ScanEvent>,
    profile: Profile,
    layers: Vec<ScanLayer>,
) {
    let mut stats = ScanStats {
        profile,
        layers,
        ..ScanStats::default()
    };
    let need_l1 = stats.layers.contains(&ScanLayer::L1);
    let need_l2 = stats.layers.contains(&ScanLayer::L2);

    for handle in traversal_handles {
        if let Ok(worker) = handle.join() {
            stats.files += worker.files;
            stats.bytes = stats.bytes.saturating_add(worker.bytes);
            stats.dirs += worker.dirs;
            stats.resumed_l1 += worker.resumed_l1;
            stats.resumed_l2 += worker.resumed_l2;
            let s = worker.skipped;
            stats.skipped.hidden += s.hidden;
            stats.skipped.system_dir += s.system_dir;
            stats.skipped.recycle_dir += s.recycle_dir;
            stats.skipped.excluded += s.excluded;
            stats.skipped.not_included += s.not_included;
            stats.skipped.unsupported_extension += s.unsupported_extension;
            stats.skipped.symlink += s.symlink;
            stats.skipped.not_recursive += s.not_recursive;
            stats.skipped.other += s.other;
            stats.skipped.unreadable += s.unreadable;
            stats.skipped.invalid_name += s.invalid_name;
        }
    }
    stats.elapsed_ms.l0 = elapsed_ms(start);

    for handle in l1_handles {
        if let Ok(worker) = handle.join() {
            stats.l1_errors += worker.errors;
        }
    }
    if need_l1 {
        stats.elapsed_ms.l1 = elapsed_ms(start);
    }

    for handle in l2_handles {
        if let Ok(worker) = handle.join() {
            stats.l2_errors += worker.errors;
        }
    }
    if need_l2 {
        stats.elapsed_ms.l2 = elapsed_ms(start);
    }
    stats.elapsed_ms.total = elapsed_ms(start);

    let _ = tx.send(ScanEvent::Stats { stats });
}

fn matches_any(patterns: &[String], name: &str, relative: &str) -> bool {
    patterns.iter().any(|pattern| {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return false;
        }
        let trimmed = pattern.trim_end_matches('/');
        glob_match(pattern, name)
            || glob_match(pattern, relative)
            || (!trimmed.is_empty() && (glob_match(trimmed, name) || glob_match(trimmed, relative)))
    })
}

/// Case-insensitive shell-style wildcard match supporting `*` and `?`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            pi += 1;
            star_text = ti;
        } else if let Some(star_pos) = star {
            pi = star_pos + 1;
            star_text += 1;
            ti = star_text;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Reads one bounded header buffer and extracts L1 metadata. No pixel data is decoded.
fn read_l1(
    path: &Path,
    header: &mut Vec<u8>,
    limits: DecodeLimits,
    size: u64,
    mtime_ns: u64,
) -> Result<L1Entry, String> {
    let mut file = File::open(path).map_err(|err| format!("open failed: {err}"))?;
    header.clear();
    {
        let mut limited = (&mut file).take(L1_HEADER_BYTES as u64);
        limited
            .read_to_end(header)
            .map_err(|err| format!("read failed: {err}"))?;
    }
    let truncated = header.len() >= L1_HEADER_BYTES;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    // M3-06 sniffer first: optional families are named from magic bytes, never decoded.
    if let Some(optional) = formats::sniff_format(header, extension.as_deref()) {
        return Ok(L1Entry {
            format: optional.name().to_string(),
            width: None,
            height: None,
            color_type: None,
            exif: None,
            optional: true,
            error: None,
            info_v1: None,
        });
    }
    let exif_data = match exif::read_exif_from_header(header) {
        Some(data) => Some(data),
        // The EXIF segment may sit past the header cap; read_exif streams headers only.
        None if truncated => exif::read_exif(path).ok().flatten(),
        None => None,
    };
    let summary = exif_data.as_ref().and_then(exif_summary);
    let orientation = exif_data
        .as_ref()
        .map(ExifData::orientation)
        .unwrap_or(Orientation::NoTransforms);
    let raw_orientation = exif_data.as_ref().and_then(ExifData::orientation_u16);
    match parse_header(header, limits) {
        Ok((format, raw_width, raw_height, color_type)) => {
            let info_v1 = image_info_v1_from_parts(
                path,
                header,
                format.clone(),
                raw_width,
                raw_height,
                &color_type,
                raw_orientation,
                exif_data.as_ref(),
                size,
                mtime_ns,
            );
            let (width, height) = display_dimensions(raw_width, raw_height, orientation);
            Ok(L1Entry {
                format,
                width: Some(width),
                height: Some(height),
                color_type: Some(color_type),
                exif: summary,
                optional: false,
                error: None,
                info_v1: Some(Box::new(info_v1)),
            })
        }
        // Header needed more than L1_HEADER_BYTES (e.g. very large APP segments): fall
        // back to the header-only path (still no pixel data).
        Err(_) if truncated => {
            let info = inspect_limited(path, limits).map_err(|err| err.to_string())?;
            let info_v1 = image_info_v1_limited(path, limits).ok().map(Box::new);
            Ok(L1Entry {
                format: info.format,
                width: Some(info.width),
                height: Some(info.height),
                color_type: Some(info.color_type),
                exif: summary,
                optional: false,
                error: None,
                info_v1,
            })
        }
        Err(err) => Err(err.to_string()),
    }
}

fn exif_summary(data: &ExifData) -> Option<ExifSummary> {
    let get = |tag: u16| {
        data.entries
            .iter()
            .find(|entry| entry.tag == tag)
            .map(|entry| entry.value.clone())
    };
    let capture_time = get(0x9003).or_else(|| get(0x0132));
    let make = get(0x010F);
    let model = get(0x0110);
    let orientation = get(0x0112).and_then(|value| value.trim().parse::<u8>().ok());
    if capture_time.is_none() && make.is_none() && model.is_none() && orientation.is_none() {
        return None;
    }
    Some(ExifSummary {
        capture_time,
        make,
        model,
        orientation,
    })
}

/// Parses a header from the in-memory buffer with `image`'s header-only decoder API.
pub(crate) fn parse_header(
    bytes: &[u8],
    limits: DecodeLimits,
) -> Result<(String, u32, u32, String), DecodeError> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(limits.image_limits());
    let format = reader
        .format()
        .map(|format| format!("{format:?}"))
        .unwrap_or_else(|| "Unknown".to_string());
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    limits.check_dimensions(width, height)?;
    Ok((
        format,
        width,
        height,
        color_name(decoder.color_type()).to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TAG: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT_TAG.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("peekaboo-scan-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        })
        .save(path)
        .unwrap();
    }

    fn write_jpeg(path: &Path, width: u32, height: u32) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 96])
        })
        .save(path)
        .unwrap();
    }

    fn options(roots: Vec<PathBuf>) -> ScanOptions {
        ScanOptions {
            roots,
            threads: 2,
            queue_capacity: 8,
            ..ScanOptions::default()
        }
    }

    fn ftyp_heic() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&24u32.to_be_bytes());
        out.extend_from_slice(b"ftyp");
        out.extend_from_slice(b"heic");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(b"mif1");
        out.extend_from_slice(b"heic");
        out
    }

    #[test]
    fn l0_lists_corrupt_images_without_opening_them() {
        let dir = temp_dir("l0");
        write_png(&dir.join("good.png"), 12, 10);
        // Valid extension, nonsense bytes: L0 must still list it and never parse it.
        let corrupt = b"this is not a png at all".to_vec();
        std::fs::write(dir.join("broken.png"), &corrupt).unwrap();
        std::fs::write(dir.join("notes.txt"), b"ignored").unwrap();

        let report = scan_report(ScanOptions {
            roots: vec![dir.clone()],
            layers: vec![ScanLayer::L0],
            ..options(vec![dir.clone()])
        })
        .unwrap();

        assert_eq!(report.entries.len(), 2, "{:?}", report.entries);
        let broken = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("broken.png"))
            .unwrap();
        assert_eq!(broken.size, corrupt.len() as u64);
        assert!(broken.mtime_ns > 0);
        assert!(broken.l1.is_none(), "L0 must not read headers");
        assert!(broken.l2.is_none(), "L0 must not decode pixels");
        assert_eq!(report.stats.files, 2);
        assert!(report.stats.bytes >= corrupt.len() as u64);
        assert_eq!(report.stats.layers, vec![ScanLayer::L0]);
        assert_eq!(report.stats.skipped.unsupported_extension, 1);
        assert_eq!(report.stats.elapsed_ms.l1, 0);
        assert_eq!(report.stats.elapsed_ms.l2, 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn l1_reads_format_dimensions_colour_exif_and_optional_formats() {
        let dir = temp_dir("l1");
        write_png(&dir.join("a.png"), 20, 14);
        let oriented = dir.join("oriented.jpg");
        crate::test_support::write_oriented_jpeg(&oriented, 64, 48, 6);
        std::fs::write(dir.join("phone.heic"), ftyp_heic()).unwrap();
        std::fs::write(dir.join("broken.png"), b"not an image").unwrap();

        let report = scan_report(ScanOptions {
            roots: vec![dir.clone()],
            layers: vec![ScanLayer::L1],
            ..options(vec![dir.clone()])
        })
        .unwrap();

        let png = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("a.png"))
            .unwrap();
        let l1 = png.l1.as_ref().expect("L1 entry");
        assert_eq!(l1.format, "Png");
        assert_eq!(l1.width, Some(20));
        assert_eq!(l1.height, Some(14));
        assert_eq!(l1.color_type.as_deref(), Some("Rgb8"));
        assert!(!l1.optional);
        assert!(l1.error.is_none());

        let jpg = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("oriented.jpg"))
            .unwrap();
        let l1 = jpg.l1.as_ref().unwrap();
        assert_eq!(l1.format, "Jpeg");
        // Orientation 6 rotates 64x48 into display dimensions 48x64, same as `inspect`.
        assert_eq!((l1.width, l1.height), (Some(48), Some(64)));
        let exif = l1.exif.as_ref().expect("orientation EXIF summary");
        assert_eq!(exif.orientation, Some(6));

        let heic = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("phone.heic"))
            .unwrap();
        let l1 = heic.l1.as_ref().unwrap();
        assert_eq!(l1.format, "HEIC");
        assert!(l1.optional);
        assert!(l1.width.is_none());
        assert!(l1.error.is_none());

        let broken = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("broken.png"))
            .unwrap();
        let l1 = broken.l1.as_ref().unwrap();
        assert!(l1.error.is_some());
        assert_eq!(report.stats.l1_errors, 1);

        // L1 also feeds L0 fields into the merged report.
        assert_eq!(
            png.size,
            std::fs::metadata(dir.join("a.png")).unwrap().len()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_skips_hidden_system_and_recycle_directories_and_honours_lists() {
        let dir = temp_dir("skip");
        write_png(&dir.join("keep.png"), 8, 8);
        write_jpeg(&dir.join("keep.jpg"), 8, 8);
        write_png(&dir.join(".hidden/a.png"), 4, 4);
        write_png(&dir.join("$RECYCLE.BIN/b.png"), 4, 4);
        write_png(&dir.join("System Volume Information/c.png"), 4, 4);
        write_png(&dir.join("sub/deep.png"), 4, 4);
        write_png(&dir.join("skipme/out.png"), 4, 4);
        std::fs::write(dir.join(".hidden.png"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();

        let report = scan_report(ScanOptions {
            layers: vec![ScanLayer::L0],
            exclude: vec!["skipme".to_string()],
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let rels: Vec<String> = report
            .entries
            .iter()
            .map(|e| {
                e.path
                    .strip_prefix(&dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(rels, vec!["keep.jpg", "keep.png", "sub/deep.png"]);
        assert!(
            report.stats.skipped.hidden >= 2,
            "{:?}",
            report.stats.skipped
        );
        assert_eq!(report.stats.skipped.recycle_dir, 1);
        assert_eq!(report.stats.skipped.system_dir, 1);
        assert_eq!(report.stats.skipped.excluded, 1);
        assert_eq!(report.stats.skipped.unsupported_extension, 1);

        let included = scan_report(ScanOptions {
            layers: vec![ScanLayer::L0],
            include: vec!["*.jpg".to_string()],
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let names: Vec<_> = included
            .entries
            .iter()
            .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["keep.jpg"]);
        assert!(included.stats.skipped.not_included >= 1);

        // Without the default excludes hidden, system and recycle directories are scanned.
        let all = scan_report(ScanOptions {
            layers: vec![ScanLayer::L0],
            skip_default_excludes: false,
            ..options(vec![dir.clone()])
        })
        .unwrap();
        assert!(all.entries.iter().any(|e| e.path.ends_with("a.png")));
        assert!(all.entries.iter().any(|e| e.path.ends_with("b.png")));
        assert!(all.entries.iter().any(|e| e.path.ends_with("c.png")));
        assert_eq!(all.stats.skipped.hidden, 0);

        let flat = scan_report(ScanOptions {
            layers: vec![ScanLayer::L0],
            recursive: false,
            ..options(vec![dir.clone()])
        })
        .unwrap();
        assert!(
            flat.entries
                .iter()
                .all(|e| e.path.parent() == Some(dir.as_path()))
        );
        assert!(flat.stats.skipped.not_recursive >= 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn batch_staging_files_are_skipped_even_when_hidden_names_are_scanned() {
        let dir = temp_dir("staging-skip");
        write_png(&dir.join("keep.png"), 8, 8);
        write_png(
            &dir.join(".peekaboo-tmp-00000000-0000-4000-8000-000000000001.png"),
            4,
            4,
        );
        let report = scan_report(ScanOptions {
            layers: vec![ScanLayer::L0],
            skip_default_excludes: false,
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let names: Vec<String> = report
            .entries
            .iter()
            .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["keep.png"]);
        assert!(report.stats.skipped.hidden >= 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn layers_can_be_rerun_and_resumed_by_fingerprint() {
        let dir = temp_dir("resume");
        write_png(&dir.join("a.png"), 16, 12);
        write_png(&dir.join("b.png"), 16, 12);

        let full = ScanOptions {
            layers: vec![ScanLayer::L0, ScanLayer::L1, ScanLayer::L2],
            thumb_size: 16,
            ..options(vec![dir.clone()])
        };
        let first = scan_report(full.clone()).unwrap();
        assert_eq!(first.entries.len(), 2);
        for entry in &first.entries {
            let l1 = entry.l1.as_ref().expect("L1 result");
            assert_eq!(l1.format, "Png");
            let l2 = entry.l2.as_ref().expect("L2 thumbnail");
            assert!(l2.thumbnail.is_some());
            assert_eq!(l2.bytes, l2.thumbnail.as_ref().unwrap().bytes());
            assert!(l2.width <= 16 && l2.height <= 16);
        }
        assert_eq!(first.stats.resumed_l1, 0);
        assert_eq!(first.stats.resumed_l2, 0);

        // Re-running a layer from scratch is always allowed and gives the same entries.
        let rerun = scan_report(ScanOptions {
            layers: vec![ScanLayer::L1],
            ..full.clone()
        })
        .unwrap();
        assert_eq!(rerun.entries.len(), 2);
        assert!(rerun.entries.iter().all(|e| e.l1.is_some()));
        assert!(rerun.entries.iter().all(|e| e.l2.is_none()));
        assert_eq!(rerun.stats.skipped, first.stats.skipped);

        // Resuming reuses both layers for the unchanged files and only processes new work.
        write_png(&dir.join("c.png"), 10, 10);
        let resumed = LayeredScan::resume(full.clone(), &first)
            .unwrap()
            .collect_report();
        assert_eq!(resumed.entries.len(), 3);
        assert_eq!(resumed.stats.resumed_l1, 2);
        assert_eq!(resumed.stats.resumed_l2, 2);
        let c = resumed
            .entries
            .iter()
            .find(|e| e.path.ends_with("c.png"))
            .unwrap();
        assert!(c.l1.is_some() && c.l2.is_some());
        assert_eq!(resumed.stats.files, 3);

        // A changed file (different size) is re-read despite the resume state.
        write_png(&dir.join("a.png"), 24, 18);
        let changed = scan_report(ScanOptions {
            force: false,
            ..full.clone()
        })
        .unwrap();
        assert_eq!(changed.stats.resumed_l1, 0);
        let resumed_changed = {
            // Resume against `resumed`, where `a.png` had the old fingerprint.
            LayeredScan::resume(full.clone(), &resumed)
                .unwrap()
                .collect_report()
        };
        let a = resumed_changed
            .entries
            .iter()
            .find(|e| e.path.ends_with("a.png"))
            .unwrap();
        assert_eq!(a.l1.as_ref().unwrap().width, Some(24));
        assert_eq!(
            resumed_changed.stats.resumed_l1, 2,
            "b.png and c.png reused"
        );

        // `force` ignores the resume report entirely.
        let forced = scan_report(ScanOptions {
            force: true,
            ..full
        })
        .unwrap();
        assert_eq!(forced.stats.resumed_l1, 0);
        assert_eq!(forced.stats.resumed_l2, 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn l0_events_stream_before_l1_and_stats_come_last() {
        let dir = temp_dir("stream");
        for i in 0..10 {
            write_png(&dir.join(format!("img{i}.png")), 4, 4);
        }
        let mut scan = LayeredScan::new(ScanOptions {
            layers: vec![ScanLayer::L0, ScanLayer::L1, ScanLayer::L2],
            thumb_size: 8,
            threads: 2,
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let first = scan.next().expect("first event");
        assert!(matches!(first, ScanEvent::L0 { .. }), "{first:?}");
        let mut events: Vec<ScanEvent> = vec![first];
        events.extend(scan.collect::<Vec<_>>());
        assert!(matches!(events.last(), Some(ScanEvent::Stats { .. })));
        let l0 = events
            .iter()
            .filter(|e| matches!(e, ScanEvent::L0 { .. }))
            .count();
        let l1 = events
            .iter()
            .filter(|e| matches!(e, ScanEvent::L1 { .. }))
            .count();
        let l2 = events
            .iter()
            .filter(|e| matches!(e, ScanEvent::L2 { .. }))
            .count();
        assert_eq!((l0, l1, l2), (10, 10, 10));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dropping_the_stream_early_stops_all_workers() {
        let dir = temp_dir("drop");
        for i in 0..32 {
            write_png(&dir.join(format!("img{i}.png")), 24, 24);
        }
        let mut scan = LayeredScan::new(ScanOptions {
            layers: vec![ScanLayer::L0, ScanLayer::L1, ScanLayer::L2],
            thumb_size: 16,
            threads: 2,
            queue_capacity: 2,
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let first = scan.next().expect("first event");
        assert!(matches!(first, ScanEvent::L0 { .. }), "{first:?}");
        drop(scan);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn l2_records_decode_errors_and_respects_the_thumbnail_size() {
        let dir = temp_dir("l2");
        write_png(&dir.join("ok.png"), 64, 48);
        std::fs::write(dir.join("bad.png"), b"corrupt").unwrap();

        let report = scan_report(ScanOptions {
            layers: vec![ScanLayer::L2],
            thumb_size: 16,
            profile: Profile::Lean,
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let ok = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("ok.png"))
            .unwrap();
        let l2 = ok.l2.as_ref().unwrap();
        assert_eq!((l2.width, l2.height), (16, 12));
        assert_eq!(l2.bytes, 16 * 12 * 4);
        assert!(l2.error.is_none());
        let bad = report
            .entries
            .iter()
            .find(|e| e.path.ends_with("bad.png"))
            .unwrap();
        assert!(bad.l2.as_ref().unwrap().error.is_some());
        assert_eq!(report.stats.l2_errors, 1);
        assert_eq!(report.stats.layers, vec![ScanLayer::L2]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stats_serialize_files_bytes_skips_and_elapsed() {
        let dir = temp_dir("stats");
        write_png(&dir.join("x.png"), 8, 8);
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        std::fs::write(dir.join(".hidden"), b"x").unwrap();

        let report = scan_report(ScanOptions {
            layers: vec![ScanLayer::L0, ScanLayer::L1],
            ..options(vec![dir.clone()])
        })
        .unwrap();
        let json = serde_json::to_value(&report.stats).unwrap();
        assert_eq!(json["profile"], "default");
        assert_eq!(json["layers"], serde_json::json!(["l0", "l1"]));
        assert_eq!(json["files"], 1);
        assert!(json["bytes"].as_u64().unwrap() > 0);
        assert_eq!(json["dirs"], 2);
        assert_eq!(json["skipped"]["hidden"], 1);
        for reason in [
            "hidden",
            "system_dir",
            "recycle_dir",
            "excluded",
            "not_included",
            "unsupported_extension",
            "symlink",
            "not_recursive",
            "other",
            "unreadable",
            "invalid_name",
        ] {
            assert!(
                json["skipped"][reason].is_u64(),
                "missing skip reason {reason}"
            );
        }
        assert!(json["elapsed_ms"]["l0"].is_u64());
        assert!(json["elapsed_ms"]["l1"].is_u64());
        assert!(json["elapsed_ms"]["l2"].is_u64());
        assert!(json["elapsed_ms"]["total"].is_u64());

        let report_json = serde_json::to_value(&report).unwrap();
        let entry = &report_json["entries"][0];
        assert_eq!(entry["l1"]["format"], "Png");
        assert!(entry["path"].as_str().unwrap().ends_with("x.png"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn roots_are_required_and_must_be_directories() {
        let err = LayeredScan::new(ScanOptions::default()).unwrap_err();
        assert!(matches!(err, ScanError::NoRoots));
        assert_eq!(err.code(), "invalid_argument");

        let err = LayeredScan::new(ScanOptions {
            roots: vec![PathBuf::from("/definitely/not/a/real/peekaboo/root")],
            ..ScanOptions::default()
        })
        .unwrap_err();
        assert!(matches!(err, ScanError::RootIo { .. }));
        assert_eq!(err.code(), "io_error");

        let dir = temp_dir("notdir");
        let file = dir.join("file.png");
        std::fs::write(&file, b"x").unwrap();
        let err = LayeredScan::new(ScanOptions {
            roots: vec![file],
            ..ScanOptions::default()
        })
        .unwrap_err();
        assert!(matches!(err, ScanError::RootNotDirectory(_)));

        let err = LayeredScan::new(ScanOptions {
            roots: vec![dir.clone()],
            layers: Vec::new(),
            ..ScanOptions::default()
        })
        .unwrap_err();
        assert!(matches!(err, ScanError::NoLayers));

        assert!(parse_layers("l0,l1").is_ok());
        assert!(parse_layers("").is_err());
        assert!(parse_layers("l3").is_err());
        assert!(
            LayeredScan::new(ScanOptions {
                roots: vec![dir.clone()],
                thumb_size: 0,
                ..ScanOptions::default()
            })
            .is_err()
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn glob_matches_names_and_relative_paths_case_insensitively() {
        assert!(glob_match("*.png", "A.PNG"));
        assert!(glob_match("sub/*.jpg", "sub/x.jpg"));
        assert!(glob_match("?.png", "a.png"));
        assert!(!glob_match("?.png", "ab.png"));
        assert!(matches_any(
            &["skip*".to_string()],
            "skipme",
            "nested/skipme"
        ));
        assert!(matches_any(&["sub/".to_string()], "sub", "sub"));
    }
}
