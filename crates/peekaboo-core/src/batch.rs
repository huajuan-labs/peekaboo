//! JSON-driven batch image plans (`convert`, `rename`, `resize`) with a dry-run default.
//!
//! Shared by the CLI (`peekaboo batch`) and MCP (`batch` write tool) so both enforce the
//! exact same preflight, overwrite policy and profile-aware execution. Without `allow_writes`
//! operations are validated and reported as `planned` without touching the filesystem.
//!
//! M2-15: plan fields deserialise into [`TypedOperation`] variants **before** any write.
//! With `allow_writes`, the whole plan is preflighted (including cross-op output conflicts)
//! before the first file is modified; `convert` and `resize` refuse to overwrite an
//! existing destination unless `force` is set, and write through a sibling temp file plus
//! atomic rename so a failed write never leaves a truncated output.
//!
//! M2-16: staging files use the documented `.peekaboo-tmp-<uuid>.<ext>` name in the
//! destination directory, are fsynced before rename, and are ignored by scan/index/list/cache.
//! Replacing a destination retries transient sharing/access errors (five attempts, backoff
//! 50 ms doubling up to 800 ms) and never overwrites under the no-overwrite policy. A
//! journaled write run (`--apply`) records a per-op journal before the first write and a
//! `receipt.json` next to it; `--resume <journal>` skips completed ops and continues the rest
//! (no automatic rollback). Stale staging files (> 10 min) are swept only when an exclusive
//! open succeeds.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::Profile;
use crate::decode::{DecodeLimits, decode_limited};
use crate::ops::convert_image_with_policy_profile;
use crate::thumb::write_thumbnail_with_meta;

/// Prefix of in-progress batch staging files (hidden, in the destination directory).
pub const STAGING_PREFIX: &str = ".peekaboo-tmp-";
/// Staging files older than this (10 minutes) are eligible for [`sweep_stale_staging`].
pub const STAGING_MAX_AGE_SECS: u64 = 600;
/// Attempts for replacing a destination that reports a transient sharing/access error.
pub const REPLACE_ATTEMPTS: u32 = 5;
/// First retry backoff in milliseconds (doubled per retry, capped at `REPLACE_MAX_BACKOFF_MS`).
pub const REPLACE_INITIAL_BACKOFF_MS: u64 = 50;
/// Upper bound for the replace retry backoff in milliseconds.
pub const REPLACE_MAX_BACKOFF_MS: u64 = 800;
/// Default per-op journal file written next to the plan file.
pub const JOURNAL_FILE_NAME: &str = ".peekaboo-batch-journal.json";
/// Receipt written next to the journal when a journaled run finishes.
pub const RECEIPT_FILE_NAME: &str = "receipt.json";

/// True when `name` is one of our in-progress batch staging files.
pub fn is_staging_name(name: &str) -> bool {
    name.starts_with(STAGING_PREFIX)
}

/// A parsed batch plan (`{"operations": [...]}`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Plan {
    pub operations: Vec<Operation>,
}

/// One raw batch operation. Unused fields for a given `op` kind are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub op: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub size: Option<u32>,
    /// Parameters for the `watermark` operation (M3-08).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<WatermarkSpec>,
    /// `crop` region "X,Y,W,H" in display-oriented source pixels (AGENT-04),
    /// reusing the shared `region` semantics after EXIF orientation normalisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// `rotate` degrees: one of 90, 180 or 270 (AGENT-04).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degrees: Option<u32>,
    /// `flip` axis: `h` (horizontal mirror) or `v` (vertical mirror) (AGENT-04).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flip: Option<String>,
    /// AGENT-07: `strip_metadata: false` keeps the EXIF block (GPS included);
    /// default true (every write path drops EXIF/XMP/IPTC when re-encoding).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_metadata: Option<bool>,
    /// AGENT-07: `keep_icc: true` re-embeds the source ICC colour profile;
    /// default false (ICC is dropped unless explicitly preserved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_icc: Option<bool>,
    /// Parameters for the `annotate` operation (AGENT-05).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotate: Option<AnnotateSpec>,
}

/// Parameters of a `watermark` operation (M3-08). Exactly one of `text` or `image`
/// must be set; `anchor` / `position`, `opacity` and the text or overlay options are
/// validated before any file is written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatermarkSpec {
    /// Literal ASCII text drawn with the built-in 5×7 bitmap font.
    #[serde(default)]
    pub text: Option<String>,
    /// Overlay image (PNG/JPEG) composited over the source.
    #[serde(default)]
    pub image: Option<String>,
    /// One of `top-left`, `top-center`, `top-right`, `middle-left`, `center`,
    /// `middle-right`, `bottom-left`, `bottom-center`, `bottom-right` (default).
    #[serde(default)]
    pub anchor: Option<String>,
    /// Explicit top-left pixel position; overrides `anchor`.
    #[serde(default)]
    pub position: Option<WatermarkPosition>,
    /// Blend opacity in `0.0..=1.0` (default `0.6`).
    #[serde(default)]
    pub opacity: Option<f32>,
    /// Text colour as `#RRGGBB` (default `#FFFFFF`).
    #[serde(default)]
    pub color: Option<String>,
    /// Text scale multiplier `1..=16` (default `2`); text only.
    #[serde(default)]
    pub scale: Option<u32>,
    /// Distance in pixels from the anchored edges (default `16`).
    #[serde(default)]
    pub margin: Option<u32>,
    /// Longest-edge target size for an overlay image; image only.
    #[serde(default)]
    pub size: Option<u32>,
}

/// Explicit pixel position of a watermark overlay's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatermarkPosition {
    pub x: u32,
    pub y: u32,
}

/// Where a watermark is placed when no explicit `position` is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl WatermarkAnchor {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "top-left" => Ok(Self::TopLeft),
            "top-center" => Ok(Self::TopCenter),
            "top-right" => Ok(Self::TopRight),
            "middle-left" => Ok(Self::MiddleLeft),
            "center" => Ok(Self::Center),
            "middle-right" => Ok(Self::MiddleRight),
            "bottom-left" => Ok(Self::BottomLeft),
            "bottom-center" => Ok(Self::BottomCenter),
            "bottom-right" => Ok(Self::BottomRight),
            other => Err(format!(
                "invalid watermark anchor '{other}' (expected top-left, top-center, top-right, middle-left, center, middle-right, bottom-left, bottom-center or bottom-right)"
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopCenter => "top-center",
            Self::TopRight => "top-right",
            Self::MiddleLeft => "middle-left",
            Self::Center => "center",
            Self::MiddleRight => "middle-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomCenter => "bottom-center",
            Self::BottomRight => "bottom-right",
        }
    }
}

/// Validated watermark content: text rendered with the built-in bitmap font or an
/// overlay image file.
#[derive(Debug, Clone, PartialEq)]
pub enum WatermarkContent {
    Text {
        text: String,
        color: [u8; 3],
        scale: u32,
    },
    Image {
        path: PathBuf,
        size: Option<u32>,
    },
}

/// Fully validated watermark layer passed to the write path.
#[derive(Debug, Clone, PartialEq)]
pub struct WatermarkLayer {
    pub content: WatermarkContent,
    pub anchor: WatermarkAnchor,
    pub position: Option<(u32, u32)>,
    pub opacity: f32,
    pub margin: u32,
}

/// Parameters for the `annotate` operation (AGENT-05): a list of annotation
/// primitives drawn in order, in display-oriented source pixels (after EXIF
/// orientation normalisation, matching the shared `region` semantics).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotateSpec {
    pub primitives: Vec<AnnotatePrimitive>,
}

/// One raw annotation primitive parsed from a plan (AGENT-05).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotatePrimitive {
    /// One of `rect`, `arrow`, `text` or `mosaic`.
    pub kind: String,
    /// Top-left corner for `rect` / `mosaic` / `text`.
    #[serde(default)]
    pub x: Option<u32>,
    #[serde(default)]
    pub y: Option<u32>,
    /// Size for `rect` / `mosaic` (1..=16384).
    #[serde(default)]
    pub w: Option<u32>,
    #[serde(default)]
    pub h: Option<u32>,
    /// Arrow tail point (from) and head point (to) for `arrow`.
    #[serde(default)]
    pub from: Option<AnnotatePoint>,
    #[serde(default)]
    pub to: Option<AnnotatePoint>,
    /// Literal ASCII text for `text` (1-128 printable characters).
    #[serde(default)]
    pub text: Option<String>,
    /// Stroke thickness for `rect` / `arrow` (1..=32, default 2); bitmap font
    /// scale for `text` (1..=16, default 2).
    #[serde(default)]
    pub width: Option<u32>,
    /// Mosaic block size, 2..=128 (`mosaic` only).
    #[serde(default)]
    pub block: Option<u32>,
    /// Fill colour `#RRGGBB` for `rect` / `arrow` / `text`.
    #[serde(default)]
    pub color: Option<String>,
    /// Fill the rect interior instead of stroking its border (`rect` only).
    #[serde(default)]
    pub fill: Option<bool>,
}

/// One endpoint of an `arrow` primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotatePoint {
    pub x: u32,
    pub y: u32,
}

/// Validated annotation primitives passed to the write path (AGENT-05).
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotateLayer {
    pub primitives: Vec<TypedPrimitive>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypedPrimitive {
    Rect {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        color: [u8; 3],
        width: u32,
        fill: bool,
    },
    Arrow {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        color: [u8; 3],
        width: u32,
    },
    Text {
        x: u32,
        y: u32,
        text: String,
        color: [u8; 3],
        scale: u32,
    },
    Mosaic {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        block: u32,
    },
}

/// A validated operation. Execute receives only typed, already-checked fields, so the
/// write path never re-parses optional strings or uses `unwrap()` / `unreachable!()`.
#[derive(Debug, Clone, PartialEq)]
pub enum TypedOperation {
    Convert {
        path: PathBuf,
        out: PathBuf,
        format: image::ImageFormat,
        /// Explicit metadata policy (AGENT-07).
        meta: crate::meta::MetaPolicy,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    Resize {
        path: PathBuf,
        out: PathBuf,
        size: u32,
        /// Explicit metadata policy (AGENT-07).
        meta: crate::meta::MetaPolicy,
    },
    Copy {
        path: PathBuf,
        out: PathBuf,
    },
    Watermark {
        path: PathBuf,
        out: PathBuf,
        layer: WatermarkLayer,
    },
    /// Crop to a display-oriented source-pixel rect (AGENT-04).
    Crop {
        path: PathBuf,
        out: PathBuf,
        rect: crate::Region,
    },
    /// Rotate by exactly 90 / 180 / 270 degrees (AGENT-04).
    Rotate {
        path: PathBuf,
        out: PathBuf,
        degrees: u32,
    },
    /// Mirror horizontally or vertically (AGENT-04).
    Flip {
        path: PathBuf,
        out: PathBuf,
        axis: FlipAxis,
    },
    /// Draw annotation primitives (rect / arrow / text / mosaic) (AGENT-05).
    Annotate {
        path: PathBuf,
        out: PathBuf,
        layer: AnnotateLayer,
    },
}

/// Mirror axis for the `flip` operation (AGENT-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlipAxis {
    Horizontal,
    Vertical,
}

impl FlipAxis {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "h" | "horizontal" => Ok(Self::Horizontal),
            "v" | "vertical" => Ok(Self::Vertical),
            other => Err(format!(
                "invalid flip axis '{other}' (expected h, horizontal, v or vertical)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "h",
            Self::Vertical => "v",
        }
    }
}

impl TypedOperation {
    /// Metadata policy for operations that write pixels from a source image.
    pub fn meta_policy(&self) -> Option<crate::meta::MetaPolicy> {
        match self {
            Self::Convert { meta, .. } | Self::Resize { meta, .. } => Some(*meta),
            _ => None,
        }
    }

    pub fn op_name(&self) -> &'static str {
        match self {
            Self::Convert { .. } => "convert",
            Self::Rename { .. } => "rename",
            Self::Resize { .. } => "resize",
            Self::Copy { .. } => "copy",
            Self::Watermark { .. } => "watermark",
            Self::Crop { .. } => "crop",
            Self::Rotate { .. } => "rotate",
            Self::Flip { .. } => "flip",
            Self::Annotate { .. } => "annotate",
        }
    }

    /// Destination path of this operation, if it writes a new file.
    fn output(&self) -> &Path {
        match self {
            Self::Convert { out, .. }
            | Self::Resize { out, .. }
            | Self::Copy { out, .. }
            | Self::Watermark { out, .. }
            | Self::Crop { out, .. }
            | Self::Rotate { out, .. }
            | Self::Flip { out, .. }
            | Self::Annotate { out, .. } => out,
            Self::Rename { to, .. } => to,
        }
    }

    /// Input path of this operation (used for cross-op conflict detection).
    fn input(&self) -> &Path {
        match self {
            Self::Convert { path, .. }
            | Self::Resize { path, .. }
            | Self::Copy { path, .. }
            | Self::Watermark { path, .. }
            | Self::Crop { path, .. }
            | Self::Rotate { path, .. }
            | Self::Flip { path, .. }
            | Self::Annotate { path, .. } => path,
            Self::Rename { from, .. } => from,
        }
    }

    fn plan_detail(&self) -> String {
        match self {
            Self::Convert {
                path,
                out,
                format,
                meta,
            } => {
                format!(
                    "{} -> {} ({format:?}; metadata {})",
                    path.display(),
                    out.display(),
                    meta.label()
                )
            }
            Self::Rename { from, to } => format!("{} -> {}", from.display(), to.display()),
            Self::Resize {
                path,
                out,
                size,
                meta,
            } => format!(
                "{} -> {} (longest edge {size}; metadata {})",
                path.display(),
                out.display(),
                meta.label()
            ),
            Self::Copy { path, out } => format!("{} -> {}", path.display(), out.display()),
            Self::Watermark { path, out, layer } => format!(
                "{} -> {} (watermark {}, {})",
                path.display(),
                out.display(),
                layer.describe(),
                layer.placement()
            ),
            Self::Crop {
                path,
                out,
                rect: crate::Region { x, y, w, h },
            } => format!(
                "{} -> {} (crop {},{},{},{} after EXIF orientation)",
                path.display(),
                out.display(),
                x,
                y,
                w,
                h
            ),
            Self::Rotate { path, out, degrees } => format!(
                "{} -> {} (rotate {degrees}°)",
                path.display(),
                out.display()
            ),
            Self::Flip { path, out, axis } => format!(
                "{} -> {} (flip {})",
                path.display(),
                out.display(),
                axis.as_str()
            ),
            Self::Annotate { path, out, layer } => format!(
                "{} -> {} (annotate {} primitive(s))",
                path.display(),
                out.display(),
                layer.primitives.len()
            ),
        }
    }
}

