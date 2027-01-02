use clap::{Parser, Subcommand};
use serde::Serialize;
use serde_json::json;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;

mod ai_edit;
mod assoc;
mod batch;
mod cache;
mod index;
mod list;
mod measure;
mod ocr;
mod pack;
mod scan;
mod view;
mod watch;

/// Additive schema version carried by every JSON success and error object.
pub(crate) const SCHEMA_VERSION: u32 = 1;

/// Peekaboo: a tiny, memory-conscious image inspector.
#[derive(Parser, Debug)]
#[command(name = "peekaboo", version, about, long_about = None)]
struct Cli {
    /// Emit machine-readable JSON on stdout (the default for every subcommand)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

/// JSON result of `peekaboo thumb`.
#[derive(Serialize)]
struct ThumbOutput {
    path: String,
    /// Region actually thumbnailed: the requested region, or the whole image.
    region: peekaboo_core::Region,
}

/// Structured error payload emitted on stderr for runtime failures.
#[derive(Serialize)]
struct ErrorOutput {
    error: ErrorDetail,
    schema_version: u32,
}

#[derive(Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: String,
    /// Optional format family name for `unsupported_format` errors.
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'static str>,
}

/// Error with a stable machine-readable code (see docs/CLI.md).
#[derive(Debug)]
struct CliError {
    code: &'static str,
    message: String,
}

impl CliError {
    pub(crate) fn boxed(code: &'static str, message: impl Into<String>) -> Box<dyn Error> {
        Box::new(Self {
            code,
            message: message.into(),
        })
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for CliError {}

/// Classify a runtime error into a stable code, message and optional format name.
fn classify(err: &(dyn Error + 'static)) -> (&'static str, String, Option<&'static str>) {
    if let Some(pe) = err.downcast_ref::<peekaboo_core::ProfileError>() {
        let (code, message, format) = classify(pe.inner.as_ref());
        return (
            code,
            format!("{message} (profile '{}')", pe.profile.name()),
            format,
        );
    }
    if let Some(cli) = err.downcast_ref::<CliError>() {
        return (cli.code, cli.message.clone(), None);
    }
    if let Some(codec) = err.downcast_ref::<peekaboo_codecs::CodecHostError>() {
        return (codec.code(), codec.to_string(), None);
    }
    if let Some(url) = err.downcast_ref::<peekaboo_url::UrlInputError>() {
        return (url.code(), url.to_string(), None);
    }
    if let Some(measure) = err.downcast_ref::<peekaboo_core::MeasureError>() {
        return (measure.code(), measure.to_string(), None);
    }
    if let Some(scan) = err.downcast_ref::<peekaboo_core::ScanError>() {
        return (scan.code(), scan.to_string(), None);
    }
    if let Some(idx) = err.downcast_ref::<peekaboo_core::IndexError>() {
        return (idx.code(), idx.to_string(), None);
    }
    if let Some(region) = peekaboo_core::region_error_of(err) {
        return (region.code(), region.to_string(), None);
    }
    let mut format = None;
    let code = match err.downcast_ref::<peekaboo_core::DecodeError>() {
        Some(peekaboo_core::DecodeError::Io(_)) => "io_error",
        Some(peekaboo_core::DecodeError::DimensionsExceeded { .. })
        | Some(peekaboo_core::DecodeError::AllocationExceeded { .. })
        | Some(peekaboo_core::DecodeError::Quota { .. }) => "limit_error",
        Some(peekaboo_core::DecodeError::UnsupportedFormat { format: name, .. }) => {
            format = Some(*name);
            "unsupported_format"
        }
        Some(peekaboo_core::DecodeError::Image(_))
        | Some(peekaboo_core::DecodeError::Jpeg(_))
        | Some(peekaboo_core::DecodeError::Stream(_)) => "decode_error",
        None if err.downcast_ref::<std::io::Error>().is_some() => "io_error",
        None if err.downcast_ref::<image::ImageError>().is_some() => "decode_error",
        None if err.downcast_ref::<peekaboo_core::QuotaError>().is_some() => "limit_error",
        _ => "error",
    };
    (code, err.to_string(), format)
}

fn parse_profile_choice(
    flag: Option<String>,
    env_value: Option<String>,
) -> Result<peekaboo_core::Profile, Box<dyn Error>> {
    let (name, source) = match flag.filter(|s| !s.trim().is_empty()) {
        Some(name) => (name, "--profile"),
        None => match env_value.filter(|s| !s.trim().is_empty()) {
            Some(name) => (name, "PEEKABOO_PROFILE"),
            None => return Ok(peekaboo_core::Profile::Default),
        },
    };
    peekaboo_core::Profile::parse(name.trim()).ok_or_else(|| {
        CliError::boxed(
            "invalid_argument",
            format!("unknown profile '{name}' from {source} (expected lean, default or roomy)"),
        )
    })
}

pub(crate) fn resolve_profile(
    flag: Option<String>,
) -> Result<peekaboo_core::Profile, Box<dyn Error>> {
    parse_profile_choice(flag, std::env::var("PEEKABOO_PROFILE").ok())
}

pub(crate) fn emit<T: Serialize>(value: &T, pretty: bool) {
    let mut v = serde_json::to_value(value).expect("serialize json");
    if let Some(obj) = v.as_object_mut() {
        obj.insert("schema_version".to_string(), json!(SCHEMA_VERSION));
    }
    peekaboo_codecs::restore_value(&mut v);
    let text = if pretty {
        serde_json::to_string_pretty(&v)
    } else {
        serde_json::to_string(&v)
    }
    .expect("serialize json");
    println!("{text}");
}

fn parse_rendering_intent(raw: &str) -> Result<peekaboo_core::RenderingIntent, Box<dyn Error>> {
    peekaboo_core::RenderingIntent::parse(raw).ok_or_else(|| {
        CliError::boxed(
            "invalid_argument",
            format!(
                "invalid --rendering-intent '{raw}' (expected relative-colorimetric or perceptual)"
            ),
        )
    })
}

fn emit_with_intent<T: Serialize>(value: &T, intent: peekaboo_core::RenderingIntent, pretty: bool) {
    let mut json = serde_json::to_value(value).expect("serialize json");
    if let Some(obj) = json.as_object_mut() {
        obj.insert("rendering_intent".to_string(), json!(intent.as_str()));
    }
    emit(&json, pretty);
}

fn parse_region_flag(raw: Option<String>) -> Result<Option<peekaboo_core::Region>, Box<dyn Error>> {
    raw.map(|s| peekaboo_core::Region::parse(&s))
        .transpose()
        .map_err(Into::into)
}

fn parse_at(s: &str) -> Result<(u32, u32), String> {
    let (x, y) = s
        .split_once(',')
        .ok_or_else(|| format!("invalid --at '{s}' (expected X,Y)"))?;
    let x: u32 = x
        .trim()
        .parse()
        .map_err(|_| format!("invalid --at '{s}' (expected X,Y)"))?;
    let y: u32 = y
        .trim()
        .parse()
        .map_err(|_| format!("invalid --at '{s}' (expected X,Y)"))?;
    Ok((x, y))
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Read only the image header and emit machine-readable JSON.
    /// No pixel data is decoded.
    Info {
        path: PathBuf,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Report built-in and optional image formats with decoder route and availability.
    Formats {
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Enumerate a directory and emit header-only image metadata.
    List {
        dir: PathBuf,
        /// Sort order: natural, name-bytes, mtime, captured, size or pixels
        #[arg(long, default_value = "natural")]
        sort: String,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Compare two images: metadata differences and structural pixel diff.
    Compare {
        a: PathBuf,
        b: PathBuf,
        /// Region of interest X,Y,W,H in display-oriented source pixels
        #[arg(long)]
        region: Option<String>,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
    },
    /// Sample one pixel as RGBA plus a #rrggbb hex string.
    PickColor {
        path: PathBuf,
        /// Pixel coordinates in image space, X,Y (0-based)
        #[arg(long)]
        at: String,
        /// Region of interest X,Y,W,H in display-oriented source pixels; --at must lie inside
        #[arg(long)]
        region: Option<String>,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Colour space of returned values: raw (default) or srgb
        #[arg(long, default_value = "raw")]
        color_space: String,
        /// ICC rendering intent for colour normalisation: relative-colorimetric (default) or perceptual
        #[arg(long, default_value = "relative-colorimetric")]
        rendering_intent: String,
    },
    /// Sample a source-pixel grid around one coordinate (the GUI magnifier's CLI
    /// equivalent), optionally isolating one channel, and emit JSON.
    Inspect {
        path: PathBuf,
        /// Centre coordinate in display-oriented source pixels, X,Y (0-based)
        #[arg(long)]
        at: String,
        /// Grid side length in source pixels, 1..=33 (odd keeps the point centred; default 15)
        #[arg(long, default_value_t = 15)]
        size: u32,
        /// Isolate one channel: rgb (default), r, g, b, a or luma
        #[arg(long, default_value = "rgb")]
        channel: String,
        /// Region of interest X,Y,W,H in display-oriented source pixels; --at must lie inside
        #[arg(long)]
        region: Option<String>,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Watch a directory and emit a JSON event per new image (read-only, foreground).
    Watch {
        dir: PathBuf,
        /// Poll interval in milliseconds
        #[arg(long, default_value_t = 500)]
        interval: u64,
        /// Emit current images once and exit
        #[arg(long)]
        once: bool,
        /// Exit after emitting this many image events
        #[arg(long)]
        max_events: Option<u64>,
        /// Exit after this many milliseconds
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Run a JSON batch plan (convert / rename / resize / copy / watermark); dry-run unless --apply/--allow-writes.
    Batch {
        /// Path to a JSON plan file (not needed with --resume)
        #[arg(required_unless_present = "resume")]
        plan: Option<PathBuf>,
        /// Explicit opt-in: execute the plan with a per-op journal and receipt (alias: --apply)
        #[arg(long, visible_alias = "apply")]
        allow_writes: bool,
        /// Allow overwriting an existing output (never allows overwriting an input)
        #[arg(long)]
        force: bool,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Resume an interrupted journaled batch from its journal file
        #[arg(long)]
        resume: Option<PathBuf>,
    },
    /// Write a downscaled PNG thumbnail (JPEG uses reduced-scale decoding).
    /// Requires --allow-writes; never overwrites the input file.
    Thumb {
        path: PathBuf,
        /// Longest edge of the thumbnail, in pixels
        #[arg(long, default_value_t = 128)]
        size: u32,
        /// Output path (defaults to <input>_thumb.png)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Region of interest X,Y,W,H in display-oriented source pixels to crop before scaling
        #[arg(long)]
        region: Option<String>,
        /// Explicit opt-in: permit writing a thumbnail file
        #[arg(long)]
        allow_writes: bool,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Strip EXIF (incl. GPS)/XMP/IPTC metadata from the output (default true;
        /// pass --strip-metadata false to keep EXIF)
        #[arg(long, default_value = "true", action = clap::ArgAction::Set)]
        strip_metadata: bool,
        /// Keep the source ICC colour profile in the output
        #[arg(long)]
        keep_icc: bool,
    },
    /// Read EXIF metadata from a JPEG header (no pixel decoding) as JSON.
    Exif { path: PathBuf },
    /// Compute a quota-bounded RGB + luma histogram from tiles as JSON.
    Histogram {
        path: PathBuf,
        /// Aggregate the 256 bins into N equal-width buckets (1..=256)
        #[arg(long)]
        buckets: Option<usize>,
        /// Subsample every N-th pixel per axis (default 1)
        #[arg(long, default_value_t = 1)]
        stride: usize,
        /// Region of interest X,Y,W,H in display-oriented source pixels
        #[arg(long)]
        region: Option<String>,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Colour space of returned values: raw (default) or srgb
        #[arg(long, default_value = "raw")]
        color_space: String,
        /// ICC rendering intent for colour normalisation: relative-colorimetric (default) or perceptual
        #[arg(long, default_value = "relative-colorimetric")]
        rendering_intent: String,
    },
    /// Print the memory budget policy as JSON.
    Budget {
        /// Memory profile: lean (96 MB), default (140 MB) or roomy (256 MB)
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Manage optional AI sidecar packs (list / install / run / remove).
    Pack {
        #[command(subcommand)]
        action: pack::PackCommand,
    },
    /// Inspect the ingest fingerprint and cache state for any supported image.
    Prepare {
        /// Source image path
        path: PathBuf,
        /// Cache directory (defaults to PEEKABOO_CACHE_DIR or the user cache dir)
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Write prepared tiles into the cache; without it this is a read-only dry run
        #[arg(long)]
        allow_writes: bool,
        /// Memory profile: lean, default or roomy
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Inspect, preview or apply opt-in per-user file associations (Windows).
    Assoc {
        #[command(subcommand)]
        action: assoc::AssocCommand,
    },
    /// Launch the GUI shell with the given image or folder (foreground, no daemon).
    View {
        /// Image file or folder to open in peekaboo-gui
        path: PathBuf,
        /// Memory profile forwarded to peekaboo-gui
        #[arg(long)]
        profile: Option<String>,
        /// Human–agent co-viewing channel (VIEW-05): forward `--control stdio` so
        /// the GUI reads newline-delimited JSON requests from stdin and answers on
        /// stdout while the window runs; no daemon, one agent per window
        #[arg(long)]
        control: Option<String>,
        /// Opt-in for set_view_state / set_selection on the control channel
        /// (reads are always free; this never grants any file write)
        #[arg(long)]
        allow_ui_control: bool,
        /// Open the A/B comparison view with this image as B (VIEW-03)
        #[arg(long)]
        compare: Option<PathBuf>,
        /// Comparison layout: split (default) or side-by-side
        #[arg(long)]
        compare_mode: Option<String>,
        /// Split slider position 0.0..=1.0 (default 0.5)
        #[arg(long)]
        split: Option<f64>,
        /// Start with the difference highlight on
        #[arg(long)]
        diff: bool,
        /// ICC rendering intent for the display colour pass: relative-colorimetric (default) or perceptual
        #[arg(long)]
        rendering_intent: Option<String>,
    },
    /// Layered offline scan of user-named roots (L0 entries, L1 headers, optional L2 thumbs).
    Scan {
        /// Root directories to scan (required; there is no default root)
        roots: Vec<PathBuf>,
        /// Layers to run: comma-separated l0,l1,l2 (default l0,l1; l2 decodes thumbnails)
        #[arg(long, default_value = "l0,l1")]
        layers: String,
        /// Include pattern (repeatable): wildcard matched against the file name or relative path
        #[arg(long = "include")]
        include: Vec<String>,
        /// Exclude pattern (repeatable): matching directories are pruned
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Scan hidden names, system directories and recycle bins too
        #[arg(long)]
        no_default_excludes: bool,
        /// Do not recurse into subdirectories
        #[arg(long)]
        no_recursive: bool,
        /// Traversal and L1 worker threads
        #[arg(long)]
        threads: Option<usize>,
        /// Capacity of each bounded queue between layers
        #[arg(long)]
        queue_capacity: Option<usize>,
        /// L2 thumbnail worker threads
        #[arg(long)]
        thumb_workers: Option<usize>,
        /// L2 thumbnail longest edge in pixels (1..=1024)
        #[arg(long, default_value_t = 128)]
        thumb_size: u32,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Explicit foreground index maintenance (rebuildable cache, no daemon).
    Index {
        #[command(subcommand)]
        action: IndexCommand,
    },
    /// Inspect or purge the bounded index, thumbnail and tile caches (IDX-03).
    Cache {
        #[command(subcommand)]
        action: CacheCommand,
    },
    /// Measurement and sampling tools: ruler, palette, region statistics and diff export.
    Measure {
        #[command(subcommand)]
        action: measure::MeasureCommand,
    },
    /// Run the installed offline OCR sidecar on an image and emit its JSON.
    Ocr { path: PathBuf },
    /// Run the local AI retouch backend (erase / inpaint / text_edit) as a new PNG.
    /// Requires --allow-writes; the source is never overwritten (AGENT-17).
    Retouch {
        /// Source image path
        path: PathBuf,
        /// Retouch operation: erase, inpaint or text_edit
        #[arg(long)]
        mode: String,
        /// Text instruction for the backend (max 200 characters)
        #[arg(long)]
        prompt: String,
        /// Selection X,Y,W,H in display-oriented source pixels
        #[arg(long)]
        rect: Option<String>,
        /// Optional mask PNG path in source coordinates
        #[arg(long)]
        mask: Option<PathBuf>,
        /// Output PNG path (defaults to <stem>-retouch.png; must not exist)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Explicit opt-in: permit writing a new output file
        #[arg(long)]
        allow_writes: bool,
        /// Backend timeout in milliseconds (default 180000)
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Ask the local agent backend for a validated edit plan (crop / adjust /
    /// mosaic / redact / retouch ops). Read-only: nothing is written (AGENT-17).
    Plan {
        /// Source image path
        path: PathBuf,
        /// Natural-language edit instruction (max 500 characters)
        #[arg(long)]
        instruction: String,
        /// Optional drag-selection X,Y,W,H forwarded to the backend
        #[arg(long)]
        selection: Option<String>,
        /// Backend timeout in milliseconds (default 120000)
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Run the local enhance backend (denoise / upscale / deblur) as a new PNG.
    /// Requires --allow-writes; the source is never overwritten (AGENT-17).
    Upscale {
        /// Source image path
        path: PathBuf,
        /// Enhancement operation: denoise, upscale or deblur
        #[arg(long)]
        mode: String,
        /// Upscale factor (1..=4 for upscale, 1 otherwise)
        #[arg(long, default_value_t = 1)]
        scale: u32,
        /// Output PNG path (defaults to <stem>-denoise/-upscale/-deblur.png)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Explicit opt-in: permit writing a new output file
        #[arg(long)]
        allow_writes: bool,
        /// Backend timeout in milliseconds (default 180000)
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Run the local background-removal backend into a cutout PNG.
    /// Requires --allow-writes; the source is never overwritten (AGENT-17).
    Bgremove {
        /// Source image path
        path: PathBuf,
        /// Output background: transparent (default), white or black
        #[arg(long, default_value = "transparent")]
        background: String,
        /// Output PNG path (defaults to <stem>-nobg.png)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Explicit opt-in: permit writing a new output file
        #[arg(long)]
        allow_writes: bool,
        /// Backend timeout in milliseconds (default 180000)
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Explicitly check packaging/releases.json for a newer release (UXH-03).
    /// Only runs when invoked by the user; no background timer or automatic network request.
    CheckUpdates {
        /// Optional local releases.json path or https URL (default: canonical release manifest)
        #[arg(long)]
        source: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum CacheCommand {
    /// Show byte usage and caps for index, thumbnails and tiles.
    Stats {
        /// Cache directory (default: PEEKABOO_CACHE_DIR or the OS user cache dir)
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Delete one cache category (or all) without touching source images.
    Purge {
        /// Category to clear: index, thumbs, tiles or all
        #[arg(long)]
        what: String,
        /// Cache directory (default: PEEKABOO_CACHE_DIR or the OS user cache dir)
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
}

#[derive(Subcommand, Debug)]
enum IndexCommand {
    /// Refresh the persistent index for user-named roots (incremental by fingerprint).
    Refresh {
        /// Root directories to index (required; there is no default root)
        roots: Vec<PathBuf>,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Layers to run: comma-separated l0,l1,l2 (default l0,l1)
        #[arg(long, default_value = "l0,l1")]
        layers: String,
        /// Include pattern (repeatable)
        #[arg(long = "include")]
        include: Vec<String>,
        /// Exclude pattern (repeatable)
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Scan hidden names, system directories and recycle bins too
        #[arg(long)]
        no_default_excludes: bool,
        /// Do not recurse into subdirectories
        #[arg(long)]
        no_recursive: bool,
        /// Traversal and L1 worker threads
        #[arg(long)]
        threads: Option<usize>,
        /// Capacity of each bounded queue between layers
        #[arg(long)]
        queue_capacity: Option<usize>,
        /// Memory profile: lean, default or roomy
        #[arg(long)]
        profile: Option<String>,
        /// Drop tombstones before refreshing
        #[arg(long)]
        compact: bool,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Fill in bounded perceptual hashes (dHash) for similar-image search and
    /// duplicate detection; read-only over image files.
    Hashes {
        /// Root directories to refresh before hashing (optional)
        roots: Vec<PathBuf>,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Layers to run when roots are given: comma-separated l0,l1,l2 (default l0,l1)
        #[arg(long, default_value = "l0,l1")]
        layers: String,
        /// Memory profile: lean, default or roomy
        #[arg(long)]
        profile: Option<String>,
        /// Drop tombstones before hashing
        #[arg(long)]
        compact: bool,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Show index format, roots, live entries and tombstones.
    Stats {
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Group indexed images (default: by the directory each image already lives in).
    Groups {
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Grouping axis: directory, capture-date, format, resolution, camera or tags
        #[arg(long, default_value = "directory")]
        by: String,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Virtual collections stored in the index (never copies, moves or renames files).
    Collections {
        #[command(subcommand)]
        action: CollectionsCommand,
    },
}

#[derive(Subcommand, Debug)]
enum CollectionsCommand {
    /// List collections with member counts and byte totals.
    List {
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Show one collection and its member paths.
    Show {
        /// Collection name
        name: String,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Create a collection from indexed paths.
    Create {
        /// Collection name
        name: String,
        /// Indexed image paths to include
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Add indexed paths to a collection (creates it when missing).
    Add {
        /// Collection name
        name: String,
        /// Indexed image paths to add
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Remove paths from a collection.
    Remove {
        /// Collection name
        name: String,
        /// Indexed image paths to remove
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Delete a collection (indexed records and user files are untouched).
    Delete {
        /// Collection name
        name: String,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Copy collection members into a folder through the batch write path.
    /// Dry-run unless --allow-writes; never overwrites unless --force.
    Export {
        /// Collection name
        name: String,
        /// Destination folder for the copied images
        #[arg(long)]
        to: PathBuf,
        /// Index file path (default: <cache>/index.jsonl)
        #[arg(long)]
        index: Option<PathBuf>,
        /// Explicit opt-in: actually copy files (otherwise dry-run)
        #[arg(long, visible_alias = "apply")]
        allow_writes: bool,
        /// Allow overwriting an existing destination file
        #[arg(long)]
        force: bool,
        /// Memory profile: lean, default or roomy
        #[arg(long)]
        profile: Option<String>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
}

/// UXH-03: explicit user-initiated release lookup. Never schedules a timer or background
/// process; a failed lookup degrades to a structured offline status instead of an error.
fn explicit_release_lookup(source: Option<String>) -> peekaboo_url::ReleaseStatus {
    let current = env!("CARGO_PKG_VERSION");
    let raw_source = source
        .clone()
        .unwrap_or_else(|| peekaboo_url::release::RELEASE_MANIFEST_URL.to_string());
    let body = match source {
        Some(path) if !peekaboo_url::is_http_url(&path) => {
            std::fs::read_to_string(&path).map_err(|e| format!("cannot read '{path}': {e}"))
        }
        Some(url) => peekaboo_url::fetch_text(&url, &peekaboo_url::manifest_policy())
            .map_err(|e| e.to_string()),
        None => peekaboo_url::fetch_text(
            peekaboo_url::release::RELEASE_MANIFEST_URL,
            &peekaboo_url::manifest_policy(),
        )
        .map_err(|e| e.to_string()),
    };
    match body {
        Ok(text) => peekaboo_url::parse_manifest(&text, current, &raw_source)
            .unwrap_or_else(|e| peekaboo_url::offline_status(current, &raw_source, &e.to_string())),
        Err(reason) => peekaboo_url::offline_status(current, &raw_source, &reason),
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn Error>> {
    let compact = cli.json;
    match cli.command {
        Command::Info { path, pretty } => {
            let info = peekaboo_core::image_info_v1(&path)?;
            emit(&info, pretty && !compact);
        }
        Command::Formats { pretty } => {
            // Runtime capability report: reflect installed/available packs without invoking them.
            let available_packs = peekaboo_packs::PackStore::default_root()
                .ok()
                .map(|root| {
                    let manifest = peekaboo_packs::PackStore::default_manifest(&root);
                    let store = peekaboo_packs::PackStore::new(root, manifest);
                    store
                        .list()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|pack| pack.available)
                        .map(|pack| pack.name)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            emit(
                &json!({
                    "platform": std::env::consts::OS,
                    "formats": peekaboo_core::format_capabilities_for_packs(&available_packs),
                }),
                pretty && !compact,
            );
        }
        Command::List { dir, sort, pretty } => {
            list::run_list(&dir, &sort, pretty, compact)?;
        }
        Command::Compare {
            a,
            b,
            region,
            profile,
        } => {
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let result =
                peekaboo_core::compare_images_region_with_profile(&a, &b, region, profile)?;
            emit(&result, !compact);
        }
        Command::PickColor {
            path,
            at,
            region,
            profile,
            color_space,
            rendering_intent,
        } => {
            let (x, y) = parse_at(&at).map_err(|e| CliError::boxed("invalid_argument", e))?;
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let color_space = peekaboo_core::ColorSpace::parse(&color_space).ok_or_else(|| {
                CliError::boxed(
                    "invalid_argument",
                    format!("invalid --color-space '{color_space}' (expected raw or srgb)"),
                )
            })?;
            let intent = parse_rendering_intent(&rendering_intent)?;
            let sample = peekaboo_core::pick_color_region_with_color_space_and_intent(
                &path,
                x,
                y,
                region,
                profile,
                color_space,
                intent,
            )?;
            emit_with_intent(&sample, intent, !compact);
        }
        Command::Inspect {
            path,
            at,
            size,
            channel,
            region,
            profile,
            pretty,
        } => {
            let (x, y) = parse_at(&at).map_err(|e| CliError::boxed("invalid_argument", e))?;
            let channel = peekaboo_core::Channel::parse(&channel).ok_or_else(|| {
                CliError::boxed(
                    "invalid_argument",
                    format!("unknown channel '{channel}' (expected rgb, r, g, b, a or luma)"),
                )
            })?;
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let report =
                peekaboo_core::inspect_grid_from_file(&path, x, y, size, channel, region, profile)?;
            emit(&report, pretty && !compact);
        }
        Command::Batch {
            plan,
            allow_writes,
            force,
            profile,
            resume,
        } => {
            let profile = resolve_profile(profile)?;
            let (had_errors, wrote) = if let Some(journal) = resume {
                (batch::resume_batch(&journal, profile, force)?, true)
            } else {
                let plan = plan.ok_or_else(|| {
                    CliError::boxed("invalid_argument", "missing batch plan path")
                })?;
                (
                    batch::run_batch(&plan, allow_writes, force, profile)?,
                    allow_writes,
                )
            };
            if had_errors {
                if wrote {
                    return Err(format!(
                        "batch completed with errors (profile '{}')",
                        profile.name()
                    )
                    .into());
                }
                return Err("batch completed with errors".into());
            }
        }
        Command::Watch {
            dir,
            interval,
            once,
            max_events,
            timeout,
        } => {
            watch::watch(&dir, interval, once, max_events, timeout)?;
        }
        Command::Thumb {
            path,
            size,
            out,
            region,
            allow_writes,
            profile,
            strip_metadata,
            keep_icc,
        } => {
            if !allow_writes {
                return Err(CliError::boxed(
                    "write_denied",
                    "write operations require --allow-writes",
                ));
            }
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let policy =
                peekaboo_core::MetaPolicy::from_options(Some(strip_metadata), Some(keep_icc));
            let outcome = peekaboo_core::write_thumbnail_region_with_policy(
                &path,
                size,
                out.as_deref(),
                region,
                profile,
                policy,
            )?;
            emit(
                &ThumbOutput {
                    path: outcome.path.display().to_string(),
                    region: outcome.region,
                },
                false,
            );
        }
        Command::Exif { path } => {
            let exif = peekaboo_core::read_exif(&path)?.unwrap_or_default();
            emit(&exif, !compact);
        }
        Command::Histogram {
            path,
            buckets,
            stride,
            region,
            profile,
            color_space,
            rendering_intent,
        } => {
            if stride == 0 {
                return Err(CliError::boxed(
                    "invalid_argument",
                    "--stride must be at least 1",
                ));
            }
            if let Some(b) = buckets
                && (b == 0 || b > peekaboo_core::HISTOGRAM_BINS)
            {
                return Err(CliError::boxed(
                    "invalid_argument",
                    "--buckets must be between 1 and 256",
                ));
            }
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let color_space = peekaboo_core::ColorSpace::parse(&color_space).ok_or_else(|| {
                CliError::boxed(
                    "invalid_argument",
                    format!("invalid --color-space '{color_space}' (expected raw or srgb)"),
                )
            })?;
            let intent = parse_rendering_intent(&rendering_intent)?;
            let mut hist = peekaboo_core::histogram_file_region_with_color_space_and_intent(
                &path,
                stride,
                region,
                profile,
                color_space,
                intent,
            )?;
            if let Some(b) = buckets {
                let (red, green, blue, luma) = hist.buckets(b);
                hist = peekaboo_core::Histogram {
                    bins: b,
                    red,
                    green,
                    blue,
                    luma,
                    ..hist
                };
            }
            emit_with_intent(&hist, intent, !compact);
        }
        Command::Budget { profile } => {
            let profile = peekaboo_core::Profile::parse(&profile).ok_or_else(|| {
                CliError::boxed(
                    "invalid_argument",
                    format!("unknown profile '{profile}' (expected lean, default or roomy)"),
                )
            })?;
            emit(&peekaboo_core::Budget::for_profile(profile), !compact);
        }
        Command::CheckUpdates { source } => {
            emit(&explicit_release_lookup(source), !compact);
        }
        Command::Pack { action } => {
            pack::run_pack(action, compact)?;
        }
        Command::Prepare {
            path,
            cache_dir,
            allow_writes,
            profile,
        } => {
            let profile = peekaboo_core::Profile::parse(&profile).ok_or_else(|| {
                CliError::boxed(
                    "invalid_argument",
                    format!("unknown profile '{profile}' (expected lean, default or roomy)"),
                )
            })?;
            let cache = match cache_dir {
                Some(dir) => peekaboo_core::IngestCache::new(dir),
                None => peekaboo_core::IngestCache::default_location()?,
            };
            let info = peekaboo_core::inspect_limited(
                &path,
                peekaboo_core::DecodeLimits::for_profile(profile),
            )?;
            let fingerprint = peekaboo_core::SourceFingerprint::of(&path)?;
            let key = fingerprint.cache_key(&info);
            let entry = cache.entry_dir(&key);
            let cached = entry.join("manifest.json").is_file();
            if allow_writes {
                let prepared = peekaboo_core::ingest_image(&path, &cache, profile)?;
                let grid = prepared.grid();
                let (overview_w, overview_h) =
                    prepared.overview().map(|(_, dims)| dims).unwrap_or((0, 0));
                emit(
                    &json!({
                        "path": path.display().to_string(),
                        "cache_root": cache.root().display().to_string(),
                        "cache_key": key,
                        "cached": cached,
                        "prepared": true,
                        "tiles_dir": prepared.tiles_dir().display().to_string(),
                        "tile_size": grid.tile_size,
                        "tiles_x": grid.tile_count_x(),
                        "tiles_y": grid.tile_count_y(),
                        "overview_w": overview_w,
                        "overview_h": overview_h,
                        "fingerprint": fingerprint,
                        "info": info,
                    }),
                    !compact,
                );
            } else {
                emit(
                    &json!({
                        "path": path.display().to_string(),
                        "cache_root": cache.root().display().to_string(),
                        "cache_key": key,
                        "cached": cached,
                        "prepared": false,
                        "tiles_dir": entry.display().to_string(),
                        "fingerprint": fingerprint,
                        "info": info,
                    }),
                    !compact,
                );
            }
        }
        Command::Assoc { action } => {
            assoc::run_assoc(action, compact)?;
        }
        Command::View {
            path,
            profile,
            control,
            allow_ui_control,
            compare,
            compare_mode,
            split,
            diff,
            rendering_intent,
        } => {
            if let Some(name) = &rendering_intent {
                parse_rendering_intent(name)?;
            }
            if let Some(name) = &profile {
                peekaboo_core::Profile::parse(name).ok_or_else(|| {
                    CliError::boxed(
                        "invalid_argument",
                        format!("unknown profile '{name}' (expected lean, default or roomy)"),
                    )
                })?;
            }
            let control_stdio = match control.as_deref() {
                None | Some("stdio") => control.is_some(),
                Some(other) => {
                    return Err(CliError::boxed(
                        "invalid_argument",
                        format!("unknown control channel '{other}' (expected stdio)"),
                    ));
                }
            };
            if let Some(mode) = &compare_mode
                && peekaboo_core::CompareMode::parse(mode).is_none()
            {
                return Err(CliError::boxed(
                    "invalid_argument",
                    format!("unknown compare mode '{mode}' (expected split or side-by-side)"),
                ));
            }
            if let Some(value) = split
                && (!value.is_finite() || !(0.0..=1.0).contains(&value))
            {
                return Err(CliError::boxed(
                    "invalid_argument",
                    format!("invalid --split '{value}' (expected a number between 0 and 1)"),
                ));
            }
            let compare_opts = view::ViewCompare {
                path: compare.as_deref(),
                mode: compare_mode.as_deref(),
                split,
                diff,
            };
            let result = view::run_view(
                &path,
                profile.as_deref(),
                control_stdio,
                allow_ui_control,
                &compare_opts,
                rendering_intent.as_deref(),
            )?;
            emit(&result, !compact);
        }
        Command::Scan {
            roots,
            layers,
            include,
            exclude,
            no_default_excludes,
            no_recursive,
            threads,
            queue_capacity,
            thumb_workers,
            thumb_size,
            profile,
            pretty,
        } => {
            scan::run_scan(
                scan::ScanRequest {
                    roots,
                    layers,
                    include,
                    exclude,
                    no_default_excludes,
                    no_recursive,
                    threads,
                    queue_capacity,
                    thumb_workers,
                    thumb_size,
                    profile,
                    pretty,
                },
                compact,
            )?;
        }
        Command::Index { action } => match action {
            IndexCommand::Refresh {
                roots,
                index,
                layers,
                include,
                exclude,
                no_default_excludes,
                no_recursive,
                threads,
                queue_capacity,
                profile,
                compact: drop_tombstones,
                pretty,
            } => index::run_refresh(
                index::RefreshRequest {
                    roots,
                    index,
                    layers,
                    include,
                    exclude,
                    no_default_excludes,
                    no_recursive,
                    threads,
                    queue_capacity,
                    profile,
                    compact: drop_tombstones,
                    pretty,
                },
                compact,
            )?,
            IndexCommand::Hashes {
                roots,
                index,
                layers,
                profile,
                compact,
                pretty,
            } => index::run_hashes(
                index::HashesRequest {
                    roots,
                    index,
                    layers,
                    profile,
                    pretty,
                },
                compact,
            )?,
            IndexCommand::Stats { index, pretty } => {
                index::run_stats(index, pretty, compact)?;
            }
            IndexCommand::Groups { index, by, pretty } => {
                index::run_groups(index, &by, pretty, compact)?;
            }
            IndexCommand::Collections { action } => match action {
                CollectionsCommand::List { index, pretty } => {
                    index::run_collections_list(index, pretty, compact)?;
                }
                CollectionsCommand::Show {
                    name,
                    index,
                    pretty,
                } => {
                    index::run_collections_show(&name, index, pretty, compact)?;
                }
                CollectionsCommand::Create {
                    name,
                    paths,
                    index,
                    pretty,
                } => {
                    index::run_collections_edit(
                        index::CollectionEdit::Create { name, paths },
                        index,
                        pretty,
                        compact,
                    )?;
                }
                CollectionsCommand::Add {
                    name,
                    paths,
                    index,
                    pretty,
                } => {
                    index::run_collections_edit(
                        index::CollectionEdit::Add { name, paths },
                        index,
                        pretty,
                        compact,
                    )?;
                }
                CollectionsCommand::Remove {
                    name,
                    paths,
                    index,
                    pretty,
                } => {
                    index::run_collections_edit(
                        index::CollectionEdit::Remove { name, paths },
                        index,
                        pretty,
                        compact,
                    )?;
                }
                CollectionsCommand::Delete {
                    name,
                    index,
                    pretty,
                } => {
                    index::run_collections_edit(
                        index::CollectionEdit::Delete { name },
                        index,
                        pretty,
                        compact,
                    )?;
                }
                CollectionsCommand::Export {
                    name,
                    to,
                    index,
                    allow_writes,
                    force,
                    profile,
                    pretty,
                } => {
                    index::run_collections_export(
                        index::ExportRequest {
                            name,
                            to,
                            index,
                            allow_writes,
                            force,
                            profile,
                            pretty,
                        },
                        compact,
                    )?;
                }
            },
        },
        Command::Cache { action } => match action {
            CacheCommand::Stats { cache_dir, pretty } => {
                cache::run_stats(cache_dir, pretty, compact)?;
            }
            CacheCommand::Purge {
                what,
                cache_dir,
                pretty,
            } => cache::run_purge(&what, cache_dir, pretty, compact)?,
        },
        Command::Measure { action } => {
            measure::run_measure(action, compact)?;
        }
        Command::Ocr { path } => {
            ocr::run_ocr(&path, compact)?;
        }
        Command::Retouch {
            path,
            mode,
            prompt,
            rect,
            mask,
            out,
            allow_writes,
            timeout_ms,
        } => {
            ai_edit::run_retouch(
                &path,
                &mode,
                &prompt,
                rect,
                mask,
                out,
                allow_writes,
                timeout_ms,
                compact,
            )?;
        }
        Command::Plan {
            path,
            instruction,
            selection,
            timeout_ms,
        } => {
            ai_edit::run_plan(&path, &instruction, selection, timeout_ms, compact)?;
        }
        Command::Upscale {
            path,
            mode,
            scale,
            out,
            allow_writes,
            timeout_ms,
        } => {
            ai_edit::run_upscale(&path, &mode, scale, out, allow_writes, timeout_ms, compact)?;
        }
        Command::Bgremove {
            path,
            background,
            out,
            allow_writes,
            timeout_ms,
        } => {
            ai_edit::run_bgremove(&path, &background, out, allow_writes, timeout_ms, compact)?;
        }
    }
    Ok(())
}

fn print_error(err: &(dyn Error + 'static)) {
    let (code, message, format) = classify(err);
    eprintln!(
        "{}",
        serde_json::to_string(&ErrorOutput {
            error: ErrorDetail {
                code,
                message,
                format,
            },
            schema_version: SCHEMA_VERSION,
        })
        .expect("serialize error json")
    );
}

/// Downloaded temporary inputs stay alive for the lifetime of the CLI process.
static DOWNLOADS: std::sync::Mutex<Vec<peekaboo_url::TempDownload>> =
    std::sync::Mutex::new(Vec::new());
/// Host-configured `--scope` directories for write targets (AGENT-03).
static WRITE_SCOPES: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
/// Write-target paths observed in host arguments.
static WRITE_TARGETS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Consumes host-level `--allow-download` / `--max-download-bytes` and rewrites http(s) URL
/// arguments into bounded temporary files before any tool operates on them (AGENT-02).
fn resolve_url_args(
    raw: &[std::ffi::OsString],
) -> Result<Vec<std::ffi::OsString>, peekaboo_url::UrlInputError> {
    use peekaboo_url::{DownloadPolicy, resolve_arg};
    let mut allow = false;
    let mut max_bytes = peekaboo_url::DEFAULT_MAX_DOWNLOAD_BYTES;
    let mut out = Vec::with_capacity(raw.len());
    // `peekaboo pack run ... --allow-download` already uses this flag for sidecar packs;
    // leave it intact for pack subcommands so URL input does not hijack pack semantics.
    let is_pack_command = raw
        .iter()
        .skip(1)
        .map(|a| a.to_string_lossy())
        .find(|text| !text.starts_with('-'))
        .map(|text| text == "pack")
        .unwrap_or(false);
    let mut iter = raw.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        if text == "--scope" {
            let value = iter.next().ok_or_else(|| {
                peekaboo_url::UrlInputError::Invalid("--scope requires a directory".into())
            })?;
            let path = std::path::PathBuf::from(value);
            if !path.is_dir() {
                return Err(peekaboo_url::UrlInputError::Invalid(format!(
                    "--scope '{}' is not an existing directory",
                    path.display()
                )));
            }
            WRITE_SCOPES
                .lock()
                .unwrap()
                .push(std::fs::canonicalize(&path).unwrap_or(path));
            continue;
        }
        if matches!(text.as_ref(), "--out" | "--to")
            && let Some(value) = iter.next()
        {
            WRITE_TARGETS
                .lock()
                .unwrap()
                .push(std::path::PathBuf::from(value));
            out.push(arg.clone());
            out.push(value.clone());
            continue;
        }
        if text == "--allow-download" && !is_pack_command {
            allow = true;
            continue;
        }
        if text == "--max-download-bytes" {
            let value = iter
                .next()
                .ok_or_else(|| {
                    peekaboo_url::UrlInputError::Invalid(
                        "--max-download-bytes requires a positive integer".into(),
                    )
                })?
                .to_string_lossy();
            max_bytes = value.parse::<u64>().map_err(|_| {
                peekaboo_url::UrlInputError::Invalid(format!(
                    "invalid --max-download-bytes '{value}'"
                ))
            })?;
            continue;
        }
        if let Some(value) = text.strip_prefix("--max-download-bytes=") {
            max_bytes = value.parse::<u64>().map_err(|_| {
                peekaboo_url::UrlInputError::Invalid(format!(
                    "invalid --max-download-bytes '{value}'"
                ))
            })?;
            continue;
        }
        let policy = if allow {
            DownloadPolicy::opt_in(max_bytes, peekaboo_url::DEFAULT_TIMEOUT)
        } else {
            DownloadPolicy::default()
        };
        match resolve_arg(&text, &policy)? {
            Some(temp) => {
                let path = temp.path().to_path_buf();
                DOWNLOADS.lock().unwrap().push(temp);
                out.push(std::ffi::OsString::from(path));
            }
            None => out.push(arg.clone()),
        }
    }
    Ok(out)
}

/// Validates observed write targets against host `--scope` directories (AGENT-03).
fn check_cli_write_scope() -> Result<(), Box<dyn Error>> {
    let scopes = WRITE_SCOPES.lock().unwrap();
    if scopes.is_empty() {
        return Ok(());
    }
    let targets = WRITE_TARGETS.lock().unwrap();
    for target in targets.iter() {
        let text = target.to_string_lossy();
        if std::path::Path::new(text.as_ref())
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(CliError::boxed(
                "write_denied",
                format!("path traversal is not allowed in '{text}'"),
            ));
        }
        let canonical = canonical_cli_path(target);
        if !scopes.iter().any(|scope| canonical.starts_with(scope)) {
            return Err(CliError::boxed(
                "write_denied",
                format!(
                    "path '{}' is outside allowed write scopes ({})",
                    target.display(),
                    scopes
                        .iter()
                        .map(|s| s.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn canonical_cli_path(path: &std::path::Path) -> std::path::PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let mut missing = Vec::new();
    let mut ancestor = path;
    while !ancestor.exists() {
        if let Some(name) = ancestor.file_name() {
            missing.push(name.to_os_string());
        }
        match ancestor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => ancestor = parent,
            _ => break,
        }
    }
    let mut canonical = std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf());
    for component in missing.into_iter().rev() {
        canonical.push(component);
    }
    canonical
}

fn main() {
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let resolved = match resolve_url_args(&raw) {
        Ok(args) => args,
        Err(err) => {
            print_error(&err);
            std::process::exit(1);
        }
    };
    let args = match peekaboo_codecs::prepare_cli_args(&resolved) {
        Ok(args) => args,
        Err(err) => {
            print_error(&err);
            std::process::exit(1);
        }
    };
    let cli = Cli::parse_from(args);
    if let Err(err) = check_cli_write_scope() {
        print_error(&*err);
        std::process::exit(1);
    }
    if let Err(err) = run(cli) {
        print_error(&*err);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_choice_flag_beats_env_and_default_is_default() {
        assert_eq!(
            parse_profile_choice(None, None).unwrap(),
            peekaboo_core::Profile::Default
        );
        assert_eq!(
            parse_profile_choice(None, Some("lean".into())).unwrap(),
            peekaboo_core::Profile::Lean
        );
        assert_eq!(
            parse_profile_choice(Some("roomy".into()), Some("lean".into())).unwrap(),
            peekaboo_core::Profile::Roomy
        );
        let err = parse_profile_choice(Some("huge".into()), None).unwrap_err();
        assert!(err.to_string().contains("huge"), "{err}");
        let env_err = parse_profile_choice(None, Some("bogus".into())).unwrap_err();
        assert!(
            env_err.to_string().contains("PEEKABOO_PROFILE"),
            "{env_err}"
        );
    }

    #[test]
    fn profile_errors_keep_machine_codes_and_name_profile() {
        let inner: Box<dyn Error> = Box::new(peekaboo_core::DecodeError::AllocationExceeded {
            bytes: 10,
            max_bytes: 5,
        });
        let wrapped = peekaboo_core::ProfileError::wrap(peekaboo_core::Profile::Lean, inner);
        let (code, msg, _) = classify(&*wrapped);
        assert_eq!(code, "limit_error");
        assert!(msg.contains("(profile 'lean')"), "{msg}");

        let quota_err: Box<dyn Error> = Box::new(peekaboo_core::QuotaError::ProfileTotal {
            requested: 10,
            used: 5,
            cap: 6,
        });
        let (code, msg, _) = classify(&*quota_err);
        assert_eq!(code, "limit_error");
        assert!(msg.contains("profile total"), "{msg}");
    }

    #[test]
    fn url_argument_requires_explicit_allow_download() {
        let os = |s: &str| std::ffi::OsString::from(s);
        let args = [os("peekaboo"), os("info"), os("https://example.com/a.png")];
        let err = resolve_url_args(&args).unwrap_err();
        assert_eq!(err.code(), "unsupported_input");
        assert!(err.to_string().contains("--allow-download"));
        // Local paths pass through untouched with the host flags stripped.
        let local = [
            os("peekaboo"),
            os("--allow-download"),
            os("--max-download-bytes=1024"),
            os("info"),
            os("/tmp/a.png"),
        ];
        assert_eq!(
            resolve_url_args(&local).unwrap(),
            vec![os("peekaboo"), os("info"), os("/tmp/a.png")]
        );
    }

    #[test]
    fn explicit_release_lookup_handles_up_to_date_newer_and_offline() {
        let dir =
            std::env::temp_dir().join(format!("peekaboo-release-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("releases.json");
        std::fs::write(
            &manifest,
            r#"{"v0.3.0":{"linux-x86_64":{"file":"a.tar.gz","sha256":"x"}},"v0.2.0":{}}"#,
        )
        .unwrap();
        let source = Some(manifest.display().to_string());

        let current = explicit_release_lookup(source.clone());
        assert_eq!(current.status, "up-to-date");
        assert_eq!(current.current_version, "v0.3.0");
        assert_eq!(current.latest_version.as_deref(), Some("v0.3.0"));

        let missing = explicit_release_lookup(Some(dir.join("missing.json").display().to_string()));
        assert_eq!(missing.status, "offline");
        assert_eq!(missing.up_to_date, None);
        assert_eq!(missing.latest_version, None);
        assert!(missing.release_url.starts_with("https://github.com/"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