impl WatermarkLayer {
    fn describe(&self) -> String {
        match &self.content {
            WatermarkContent::Text { text, scale, .. } => {
                format!("text '{text}' scale {scale}")
            }
            WatermarkContent::Image { path, size } => match size {
                Some(size) => format!("image '{}' longest edge {size}", path.display()),
                None => format!("image '{}'", path.display()),
            },
        }
    }

    fn placement(&self) -> String {
        let anchor = match self.position {
            Some((x, y)) => format!("position {x},{y}"),
            None => format!("anchor {}", self.anchor.name()),
        };
        format!("{anchor}, opacity {:.2}", self.opacity)
    }
}

/// Per-operation outcome. `status` is `"ok"`, `"planned"`, or `"error"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpResult {
    pub op: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// AGENT-07: for `convert` / `resize` operations, whether EXIF/GPS metadata
    /// was stripped (`true`) or kept (`false`); absent for other operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_stripped: Option<bool>,
}

impl OpResult {
    fn ok(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "ok",
            detail: Some(detail.into()),
            metadata_stripped: None,
        }
    }

    fn planned(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "planned",
            detail: Some(detail.into()),
            metadata_stripped: None,
        }
    }

    fn error(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "error",
            detail: Some(detail.into()),
            metadata_stripped: None,
        }
    }
}

/// Result of running a batch plan. `dry_run` is `!allow_writes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchReport {
    pub dry_run: bool,
    pub results: Vec<OpResult>,
    /// Journal file used by a journaled write run (`--apply` / `--resume`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<String>,
    /// Receipt written next to the journal when a journaled run finishes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
    /// True when this report came from `--resume`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumed: Option<bool>,
}

impl BatchReport {
    /// True when at least one operation failed validation or execution.
    pub fn had_errors(&self) -> bool {
        self.results.iter().any(|r| r.status == "error")
    }
}

/// Options for [`run_batch_plan_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BatchOptions {
    /// Allow writing to an already-existing output (never allows overwriting an input).
    pub force: bool,
}

/// Parses plan JSON, returning `"invalid batch plan JSON: …"` on malformed input.
pub fn parse_plan(text: &str) -> Result<Plan, String> {
    serde_json::from_str(text).map_err(|e| format!("invalid batch plan JSON: {e}"))
}

/// Validates one operation against the filesystem without writing and returns its typed form.
/// Paths in `produced_inputs` are outputs of earlier operations in the same plan and count
/// as available inputs even though they do not exist on disk yet.
pub fn validate_operation_typed(
    op: &Operation,
    force: bool,
    produced_inputs: &HashSet<PathBuf>,
) -> Result<TypedOperation, String> {
    let typed = match op.op.as_str() {
        "convert" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            TypedOperation::Convert {
                path,
                out,
                format,
                meta: crate::meta::MetaPolicy::from_options(op.strip_metadata, op.keep_icc),
            }
        }
        "rename" => {
            let from = PathBuf::from(
                op.from
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| "missing 'from'".to_string())?,
            );
            let to = PathBuf::from(
                op.to
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| "missing 'to'".to_string())?,
            );
            if !input_available(&from, produced_inputs)? {
                return Err(format!("input not found: '{}'", from.display()));
            }
            if paths_same(&from, &to)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    from.display()
                ));
            }
            if !force && to.exists() {
                return Err(format!("destination already exists: '{}'", to.display()));
            }
            TypedOperation::Rename { from, to }
        }
        "resize" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let size = op.size.ok_or_else(|| "missing 'size'".to_string())?;
            if size == 0 {
                return Err("'size' must be >= 1".to_string());
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            TypedOperation::Resize {
                path,
                out,
                size,
                meta: crate::meta::MetaPolicy::from_options(op.strip_metadata, op.keep_icc),
            }
        }
        "copy" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            TypedOperation::Copy { path, out }
        }
        "watermark" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            let spec = op
                .watermark
                .as_ref()
                .ok_or_else(|| "missing 'watermark'".to_string())?;
            let layer = validate_watermark(spec, produced_inputs)?;
            TypedOperation::Watermark { path, out, layer }
        }
        "crop" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            let region_text = op
                .region
                .as_deref()
                .filter(|r| !r.is_empty())
                .ok_or_else(|| "missing 'region' (expected \"X,Y,W,H\")".to_string())?;
            let rect = crate::Region::parse(region_text).map_err(|e| e.to_string())?;
            // Bounds precheck against the EXIF-normalised display size when the
            // input already exists; inputs produced earlier in the same plan are
            // checked against their real dimensions at execution time (AGENT-04).
            if !produced_inputs.contains(&path)
                && let Ok(info) = crate::image_info_v1(&path)
            {
                let (width, height) = (info.width(), info.height());
                let end_x = u64::from(rect.x) + u64::from(rect.w);
                let end_y = u64::from(rect.y) + u64::from(rect.h);
                if end_x > u64::from(width) || end_y > u64::from(height) {
                    return Err(format!(
                        "crop rect ({}, {}, {}, {}) is outside the {width}x{height} image",
                        rect.x, rect.y, rect.w, rect.h
                    ));
                }
            }
            TypedOperation::Crop { path, out, rect }
        }
        "rotate" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            let degrees = op.degrees.ok_or_else(|| "missing 'degrees'".to_string())?;
            if !matches!(degrees, 90 | 180 | 270) {
                return Err(format!("'degrees' must be 90, 180 or 270 (got {degrees})"));
            }
            TypedOperation::Rotate { path, out, degrees }
        }
        "flip" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            let flip = op
                .flip
                .as_deref()
                .filter(|f| !f.is_empty())
                .ok_or_else(|| "missing 'flip' (expected \"h\" or \"v\")".to_string())?;
            let axis = FlipAxis::parse(flip)?;
            TypedOperation::Flip { path, out, axis }
        }
        "annotate" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            let spec = op
                .annotate
                .as_ref()
                .ok_or_else(|| "missing 'annotate'".to_string())?;
            let layer = validate_annotate(spec, produced_inputs)?;
            TypedOperation::Annotate { path, out, layer }
        }
        other => return Err(format!("unknown operation '{other}'")),
    };
    Ok(typed)
}

/// Backward-compatible validation returning a human-readable description.
pub fn validate_operation(op: &Operation) -> Result<String, String> {
    Ok(validate_operation_typed(op, false, &HashSet::new())?.plan_detail())
}

fn required<'a>(field: &'a Option<String>, name: &str) -> Result<&'a str, String> {
    field
        .as_deref()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("missing '{name}'"))
}

/// Validates the `watermark` object of a `watermark` operation (M3-08) without reading
/// pixel data. Text is limited to printable ASCII, `scale` 1..=16 and a rendered width of
/// at most 8192 px; overlay images must exist (or be produced by an earlier op) and
/// `size` is limited to 1..=16384.
fn validate_watermark(
    spec: &WatermarkSpec,
    produced_inputs: &HashSet<PathBuf>,
) -> Result<WatermarkLayer, String> {
    let content = match (&spec.text, &spec.image) {
        (Some(_), Some(_)) => {
            return Err("watermark accepts either 'text' or 'image', not both".to_string());
        }
        (None, None) => {
            return Err("watermark requires 'text' or 'image'".to_string());
        }
        (Some(text), None) => {
            if text.trim().is_empty() {
                return Err("watermark 'text' must not be empty".to_string());
            }
            if text.chars().any(|c| c.is_control()) {
                return Err("watermark 'text' must not contain control characters".to_string());
            }
            let chars = text.chars().count();
            if chars > 128 {
                return Err("watermark 'text' must be at most 128 characters".to_string());
            }
            let scale = spec.scale.unwrap_or(2);
            if !(1..=16).contains(&scale) {
                return Err("watermark 'scale' must be in 1..=16".to_string());
            }
            if chars as u64 * 6 * scale as u64 > 8192 {
                return Err(format!(
                    "watermark text is too large ({chars} chars at scale {scale}; rendered width exceeds 8192 px)"
                ));
            }
            if spec.size.is_some() {
                return Err("watermark 'size' applies to overlay images, not text".to_string());
            }
            let color = match &spec.color {
                Some(value) => parse_hex_color(value)?,
                None => [255, 255, 255],
            };
            WatermarkContent::Text {
                text: text.clone(),
                color,
                scale,
            }
        }
        (None, Some(image)) => {
            if image.trim().is_empty() {
                return Err("watermark 'image' must not be empty".to_string());
            }
            if spec.scale.is_some() {
                return Err("watermark 'scale' applies to text, not overlay images".to_string());
            }
            if spec.color.is_some() {
                return Err("watermark 'color' applies to text, not overlay images".to_string());
            }
            let overlay = PathBuf::from(image);
            if !input_available(&overlay, produced_inputs)? {
                return Err(format!(
                    "watermark overlay image not found: '{}'",
                    overlay.display()
                ));
            }
            let size = match spec.size {
                Some(0) => return Err("watermark 'size' must be >= 1".to_string()),
                Some(size) if size > 16_384 => {
                    return Err("watermark 'size' must be <= 16384".to_string());
                }
                other => other,
            };
            WatermarkContent::Image {
                path: overlay,
                size,
            }
        }
    };
    let opacity = spec.opacity.unwrap_or(0.6);
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err("watermark 'opacity' must be between 0.0 and 1.0".to_string());
    }
    let anchor = match &spec.anchor {
        Some(value) => WatermarkAnchor::parse(value)?,
        None => WatermarkAnchor::BottomRight,
    };
    let margin = spec.margin.unwrap_or(16);
    if margin > 100_000 {
        return Err("watermark 'margin' must be <= 100000".to_string());
    }
    Ok(WatermarkLayer {
        content,
        anchor,
        position: spec.position.map(|p| (p.x, p.y)),
        opacity,
        margin,
    })
}

/// Parses `#RRGGBB` (case-insensitive); `#RGB` is expanded to `#RRGGBB`.
fn parse_hex_color(value: &str) -> Result<[u8; 3], String> {
    let hex = value
        .strip_prefix('#')
        .ok_or_else(|| format!("invalid watermark colour '{value}' (expected #RRGGBB)"))?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid watermark colour '{value}' (expected #RRGGBB)"
        ));
    }
    let parse = |s: &str| {
        u8::from_str_radix(s, 16)
            .map_err(|_| format!("invalid watermark colour '{value}' (expected #RRGGBB)"))
    };
    match hex.len() {
        6 => Ok([parse(&hex[0..2])?, parse(&hex[2..4])?, parse(&hex[4..6])?]),
        3 => {
            let r = parse(&hex[0..1])?;
            let g = parse(&hex[1..2])?;
            let b = parse(&hex[2..3])?;
            Ok([r * 17, g * 17, b * 17])
        }
        _ => Err(format!(
            "invalid watermark colour '{value}' (expected #RRGGBB)"
        )),
    }
}

pub(crate) fn canonical_path(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return std::fs::canonicalize(path).map_err(|e| e.to_string());
    }
    // Walk up to the deepest existing ancestor so a destination inside a folder that will
    // be created on write (for example a collection export folder) still resolves
    // consistently during preflight and dry-run.
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = path;
    let base = loop {
        if let Some(name) = cursor.file_name() {
            missing.push(name);
        }
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                if parent.exists() {
                    break parent;
                }
                cursor = parent;
            }
            _ => break Path::new("."),
        }
    };
    let mut resolved = std::fs::canonicalize(base).map_err(|e| e.to_string())?;
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn input_available(path: &Path, produced_inputs: &HashSet<PathBuf>) -> Result<bool, String> {
    if path.is_file() {
        return Ok(true);
    }
    Ok(produced_inputs.contains(&canonical_path(path)?))
}

fn paths_same(a: &Path, b: &Path) -> Result<bool, String> {
    Ok(canonical_path(a)? == canonical_path(b)?)
}

/// Preflight the whole plan before any write: validate each operation's typed fields and
/// reject cross-op conflicts (two operations writing the same destination, an output
/// clobbering an earlier operation's input, or an input produced by a later operation).
/// Sequential chaining (op A writes X, op B later reads X) is allowed.
fn preflight(plan: &Plan, force: bool) -> Vec<Result<TypedOperation, String>> {
    let mut produced: HashSet<PathBuf> = HashSet::new();
    let mut consumed: HashSet<PathBuf> = HashSet::new();
    let mut results = Vec::with_capacity(plan.operations.len());
    for op in &plan.operations {
        let validated = validate_operation_typed(op, force, &produced).and_then(|typed| {
            let out = canonical_path(typed.output())?;
            let input = canonical_path(typed.input())?;
            if produced.contains(&out) {
                return Err(format!(
                    "output '{}' conflicts with another operation in this plan",
                    typed.output().display()
                ));
            }
            if consumed.contains(&out) {
                return Err(format!(
                    "output '{}' is an input of an earlier operation",
                    typed.output().display()
                ));
            }
            produced.insert(out);
            consumed.insert(input);
            Ok(typed)
        });
        results.push(validated);
    }
    results
}

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generates a random UUID v4 string without adding a dependency: `RandomState` seeds
/// each hash from OS entropy, mixed with time, pid and a process-wide counter.
fn new_uuid_v4() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let mut bytes = [0u8; 16];
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for chunk in bytes.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(now);
        hasher.write_u32(std::process::id());
        hasher.write_u64(STAGING_COUNTER.fetch_add(1, Ordering::Relaxed));
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let b = bytes;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Staging path in the destination directory: `.peekaboo-tmp-<uuid>.<original-extension>`.
pub(crate) fn staging_path_for(out: &Path) -> PathBuf {
    let uuid = new_uuid_v4();
    let name = match out.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{STAGING_PREFIX}{uuid}.{ext}"),
        _ => format!("{STAGING_PREFIX}{uuid}"),
    };
    match out.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

pub(crate) struct StagingFile {
    pub(crate) path: PathBuf,
    pub(crate) handle: File,
}

#[cfg(unix)]
fn flock_handle(file: &File, operation: std::os::raw::c_int) -> bool {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: std::os::raw::c_int, operation: std::os::raw::c_int) -> std::os::raw::c_int;
    }
    // SAFETY: `file` owns a valid open descriptor for the duration of the call; flock
    // only updates the kernel lock table for that descriptor.
    unsafe { flock(file.as_raw_fd(), operation) == 0 }
}

#[cfg(unix)]
fn lock_staging_handle(file: &File) {
    const LOCK_EX: std::os::raw::c_int = 2;
    let _ = flock_handle(file, LOCK_EX);
}

#[cfg(not(unix))]
fn lock_staging_handle(_file: &File) {}

/// Reserves a fresh staging file exclusively (`create_new`) in the destination directory
/// and holds an advisory lock while it is being written so a concurrent sweep never
/// removes it.
pub(crate) fn create_staging_file(out: &Path) -> Result<StagingFile, String> {
    for _ in 0..8 {
        let path = staging_path_for(out);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(handle) => {
                lock_staging_handle(&handle);
                return Ok(StagingFile { path, handle });
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("could not allocate a unique staging file".to_string())
}

/// Opens `path` only if no other process currently holds it open/locked.
fn open_exclusive(path: &Path) -> Option<File> {
    #[cfg(unix)]
    {
        const LOCK_EX: std::os::raw::c_int = 2;
        const LOCK_NB: std::os::raw::c_int = 4;
        let file = OpenOptions::new().write(true).open(path).ok()?;
        if flock_handle(&file, LOCK_EX | LOCK_NB) {
            Some(file)
        } else {
            None
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        OpenOptions::new().write(true).share_mode(0).open(path).ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        OpenOptions::new().write(true).open(path).ok()
    }
}

fn is_transient_replace_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        // EBUSY / ETXTBSY
        if matches!(code, 16 | 26) {
            return true;
        }
    }
    #[cfg(windows)]
    if let Some(code) = err.raw_os_error() {
        // ERROR_ACCESS_DENIED / ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION
        if matches!(code, 5 | 32 | 33) {
            return true;
        }
    }
    false
}

/// Runs `attempt` up to [`REPLACE_ATTEMPTS`] times, backing off from
/// [`REPLACE_INITIAL_BACKOFF_MS`] (doubling, capped at [`REPLACE_MAX_BACKOFF_MS`]) while the
/// error is a transient sharing/access error. Refuses to touch an existing destination when
/// `allow_replace` is false.
fn replace_with_retry(
    allow_replace: bool,
    destination: &Path,
    mut attempt: impl FnMut() -> io::Result<()>,
    mut sleep: impl FnMut(Duration),
) -> Result<(), String> {
    if destination.exists() && !allow_replace {
        return Err(format!(
            "destination already exists: '{}'",
            destination.display()
        ));
    }
    let mut backoff_ms = REPLACE_INITIAL_BACKOFF_MS;
    let mut last_error: Option<io::Error> = None;
    for attempt_index in 0..REPLACE_ATTEMPTS {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(err) => {
                let transient = is_transient_replace_error(&err);
                last_error = Some(err);
                if !transient || attempt_index + 1 >= REPLACE_ATTEMPTS {
                    break;
                }
                sleep(Duration::from_millis(
                    backoff_ms.min(REPLACE_MAX_BACKOFF_MS),
                ));
                backoff_ms = (backoff_ms * 2).min(REPLACE_MAX_BACKOFF_MS);
            }
        }
    }
    Err(last_error
        .map(|e| e.to_string())
        .unwrap_or_else(|| "replace failed".to_string()))
}

/// Renames `from` to `to`, replacing an existing destination only when `allow_replace` is
/// true, with the transient-error retry policy.
fn replace_path(from: &Path, to: &Path, allow_replace: bool) -> Result<(), String> {
    if to.exists() && !allow_replace {
        return Err(format!("destination already exists: '{}'", to.display()));
    }
    replace_with_retry(
        allow_replace,
        to,
        || {
            #[cfg(windows)]
            if to.exists() {
                fs::remove_file(to)?;
            }
            fs::rename(from, to)
        },
        std::thread::sleep,
    )
}

/// Flushes the staging file, closes its handle and renames it into `out`.
pub(crate) fn finish_staging(
    staged: &Path,
    handle: File,
    out: &Path,
    allow_replace: bool,
) -> Result<(), String> {
    handle.sync_all().map_err(|e| e.to_string())?;
    drop(handle);
    replace_path(staged, out, allow_replace)
}

/// Executes one preflighted operation. `convert` and `resize` write to a staging file
/// `.peekaboo-tmp-<uuid>.<ext>` in the destination directory, fsync it and rename it into
/// place; `rename` uses the same replace-with-retry policy.
fn execute_typed(
    op: &TypedOperation,
    profile: Profile,
    allow_replace: bool,
) -> Result<String, String> {
    match op {
        TypedOperation::Convert {
            path, out, meta, ..
        } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match convert_image_with_policy_profile(path, &staged, profile, *meta) {
                Ok(fmt) => finish_staging(&staged, handle, out, allow_replace).map(|()| {
                    format!(
                        "wrote {} ({fmt:?}; metadata {})",
                        out.display(),
                        meta.label()
                    )
                }),
                Err(err) => Err(err.to_string()),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Rename { from, to } => {
            replace_path(from, to, allow_replace)?;
            Ok(format!("renamed to {}", to.display()))
        }
        TypedOperation::Resize {
            path,
            out,
            size,
            meta,
        } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match write_thumbnail_with_meta(path, *size, Some(&staged), profile, *meta)
            {
                Ok(_) => finish_staging(&staged, handle, out, allow_replace)
                    .map(|()| format!("wrote {} (metadata {})", out.display(), meta.label())),
                Err(err) => Err(err.to_string()),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Copy { path, out } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = (|| -> Result<String, String> {
                let mut source = File::open(path).map_err(|e| e.to_string())?;
                std::io::copy(&mut source, &mut &handle).map_err(|e| e.to_string())?;
                finish_staging(&staged, handle, out, allow_replace)?;
                Ok(format!("copied to {}", out.display()))
            })();
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Watermark { path, out, layer } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match watermark_image_with_profile(path, &staged, layer, profile) {
                Ok(()) => finish_staging(&staged, handle, out, allow_replace)
                    .map(|()| format!("watermarked to {}", out.display())),
                Err(err) => Err(err),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Crop { path, out, rect } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match crop_image_with_profile(path, &staged, rect, profile) {
                Ok(()) => finish_staging(&staged, handle, out, allow_replace)
                    .map(|()| format!("cropped {}x{} to {}", rect.w, rect.h, out.display())),
                Err(err) => Err(err),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Rotate { path, out, degrees } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match rotate_image_with_profile(path, &staged, *degrees, profile) {
                Ok(()) => finish_staging(&staged, handle, out, allow_replace)
                    .map(|()| format!("rotated {degrees}° to {}", out.display())),
                Err(err) => Err(err),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Flip { path, out, axis } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match flip_image_with_profile(path, &staged, *axis, profile) {
                Ok(()) => finish_staging(&staged, handle, out, allow_replace)
                    .map(|()| format!("flipped {} to {}", axis.as_str(), out.display())),
                Err(err) => Err(err),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
        TypedOperation::Annotate { path, out, layer } => {
            let StagingFile {
                path: staged,
                handle,
            } = create_staging_file(out)?;
            let result = match annotate_image_with_profile(path, &staged, layer, profile) {
                Ok(()) => finish_staging(&staged, handle, out, allow_replace).map(|()| {
                    format!(
                        "annotated {} primitive(s) to {}",
                        layer.primitives.len(),
                        out.display()
                    )
                }),
                Err(err) => Err(err),
            };
            if result.is_err() {
                let _ = fs::remove_file(&staged);
            }
            result
        }
    }
}

/// Saves an RGBA buffer to `output` as PNG (alpha preserved) or JPEG (RGB, alpha
/// dropped), per the format already validated from `output`'s extension.
fn save_rgba(
    image: image::RgbaImage,
    output: &Path,
    format: image::ImageFormat,
) -> Result<(), String> {
    match format {
        image::ImageFormat::Png => image
            .save_with_format(output, format)
            .map_err(|e| e.to_string()),
        image::ImageFormat::Jpeg => image::DynamicImage::ImageRgba8(image)
            .to_rgb8()
            .save_with_format(output, format)
            .map_err(|e| e.to_string()),
        _ => unreachable!("checked above"),
    }
}

/// Decodes `input` (EXIF orientation normalised once) and returns the RGBA buffer
/// plus the output format inferred and validated from `output`'s extension.
fn decode_rgba_for_write(
    input: &Path,
    output: &Path,
    profile: Profile,
) -> Result<(image::RgbaImage, image::ImageFormat), String> {
    let limits = DecodeLimits::for_profile(profile);
    let format = image::ImageFormat::from_path(output).map_err(|e| e.to_string())?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return Err(format!(
            "unsupported output format {format:?} (expected png or jpeg)"
        ));
    }
    let base = decode_limited(input, limits)
        .map_err(|e| e.to_string())?
        .to_rgba8();
    Ok((base, format))
}

/// Crops the EXIF-normalised pixels of `input` to `rect` and writes the result to
/// `output` (AGENT-04). Bounds are re-checked against the real decoded dimensions.
fn crop_image_with_profile(
    input: &Path,
    output: &Path,
    rect: &crate::Region,
    profile: Profile,
) -> Result<(), String> {
    let (base, format) = decode_rgba_for_write(input, output, profile)?;
    let (width, height) = base.dimensions();
    let end_x = u64::from(rect.x) + u64::from(rect.w);
    let end_y = u64::from(rect.y) + u64::from(rect.h);
    if end_x > u64::from(width) || end_y > u64::from(height) {
        return Err(format!(
            "crop rect ({}, {}, {}, {}) is outside the {width}x{height} image",
            rect.x, rect.y, rect.w, rect.h
        ));
    }
    let cropped = {
        let mut base = base;
        image::imageops::crop(&mut base, rect.x, rect.y, rect.w, rect.h).to_image()
    };
    save_rgba(cropped, output, format)
}

/// Rotates the EXIF-normalised pixels of `input` by exactly 90 / 180 / 270 degrees
/// and writes the result to `output` (AGENT-04).
fn rotate_image_with_profile(
    input: &Path,
    output: &Path,
    degrees: u32,
    profile: Profile,
) -> Result<(), String> {
    let (base, format) = decode_rgba_for_write(input, output, profile)?;
    let rotated = match degrees {
        90 => image::imageops::rotate90(&base),
        180 => image::imageops::rotate180(&base),
        270 => image::imageops::rotate270(&base),
        other => return Err(format!("'degrees' must be 90, 180 or 270 (got {other})")),
    };
    save_rgba(rotated, output, format)
}

/// Mirrors the EXIF-normalised pixels of `input` on the given axis and writes the
/// result to `output` (AGENT-04).
fn flip_image_with_profile(
    input: &Path,
    output: &Path,
    axis: FlipAxis,
    profile: Profile,
) -> Result<(), String> {
    let (base, format) = decode_rgba_for_write(input, output, profile)?;
    let flipped = match axis {
        FlipAxis::Horizontal => image::imageops::flip_horizontal(&base),
        FlipAxis::Vertical => image::imageops::flip_vertical(&base),
    };
    save_rgba(flipped, output, format)
}

/// Upper bound on the number of annotation primitives in one `annotate` operation.
const MAX_ANNOTATE_PRIMITIVES: usize = 64;
/// Upper bound on one annotation text (characters).
const MAX_ANNOTATE_TEXT_LEN: usize = 128;
/// Upper bound on one annotation rect / mosaic extent.
const MAX_ANNOTATE_EXTENT: u32 = 16384;

/// Validates the `annotate` object of an `annotate` operation (AGENT-05) without
/// reading pixel data. Coordinates are display-oriented source pixels; bounds are
/// preflighted against the header display size when the input already exists and
/// re-checked at execution time otherwise.
fn validate_annotate(
    spec: &AnnotateSpec,
    _produced_inputs: &HashSet<PathBuf>,
) -> Result<AnnotateLayer, String> {
    if spec.primitives.is_empty() {
        return Err("annotate requires at least one primitive".to_string());
    }
    if spec.primitives.len() > MAX_ANNOTATE_PRIMITIVES {
        return Err(format!(
            "annotate exceeds {MAX_ANNOTATE_PRIMITIVES} primitives"
        ));
    }
    let mut typed = Vec::with_capacity(spec.primitives.len());
    for (index, primitive) in spec.primitives.iter().enumerate() {
        let prefix = |message: String| format!("annotate[{index}] {message}");
        let width = primitive.width.unwrap_or(2);
        let color = match &primitive.color {
            Some(value) => {
                parse_hex_color(value).map_err(|e| e.replace("watermark", "annotate"))?
            }
            None => [255, 40, 40],
        };
        let item = match primitive.kind.as_str() {
            "rect" => {
                let (x, y, w, h) = require_rect_xywh(primitive, &prefix)?;
                if width == 0 || width > 32 {
                    return Err(prefix("width must be in 1..=32".to_string()));
                }
                TypedPrimitive::Rect {
                    x,
                    y,
                    w,
                    h,
                    color,
                    width,
                    fill: primitive.fill.unwrap_or(false),
                }
            }
            "arrow" => {
                let from = primitive
                    .from
                    .ok_or_else(|| prefix("missing 'from'".to_string()))?;
                let to = primitive
                    .to
                    .ok_or_else(|| prefix("missing 'to'".to_string()))?;
                if width == 0 || width > 32 {
                    return Err(prefix("width must be in 1..=32".to_string()));
                }
                TypedPrimitive::Arrow {
                    x1: from.x,
                    y1: from.y,
                    x2: to.x,
                    y2: to.y,
                    color,
                    width,
                }
            }
            "text" => {
                let x = primitive
                    .x
                    .ok_or_else(|| prefix("missing 'x'".to_string()))?;
                let y = primitive
                    .y
                    .ok_or_else(|| prefix("missing 'y'".to_string()))?;
                let raw = primitive
                    .text
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| prefix("missing 'text'".to_string()))?;
                if raw.chars().count() > MAX_ANNOTATE_TEXT_LEN {
                    return Err(prefix(format!(
                        "text exceeds {MAX_ANNOTATE_TEXT_LEN} characters"
                    )));
                }
                if raw
                    .chars()
                    .any(|c| c.is_control() || !c.is_ascii_graphic() && c != ' ')
                {
                    return Err(prefix(
                        "text must contain only printable characters".to_string(),
                    ));
                }
                if width == 0 || width > 16 {
                    return Err(prefix("width (font scale) must be in 1..=16".to_string()));
                }
                TypedPrimitive::Text {
                    x,
                    y,
                    text: raw.to_string(),
                    color,
                    scale: width,
                }
            }
            "mosaic" => {
                let (x, y, w, h) = require_rect_xywh(primitive, &prefix)?;
                let block = primitive
                    .block
                    .ok_or_else(|| prefix("missing 'block'".to_string()))?;
                if !(2..=128).contains(&block) {
                    return Err(prefix("block must be in 2..=128".to_string()));
                }
                TypedPrimitive::Mosaic { x, y, w, h, block }
            }
            other => {
                return Err(prefix(format!(
                    "unknown kind '{other}' (expected rect, arrow, text or mosaic)"
                )));
            }
        };
        typed.push(item);
    }
    Ok(AnnotateLayer { primitives: typed })
}

/// Reads the required `x` / `y` / `w` / `h` fields of a rect-shaped primitive.
fn require_rect_xywh(
    primitive: &AnnotatePrimitive,
    prefix: &dyn Fn(String) -> String,
) -> Result<(u32, u32, u32, u32), String> {
    let x = primitive
        .x
        .ok_or_else(|| prefix("missing 'x'".to_string()))?;
    let y = primitive
        .y
        .ok_or_else(|| prefix("missing 'y'".to_string()))?;
    let w = primitive
        .w
        .ok_or_else(|| prefix("missing 'w'".to_string()))?;
    let h = primitive
        .h
        .ok_or_else(|| prefix("missing 'h'".to_string()))?;
    if w == 0 || h == 0 {
        return Err(prefix("w and h must be >= 1".to_string()));
    }
    if w > MAX_ANNOTATE_EXTENT || h > MAX_ANNOTATE_EXTENT {
        return Err(prefix(format!("w and h must be <= {MAX_ANNOTATE_EXTENT}")));
    }
    Ok((x, y, w, h))
}

/// Draws the validated annotation primitives onto the EXIF-normalised pixels of
/// `input` and writes the result to `output` (AGENT-05). Primitive bounds are
/// re-checked against the real decoded dimensions before drawing.
fn annotate_image_with_profile(
    input: &Path,
    output: &Path,
    layer: &AnnotateLayer,
    profile: Profile,
) -> Result<(), String> {
    let (mut base, format) = decode_rgba_for_write(input, output, profile)?;
    let (width, height) = base.dimensions();
    for (index, primitive) in layer.primitives.iter().enumerate() {
        let prefix = |message: String| format!("annotate[{index}] {message}");
        match primitive {
            TypedPrimitive::Rect {
                x,
                y,
                w,
                h,
                color,
                width: stroke,
                fill,
            } => {
                check_rect_bounds(*x, *y, *w, *h, width, height, &prefix)?;
                if *fill {
                    fill_rect(&mut base, *x, *y, *w, *h, *color);
                } else {
                    stroke_rect(&mut base, *x, *y, *w, *h, *color, *stroke);
                }
            }
            TypedPrimitive::Arrow {
                x1,
                y1,
                x2,
                y2,
                color,
                width: stroke,
            } => {
                for point in [(*x1, *y1), (*x2, *y2)] {
                    if point.0 >= width || point.1 >= height {
                        return Err(prefix(format!(
                            "arrow endpoint ({}, {}) is outside the {width}x{height} image",
                            point.0, point.1
                        )));
                    }
                }
                draw_arrow(&mut base, *x1, *y1, *x2, *y2, *color, *stroke);
            }
            TypedPrimitive::Text {
                x,
                y,
                text,
                color,
                scale,
            } => {
                if *x >= width || *y >= height {
                    return Err(prefix(format!(
                        "text origin ({x}, {y}) is outside the {width}x{height} image"
                    )));
                }
                let rendered = render_text_layer(text, *color, *scale);
                blend_overlay(&mut base, &rendered, *x as i64, *y as i64, 1.0);
            }
            TypedPrimitive::Mosaic { x, y, w, h, block } => {
                check_rect_bounds(*x, *y, *w, *h, width, height, &prefix)?;
                crate::apply_mosaic_rgba(
                    base.as_mut(),
                    width,
                    height,
                    crate::EditRect {
                        x: *x,
                        y: *y,
                        width: *w,
                        height: *h,
                    },
                    *block,
                )
                .map_err(|e| prefix(e.to_string()))?;
            }
        }
    }
    save_rgba(base, output, format)
}

fn check_rect_bounds(
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    width: u32,
    height: u32,
    prefix: &dyn Fn(String) -> String,
) -> Result<(), String> {
    let end_x = u64::from(x) + u64::from(w);
    let end_y = u64::from(y) + u64::from(h);
    if end_x > u64::from(width) || end_y > u64::from(height) {
        return Err(prefix(format!(
            "rect ({x}, {y}, {w}, {h}) is outside the {width}x{height} image"
        )));
    }
    Ok(())
}

/// Fills a rectangle with an opaque solid colour.
fn fill_rect(base: &mut image::RgbaImage, x: u32, y: u32, w: u32, h: u32, color: [u8; 3]) {
    for py in y..(y + h).min(base.height()) {
        for px in x..(x + w).min(base.width()) {
            base.put_pixel(px, py, image::Rgba([color[0], color[1], color[2], 255]));
        }
    }
}

/// Strokes a rectangle border with a square brush of `stroke` pixels.
fn stroke_rect(
    base: &mut image::RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    color: [u8; 3],
    stroke: u32,
) {
    let x1 = x + w.saturating_sub(1);
    let y1 = y + h.saturating_sub(1);
    let half = (stroke / 2) as i64;
    let paint = |img: &mut image::RgbaImage, cx: i64, cy: i64| {
        let (iw, ih) = (img.width() as i64, img.height() as i64);
        for oy in -half..=half {
            for ox in -half..=half {
                let px = cx + ox;
                let py = cy + oy;
                if px >= 0 && py >= 0 && px < iw && py < ih {
                    img.put_pixel(
                        px as u32,
                        py as u32,
                        image::Rgba([color[0], color[1], color[2], 255]),
                    );
                }
            }
        }
    };
    for offset in 0..w.max(1) {
        paint(base, (x + offset) as i64, y as i64);
        paint(base, (x + offset) as i64, y1 as i64);
    }
    for offset in 0..h.max(1) {
        paint(base, x as i64, (y + offset) as i64);
        paint(base, x1 as i64, (y + offset) as i64);
    }
}

/// Draws a Bresenham line with a square brush (the arrow shaft).
fn draw_line(
    base: &mut image::RgbaImage,
    x1: i64,
    y1: i64,
    x2: i64,
    y2: i64,
    color: [u8; 3],
    stroke: u32,
) {
    let half = (stroke / 2) as i64;
    let (iw, ih) = (base.width() as i64, base.height() as i64);
    let mut paint = |cx: i64, cy: i64| {
        for oy in -half..=half {
            for ox in -half..=half {
                let px = cx + ox;
                let py = cy + oy;
                if px >= 0 && py >= 0 && px < iw && py < ih {
                    base.put_pixel(
                        px as u32,
                        py as u32,
                        image::Rgba([color[0], color[1], color[2], 255]),
                    );
                }
            }
        }
    };
    let (mut x, mut y) = (x1, y1);
    let dx = (x2 - x1).abs();
    let dy = -(y2 - y1).abs();
    let sx = if x1 < x2 { 1 } else { -1 };
    let sy = if y1 < y2 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        paint(x, y);
        if x == x2 && y == y2 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

/// Draws a shaft plus two barbs whose length scales with the stroke width.
fn draw_arrow(
    base: &mut image::RgbaImage,
    x1: u32,
    y1: u32,
    x2: u32,
    y2: u32,
    color: [u8; 3],
    stroke: u32,
) {
    draw_line(
        base, x1 as i64, y1 as i64, x2 as i64, y2 as i64, color, stroke,
    );
    // Arrowhead barbs at (x2, y2), oriented against the shaft direction.
    let dx = x2 as f64 - x1 as f64;
    let dy = y2 as f64 - y1 as f64;
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let ux = dx / len;
    let uy = dy / len;
    let barb = (8.0 + 4.0 * stroke as f64).min(len * 0.5);
    let (px, py) = (-uy, ux); // perpendicular unit vector
    let bx = (ux * barb) as i64;
    let by = (uy * barb) as i64;
    let px = (px * barb) as i64;
    let py = (py * barb) as i64;
    draw_line(
        base,
        x2 as i64,
        y2 as i64,
        x2 as i64 - bx + px,
        y2 as i64 - by + py,
        color,
        stroke,
    );
    draw_line(
        base,
        x2 as i64,
        y2 as i64,
        x2 as i64 - bx - px,
        y2 as i64 - by - py,
        color,
        stroke,
    );
}

/// Applies `layer` to the image at `input` and writes the result to `output` (PNG or
/// JPEG inferred from `output`'s extension). Decoding is bounded by `profile`'s
/// [`DecodeLimits`]; overlay images are scaled with Lanczos3 when `size` is set.
fn watermark_image_with_profile(
    input: &Path,
    output: &Path,
    layer: &WatermarkLayer,
    profile: Profile,
) -> Result<(), String> {
    let limits = DecodeLimits::for_profile(profile);
    let format = image::ImageFormat::from_path(output).map_err(|e| e.to_string())?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return Err(format!(
            "unsupported output format {format:?} (expected png or jpeg)"
        ));
    }
    let mut base = decode_limited(input, limits)
        .map_err(|e| e.to_string())?
        .to_rgba8();
    let overlay = match &layer.content {
        WatermarkContent::Text { text, color, scale } => render_text_layer(text, *color, *scale),
        WatermarkContent::Image { path, size } => {
            let mut image = decode_limited(path, limits)
                .map_err(|e| format!("cannot decode watermark overlay '{}': {e}", path.display()))?
                .to_rgba8();
            if let Some(size) = size {
                let (w, h) = image.dimensions();
                let longest = w.max(h).max(1);
                let target_w = (w as u64 * *size as u64).div_ceil(longest as u64).max(1) as u32;
                let target_h = (h as u64 * *size as u64).div_ceil(longest as u64).max(1) as u32;
                image = image::imageops::resize(
                    &image,
                    target_w,
                    target_h,
                    image::imageops::FilterType::Lanczos3,
                );
            }
            image
        }
    };
    let (base_w, base_h) = base.dimensions();
    let (overlay_w, overlay_h) = overlay.dimensions();
    let (x, y) = watermark_origin(
        base_w,
        base_h,
        overlay_w,
        overlay_h,
        layer.anchor,
        layer.position,
        layer.margin,
    );
    blend_overlay(&mut base, &overlay, x, y, layer.opacity);
    save_rgba(base, output, format)
}

/// Top-left placement of an overlay on the base image. Explicit positions are used
/// verbatim; anchored placements respect `margin` and may be negative when the overlay
/// is larger than the base (the blend clips to the base bounds).
fn watermark_origin(
    base_w: u32,
    base_h: u32,
    overlay_w: u32,
    overlay_h: u32,
    anchor: WatermarkAnchor,
    position: Option<(u32, u32)>,
    margin: u32,
) -> (i64, i64) {
    if let Some((x, y)) = position {
        return (x as i64, y as i64);
    }
    let m = margin as i64;
    let w = base_w as i64;
    let h = base_h as i64;
    let lw = overlay_w as i64;
    let lh = overlay_h as i64;
    let x = match anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::MiddleLeft | WatermarkAnchor::BottomLeft => m,
        WatermarkAnchor::TopCenter | WatermarkAnchor::Center | WatermarkAnchor::BottomCenter => {
            (w - lw) / 2
        }
        WatermarkAnchor::TopRight | WatermarkAnchor::MiddleRight | WatermarkAnchor::BottomRight => {
            w - lw - m
        }
    };
    let y = match anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::TopCenter | WatermarkAnchor::TopRight => m,
        WatermarkAnchor::MiddleLeft | WatermarkAnchor::Center | WatermarkAnchor::MiddleRight => {
            (h - lh) / 2
        }
        WatermarkAnchor::BottomLeft
        | WatermarkAnchor::BottomCenter
        | WatermarkAnchor::BottomRight => h - lh - m,
    };
    (x, y)
}

/// Alpha-composites `overlay` onto `base` at `(x, y)` with a global `opacity` in
/// `0.0..=1.0`, clipping anything outside the base bounds.
fn blend_overlay(
    base: &mut image::RgbaImage,
    overlay: &image::RgbaImage,
    x: i64,
    y: i64,
    opacity: f32,
) {
    let (base_w, base_h) = base.dimensions();
    for (ox, oy, px) in overlay.enumerate_pixels() {
        let tx = x + ox as i64;
        let ty = y + oy as i64;
        if tx < 0 || ty < 0 || tx >= base_w as i64 || ty >= base_h as i64 {
            continue;
        }
        let alpha = ((px[3] as f32 * opacity).round() as u32).min(255);
        if alpha == 0 {
            continue;
        }
        let dst = base.get_pixel_mut(tx as u32, ty as u32);
        let inv = 255 - alpha;
        for channel in 0..3 {
            dst[channel] =
                ((px[channel] as u32 * alpha + dst[channel] as u32 * inv + 127) / 255) as u8;
        }
        dst[3] = (alpha + (dst[3] as u32 * inv + 127) / 255).min(255) as u8;
    }
}

/// Renders ASCII text with the built-in 5×7 bitmap font scaled by `scale`. Lowercase is
/// mapped to uppercase; unsupported characters render as `?`.
fn render_text_layer(text: &str, color: [u8; 3], scale: u32) -> image::RgbaImage {
    let chars: Vec<char> = text.chars().collect();
    let scale = scale.max(1);
    let glyph_w = 5 * scale;
    let glyph_h = 7 * scale;
    let gap = scale;
    let width = (chars.len() as u32 * (glyph_w + gap))
        .saturating_sub(gap)
        .max(1);
    let mut image = image::RgbaImage::new(width, glyph_h);
    for (index, ch) in chars.iter().enumerate() {
        let rows = glyph_rows(*ch);
        let origin_x = index as u32 * (glyph_w + gap);
        for (row_index, bits) in rows.iter().enumerate() {
            for col in 0..5u32 {
                if bits & (1 << (4 - col)) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = origin_x + col * scale + dx;
                        let py = row_index as u32 * scale + dy;
                        if px < width && py < glyph_h {
                            image.put_pixel(
                                px,
                                py,
                                image::Rgba([color[0], color[1], color[2], 255]),
                            );
                        }
                    }
                }
            }
        }
    }
    image
}

/// Built-in 5×7 bitmap glyphs (5 low bits per row, bit 4 = leftmost column).
fn glyph_rows(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '%' => [0x11, 0x12, 0x04, 0x04, 0x08, 0x09, 0x11],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x06, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x06, 0x06, 0x00, 0x06, 0x06, 0x00],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        '\\' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '`' => [0x08, 0x04, 0x02, 0x00, 0x00, 0x00, 0x00],
        '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
    }
}

/// Destination directories of every operation in `plan` (used for the stale-staging sweep).
fn staging_dirs(plan: &Plan) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for op in &plan.operations {
        let dest = match op.op.as_str() {
            "convert" | "resize" | "copy" | "watermark" => op.out.as_deref(),
            "rename" => op.to.as_deref(),
            _ => None,
        };
        let Some(dest) = dest.filter(|d| !d.is_empty()) else {
            continue;
        };
        let path = Path::new(dest);
        let dir = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        dirs.push(dir);
    }
    dirs
}

/// Removes staging files older than [`STAGING_MAX_AGE_SECS`] in `dirs` when an exclusive
/// open succeeds; a file another process is still writing is left untouched.
pub fn sweep_stale_staging(dirs: &[PathBuf], now: SystemTime) -> usize {
    let max_age = Duration::from_secs(STAGING_MAX_AGE_SECS);
    let mut swept = 0;
    let mut seen = HashSet::new();
    for dir in dirs {
        if !seen.insert(dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !is_staging_name(name) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let Ok(modified) = meta.modified() else {
                continue;
            };
            if now.duration_since(modified).unwrap_or_default() <= max_age {
                continue;
            }
            if let Some(guard) = open_exclusive(&path) {
                #[cfg(windows)]
                drop(guard);
                let removed = fs::remove_file(&path).is_ok();
                #[cfg(unix)]
                drop(guard);
                if removed {
                    swept += 1;
                }
            }
        }
    }
    swept
}

/// Header line of a batch journal (`kind: "batch-journal"`, schema 1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalHeader {
    pub schema_version: u32,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_path: Option<String>,
    pub plan: Plan,
    #[serde(default)]
    pub force: bool,
    pub created_at_secs: u64,
}

/// Per-operation completion line appended to the journal after each operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub index: usize,
    pub op: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Parsed journal: header plus every appended completion entry.
#[derive(Debug, Clone)]
pub struct LoadedJournal {
    pub header: JournalHeader,
    pub entries: Vec<JournalEntry>,
}

/// One operation listed in a receipt's `done` / `skipped` / `failed` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptEntry {
    pub index: usize,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// AGENT-07: whether metadata (EXIF/GPS) was stripped by this operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_stripped: Option<bool>,
}

/// `receipt.json` written next to the journal when a journaled run finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchReceipt {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub journal: String,
    /// True when no operation failed (the journal is then removed).
    pub complete: bool,
    pub done: Vec<ReceiptEntry>,
    pub skipped: Vec<ReceiptEntry>,
    pub failed: Vec<ReceiptEntry>,
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Default journal path for `plan_path`: `.peekaboo-batch-journal.json` next to the plan.
pub fn journal_path_for(plan_path: &Path) -> PathBuf {
    match plan_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(JOURNAL_FILE_NAME),
        _ => PathBuf::from(JOURNAL_FILE_NAME),
    }
}

/// Receipt path next to `journal_path`: `receipt.json`.
pub fn receipt_path_for(journal_path: &Path) -> PathBuf {
    match journal_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(RECEIPT_FILE_NAME),
        _ => PathBuf::from(RECEIPT_FILE_NAME),
    }
}

fn write_journal_header(journal_path: &Path, header: &JournalHeader) -> Result<(), String> {
    if let Some(parent) = journal_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let line = serde_json::to_string(header).map_err(|e| e.to_string())?;
    let mut file = File::create(journal_path).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

fn append_journal_entry(journal_path: &Path, entry: &JournalEntry) -> Result<(), String> {
    let line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new()
        .append(true)
        .open(journal_path)
        .map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

/// Reads a batch journal. A torn final line (crash mid-append) is ignored; malformed
/// earlier lines are an error.
pub fn load_journal(journal_path: &Path) -> Result<LoadedJournal, String> {
    let text = fs::read_to_string(journal_path).map_err(|e| e.to_string())?;
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header_line = lines
        .next()
        .ok_or_else(|| format!("empty batch journal: '{}'", journal_path.display()))?;
    let header: JournalHeader = serde_json::from_str(header_line)
        .map_err(|e| format!("invalid batch journal header: {e}"))?;
    if header.kind != "batch-journal" || header.schema_version != 1 {
        return Err(format!(
            "unsupported batch journal format (schema {} kind '{}')",
            header.schema_version, header.kind
        ));
    }
    let rest: Vec<&str> = lines.collect();
    let mut entries = Vec::new();
    for (index, line) in rest.iter().enumerate() {
        match serde_json::from_str::<JournalEntry>(line) {
            Ok(entry) => entries.push(entry),
            Err(err) => {
                if index + 1 == rest.len() {
                    break;
                }
                return Err(format!("invalid batch journal entry: {err}"));
            }
        }
    }
    Ok(LoadedJournal { header, entries })
}

fn write_receipt(receipt_path: &Path, receipt: &BatchReceipt) -> Result<(), String> {
    if let Some(parent) = receipt_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(receipt).map_err(|e| e.to_string())?;
    let tmp = receipt_path.with_extension("json.tmp");
    fs::write(&tmp, format!("{text}\n")).map_err(|e| e.to_string())?;
    if receipt_path.exists() {
        let _ = fs::remove_file(receipt_path);
    }
    fs::rename(&tmp, receipt_path).map_err(|e| e.to_string())
}

fn with_profile(detail: String, profile: Profile) -> String {
    if detail.contains("(profile '") {
        detail
    } else {
        format!("{detail} (profile '{}')", profile.name())
    }
}

/// Runs `plan` under `profile` and [`BatchOptions`].
///
/// When `allow_writes` is false, every operation is only validated (`status: "planned"`,
/// `dry_run: true`). When true, stale staging files in destination directories are swept,
/// the whole plan is preflighted before the first write, and each item then executes
/// independently, so a runtime failure never aborts the rest.
pub fn run_batch_plan_with_options(
    plan: &Plan,
    allow_writes: bool,
    profile: Profile,
    options: BatchOptions,
) -> BatchReport {
    let mut results = Vec::with_capacity(plan.operations.len());
    if !allow_writes {
        for op in preflight(plan, options.force) {
            results.push(match op {
                Ok(typed) => {
                    let mut r = OpResult::planned(typed.op_name(), typed.plan_detail());
                    r.metadata_stripped = typed.meta_policy().map(|m| !m.keep_exif);
                    r
                }
                Err(e) => OpResult::error("planned", e),
            });
        }
        return BatchReport {
            dry_run: true,
            results,
            journal: None,
            receipt: None,
            resumed: None,
        };
    }

    let dirs = staging_dirs(plan);
    sweep_stale_staging(&dirs, SystemTime::now());
    let preflighted = preflight(plan, options.force);
    for (index, item) in preflighted.into_iter().enumerate() {
        let metadata_stripped = item
            .as_ref()
            .ok()
            .and_then(TypedOperation::meta_policy)
            .map(|m| !m.keep_exif);
        let mut result = match item {
            Ok(typed) => match execute_typed(&typed, profile, options.force) {
                Ok(detail) => OpResult::ok(typed.op_name(), detail),
                Err(e) => OpResult::error(typed.op_name(), with_profile(e, profile)),
            },
            Err(e) => OpResult::error(
                plan.operations
                    .get(index)
                    .map(|op| op.op.as_str())
                    .unwrap_or("unknown"),
                with_profile(e, profile),
            ),
        };
        result.metadata_stripped = metadata_stripped;
        results.push(result);
    }
    BatchReport {
        dry_run: false,
        results,
        journal: None,
        receipt: None,
        resumed: None,
    }
}

/// Runs `plan` under `profile` with the default (no-force) policy.
pub fn run_batch_plan(plan: &Plan, allow_writes: bool, profile: Profile) -> BatchReport {
    run_batch_plan_with_options(plan, allow_writes, profile, BatchOptions::default())
}

fn run_journaled(
    plan: &Plan,
    plan_path: Option<&Path>,
    journal_path: &Path,
    profile: Profile,
    options: BatchOptions,
    resumed: bool,
    completed: HashSet<usize>,
) -> Result<BatchReport, String> {
    let receipt_path = receipt_path_for(journal_path);
    let dirs = staging_dirs(plan);
    sweep_stale_staging(&dirs, SystemTime::now());

    let preflighted = preflight(plan, options.force);
    let mut results = Vec::with_capacity(plan.operations.len());
    let mut done = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();

    for (index, item) in preflighted.into_iter().enumerate() {
        let op_name = plan
            .operations
            .get(index)
            .map(|op| op.op.as_str())
            .unwrap_or("unknown");
        if completed.contains(&index) {
            let detail = Some("already completed (skipped on resume)".to_string());
            results.push(OpResult {
                op: op_name.to_string(),
                status: "skipped",
                detail: detail.clone(),
                metadata_stripped: None,
            });
            skipped.push(ReceiptEntry {
                index,
                op: op_name.to_string(),
                detail,
                metadata_stripped: None,
            });
            continue;
        }
        let metadata_stripped = item
            .as_ref()
            .ok()
            .and_then(TypedOperation::meta_policy)
            .map(|m| !m.keep_exif);
        let mut result = match item {
            Ok(typed) => match execute_typed(&typed, profile, options.force) {
                Ok(detail) => OpResult::ok(typed.op_name(), detail),
                Err(e) => OpResult::error(typed.op_name(), with_profile(e, profile)),
            },
            Err(e) => OpResult::error(op_name, with_profile(e, profile)),
        };
        result.metadata_stripped = metadata_stripped;
        let entry = JournalEntry {
            index,
            op: result.op.clone(),
            status: if result.status == "ok" {
                "ok".to_string()
            } else {
                "error".to_string()
            },
            detail: result.detail.clone(),
        };
        append_journal_entry(journal_path, &entry)?;
        let receipt_entry = ReceiptEntry {
            index,
            op: result.op.clone(),
            detail: result.detail.clone(),
            metadata_stripped: result.metadata_stripped,
        };
        if result.status == "ok" {
            done.push(receipt_entry);
        } else {
            failed.push(receipt_entry);
        }
        results.push(result);
    }

    let complete = failed.is_empty();
    let receipt = BatchReceipt {
        schema_version: 1,
        plan: plan_path.map(|path| path.display().to_string()),
        journal: journal_path.display().to_string(),
        complete,
        done,
        skipped,
        failed,
    };
    write_receipt(&receipt_path, &receipt)?;
    if complete {
        let _ = fs::remove_file(journal_path);
    }
    Ok(BatchReport {
        dry_run: false,
        results,
        journal: Some(journal_path.display().to_string()),
        receipt: Some(receipt_path.display().to_string()),
        resumed: Some(resumed),
    })
}

/// Runs `plan` as a journaled write batch: writes the journal header before the first
/// write, appends one completion entry per operation, writes `receipt.json` next to the
/// journal and removes the journal when no operation failed. No automatic rollback.
pub fn run_batch_plan_journaled(
    plan: &Plan,
    plan_path: Option<&Path>,
    journal_path: &Path,
    profile: Profile,
    options: BatchOptions,
) -> Result<BatchReport, String> {
    let header = JournalHeader {
        schema_version: 1,
        kind: "batch-journal".to_string(),
        plan_path: plan_path.map(|path| path.display().to_string()),
        plan: plan.clone(),
        force: options.force,
        created_at_secs: unix_now_secs(),
    };
    write_journal_header(journal_path, &header)?;
    run_journaled(
        plan,
        plan_path,
        journal_path,
        profile,
        options,
        false,
        HashSet::new(),
    )
}

/// Resumes an interrupted journaled batch: completed (`status: "ok"`) operations are
/// reported as `skipped`, every other operation is executed again, and `receipt.json` is
/// refreshed (journal removed once nothing failed).
pub fn resume_batch_plan(
    journal_path: &Path,
    profile: Profile,
    force: bool,
) -> Result<BatchReport, String> {
    let loaded = load_journal(journal_path)?;
    let options = BatchOptions {
        force: force || loaded.header.force,
    };
    let completed: HashSet<usize> = loaded
        .entries
        .iter()
        .filter(|entry| entry.status == "ok")
        .map(|entry| entry.index)
        .collect();
    let plan_path = loaded.header.plan_path.as_deref().map(Path::new);
    run_journaled(
        &loaded.header.plan,
        plan_path,
        journal_path,
        profile,
        options,
        true,
        completed,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-batch-core-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path) {
        image::RgbImage::from_pixel(8, 8, image::Rgb([20, 40, 60]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn dry_run_validates_without_writing_and_allow_writes_executes() {
        let dir = temp_dir("dry");
        let src = dir.join("in.png");
        write_png(&src);
        let dst = dir.join("out.jpg");
        let plan_text = serde_json::json!({
            "operations": [{
                "op": "convert",
                "path": src.display().to_string(),
                "out": dst.display().to_string(),
            }]
        })
        .to_string();
        let plan = parse_plan(&plan_text).unwrap();

        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert!(dry.dry_run);
        assert!(!dry.had_errors());
        assert_eq!(dry.results[0].status, "planned");
        assert!(!dst.exists(), "dry run must not write files");

        let applied = run_batch_plan(&plan, true, Profile::Default);
        assert!(!applied.dry_run);
        assert!(!applied.had_errors(), "{:?}", applied.results);
        assert!(dst.exists());
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("tmp"))
                .count(),
            0,
            "no temp files left behind"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_operations_report_errors_without_panicking_or_stopping_plan() {
        let dir = temp_dir("invalid");
        let src = dir.join("in.png");
        write_png(&src);
        let good_out = dir.join("ok.png");
        let plan = Plan {
            operations: vec![
                Operation {
                    op: "bogus".into(),
                    path: None,
                    out: None,
                    from: None,
                    to: None,
                    size: None,
                    watermark: None,
                    strip_metadata: None,
                    keep_icc: None,
                    region: None,
                    degrees: None,
                    flip: None,
                    annotate: None,
                },
                Operation {
                    op: "resize".into(),
                    path: Some(src.display().to_string()),
                    out: Some(src.display().to_string()),
                    from: None,
                    to: None,
                    size: Some(4),
                    watermark: None,
                    strip_metadata: None,
                    keep_icc: None,
                    region: None,
                    degrees: None,
                    flip: None,
                    annotate: None,
                },
                Operation {
                    op: "resize".into(),
                    path: Some(src.display().to_string()),
                    out: Some(good_out.display().to_string()),
                    from: None,
                    to: None,
                    size: Some(4),
                    watermark: None,
                    strip_metadata: None,
                    keep_icc: None,
                    region: None,
                    degrees: None,
                    flip: None,
                    annotate: None,
                },
            ],
        };
        let report = run_batch_plan(&plan, true, Profile::Lean);
        assert!(report.had_errors());
        assert_eq!(report.results[0].status, "error");
        assert!(
            report.results[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("refusing to overwrite the input file")
        );
        assert!(
            report.results[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("(profile 'lean')")
        );
        assert_eq!(report.results[2].status, "ok");
        assert!(good_out.exists());
        assert!(parse_plan("{not json").is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn preflight_rejects_existing_destinations_and_cross_op_conflicts_before_any_write() {
        let dir = temp_dir("preflight");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let existing = dir.join("existing.png");
        write_png(&a);
        write_png(&b);
        write_png(&existing);
        let existing_bytes = std::fs::read(&existing).unwrap();

        let op = |kind: &str, path: &Path, out: &Path| Operation {
            op: kind.into(),
            path: Some(path.display().to_string()),
            out: Some(out.display().to_string()),
            from: None,
            to: None,
            size: Some(4),
            watermark: None,
            strip_metadata: None,
            keep_icc: None,
            region: None,
            degrees: None,
            flip: None,
            annotate: None,
        };
        let dup = dir.join("dup.jpg");
        let plan = Plan {
            operations: vec![
                op("convert", &a, &dup),
                op("convert", &b, &dup),
                op("resize", &a, &existing),
            ],
        };
        // Dry run sees every conflict too.
        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert_eq!(dry.results[0].status, "planned");
        assert!(
            dry.results[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("conflicts")
        );
        assert!(
            dry.results[2]
                .detail
                .as_deref()
                .unwrap()
                .contains("already exists")
        );

        let applied = run_batch_plan(&plan, true, Profile::Default);
        assert_eq!(applied.results[0].status, "ok");
        assert_eq!(applied.results[1].status, "error");
        assert_eq!(applied.results[2].status, "error");
        assert_eq!(std::fs::read(&existing).unwrap(), existing_bytes);

        // Force allows overwriting an existing output but never an input or cross-op conflict.
        let forced = run_batch_plan_with_options(
            &plan,
            true,
            Profile::Default,
            BatchOptions { force: true },
        );
        assert_eq!(forced.results[0].status, "ok");
        assert_eq!(
            forced.results[1].status, "error",
            "cross-op conflict still refused"
        );
        assert_eq!(
            forced.results[2].status, "ok",
            "existing destination overwritten with force"
        );
        assert_ne!(std::fs::read(&existing).unwrap(), existing_bytes);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn convert_and_resize_are_typed_before_execution_and_leave_no_temp_on_error() {
        let dir = temp_dir("typed");
        let src = dir.join("in.png");
        let missing = dir.join("missing.png");
        let out = dir.join("out.png");
        write_png(&src);
        let plan = Plan {
            operations: vec![
                Operation {
                    op: "convert".into(),
                    path: Some(src.display().to_string()),
                    out: Some(out.display().to_string()),
                    from: None,
                    to: None,
                    size: None,
                    watermark: None,
                    strip_metadata: None,
                    keep_icc: None,
                    region: None,
                    degrees: None,
                    flip: None,
                    annotate: None,
                },
                Operation {
                    op: "resize".into(),
                    path: Some(missing.display().to_string()),
                    out: Some(dir.join("never.png").display().to_string()),
                    from: None,
                    to: None,
                    size: Some(4),
                    watermark: None,
                    strip_metadata: None,
                    keep_icc: None,
                    region: None,
                    degrees: None,
                    flip: None,
                    annotate: None,
                },
            ],
        };
        let typed = preflight(&plan, false);
        assert_eq!(typed.len(), 2);
        assert!(matches!(
            typed[0],
            Ok(TypedOperation::Convert {
                format: image::ImageFormat::Png,
                ..
            })
        ));
        assert!(typed[1].is_err());
        let report = run_batch_plan(&plan, true, Profile::Default);
        assert_eq!(report.results[0].status, "ok");
        assert!(out.exists());
        assert_eq!(report.results[1].status, "error");
        assert!(!dir.join("never.png").exists());
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("tmp"))
                .count(),
            0,
            "failed operation leaves no truncated temp file"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn staging_names_follow_documented_prefix_uuid_and_extension() {
        let out = Path::new("/tmp/some/photo.JPG");
        let first = staging_path_for(out);
        let second = staging_path_for(out);
        assert_ne!(first, second, "staging names are unique");
        assert_eq!(first.parent(), out.parent());
        let name = first.file_name().unwrap().to_str().unwrap();
        assert!(is_staging_name(name), "{name}");
        assert!(name.starts_with(".peekaboo-tmp-"), "{name}");
        assert!(name.ends_with(".JPG"), "{name}");
        let uuid = name
            .strip_prefix(".peekaboo-tmp-")
            .unwrap()
            .strip_suffix(".JPG")
            .unwrap();
        let parts: Vec<&str> = uuid.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert_eq!(uuid.as_bytes()[14], b'4', "uuid v4 version nibble");
        assert!(
            matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "uuid v4 variant nibble"
        );
        let bare = staging_path_for(Path::new("/tmp/some/noext"));
        let bare_name = bare.file_name().unwrap().to_str().unwrap();
        assert!(is_staging_name(bare_name));
        assert!(!bare_name.ends_with('.'));
    }

    #[test]
    fn replace_retries_transient_errors_with_bounded_backoff() {
        let dir = temp_dir("retry");
        let dest = dir.join("out.png");
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let result = replace_with_retry(
            true,
            &dest,
            || {
                calls += 1;
                if calls < 5 {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "sharing violation",
                    ))
                } else {
                    Ok(())
                }
            },
            |delay| sleeps.push(delay.as_millis() as u64),
        );
        assert!(result.is_ok());
        assert_eq!(calls, 5);
        assert_eq!(sleeps, vec![50, 100, 200, 400]);
        assert_eq!(REPLACE_MAX_BACKOFF_MS, 800);

        // A permanently failing replacement stops after five attempts with an error.
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let err = replace_with_retry(
            true,
            &dest,
            || {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
            },
            |delay| sleeps.push(delay.as_millis() as u64),
        )
        .unwrap_err();
        assert_eq!(calls, 5);
        assert_eq!(sleeps, vec![50, 100, 200, 400]);
        assert!(err.contains("locked"));

        // Non-transient errors are not retried.
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let err = replace_with_retry(
            true,
            &dest,
            || {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::NotFound, "gone"))
            },
            |delay| sleeps.push(delay.as_millis() as u64),
        )
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
        assert!(err.contains("gone"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replace_refuses_existing_destination_without_force() {
        let dir = temp_dir("no-overwrite");
        let src = dir.join("a.png");
        let dst = dir.join("b.png");
        write_png(&src);
        write_png(&dst);
        let original = fs::read(&dst).unwrap();
        let mut calls = 0;
        let err = replace_with_retry(
            false,
            &dst,
            || {
                calls += 1;
                Ok(())
            },
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(
            calls, 0,
            "no rename attempted under the no-overwrite policy"
        );
        assert_eq!(fs::read(&dst).unwrap(), original);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_staging_sweep_removes_only_unlocked_old_files() {
        let dir = temp_dir("sweep");
        let old = dir.join(".peekaboo-tmp-00000000-0000-4000-8000-000000000001.png");
        let fresh = dir.join(".peekaboo-tmp-00000000-0000-4000-8000-000000000002.png");
        let locked = dir.join(".peekaboo-tmp-00000000-0000-4000-8000-000000000003.png");
        write_png(&old);
        write_png(&fresh);
        write_png(&locked);
        let stale_time = SystemTime::now() - Duration::from_secs(STAGING_MAX_AGE_SECS + 60);
        for path in [&old, &locked] {
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(stale_time).unwrap();
        }
        // Hold an exclusive lock on `locked` (simulates another process still writing).
        let guard = {
            let file = OpenOptions::new().write(true).open(&locked).unwrap();
            lock_staging_handle(&file);
            file
        };
        let swept = sweep_stale_staging(std::slice::from_ref(&dir), SystemTime::now());
        assert_eq!(swept, 1);
        assert!(!old.exists(), "stale unlocked staging file swept");
        assert!(fresh.exists(), "fresh staging file kept");
        assert!(locked.exists(), "staging file held by another writer kept");
        drop(guard);
        assert_eq!(
            sweep_stale_staging(std::slice::from_ref(&dir), SystemTime::now()),
            1
        );
        assert!(
            !locked.exists(),
            "stale file swept once its writer releases it"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_with_force_replaces_destination_and_no_force_refuses() {
        let dir = temp_dir("rename-force");
        let from = dir.join("from.png");
        let to = dir.join("to.png");
        write_png(&from);
        write_png(&to);
        let original_to = fs::read(&to).unwrap();
        let original_from = fs::read(&from).unwrap();
        let plan = Plan {
            operations: vec![Operation {
                op: "rename".into(),
                path: None,
                out: None,
                from: Some(from.display().to_string()),
                to: Some(to.display().to_string()),
                size: None,
                watermark: None,
                strip_metadata: None,
                keep_icc: None,
                region: None,
                degrees: None,
                flip: None,
                annotate: None,
            }],
        };
        let refused = run_batch_plan_with_options(
            &plan,
            true,
            Profile::Default,
            BatchOptions { force: false },
        );
        assert_eq!(refused.results[0].status, "error");
        assert_eq!(fs::read(&to).unwrap(), original_to);
        assert!(from.exists());
        let forced = run_batch_plan_with_options(
            &plan,
            true,
            Profile::Default,
            BatchOptions { force: true },
        );
        assert_eq!(forced.results[0].status, "ok", "{:?}", forced.results);
        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), original_from);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn journaled_batch_writes_receipt_and_resume_skips_completed_ops() {
        let dir = temp_dir("journal");
        let good = dir.join("good.png");
        let broken = dir.join("broken.png");
        let out_a = dir.join("a.jpg");
        let out_b = dir.join("b.jpg");
        let out_c = dir.join("c.png");
        write_png(&good);
        fs::write(&broken, b"not an image").unwrap();
        let op = |kind: &str, path: &Path, out: &Path, size: Option<u32>| Operation {
            op: kind.into(),
            path: Some(path.display().to_string()),
            out: Some(out.display().to_string()),
            from: None,
            to: None,
            size,
            watermark: None,
            strip_metadata: None,
            keep_icc: None,
            region: None,
            degrees: None,
            flip: None,
            annotate: None,
        };
        let plan = Plan {
            operations: vec![
                op("convert", &good, &out_a, None),
                op("convert", &broken, &out_b, None),
                op("resize", &good, &out_c, Some(4)),
            ],
        };
        let plan_path = dir.join("plan.json");
        fs::write(&plan_path, serde_json::to_string(&plan).unwrap()).unwrap();
        let journal = journal_path_for(&plan_path);
        let receipt_path = receipt_path_for(&journal);

        let first = run_batch_plan_journaled(
            &plan,
            Some(&plan_path),
            &journal,
            Profile::Default,
            BatchOptions::default(),
        )
        .unwrap();
        assert_eq!(
            first.results.iter().map(|r| r.status).collect::<Vec<_>>(),
            vec!["ok", "error", "ok"]
        );
        assert!(
            journal.exists(),
            "failed run keeps the journal for --resume"
        );
        let receipt: BatchReceipt =
            serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
        assert_eq!(receipt.schema_version, 1);
        assert!(!receipt.complete);
        assert_eq!(receipt.done.len(), 2);
        assert_eq!(receipt.failed.len(), 1);
        assert!(receipt.skipped.is_empty());
        let loaded = load_journal(&journal).unwrap();
        assert_eq!(loaded.header.plan.operations.len(), 3);
        assert_eq!(
            loaded.entries.iter().filter(|e| e.status == "ok").count(),
            2
        );

        // Fix the failing input and resume: completed ops are skipped, the rest runs.
        write_png(&broken);
        let resumed = resume_batch_plan(&journal, Profile::Default, false).unwrap();
        assert_eq!(resumed.resumed, Some(true));
        assert_eq!(
            resumed.results.iter().map(|r| r.status).collect::<Vec<_>>(),
            vec!["skipped", "ok", "skipped"]
        );
        assert!(out_a.exists() && out_b.exists() && out_c.exists());
        let receipt: BatchReceipt =
            serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
        assert!(receipt.complete);
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(
            receipt.done.iter().map(|e| e.index).collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(
            receipt.skipped.iter().map(|e| e.index).collect::<Vec<_>>(),
            vec![0, 2]
        );
        assert!(receipt.failed.is_empty());
        assert!(!journal.exists(), "journal removed on success");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_journal_ignores_a_torn_trailing_line() {
        let dir = temp_dir("journal-torn");
        let journal = dir.join("j.jsonl");
        let header = JournalHeader {
            schema_version: 1,
            kind: "batch-journal".into(),
            plan_path: None,
            plan: Plan {
                operations: Vec::new(),
            },
            force: false,
            created_at_secs: 1,
        };
        write_journal_header(&journal, &header).unwrap();
        append_journal_entry(
            &journal,
            &JournalEntry {
                index: 0,
                op: "convert".into(),
                status: "ok".into(),
                detail: None,
            },
        )
        .unwrap();
        let mut text = fs::read_to_string(&journal).unwrap();
        text.push_str("{\"index\":1,\"op\":\"conv");
        fs::write(&journal, text).unwrap();
        let loaded = load_journal(&journal).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copy_is_opt_in_no_overwrite_and_byte_identical() {
        let dir = temp_dir("copy-op");
        let src = dir.join("src.png");
        let out = dir.join("out").join("copied.png");
        fs::create_dir_all(out.parent().unwrap()).unwrap();
        let original = b"\x89PNG\r\n\x1a\n-not-a-real-image-but-bytes".to_vec();
        fs::write(&src, &original).unwrap();
        let plan = Plan {
            operations: vec![Operation {
                op: "copy".into(),
                path: Some(src.to_string_lossy().into_owned()),
                out: Some(out.to_string_lossy().into_owned()),
                from: None,
                to: None,
                size: None,
                watermark: None,
                strip_metadata: None,
                keep_icc: None,
                region: None,
                degrees: None,
                flip: None,
                annotate: None,
            }],
        };

        // Dry-run never writes.
        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert!(dry.dry_run);
        assert_eq!(dry.results[0].status, "planned");
        assert!(!out.exists());

        // With writes enabled the copy is byte-identical.
        let written = run_batch_plan(&plan, true, Profile::Default);
        assert!(!written.dry_run);
        assert_eq!(written.results[0].status, "ok", "{:?}", written.results);
        assert_eq!(fs::read(&out).unwrap(), original);
        assert_eq!(fs::read(&src).unwrap(), original);

        // No overwrite unless forced.
        let again = run_batch_plan(&plan, true, Profile::Default);
        assert_eq!(again.results[0].status, "error");
        assert!(
            again.results[0]
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("destination already exists")
        );
        let changed = b"new-bytes".to_vec();
        fs::write(&src, &changed).unwrap();
        let forced = run_batch_plan_with_options(
            &plan,
            true,
            Profile::Default,
            BatchOptions { force: true },
        );
        assert_eq!(forced.results[0].status, "ok");
        assert_eq!(fs::read(&out).unwrap(), changed);

        // Copying onto the input itself is always refused.
        let self_copy = Plan {
            operations: vec![Operation {
                op: "copy".into(),
                path: Some(src.to_string_lossy().into_owned()),
                out: Some(src.to_string_lossy().into_owned()),
                from: None,
                to: None,
                size: None,
                watermark: None,
                strip_metadata: None,
                keep_icc: None,
                region: None,
                degrees: None,
                flip: None,
                annotate: None,
            }],
        };
        let refused = run_batch_plan(&self_copy, true, Profile::Default);
        assert_eq!(refused.results[0].status, "error");
        assert_eq!(fs::read(&src).unwrap(), changed);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watermark_text_and_image_dry_run_success_and_validation_failures() {
        let dir = temp_dir("watermark");
        let src = dir.join("in.png");
        image::RgbImage::from_pixel(64, 48, image::Rgb([20, 40, 60]))
            .save(&src)
            .unwrap();
        let overlay_path = dir.join("overlay.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
            .save(&overlay_path)
            .unwrap();

        // Text watermark: dry-run validates without writing, apply blends green text.
        let text_out = dir.join("text.png");
        let plan_text = serde_json::json!({ "operations": [{
            "op": "watermark",
            "path": src,
            "out": text_out,
            "watermark": {
                "text": "Hi",
                "anchor": "bottom-right",
                "opacity": 1.0,
                "color": "#00ff00",
                "scale": 2
            }
        }] });
        let plan = parse_plan(&plan_text.to_string()).unwrap();
        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert!(dry.dry_run);
        assert!(!dry.had_errors(), "{:?}", dry.results);
        assert_eq!(dry.results[0].status, "planned");
        let detail = dry.results[0].detail.as_deref().unwrap();
        assert!(detail.contains("watermark text 'Hi'"), "{detail}");
        assert!(!text_out.exists(), "dry run must not write files");

        let applied = run_batch_plan(&plan, true, Profile::Default);
        assert!(!applied.had_errors(), "{:?}", applied.results);
        assert_eq!(applied.results[0].status, "ok");
        let out_img = image::open(&text_out).unwrap().to_rgb8();
        assert_eq!((out_img.width(), out_img.height()), (64, 48));
        assert!(
            out_img
                .pixels()
                .any(|p| p[0] < 120 && p[1] > 100 && p[2] < 120),
            "green watermark text must be blended into the image"
        );
        assert_eq!(
            out_img.get_pixel(0, 0),
            &image::Rgb([20, 40, 60]),
            "pixels outside the anchored watermark stay untouched"
        );

        // JPEG output also works through the same staging path.
        let jpeg_out = dir.join("text.jpg");
        let jpeg_plan = parse_plan(
            &serde_json::json!({ "operations": [{
                "op": "watermark",
                "path": src,
                "out": jpeg_out,
                "watermark": { "text": "Hi", "opacity": 0.8 }
            }] })
            .to_string(),
        )
        .unwrap();
        let jpeg_applied = run_batch_plan(&jpeg_plan, true, Profile::Default);
        assert_eq!(
            jpeg_applied.results[0].status, "ok",
            "{:?}",
            jpeg_applied.results
        );
        assert_eq!(image::open(&jpeg_out).unwrap().width(), 64);

        // Overlay image with explicit position and resized longest edge.
        let image_out = dir.join("overlay_out.png");
        let plan_image = parse_plan(
            &serde_json::json!({ "operations": [{
                "op": "watermark",
                "path": src,
                "out": image_out,
                "watermark": {
                    "image": overlay_path,
                    "position": { "x": 10, "y": 12 },
                    "opacity": 1.0,
                    "size": 16
                }
            }] })
            .to_string(),
        )
        .unwrap();
        let image_applied = run_batch_plan(&plan_image, true, Profile::Default);
        assert_eq!(
            image_applied.results[0].status, "ok",
            "{:?}",
            image_applied.results
        );
        let composed = image::open(&image_out).unwrap().to_rgb8();
        assert_eq!(composed.get_pixel(10, 12), &image::Rgb([255, 0, 0]));
        assert_eq!(composed.get_pixel(25, 27), &image::Rgb([255, 0, 0]));
        assert_eq!(composed.get_pixel(9, 12), &image::Rgb([20, 40, 60]));
        assert_eq!(composed.get_pixel(26, 12), &image::Rgb([20, 40, 60]));

        // Validation failures are reported per operation without writing anything.
        let bad_cases = [
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad1.png"),
                    "watermark": { "text": "x", "image": overlay_path }
                }),
                "not both",
            ),
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad2.png"),
                    "watermark": {}
                }),
                "requires 'text' or 'image'",
            ),
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad3.png"),
                    "watermark": { "text": "x", "opacity": 1.5 }
                }),
                "opacity",
            ),
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad4.png"),
                    "watermark": { "text": "x", "anchor": "diagonal" }
                }),
                "anchor",
            ),
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad5.png"),
                    "watermark": { "text": "x", "color": "red" }
                }),
                "colour",
            ),
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad6.gif"),
                    "watermark": { "text": "x" }
                }),
                "unsupported output format",
            ),
            (
                serde_json::json!({
                    "op": "watermark", "path": src, "out": dir.join("bad7.png"),
                    "watermark": { "image": dir.join("missing.png") }
                }),
                "overlay image not found",
            ),
        ];
        for (op, needle) in bad_cases {
            let plan = parse_plan(&serde_json::json!({ "operations": [op] }).to_string()).unwrap();
            let report = run_batch_plan(&plan, false, Profile::Default);
            assert_eq!(report.results[0].status, "error", "{needle}");
            let detail = report.results[0].detail.as_deref().unwrap_or("");
            assert!(detail.contains(needle), "{needle}: {detail}");
        }

        // Existing destinations follow the same no-overwrite policy as other ops.
        let existing = dir.join("existing.png");
        fs::write(&existing, b"keep").unwrap();
        let overwrite_plan = parse_plan(
            &serde_json::json!({ "operations": [{
                "op": "watermark",
                "path": src,
                "out": existing,
                "watermark": { "text": "x" }
            }] })
            .to_string(),
        )
        .unwrap();
        let refused = run_batch_plan(&overwrite_plan, true, Profile::Default);
        assert_eq!(refused.results[0].status, "error");
        assert!(
            refused.results[0]
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("destination already exists")
        );
        assert_eq!(fs::read(&existing).unwrap(), b"keep");

        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-batch-geo-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 4x4 PNG with one distinct colour per quadrant:
    /// red (top-left) / green (top-right) / blue (bottom-left) / yellow (bottom-right).
    fn write_quadrants(path: &Path) {
        let mut img = image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]));
        for y in 0..4 {
            for x in 0..4 {
                let px = match (x >= 2, y >= 2) {
                    (false, false) => [255, 0, 0],
                    (true, false) => [0, 255, 0],
                    (false, true) => [0, 0, 255],
                    (true, true) => [255, 255, 0],
                };
                img.put_pixel(x, y, image::Rgb(px));
            }
        }
        img.save(path).unwrap();
    }

    fn run_plan_str(text: &str, allow_writes: bool, dir: &Path) -> BatchReport {
        let plan_path = dir.join("plan.json");
        std::fs::write(&plan_path, text).unwrap();
        let plan = parse_plan(&std::fs::read_to_string(&plan_path).unwrap()).unwrap();
        run_batch_plan(&plan, allow_writes, Profile::Default)
    }

    #[test]
    fn crop_keeps_the_requested_quadrant_after_exif_normalisation() {
        let dir = temp_dir("crop");
        let src = dir.join("src.png");
        write_quadrants(&src);
        let out = dir.join("crop.png");
        let report = run_plan_str(
            &serde_json::json!({
                "operations": [{
                    "op": "crop",
                    "path": src.display().to_string(),
                    "out": out.display().to_string(),
                    "region": "2,2,2,2"
                }]
            })
            .to_string(),
            true,
            &dir,
        );
        assert!(!report.had_errors(), "{:?}", report.results);
        let img = image::open(&out).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 0]);
        assert_eq!(img.get_pixel(1, 1).0, [255, 255, 0]);

        // Out-of-bounds rects fail in preflight and never write.
        let oob = run_plan_str(
            &serde_json::json!({
                "operations": [{
                    "op": "crop",
                    "path": src.display().to_string(),
                    "out": dir.join("oob.png").display().to_string(),
                    "region": "2,2,4,4"
                }]
            })
            .to_string(),
            true,
            &dir,
        );
        assert_eq!(oob.results[0].status, "error");
        assert!(
            oob.results[0]
                .detail
                .as_ref()
                .unwrap()
                .contains("outside the 4x4")
        );
        assert!(!dir.join("oob.png").exists());

        // Dry-run plans without writing.
        let dry = run_plan_str(
            &serde_json::json!({
                "operations": [{
                    "op": "crop",
                    "path": src.display().to_string(),
                    "out": dir.join("dry.png").display().to_string(),
                    "region": "0,0,2,2"
                }]
            })
            .to_string(),
            false,
            &dir,
        );
        assert!(dry.dry_run && dry.results[0].status == "planned");
        assert!(!dir.join("dry.png").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rotate_accepts_quarter_turns_only_and_swaps_dimensions() {
        let dir = temp_dir("rotate");
        let src = dir.join("src.png");
        write_quadrants(&src);
        let out = dir.join("rot90.png");
        let report = run_plan_str(
            &serde_json::json!({
                "operations": [{
                    "op": "rotate",
                    "path": src.display().to_string(),
                    "out": out.display().to_string(),
                    "degrees": 90
                }]
            })
            .to_string(),
            true,
            &dir,
        );
        assert!(!report.had_errors(), "{:?}", report.results);
        let img = image::open(&out).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (4, 4)); // square fixture: dimensions swap is invisible
        // rotate90 maps (x, y) -> (h-1-y, x): top-left red lands at top-right.
        assert_eq!(img.get_pixel(3, 0).0, [255, 0, 0]);
        assert_eq!(img.get_pixel(0, 0).0, [0, 0, 255]);

        for bad in [45, 0, 360, 89] {
            let report = run_plan_str(
                &serde_json::json!({
                    "operations": [{
                        "op": "rotate",
                        "path": src.display().to_string(),
                        "out": dir.join(format!("bad{bad}.png")).display().to_string(),
                        "degrees": bad
                    }]
                })
                .to_string(),
                true,
                &dir,
            );
            assert_eq!(report.results[0].status, "error", "{bad}");
            assert!(
                report.results[0]
                    .detail
                    .as_ref()
                    .unwrap()
                    .contains("90, 180 or 270"),
                "{bad}"
            );
            assert!(!dir.join(format!("bad{bad}.png")).exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flip_mirrors_on_the_requested_axis() {
        let dir = temp_dir("flip");
        let src = dir.join("src.png");
        write_quadrants(&src);
        let out_h = dir.join("fliph.png");
        let out_v = dir.join("flipv.png");
        let report = run_plan_str(
            &serde_json::json!({
                "operations": [
                    {"op": "flip", "path": src.display().to_string(), "out": out_h.display().to_string(), "flip": "h"},
                    {"op": "flip", "path": src.display().to_string(), "out": out_v.display().to_string(), "flip": "v"}
                ]
            })
            .to_string(),
            true,
            &dir,
        );
        assert!(!report.had_errors(), "{:?}", report.results);
        let h = image::open(&out_h).unwrap().to_rgb8();
        // Horizontal mirror swaps left/right: red (top-left) lands top-right.
        assert_eq!(h.get_pixel(3, 0).0, [255, 0, 0]);
        assert_eq!(h.get_pixel(0, 0).0, [0, 255, 0]);
        let v = image::open(&out_v).unwrap().to_rgb8();
        // Vertical mirror swaps top/bottom: red lands bottom-left.
        assert_eq!(v.get_pixel(0, 3).0, [255, 0, 0]);
        assert_eq!(v.get_pixel(0, 0).0, [0, 0, 255]);

        let bad = run_plan_str(
            &serde_json::json!({
                "operations": [{
                    "op": "flip",
                    "path": src.display().to_string(),
                    "out": dir.join("bogus.png").display().to_string(),
                    "flip": "diagonal"
                }]
            })
            .to_string(),
            true,
            &dir,
        );
        assert_eq!(bad.results[0].status, "error");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn chained_geometry_ops_feed_later_operations_like_other_writes() {
        let dir = temp_dir("chain");
        let src = dir.join("src.png");
        write_quadrants(&src);
        let cropped = dir.join("c.png");
        let rotated = dir.join("r.png");
        let plan_text = serde_json::json!({
            "operations": [
                {"op": "crop", "path": src.display().to_string(), "out": cropped.display().to_string(), "region": "0,0,2,2"},
                {"op": "rotate", "path": cropped.display().to_string(), "out": rotated.display().to_string(), "degrees": 180},
                {"op": "convert", "path": rotated.display().to_string(), "out": dir.join("final.jpg").display().to_string()}
            ]
        })
        .to_string();
        let plan = parse_plan(&plan_text).unwrap();
        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert!(!dry.had_errors(), "{:?}", dry.results);
        assert!(dry.results.iter().all(|r| r.status == "planned"));
        let applied = run_batch_plan(&plan, true, Profile::Default);
        assert!(!applied.had_errors(), "{:?}", applied.results);
        assert!(dir.join("final.jpg").exists());
        assert_eq!(
            image::GenericImageView::dimensions(&image::open(&rotated).unwrap()),
            (2, 2)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod annotate_tests {
    use super::*;
    use serde_json::Value;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-batch-annot-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path) {
        // Left 4 columns red, everything else blue: the mosaic fixture crosses
        // this boundary so block averaging produces mixed pixels.
        let mut img = image::RgbImage::from_pixel(32, 24, image::Rgb([10, 20, 30]));
        for y in 0..24 {
            for x in 0..4 {
                img.put_pixel(x, y, image::Rgb([200, 0, 0]));
            }
        }
        img.save(path).unwrap();
    }

    fn run(dir: &Path, primitives: Value, out: &str, allow: bool) -> BatchReport {
        let src = dir.join("src.png");
        let text = serde_json::json!({
            "operations": [{
                "op": "annotate",
                "path": src.display().to_string(),
                "out": dir.join(out).display().to_string(),
                "annotate": { "primitives": primitives }
            }]
        })
        .to_string();
        let plan = parse_plan(&text).unwrap();
        run_batch_plan(&plan, allow, Profile::Default)
    }

    fn image_pixel(path: &Path, x: u32, y: u32) -> [u8; 3] {
        image::GenericImageView::get_pixel(&image::open(path).unwrap().to_rgb8(), x, y).0
    }

    #[test]
    fn annotate_draws_rect_arrow_text_and_mosaic() {
        let dir = temp_dir("draw");
        let src = dir.join("src.png");
        write_png(&src);
        let primitives = serde_json::json!([
            {"kind": "rect", "x": 2, "y": 12, "w": 10, "h": 6, "color": "#ff0000", "width": 2},
            {"kind": "rect", "x": 14, "y": 10, "w": 4, "h": 4, "color": "#00ff00", "fill": true},
            {"kind": "arrow", "from": {"x": 1, "y": 20}, "to": {"x": 20, "y": 20}, "color": "#ffffff", "width": 2},
            {"kind": "text", "x": 1, "y": 1, "text": "PEEKABOO", "color": "#ffff00", "width": 1},
            {"kind": "mosaic", "x": 2, "y": 0, "w": 6, "h": 6, "block": 3}
        ]);
        let out = dir.join("out.png");
        let report = run(&dir, primitives, "out.png", true);
        assert!(!report.had_errors(), "{:?}", report.results);
        assert!(out.exists());
        let img = image::open(&out).unwrap().to_rgb8();
        assert_eq!(image::GenericImageView::dimensions(&img), (32, 24));

        // rect stroke: border pixels are red, interior keeps the source colour.
        assert_eq!(image_pixel(&out, 2, 12), [255, 0, 0]);
        assert_eq!(image_pixel(&out, 7, 15), [10, 20, 30]);
        // fill rect: interior is green.
        assert_eq!(image_pixel(&out, 16, 12), [0, 255, 0]);
        // arrow shaft crosses y=20.
        assert_eq!(image_pixel(&out, 10, 20), [255, 255, 255]);
        // text pixels appear (bitmap font renders 'P' at the origin).
        let yellowish =
            (0..40).any(|px| image_pixel(&out, px, 1)[0] > 200 && image_pixel(&out, px, 1)[2] == 0);
        assert!(yellowish, "text pixels must be drawn");
        // mosaic block-averages across the red/blue boundary: at least one pixel
        // inside the mosaic rect is neither pure red nor pure blue.
        let pure: Vec<[u8; 3]> = vec![[200, 0, 0], [10, 20, 30]];
        let mixed = (0..36)
            .map(|i| image_pixel(&out, 2 + i % 6, i / 6))
            .any(|px| !pure.contains(&px));
        assert!(mixed, "mosaic must mix pixels across the colour boundary");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn annotate_dry_run_plans_without_writing_and_out_of_bounds_fails() {
        let dir = temp_dir("gate");
        let src = dir.join("src.png");
        write_png(&src);
        let primitives = serde_json::json!([
            {"kind": "rect", "x": 0, "y": 0, "w": 4, "h": 4, "color": "#ff0000"}
        ]);
        let dry = run(&dir, primitives.clone(), "dry.png", false);
        assert!(dry.dry_run);
        assert_eq!(dry.results[0].status, "planned");
        assert!(!dir.join("dry.png").exists());

        let oob = run(
            &dir,
            serde_json::json!([
                {"kind": "rect", "x": 30, "y": 20, "w": 8, "h": 8, "color": "#ff0000"}
            ]),
            "oob.png",
            true,
        );
        assert_eq!(oob.results[0].status, "error");
        assert!(
            oob.results[0]
                .detail
                .as_ref()
                .unwrap()
                .contains("outside the 32x24")
        );
        assert!(!dir.join("oob.png").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn annotate_validates_primitives_and_limits() {
        let dir = temp_dir("validate");
        let src = dir.join("src.png");
        write_png(&src);
        let bad_primitives: Vec<(Value, &str)> = vec![
            (serde_json::json!([]), "at least one primitive"),
            (
                serde_json::json!([{"kind": "circle", "x": 0, "y": 0, "w": 2, "h": 2}]),
                "unknown kind",
            ),
            (
                serde_json::json!([{"kind": "rect", "x": 0, "y": 0, "w": 0, "h": 2, "color": "#ff0000"}]),
                ">= 1",
            ),
            (
                serde_json::json!([{"kind": "rect", "x": 0, "y": 0, "w": 4, "h": 4, "color": "#zzz"}]),
                "annotate colour",
            ),
            (
                serde_json::json!([{"kind": "arrow", "from": {"x": 0, "y": 0}, "color": "#ff0000"}]),
                "missing 'to'",
            ),
            (
                serde_json::json!([{"kind": "text", "x": 0, "y": 0, "text": "", "color": "#ff0000"}]),
                "missing 'text'",
            ),
            (
                serde_json::json!([{"kind": "mosaic", "x": 0, "y": 0, "w": 4, "h": 4, "block": 1}]),
                "2..=128",
            ),
            (
                serde_json::json!([{"kind": "rect", "x": 0, "y": 0, "w": 4, "h": 4, "color": "#ff0000", "width": 40}]),
                "1..=32",
            ),
        ];
        for (primitives, needle) in bad_primitives {
            let report = run(&dir, primitives, "bad.png", true);
            assert_eq!(report.results[0].status, "error", "{needle}");
            assert!(
                report.results[0].detail.as_ref().unwrap().contains(needle),
                "{needle}: {:?}",
                report.results[0].detail
            );
            assert!(!dir.join("bad.png").exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
