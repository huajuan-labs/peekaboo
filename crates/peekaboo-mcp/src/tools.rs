//! MCP tool catalogue: thin adapter over `peekaboo_core`.
//!
//! No protocol code lives in `core`; this module only translates JSON arguments into core calls
//! and wraps core results in MCP `ToolResult`. Read-only tools are always available; tools that
//! write to disk require the host's explicit `--allow-writes` opt-in.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::ocr::{Sidecars, run_ocr};
use crate::protocol::ToolResult;

/// Bounds for MCP image content blocks (max edge in pixels, max PNG bytes before base64).
#[derive(Debug, Clone, Copy)]
pub struct ImageContentLimits {
    pub max_edge: u32,
    pub max_bytes: u64,
}

impl Default for ImageContentLimits {
    fn default() -> Self {
        Self {
            max_edge: 512,
            max_bytes: 1024 * 1024,
        }
    }
}

/// Host-granted write permission, image-content bounds and opt-in URL download policy.
/// Disabled by default; no hidden background activity.
pub struct Permissions {
    allow_writes: AtomicBool,
    image_limits: ImageContentLimits,
    download_policy: peekaboo_url::DownloadPolicy,
    allowed_write_tools: Option<Vec<String>>,
    scopes: Vec<PathBuf>,
}

impl Permissions {
    pub fn new(allow_writes: bool) -> Self {
        Self::with_limits(allow_writes, ImageContentLimits::default())
    }

    pub fn with_limits(allow_writes: bool, image_limits: ImageContentLimits) -> Self {
        Self {
            allow_writes: AtomicBool::new(allow_writes),
            image_limits,
            download_policy: peekaboo_url::DownloadPolicy::default(),
            allowed_write_tools: None,
            scopes: Vec::new(),
        }
    }

    pub fn with_download_policy(mut self, download_policy: peekaboo_url::DownloadPolicy) -> Self {
        self.download_policy = download_policy;
        self
    }

    /// Whether the host enabled `--allow-download` for pack downloads.
    pub fn download_allowed(&self) -> bool {
        self.download_policy.allow_download()
    }

    /// Restricts enabled write tools to `names` (AGENT-03); read-only tools are unaffected.
    pub fn with_write_tools(mut self, names: Vec<String>) -> Self {
        self.allowed_write_tools = Some(names);
        self
    }

    /// Restricts write targets to canonicalised directories; empty scopes means unrestricted.
    pub fn with_scopes(mut self, scopes: Vec<PathBuf>) -> Self {
        self.scopes = scopes
            .into_iter()
            .filter_map(|dir| std::fs::canonicalize(dir).ok())
            .collect();
        self
    }

    pub fn allow_writes(&self) -> bool {
        self.allow_writes.load(Ordering::Relaxed)
    }

    pub fn can_write_tool(&self, name: &str) -> bool {
        if !self.allow_writes() {
            return false;
        }
        match &self.allowed_write_tools {
            Some(allowed) => allowed.iter().any(|item| item == name),
            None => true,
        }
    }

    pub fn scopes(&self) -> &[PathBuf] {
        &self.scopes
    }

    pub fn image_limits(&self) -> ImageContentLimits {
        self.image_limits
    }

    pub fn download_policy(&self) -> peekaboo_url::DownloadPolicy {
        self.download_policy
    }
}

/// Immutable tool descriptor returned by `tools/list`.
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub writes: bool,
    /// MCP `destructiveHint` annotation; true for tools that can overwrite/move files.
    pub destructive: bool,
}

/// JSON schema for the shared `region` (ROI) parameter on read/thumbnail tools.
fn region_schema() -> Value {
    json!({
        "type": "object",
        "description": "Region of interest in display-oriented source pixels after EXIF orientation normalisation (x, y, w, h integers, w,h >= 1). Out-of-bounds or non-positive regions return a structured invalid_argument error and are never clamped. Omit for the whole image.",
        "properties": {
            "x": { "type": "integer", "minimum": 0 },
            "y": { "type": "integer", "minimum": 0 },
            "w": { "type": "integer", "minimum": 1 },
            "h": { "type": "integer", "minimum": 1 }
        },
        "required": ["x", "y", "w", "h"],
        "additionalProperties": false
    })
}

pub fn catalogue() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "view_image",
            description: "Read-only visual perception: return a bounded base64 PNG image block (plus metadata JSON) from the existing thumbnail pipeline, with optional region crop. Never writes to disk.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "size": { "type": "integer", "minimum": 1, "description": "Longest edge in pixels (default 512, clamped to the server --image-max-edge limit)" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "image_info",
            description: "Read only the image header as Image Info Schema v1 (dimensions, orientation, color, EXIF subset, fingerprint) without decoding pixels.",
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Image file path" } },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "list_images",
            description: "Enumerate a directory and read each image's header without decoding pixels; unreadable entries are skipped.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Directory to enumerate" },
                    "sort": {
                        "type": "string",
                        "enum": ["natural", "name-bytes", "mtime", "captured", "size", "pixels"],
                        "description": "Deterministic sort order (default: peekaboo-natural-v1)"
                    }
                },
                "required": ["dir"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "formats",
            description: "Report built-in and optional image formats with decoder route and availability on this platform (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "budget",
            description: "Return the enforced memory budget caps for a profile (lean, default or roomy).",
            input_schema: json!({
                "type": "object",
                "properties": { "profile": { "type": "string", "enum": ["lean", "default", "roomy"] } },
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "compare_images",
            description: "Compare two images: metadata differences and a pixel diff when dimensions match; optional region restricts the pixel diff (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "a": { "type": "string", "description": "First image path" },
                    "b": { "type": "string", "description": "Second image path" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["a", "b"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "pick_color",
            description: "Sample one pixel as RGBA and #rrggbb through the tile cache pipeline; optional region requires the point to lie inside the ROI, optional color_space raw|srgb normalises matrix+TRC ICC profiles and optional rendering_intent selects relative-colorimetric (default) or perceptual gamut mapping (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "x": { "type": "integer", "minimum": 0, "description": "Pixel column" },
                    "y": { "type": "integer", "minimum": 0, "description": "Pixel row" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] },
                    "color_space": { "type": "string", "enum": ["raw", "srgb"] },
                    "rendering_intent": { "type": "string", "enum": ["relative-colorimetric", "perceptual"] }
                },
                "required": ["path", "x", "y"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "inspect",
            description: "Sample a source-pixel grid around one coordinate (the GUI magnifier's equivalent) and optionally isolate one channel (rgb/r/g/b/a/luma); bounded region read, no full-frame allocation (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "x": { "type": "integer", "minimum": 0, "description": "Centre pixel column" },
                    "y": { "type": "integer", "minimum": 0, "description": "Centre pixel row" },
                    "size": { "type": "integer", "minimum": 1, "maximum": 33, "description": "Grid side in source pixels (odd, default 15)" },
                    "channel": { "type": "string", "enum": ["rgb", "r", "g", "b", "a", "luma"], "description": "Channel to isolate (default rgb)" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["path", "x", "y"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "exif",
            description: "Read EXIF tags from a JPEG APP1 header without decoding pixels; empty entries for non-JPEG or missing EXIF (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Image file path" } },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "histogram",
            description: "Exact 256-bin RGB + luma histogram by default (stride 1, approximate=false); optional region/buckets/stride/profile/color_space/rendering_intent for ROI reads, subsampling and sRGB normalisation (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "buckets": { "type": "integer", "minimum": 1, "maximum": 256, "description": "Aggregate 256 bins into N equal-width buckets" },
                    "stride": { "type": "integer", "minimum": 1, "description": "Subsample every N-th pixel per axis (default 1 = exact)" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] },
                    "color_space": { "type": "string", "enum": ["raw", "srgb"] },
                    "rendering_intent": { "type": "string", "enum": ["relative-colorimetric", "perceptual"] }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "ocr",
            description: "Run the optional peekaboo-ocr sidecar on an image and return its JSON result. Fails clearly when the sidecar is not installed.",
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Image file path" } },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "thumbnail",
            description: "Write a downscaled PNG thumbnail (JPEG uses reduced IDCT scale); optional region crops the source ROI first. Strips EXIF/GPS metadata by default (strip_metadata=false keeps EXIF; keep_icc=true preserves the ICC profile). With image_content=true also returns a base64 PNG block for visual verification. Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "size": { "type": "integer", "minimum": 1, "description": "Longest edge in pixels (default 128)" },
                    "out": { "type": "string", "description": "Output path (default <stem>_thumb.png)" },
                    "strip_metadata": { "type": "boolean", "description": "Drop EXIF/GPS metadata (default true; set false to keep EXIF)" },
                    "keep_icc": { "type": "boolean", "description": "Preserve the source ICC colour profile (default false)" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] },
                    "image_content": { "type": "boolean", "description": "Also return a base64 PNG image content block (bounded by --image-max-edge/--image-max-bytes)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: true,
        },
        ToolSpec {
            name: "convert",
            description: "Convert an image to png or jpeg (format inferred from out's extension). Strips EXIF/GPS/XMP/IPTC metadata by default (strip_metadata=false keeps EXIF; keep_icc=true preserves the ICC colour profile). With return_image=true also returns a base64 PNG block of the result for visual verification. Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source image path" },
                    "out": { "type": "string", "description": "Output path ending in .png or .jpg" },
                    "strip_metadata": { "type": "boolean", "description": "Drop EXIF/GPS metadata (default true; set false to keep EXIF)" },
                    "keep_icc": { "type": "boolean", "description": "Preserve the source ICC colour profile (default false; fails if source has no ICC profile)" },
                    "return_image": { "type": "boolean", "description": "Also return a bounded base64 PNG image block of the converted result" }
                },
                "required": ["path", "out"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: true,
        },
        ToolSpec {
            name: "rename",
            description: "Rename an image file, refusing to overwrite an existing destination. Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Current path" },
                    "to": { "type": "string", "description": "New path (must not exist)" }
                },
                "required": ["from", "to"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: true,
        },
        ToolSpec {
            name: "batch",
            description: "Run a batch plan of convert/rename/resize/copy/watermark/crop/rotate/flip/annotate operations with the same validation as CLI `peekaboo batch`. crop reuses region semantics after EXIF orientation; rotate accepts 90/180/270 degrees; annotate draws rect/arrow/text/mosaic primitives in display-oriented source pixels. Requires --allow-writes; executes immediately when enabled (no dry-run without --allow-writes).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "plan": {
                        "description": "Either a path string to a JSON batch plan file, or an inline object {\"operations\": [...]} with op in convert/rename/resize/copy/watermark/crop/rotate/flip/annotate"
                    },
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] },
                    "return_image": { "type": "boolean", "description": "Also return a bounded base64 PNG image block of the first successful output for visual verification" }
                },
                "required": ["plan"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: true,
        },
        ToolSpec {
            name: "browse_groups",
            description: "Group indexed images (IDX-04) by the directory each image lives in (default) or by capture-date / format / resolution / camera / tags, with per-group counts, bytes and overlay facets (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "by": {
                        "type": "string",
                        "enum": ["directory", "capture-date", "format", "resolution", "camera", "tags"],
                        "description": "Grouping axis (default: directory)"
                    },
                    "index": { "type": "string", "description": "Index file path (default: platform cache index.jsonl)" }
                },
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "collections",
            description: "List virtual collections stored in the index, or show one collection's member paths. Collections reference paths only and never copy, move or rename files (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Collection name; omit to list all collections" },
                    "index": { "type": "string", "description": "Index file path (default: platform cache index.jsonl)" }
                },
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "find_similar",
            description: "Rank indexed images by perceptual-hash (dHash) distance from a reference image, closest first (read-only). Uses hashes already stored in the index; run CLI `peekaboo index hashes` first to fill them in.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Reference image path (must be indexed with a stored hash)" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Maximum results (default 20)" },
                    "collection": { "type": "string", "description": "Restrict results to members of this virtual collection" },
                    "under": { "type": "string", "description": "Restrict results to paths under this directory" },
                    "index": { "type": "string", "description": "Index file path (default: platform cache index.jsonl)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "find_duplicates",
            description: "Group indexed images whose perceptual hashes (dHash) are within a Hamming distance into duplicate clusters, largest first (read-only). Uses hashes already stored in the index; run CLI `peekaboo index hashes` first to fill them in.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "max_distance": { "type": "integer", "minimum": 0, "maximum": 32, "description": "Hamming distance threshold in bits (default 4)" },
                    "collection": { "type": "string", "description": "Restrict results to members of this virtual collection" },
                    "under": { "type": "string", "description": "Restrict results to paths under this directory" },
                    "index": { "type": "string", "description": "Index file path (default: platform cache index.jsonl)" }
                },
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "sidecar_status",
            description: "Report local availability, quarantine state and install hints for the optional sidecar backends (agent planner, retouch, upscale, bgremove). Read-only; never downloads or spawns anything.",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "collection_edit",
            description: "Create, add to, remove from or delete a virtual collection stored in the index (references indexed paths only, never touches image files). Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "add", "remove", "delete"] },
                    "name": { "type": "string", "description": "Collection name" },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Indexed image paths (required for create/add/remove)"
                    },
                    "index": { "type": "string", "description": "Index file path (default: platform cache index.jsonl)" }
                },
                "required": ["action", "name"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: false,
        },
        ToolSpec {
            name: "collection_export",
            description: "Copy every member of a virtual collection into a destination folder through the batch write path (byte-identical copy, never overwrites unless force=true, never modifies sources). Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Collection name" },
                    "to": { "type": "string", "description": "Destination folder" },
                    "force": { "type": "boolean", "description": "Allow overwriting existing destination files (default false)" },
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] },
                    "index": { "type": "string", "description": "Index file path (default: platform cache index.jsonl)" }
                },
                "required": ["name", "to"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: true,
        },
        ToolSpec {
            name: "measure_ruler",
            description: "Report pixel distance and angle between two display-oriented source pixels on one image (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "from": { "type": "object", "properties": { "x": { "type": "integer", "minimum": 0 }, "y": { "type": "integer", "minimum": 0 } }, "required": ["x", "y"], "additionalProperties": false },
                    "to": { "type": "object", "properties": { "x": { "type": "integer", "minimum": 0 }, "y": { "type": "integer", "minimum": 0 } }, "required": ["x", "y"], "additionalProperties": false },
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["path", "from", "to"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "measure_palette",
            description: "Extract the top-N quantised colours with counts for an optional region, from bounded streaming bands under the active quota (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "region": region_schema(),
                    "top": { "type": "integer", "minimum": 1, "maximum": 64, "description": "Number of colours (default 8)" },
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "measure_stats",
            description: "Report mean/median luma, min/max luma and clipping percentage for an optional region as JSON (read-only).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "measure_diff",
            description: "Report differing-pixel count, bounding box and channel deltas between two same-size images without a full-frame allocation (read-only; PNG export is CLI-only with --allow-writes).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "a": { "type": "string", "description": "First image path" },
                    "b": { "type": "string", "description": "Second image path" },
                    "region": region_schema(),
                    "profile": { "type": "string", "enum": ["lean", "default", "roomy"] }
                },
                "required": ["a", "b"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "plan_edits",
            description: "Run the optional local agent edit-plan backend (docs/AGENT-EDIT.md line-JSON protocol) and return a validated plan of crop/adjust/mosaic/redact/retouch ops with schema_version 1 and GUI parity limits (1-16 ops, bounded rects, 120 s timeout). Never writes files; fails clearly when the backend is not installed.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source image path" },
                    "instruction": { "type": "string", "maxLength": 500, "description": "Natural-language edit instruction" },
                    "selection": {
                        "oneOf": [
                            region_schema(),
                            { "type": "string", "description": "Region as 'X,Y,W,H'" }
                        ],
                        "description": "Optional drag-selection in display-oriented source pixels forwarded to the backend"
                    }
                },
                "required": ["path", "instruction"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "retouch_image",
            description: "Run the optional local AI retouch backend (docs/RETOUCH.md line-JSON protocol) for erase / inpaint / text_edit. Writes a new PNG only (never overwrites the source or an existing file), gated by --allow-writes, quarantined like ocr; optional return_image returns a bounded base64 PNG block for visual verification.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source image path" },
                    "mode": { "type": "string", "enum": ["erase", "inpaint", "text_edit"], "description": "Retouch operation" },
                    "prompt": { "type": "string", "maxLength": 200, "description": "Text instruction for the backend" },
                    "rect": {
                        "oneOf": [
                            region_schema(),
                            { "type": "string", "description": "Region as 'X,Y,W,H'" }
                        ],
                        "description": "Optional selection in display-oriented source pixels"
                    },
                    "mask": { "type": "string", "description": "Optional mask PNG path in source coordinates" },
                    "out": { "type": "string", "description": "Output PNG path (default <stem>-retouch.png; must not exist)" },
                    "return_image": { "type": "boolean", "description": "Also return a bounded base64 PNG image block of the result" }
                },
                "required": ["path", "mode", "prompt"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: false,
        },
        ToolSpec {
            name: "upscale_image",
            description: "Run the optional local enhance backend (docs/UPSCALE.md line-JSON protocol) for denoise / upscale (1..=4x) / deblur. Writes a new PNG only, gated by --allow-writes, quarantined like ocr; optional return_image returns a bounded base64 PNG block for visual verification.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source image path" },
                    "mode": { "type": "string", "enum": ["denoise", "upscale", "deblur"], "description": "Enhancement operation" },
                    "scale": { "type": "integer", "minimum": 1, "maximum": 4, "description": "Upscale factor (1..=4 for upscale, 1 otherwise, default 1)" },
                    "out": { "type": "string", "description": "Output PNG path (default <stem>-denoise.png / -upscale.png / -deblur.png; must not exist)" },
                    "return_image": { "type": "boolean", "description": "Also return a bounded base64 PNG image block of the result" }
                },
                "required": ["path", "mode"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: false,
        },
        ToolSpec {
            name: "remove_background",
            description: "Run the optional local background-removal backend (docs/BG-REMOVE.md line-JSON protocol) producing a transparent / white / black cutout PNG. Writes a new file only, gated by --allow-writes, quarantined like ocr; optional return_image returns a bounded base64 PNG block for visual verification.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source image path" },
                    "background": { "type": "string", "enum": ["transparent", "white", "black"], "description": "Output background (default transparent)" },
                    "out": { "type": "string", "description": "Output PNG path (default <stem>-nobg.png / -nobg-white.png / -nobg-black.png; must not exist)" },
                    "return_image": { "type": "boolean", "description": "Also return a bounded base64 PNG image block of the result" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: false,
        },
        ToolSpec {
            name: "pack_list",
            description: "List declared packs with installed/available/quarantine state, SHA-256 manifest pins and model weight governance (AGENT-18). Read-only; same store as CLI `peekaboo pack list`.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "root": { "type": "string", "description": "Optional pack store root (default: platform packs directory)" }
                },
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "pack_status",
            description: "Query one pack's status (or all packs when name is omitted), including the exact quarantine reason and install/digest state. Read-only; use pack_reset to clear a quarantine after fixing the backend.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Pack name to inspect (omit to list all)" },
                    "root": { "type": "string", "description": "Optional pack store root (default: platform packs directory)" }
                },
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
        ToolSpec {
            name: "pack_install",
            description: "Install a manifest-declared pack after SHA-256 verification, either from an explicit local executable (`from_local`) or by opting into HTTPS download (`allow_download: true`, additionally requires the host --allow-download flag). Requires --allow-writes; never auto-downloads.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Declared pack name in packs.json" },
                    "from_local": { "type": "string", "description": "Path to a locally built executable to verify and install" },
                    "allow_download": { "type": "boolean", "description": "Explicit opt-in to download the manifest's https URL (default false)" },
                    "root": { "type": "string", "description": "Optional pack store root (default: platform packs directory)" }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: false,
        },
        ToolSpec {
            name: "pack_run",
            description: "Run a manifest-declared pack one-shot with a JSON request object, enforcing SHA-256, timeout_secs, M4-06 crash quarantine and process-group cleanup. Requires --allow-writes (and --allow-tool for scoped tool access).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Declared pack name in packs.json" },
                    "request": { "type": "object", "description": "Single JSON request object passed as one stdin line to the pack" },
                    "root": { "type": "string", "description": "Optional pack store root (default: platform packs directory)" }
                },
                "required": ["name", "request"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: true,
        },
        ToolSpec {
            name: "pack_reset",
            description: "Clear the M4-06 crash-quarantine record for a pack so it can be retried (does not modify pack binaries or the manifest). Reflected immediately in tools/list. Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Pack name whose quarantine record should be cleared" },
                    "root": { "type": "string", "description": "Optional pack store root (default: platform packs directory)" }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            writes: true,
            destructive: false,
        },
        ToolSpec {
            name: "watch_events",
            description: "Non-streaming bounded folder watch (same header-only typed events as `peekaboo watch`, AGENT-08/19): collects up to max_events created/modified/deleted events within timeout_ms and returns them as a JSON array. No daemon or listener; for continuous push use resources/subscribe with --allow-watch-stream.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Existing directory to watch" },
                    "interval_ms": { "type": "integer", "minimum": 10, "maximum": 60000, "description": "Poll interval in ms (default 200)" },
                    "max_events": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Maximum events to return (default 20)" },
                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 600000, "description": "Maximum wall time in ms (default 5000)" },
                    "once": { "type": "boolean", "description": "Emit created events for all current images and return immediately (default false)" }
                },
                "required": ["dir"],
                "additionalProperties": false
            }),
            writes: false,
            destructive: false,
        },
    ]
}

pub fn tools_list() -> Value {
    let mut omitted: Vec<&str> = Vec::new();
    if crate::ocr::ocr_quarantine_reason().is_some() {
        omitted.push("ocr");
    }
    // AGENT-17: the four GUI AI edit packs are omitted from tools/list when
    // quarantined, exactly like the ocr sidecar (M4-06).
    if peekaboo_sidecar::quarantine_reason(&peekaboo_sidecar::AGENT).is_some() {
        omitted.push("plan_edits");
    }
    if peekaboo_sidecar::quarantine_reason(&peekaboo_sidecar::RETOUCH).is_some() {
        omitted.push("retouch_image");
    }
    if peekaboo_sidecar::quarantine_reason(&peekaboo_sidecar::UPSCALE).is_some() {
        omitted.push("upscale_image");
    }
    if peekaboo_sidecar::quarantine_reason(&peekaboo_sidecar::BGREMOVE).is_some() {
        omitted.push("remove_background");
    }
    tools_list_with_omitted(&omitted)
}

/// `tools/list` filtered by the host's effective permissions (AGENT-03): write tools that are
/// not enabled by `--allow-writes` / `--allow-tool` are omitted so agents cannot see them.
pub fn tools_list_for_permissions(permissions: &Permissions) -> Value {
    let mut list = tools_list();
    if let Some(tools) = list["tools"].as_array_mut() {
        tools.retain(|tool| {
            let name = tool["name"].as_str().unwrap_or_default();
            !catalogue()
                .iter()
                .any(|spec| spec.name == name && spec.writes)
                || permissions.can_write_tool(name)
        });
    }
    list
}

/// Rejects path traversal and any write target outside the host's `--scope` directories.
fn check_write_scope(permissions: &Permissions, args: &Value) -> Result<(), ToolResult> {
    if permissions.scopes().is_empty() {
        return Ok(());
    }
    let mut targets = Vec::new();
    collect_write_targets(args, &mut targets);
    for target in targets {
        if Path::new(&target)
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(ToolResult::structured_error(
                "write_denied",
                format!("path traversal is not allowed in '{target}'"),
            ));
        }
        let path = Path::new(&target);
        let canonical = canonical_write_path(path);
        if !permissions
            .scopes()
            .iter()
            .any(|scope| canonical.starts_with(scope))
        {
            return Err(ToolResult::structured_error(
                "write_denied",
                format!(
                    "path '{target}' is outside allowed write scopes ({})",
                    permissions
                        .scopes()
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

fn canonical_write_path(path: &Path) -> PathBuf {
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

fn collect_write_targets(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if matches!(
                    key.as_str(),
                    "path" | "out" | "to" | "from" | "dir" | "plan" | "target"
                ) && let Some(text) = child.as_str()
                    && !text.is_empty()
                    && !text.starts_with("http://")
                    && !text.starts_with("https://")
                {
                    out.push(text.to_string());
                } else {
                    collect_write_targets(child, out);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_write_targets(item, out);
            }
        }
        _ => {}
    }
}

/// `tools/list` with explicit omitted tool names (M4-06): quarantined sidecar packs
/// are omitted from registration so agents do not call into a crash loop.
fn tools_list_with_omitted(omitted: &[&str]) -> Value {
    let tools: Vec<Value> = catalogue()
        .into_iter()
        .filter(|spec| !omitted.contains(&spec.name))
        .map(|spec| {
            json!({
                "name": spec.name,
                "description": spec.description,
                "inputSchema": spec.input_schema,
                "annotations": {
                    "readOnlyHint": !spec.writes,
                    "destructiveHint": spec.destructive,
                }
            })
        })
        .collect();
    json!({ "tools": tools })
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or invalid string argument '{key}'"))
}

fn arg_u32(args: &Value, key: &str) -> Result<u32, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| format!("missing or invalid integer argument '{key}'"))
}

fn arg_point(args: &Value, key: &str) -> Result<peekaboo_core::Point, String> {
    let obj = args
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("missing or invalid point object '{key}'"))?;
    let field = |name: &str| -> Result<u32, String> {
        obj.get(name)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| format!("point '{key}' requires non-negative integer field '{name}'"))
    };
    Ok(peekaboo_core::Point {
        x: field("x")?,
        y: field("y")?,
    })
}

fn arg_top(args: &Value) -> Result<usize, String> {
    match args.get("top") {
        None | Some(Value::Null) => Ok(8),
        Some(Value::Number(n)) => match n.as_u64().and_then(|v| usize::try_from(v).ok()) {
            Some(v) if (1..=peekaboo_core::PALETTE_MAX_TOP_N).contains(&v) => Ok(v),
            _ => Err(format!(
                "'top' must be between 1 and {}",
                peekaboo_core::PALETTE_MAX_TOP_N
            )),
        },
        Some(_) => Err("invalid integer argument 'top'".into()),
    }
}

/// Parses the optional `region` argument: `{x, y, w, h}` object or `"X,Y,W,H"` string.
fn parse_region_arg(
    args: &Value,
) -> Result<Option<peekaboo_core::Region>, peekaboo_core::RegionError> {
    use peekaboo_core::RegionError;
    match args.get("region") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => peekaboo_core::Region::parse(s).map(Some),
        Some(Value::Object(map)) => {
            let field = |key: &str| -> Result<i64, RegionError> {
                map.get(key).and_then(Value::as_i64).ok_or_else(|| {
                    RegionError::new(format!("region requires integer field '{key}'"))
                })
            };
            peekaboo_core::Region::new(field("x")?, field("y")?, field("w")?, field("h")?).map(Some)
        }
        Some(_) => Err(RegionError::new(
            "invalid region argument (expected {x,y,w,h} object or 'X,Y,W,H' string)",
        )),
    }
}

fn parse_profile_arg(args: &Value) -> Result<peekaboo_core::Profile, String> {
    let name = match args.get("profile") {
        None | Some(Value::Null) => "default",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("invalid string argument 'profile'".into()),
    };
    peekaboo_core::Profile::parse(name)
        .ok_or_else(|| format!("unknown profile '{name}' (expected lean, default or roomy)"))
}

fn parse_color_space_arg(args: &Value) -> Result<peekaboo_core::ColorSpace, String> {
    let name = match args.get("color_space") {
        None | Some(Value::Null) => "raw",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("invalid string argument 'color_space'".into()),
    };
    peekaboo_core::ColorSpace::parse(name)
        .ok_or_else(|| format!("unknown color_space '{name}' (expected raw or srgb)"))
}

fn parse_rendering_intent_arg(args: &Value) -> Result<peekaboo_core::RenderingIntent, String> {
    let name = match args.get("rendering_intent") {
        None | Some(Value::Null) => "relative-colorimetric",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("invalid string argument 'rendering_intent'".into()),
    };
    peekaboo_core::RenderingIntent::parse(name).ok_or_else(|| {
        format!("unknown rendering_intent '{name}' (expected relative-colorimetric or perceptual)")
    })
}

fn with_intent(mut value: Value, intent: peekaboo_core::RenderingIntent) -> Value {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("rendering_intent".to_string(), json!(intent.as_str()));
    }
    value
}

fn region_argument_error(err: &peekaboo_core::RegionError) -> ToolResult {
    ToolResult::structured_error(err.code(), err.to_string())
}

/// Maps a core error to a tool result: region errors keep the structured
/// `invalid_argument` code, everything else stays a plain error message.
fn core_error(err: &(dyn std::error::Error + 'static)) -> ToolResult {
    if let Some(region) = peekaboo_core::region_error_of(err) {
        ToolResult::structured_error(region.code(), region.to_string())
    } else if let Some(measure) = peekaboo_core::measure_error_of(err) {
        ToolResult::structured_error(measure.code(), measure.to_string())
    } else {
        ToolResult::error(err.to_string())
    }
}

fn pack_root_arg(args: &Value) -> Result<PathBuf, ToolResult> {
    if let Some(text) = args
        .get("root")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(PathBuf::from(text));
    }
    peekaboo_sidecar::packs_root().ok_or_else(|| {
        ToolResult::structured_error(
            "pack_error",
            "cannot determine pack store root; pass 'root' or set PEEKABOO_PACKS_DIR",
        )
    })
}

fn pack_entry_error(err: peekaboo_sidecar::packstore::EntryError) -> ToolResult {
    ToolResult::structured_error(err.code, err.message)
}

fn pack_status_value(root: &Path, name: &str) -> Result<Value, ToolResult> {
    let packs = peekaboo_sidecar::packstore::list_packs(root)
        .map_err(|e| ToolResult::structured_error("invalid_argument", e))?;
    let mut entry = packs
        .into_iter()
        .find(|pack| pack["name"] == name)
        .ok_or_else(|| {
            ToolResult::structured_error(
                "pack_not_found",
                format!("pack '{name}' is not declared in packs.json"),
            )
        })?;
    let quarantined = entry["quarantined"].as_bool().unwrap_or(false);
    let reason = entry["reason"].clone();
    if let Some(object) = entry.as_object_mut() {
        object.insert(
            "quarantine_reason".to_string(),
            if quarantined { reason } else { Value::Null },
        );
    }
    Ok(entry)
}

fn with_schema_version(mut value: Value) -> Value {
    value["schema_version"] = json!(1);
    value
}

fn parse_meta_policy_arg(args: &Value) -> Result<peekaboo_core::MetaPolicy, String> {
    let strip = match args.get("strip_metadata") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("'strip_metadata' must be a boolean".into()),
    };
    let keep_icc = arg_bool(args, "keep_icc")?;
    Ok(peekaboo_core::MetaPolicy::from_options(
        Some(strip),
        Some(keep_icc),
    ))
}

fn arg_bool(args: &Value, key: &str) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("'{key}' must be a boolean")),
    }
}

/// Encodes a bounded base64-ready PNG through the existing thumbnail pipeline without
/// touching the filesystem. Returns a structured `image_too_large` error when the PNG exceeds
/// the host-configured byte limit.
fn encode_image_content(
    path: &Path,
    size: u32,
    region: Option<peekaboo_core::Region>,
    profile: peekaboo_core::Profile,
    limits: ImageContentLimits,
) -> Result<Vec<u8>, ToolResult> {
    let edge = size.min(limits.max_edge).max(1);
    let thumb = peekaboo_core::thumbnail_rgba_region(
        path,
        edge,
        peekaboo_core::DecodeLimits::for_profile(profile),
        region,
    )
    .map_err(|e| core_error(e.as_ref()))?;
    let image = image::DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(thumb.width, thumb.height, thumb.rgba)
            .ok_or_else(|| ToolResult::error("thumbnail pixel buffer has unexpected size"))?,
    );
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| ToolResult::error(e.to_string()))?;
    let bytes = png.into_inner();
    if bytes.len() as u64 > limits.max_bytes {
        return Err(ToolResult::structured_error(
            "image_too_large",
            format!(
                "encoded PNG ({} bytes) exceeds --image-max-bytes ({}); lower 'size' or raise the limit",
                bytes.len(),
                limits.max_bytes
            ),
        ));
    }
    Ok(bytes)
}

fn within_scope(
    index: &peekaboo_core::Index,
    path: &Path,
    collection: Option<&str>,
    under: Option<&Path>,
) -> bool {
    if let Some(under) = under
        && !path.starts_with(under)
    {
        return false;
    }
    if let Some(collection) = collection {
        return index
            .collection_live_paths(collection)
            .map(|members| members.iter().any(|member| member == path))
            .unwrap_or(false);
    }
    true
}

fn parse_scope_args(args: &Value) -> Result<(Option<String>, Option<PathBuf>), String> {
    let collection = match args.get("collection") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(_) => return Err("invalid string argument 'collection'".into()),
    };
    let under = match args.get("under") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(PathBuf::from(text)),
        Some(_) => return Err("invalid string argument 'under'".into()),
    };
    Ok((collection, under))
}

fn index_path_arg(args: &Value) -> Result<PathBuf, String> {
    match args.get("index") {
        None | Some(Value::Null) => peekaboo_core::default_cache_root()
            .map(|root| root.join(peekaboo_core::DEFAULT_INDEX_FILE))
            .map_err(|e| e.to_string()),
        Some(Value::String(path)) if !path.is_empty() => Ok(PathBuf::from(path)),
        Some(_) => Err("invalid string argument 'index'".into()),
    }
}

fn parse_paths_arg(args: &Value) -> Result<Vec<PathBuf>, String> {
    match args.get("paths") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(path) if !path.is_empty() => Ok(PathBuf::from(path)),
                _ => Err("'paths' must be an array of non-empty strings".to_string()),
            })
            .collect(),
        Some(_) => Err("'paths' must be an array of strings".into()),
    }
}

fn index_tool_error(err: &peekaboo_core::IndexError) -> ToolResult {
    ToolResult::structured_error(err.code(), err.to_string())
}

fn collection_summary_json(
    index: &peekaboo_core::Index,
    collection: &peekaboo_core::Collection,
) -> Value {
    let live: Vec<&peekaboo_core::IndexRecord> = collection
        .paths
        .iter()
        .filter_map(|member| index.get(member))
        .filter(|record| !record.tombstone)
        .collect();
    json!({
        "name": collection.name,
        "count": live.len(),
        "bytes": live.iter().map(|record| record.size).sum::<u64>(),
        "created_ns": collection.created_ns,
        "updated_ns": collection.updated_ns,
    })
}

fn collection_show_json(
    index: &peekaboo_core::Index,
    name: &str,
) -> Result<Value, peekaboo_core::IndexError> {
    let collection =
        index
            .collection(name)
            .ok_or_else(|| peekaboo_core::IndexError::Collection {
                message: format!("unknown collection '{name}'"),
            })?;
    let paths = index.collection_live_paths(name)?;
    let bytes: u64 = paths
        .iter()
        .filter_map(|member| index.get(member))
        .map(|record| record.size)
        .sum();
    Ok(json!({
        "name": collection.name,
        "count": paths.len(),
        "bytes": bytes,
        "created_ns": collection.created_ns,
        "updated_ns": collection.updated_ns,
        "paths": paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>(),
    }))
}

fn sidecar_error(err: peekaboo_sidecar::SidecarError) -> ToolResult {
    ToolResult::structured_error(err.code, err.message)
}

/// Display-oriented source dimensions after EXIF orientation (GUI parity for the
/// rect/selection coordinates forwarded to sidecar backends).
fn image_display_dimensions(path: &Path) -> Result<(u32, u32), ToolResult> {
    match peekaboo_core::image_info_v1(path) {
        Ok(info) => Ok((info.width(), info.height())),
        Err(e) => Err(ToolResult::error(e.to_string())),
    }
}

fn region_to_rect(region: Option<peekaboo_core::Region>) -> Option<[u32; 4]> {
    region.map(|region| [region.x, region.y, region.w, region.h])
}

fn with_optional(mut value: Value, key: &str, field: Option<u64>) -> Value {
    if let Some(field) = field {
        value[key] = json!(field);
    }
    value
}

/// AGENT-17: shared argument parsing for the three write-sidecar tools. Returns
/// the resolved output path (auto-named beside the source when omitted).
fn sidecar_output_arg(args: &Value, path: &str, suffix: &str) -> Result<PathBuf, ToolResult> {
    match args.get("out") {
        None | Some(Value::Null) => {
            peekaboo_sidecar::unique_output(Path::new(path), suffix).map_err(sidecar_error)
        }
        Some(Value::String(s)) if !s.is_empty() => Ok(PathBuf::from(s)),
        Some(_) => Err(ToolResult::error("invalid string argument 'out'")),
    }
}

fn sidecar_return_image(
    output: &Path,
    args: &Value,
    permissions: &Permissions,
) -> Result<Option<Vec<u8>>, ToolResult> {
    let return_image = arg_bool(args, "return_image").map_err(ToolResult::error)?;
    if !return_image {
        return Ok(None);
    }
    let limits = permissions.image_limits();
    let profile = peekaboo_core::Profile::parse("default").expect("default profile always parses");
    encode_image_content(output, limits.max_edge, None, profile, limits).map(Some)
}

/// Dispatch a `tools/call` to a core function, routing optional-format paths through
/// an installed local codec backend when available (M3-05). Unknown tools and
/// argument errors fail fast; with no backend the core's `unsupported_format` answer
/// is returned unchanged.
pub fn call(
    name: &str,
    arguments: Option<&Value>,
    permissions: &Permissions,
    sidecars: &Sidecars,
) -> ToolResult {
    let mut downloads: Vec<peekaboo_url::TempDownload> = Vec::new();
    let mut resolved_args = arguments.cloned();
    if let Some(obj) = resolved_args.as_mut().and_then(Value::as_object_mut) {
        for key in ["path", "a", "b", "from"] {
            if let Some(value) = obj.get_mut(key)
                && let Some(url) = value.as_str()
            {
                match peekaboo_url::resolve_arg(url, &permissions.download_policy()) {
                    Ok(Some(temp)) => {
                        *value = json!(temp.path().display().to_string());
                        downloads.push(temp);
                    }
                    Ok(None) => {}
                    Err(err) => return ToolResult::structured_error(err.code(), err.to_string()),
                }
            }
        }
    }
    if catalogue()
        .iter()
        .any(|spec| spec.name == name && spec.writes)
        && let Err(result) =
            check_write_scope(permissions, resolved_args.as_ref().unwrap_or(&Value::Null))
    {
        return result;
    }
    let routed = match peekaboo_codecs::prepare_mcp_args(resolved_args.as_ref()) {
        Ok(routed) => routed,
        Err(err) => return ToolResult::error(err.to_string()),
    };
    let mut result = call_inner(name, routed.as_ref(), permissions, sidecars);
    drop(downloads);
    for content in &mut result.content {
        if let Ok(mut value) = serde_json::from_str::<Value>(&content.text) {
            peekaboo_codecs::restore_value(&mut value);
            if let Ok(restored) = serde_json::to_string(&value) {
                content.text = restored;
                continue;
            }
        }
        peekaboo_codecs::restore_text(&mut content.text);
    }
    result
}

fn call_inner(
    name: &str,
    arguments: Option<&Value>,
    permissions: &Permissions,
    sidecars: &Sidecars,
) -> ToolResult {
    let args = arguments.cloned().unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return ToolResult::error("tool arguments must be an object");
    }
    if catalogue()
        .iter()
        .any(|spec| spec.name == name && spec.writes)
        && !permissions.can_write_tool(name)
    {
        return ToolResult::structured_error(
            "write_denied",
            "write tools are disabled; restart peekaboo-mcp with --allow-writes (and --allow-tool for scoped tool access)",
        );
    }
    match name {
        "view_image" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let size = match args.get("size") {
                None | Some(Value::Null) => 512,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 && n <= u64::from(u32::MAX) => n as u32,
                    _ => {
                        return ToolResult::error(
                            "invalid integer argument 'size' (1..=4294967295)",
                        );
                    }
                },
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let limits = permissions.image_limits();
            let png = match encode_image_content(Path::new(path), size, region, profile, limits) {
                Ok(bytes) => bytes,
                Err(result) => return result,
            };
            let edge = size.min(limits.max_edge).max(1);
            // Return the effective dimensions without re-parsing the PNG.
            let payload = json!({
                "path": path,
                "size": edge,
                "region": region.map(|r| json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})),
                "profile": profile.name(),
                "mimeType": "image/png",
                "schema_version": 1,
            });
            ToolResult::json_with_image(payload, &png)
        }
        "image_info" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::image_info_v1(Path::new(path)) {
                Ok(info) => match serde_json::to_value(&info) {
                    Ok(value) => ToolResult::json(value),
                    Err(e) => ToolResult::error(e.to_string()),
                },
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "list_images" => {
            let dir = match arg_str(&args, "dir") {
                Ok(d) => d,
                Err(e) => return ToolResult::error(e),
            };
            let mode = match args.get("sort") {
                None => peekaboo_core::SortMode::Natural,
                Some(Value::String(token)) => match peekaboo_core::SortMode::parse(token) {
                    Some(mode) => mode,
                    None => {
                        return ToolResult::error(format!(
                            "invalid sort '{token}' (expected natural, name-bytes, mtime, captured, size or pixels)"
                        ));
                    }
                },
                Some(_) => return ToolResult::error("'sort' must be a string"),
            };
            let entries = match std::fs::read_dir(dir) {
                Ok(e) => e,
                Err(e) => return ToolResult::error(e.to_string()),
            };
            let mut paths: Vec<_> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .collect();
            paths.sort_by(|a, b| peekaboo_core::natural_path_compare(a, b));
            let mut sortable = Vec::with_capacity(paths.len());
            for path in paths {
                let info = match peekaboo_core::inspect(&path) {
                    Ok(info) => info,
                    Err(_) => continue,
                };
                let meta = std::fs::metadata(&path).ok();
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                let mtime_ns = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let captured_ns = if mode == peekaboo_core::SortMode::Captured {
                    peekaboo_core::exif::read_exif(&path)
                        .ok()
                        .flatten()
                        .and_then(|exif| exif.captured_ns())
                } else {
                    None
                };
                sortable.push((
                    peekaboo_core::SortEntry {
                        path: path.clone(),
                        size,
                        mtime_ns,
                        captured_ns,
                        width: info.width,
                        height: info.height,
                    },
                    info,
                ));
            }
            let mut keys: Vec<peekaboo_core::SortEntry> =
                sortable.iter().map(|(entry, _)| entry.clone()).collect();
            let outcome = peekaboo_core::sort_entries(&mut keys, mode);
            let by_path: std::collections::HashMap<_, _> = sortable
                .into_iter()
                .map(|(entry, info)| (entry.path, info))
                .collect();
            let images: Vec<Value> = keys
                .into_iter()
                .filter_map(|entry| by_path.get(&entry.path))
                .map(|info| json!(info))
                .collect();
            let mut out = json!({
                "images": images,
                "sort": outcome.sort.token(),
                "order_id": outcome.order_id,
            });
            if let Some(fallback) = outcome.sort_fallback {
                out["sort_fallback"] = json!(fallback);
            }
            ToolResult::json(out)
        }
        "budget" => {
            let profile_name = match args.get("profile") {
                None | Some(Value::Null) => "default",
                Some(Value::String(s)) => s.as_str(),
                Some(_) => return ToolResult::error("invalid string argument 'profile'"),
            };
            match peekaboo_core::Profile::parse(profile_name) {
                Some(profile) => {
                    ToolResult::json(json!(peekaboo_core::Budget::for_profile(profile)))
                }
                None => ToolResult::error(format!(
                    "unknown profile '{profile_name}' (expected lean, default or roomy)"
                )),
            }
        }
        "compare_images" => {
            let a = match arg_str(&args, "a") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let b = match arg_str(&args, "b") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::compare_images_region_with_profile(
                Path::new(a),
                Path::new(b),
                region,
                profile,
            ) {
                Ok(result) => {
                    ToolResult::json(with_schema_version(serde_json::to_value(result).unwrap()))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "pick_color" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let x = match arg_u32(&args, "x") {
                Ok(v) => v,
                Err(e) => return ToolResult::error(e),
            };
            let y = match arg_u32(&args, "y") {
                Ok(v) => v,
                Err(e) => return ToolResult::error(e),
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let color_space = match parse_color_space_arg(&args) {
                Ok(c) => c,
                Err(e) => return ToolResult::error(e),
            };
            let intent = match parse_rendering_intent_arg(&args) {
                Ok(i) => i,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::pick_color_region_with_color_space_and_intent(
                Path::new(path),
                x,
                y,
                region,
                profile,
                color_space,
                intent,
            ) {
                Ok(sample) => ToolResult::json(with_schema_version(with_intent(
                    serde_json::to_value(sample).unwrap(),
                    intent,
                ))),
                Err(e) => core_error(e.as_ref()),
            }
        }
        "inspect" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let x = match arg_u32(&args, "x") {
                Ok(v) => v,
                Err(e) => return ToolResult::error(e),
            };
            let y = match arg_u32(&args, "y") {
                Ok(v) => v,
                Err(e) => return ToolResult::error(e),
            };
            let size = match args.get("size") {
                None | Some(Value::Null) => peekaboo_core::MAGNIFIER_DEFAULT_SIZE,
                Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
                    Some(n) => n,
                    None => return ToolResult::error("invalid integer argument 'size'"),
                },
            };
            let channel = match args.get("channel") {
                None | Some(Value::Null) => peekaboo_core::Channel::Rgb,
                Some(v) => match v.as_str().and_then(peekaboo_core::Channel::parse) {
                    Some(channel) => channel,
                    None => {
                        return ToolResult::error(
                            "invalid channel argument (expected rgb, r, g, b, a or luma)",
                        );
                    }
                },
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::inspect_grid_from_file(
                Path::new(path),
                x,
                y,
                size,
                channel,
                region,
                profile,
            ) {
                Ok(report) => {
                    ToolResult::json(with_schema_version(serde_json::to_value(report).unwrap()))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "formats" => ToolResult::json(json!({
            "platform": std::env::consts::OS,
            "formats": peekaboo_core::format_capabilities(),
            "schema_version": 1,
        })),
        "exif" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::read_exif(Path::new(path)) {
                Ok(data) => {
                    let mut value = serde_json::to_value(data.unwrap_or_default()).unwrap();
                    value["schema_version"] = json!(1);
                    ToolResult::json(value)
                }
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "histogram" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let stride = match args.get("stride") {
                None | Some(Value::Null) => 1_usize,
                Some(v) => match v.as_u64().and_then(|n| usize::try_from(n).ok()) {
                    Some(n) if n >= 1 => n,
                    _ => return ToolResult::error("invalid integer argument 'stride' (>= 1)"),
                },
            };
            let buckets = match args.get("buckets") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_u64().and_then(|n| usize::try_from(n).ok()) {
                    Some(n) if (1..=peekaboo_core::HISTOGRAM_BINS).contains(&n) => Some(n),
                    _ => return ToolResult::error("invalid integer argument 'buckets' (1..=256)"),
                },
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let color_space = match parse_color_space_arg(&args) {
                Ok(c) => c,
                Err(e) => return ToolResult::error(e),
            };
            let intent = match parse_rendering_intent_arg(&args) {
                Ok(i) => i,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::histogram_file_region_with_color_space_and_intent(
                Path::new(path),
                stride,
                region,
                profile,
                color_space,
                intent,
            ) {
                Ok(mut hist) => {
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
                    ToolResult::json(with_schema_version(with_intent(
                        serde_json::to_value(hist).unwrap(),
                        intent,
                    )))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "ocr" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            if let Some(reason) = crate::ocr::ocr_quarantine_reason() {
                return ToolResult::structured_error(
                    "pack_quarantined",
                    format!("OCR sidecar is quarantined: {reason}"),
                );
            }
            match run_ocr(sidecars, Path::new(path)) {
                Ok(value) => ToolResult::json(value),
                Err(e) => ToolResult::error(e),
            }
        }
        "plan_edits" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let instruction = match arg_str(&args, "instruction") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let selection = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let (width, height) = match image_display_dimensions(Path::new(path)) {
                Ok(d) => d,
                Err(result) => return result,
            };
            let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::AGENT);
            match peekaboo_sidecar::run_plan(
                binary.as_deref(),
                instruction,
                region_to_rect(selection),
                Path::new(path),
                width,
                height,
                peekaboo_sidecar::AGENT_TIMEOUT,
                peekaboo_sidecar::packs_root().as_deref(),
            ) {
                Ok(plan) => {
                    let payload = json!({
                        "path": path,
                        "explanation": plan.explanation,
                        "ops": plan.ops,
                        "selection": region_to_rect(selection)
                            .map(|rect| json!({"x": rect[0], "y": rect[1], "w": rect[2], "h": rect[3]})),
                        "width": width,
                        "height": height,
                        "schema_version": 1,
                    });
                    ToolResult::json(payload)
                }
                Err(e) => sidecar_error(e),
            }
        }
        "retouch_image" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let mode = match arg_str(&args, "mode") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let prompt = match arg_str(&args, "prompt") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let rect = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let mask = match args.get("mask") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() => Some(PathBuf::from(s)),
                Some(_) => return ToolResult::error("invalid string argument 'mask'"),
            };
            let out = match sidecar_output_arg(&args, path, "-retouch") {
                Ok(out) => out,
                Err(result) => return result,
            };
            let (width, height) = match image_display_dimensions(Path::new(path)) {
                Ok(d) => d,
                Err(result) => return result,
            };
            let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::RETOUCH);
            let outcome = match peekaboo_sidecar::run_retouch(
                binary.as_deref(),
                mode,
                Path::new(path),
                &out,
                region_to_rect(rect),
                mask.as_deref(),
                prompt,
                width,
                height,
                peekaboo_sidecar::RETOUCH_TIMEOUT,
                peekaboo_sidecar::packs_root().as_deref(),
            ) {
                Ok(outcome) => outcome,
                Err(e) => return sidecar_error(e),
            };
            let mut payload = with_optional(
                json!({
                    "output": outcome.output.display().to_string(),
                    "mode": mode,
                    "rect": region_to_rect(rect)
                        .map(|rect| json!({"x": rect[0], "y": rect[1], "w": rect[2], "h": rect[3]})),
                    "prompt": prompt,
                    "schema_version": 1,
                }),
                "wall_ms",
                outcome.wall_ms,
            );
            peekaboo_sidecar::attach_envelope(
                &mut payload,
                &outcome,
                format!("retouch {mode} produced a new PNG; input untouched"),
            );
            match sidecar_return_image(&outcome.output, &args, permissions) {
                Ok(Some(png)) => ToolResult::json_with_image(payload, &png),
                Ok(None) => ToolResult::json(payload),
                Err(result) => result,
            }
        }
        "upscale_image" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let mode = match arg_str(&args, "mode") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let scale = match args.get("scale") {
                None | Some(Value::Null) => 1,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 && n <= 4 => n as u32,
                    _ => return ToolResult::error("invalid integer argument 'scale' (1..=4)"),
                },
            };
            let suffix = match mode {
                "denoise" => "-denoise",
                "upscale" => "-upscale",
                "deblur" => "-deblur",
                other => {
                    return ToolResult::error(format!(
                        "unknown mode '{other}' (expected denoise, upscale or deblur)"
                    ));
                }
            };
            let out = match sidecar_output_arg(&args, path, suffix) {
                Ok(out) => out,
                Err(result) => return result,
            };
            let (width, height) = match image_display_dimensions(Path::new(path)) {
                Ok(d) => d,
                Err(result) => return result,
            };
            let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::UPSCALE);
            let outcome = match peekaboo_sidecar::run_upscale(
                binary.as_deref(),
                mode,
                scale,
                Path::new(path),
                &out,
                width,
                height,
                peekaboo_sidecar::SIDE_TIMEOUT,
                peekaboo_sidecar::packs_root().as_deref(),
            ) {
                Ok(outcome) => outcome,
                Err(e) => return sidecar_error(e),
            };
            let payload = with_optional(
                with_optional(
                    with_optional(
                        json!({
                            "output": outcome.output.display().to_string(),
                            "mode": mode,
                            "scale": scale,
                            "schema_version": 1,
                        }),
                        "wall_ms",
                        outcome.wall_ms,
                    ),
                    "input_bytes",
                    outcome.input_bytes,
                ),
                "output_bytes",
                outcome.output_bytes,
            );
            let mut payload = match outcome.gpu {
                Some(gpu) => {
                    let mut payload = payload;
                    payload["gpu"] = json!(gpu);
                    payload
                }
                None => payload,
            };
            peekaboo_sidecar::attach_envelope(
                &mut payload,
                &outcome,
                format!("{mode} at scale {scale}x produced a new PNG; input untouched"),
            );
            match sidecar_return_image(&outcome.output, &args, permissions) {
                Ok(Some(png)) => ToolResult::json_with_image(payload, &png),
                Ok(None) => ToolResult::json(payload),
                Err(result) => result,
            }
        }
        "remove_background" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let background = match args.get("background") {
                None | Some(Value::Null) => "transparent",
                Some(Value::String(s)) if !s.is_empty() => s.as_str(),
                Some(_) => return ToolResult::error("invalid string argument 'background'"),
            };
            let suffix = match background {
                "transparent" => "-nobg",
                "white" => "-nobg-white",
                "black" => "-nobg-black",
                other => {
                    return ToolResult::error(format!(
                        "unknown background '{other}' (expected transparent, white or black)"
                    ));
                }
            };
            let out = match sidecar_output_arg(&args, path, suffix) {
                Ok(out) => out,
                Err(result) => return result,
            };
            let (width, height) = match image_display_dimensions(Path::new(path)) {
                Ok(d) => d,
                Err(result) => return result,
            };
            let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::BGREMOVE);
            let outcome = match peekaboo_sidecar::run_bgremove(
                binary.as_deref(),
                background,
                Path::new(path),
                &out,
                width,
                height,
                peekaboo_sidecar::SIDE_TIMEOUT,
                peekaboo_sidecar::packs_root().as_deref(),
            ) {
                Ok(outcome) => outcome,
                Err(e) => return sidecar_error(e),
            };
            let payload = with_optional(
                with_optional(
                    with_optional(
                        json!({
                            "output": outcome.output.display().to_string(),
                            "background": background,
                            "schema_version": 1,
                        }),
                        "wall_ms",
                        outcome.wall_ms,
                    ),
                    "input_bytes",
                    outcome.input_bytes,
                ),
                "output_bytes",
                outcome.output_bytes,
            );
            let mut payload = match outcome.gpu {
                Some(gpu) => {
                    let mut payload = payload;
                    payload["gpu"] = json!(gpu);
                    payload
                }
                None => payload,
            };
            peekaboo_sidecar::attach_envelope(
                &mut payload,
                &outcome,
                format!("background {background} cutout produced a new PNG; input untouched"),
            );
            match sidecar_return_image(&outcome.output, &args, permissions) {
                Ok(Some(png)) => ToolResult::json_with_image(payload, &png),
                Ok(None) => ToolResult::json(payload),
                Err(result) => result,
            }
        }
        "thumbnail" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let size = match args.get("size") {
                None | Some(Value::Null) => 128,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 && n <= u64::from(u32::MAX) => n as u32,
                    _ => {
                        return ToolResult::error(
                            "invalid integer argument 'size' (1..=4294967295)",
                        );
                    }
                },
            };
            let out = match args.get("out") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() => Some(Path::new(s)),
                Some(_) => return ToolResult::error("invalid string argument 'out'"),
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let image_content = match arg_bool(&args, "image_content") {
                Ok(b) => b,
                Err(e) => return ToolResult::error(e),
            };
            let policy = match parse_meta_policy_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::write_thumbnail_region_with_policy(
                Path::new(path),
                size,
                out,
                region,
                profile,
                policy,
            ) {
                Ok(outcome) => {
                    let payload = json!({
                        "path": outcome.path.display().to_string(),
                        "region": outcome.region,
                        "metadata_stripped": !policy.keep_exif,
                        "metadata": policy.label(),
                        "schema_version": 1,
                    });
                    if image_content {
                        match encode_image_content(
                            &outcome.path,
                            size,
                            None,
                            profile,
                            permissions.image_limits(),
                        ) {
                            Ok(png) => ToolResult::json_with_image(payload, &png),
                            Err(result) => result,
                        }
                    } else {
                        ToolResult::json(payload)
                    }
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "convert" => {
            let input = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let out = match arg_str(&args, "out") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let return_image = match arg_bool(&args, "return_image") {
                Ok(b) => b,
                Err(e) => return ToolResult::error(e),
            };
            let policy = match parse_meta_policy_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::convert_image_with_policy(
                Path::new(input),
                Path::new(out),
                peekaboo_core::DecodeLimits::default(),
                &peekaboo_core::QuotaManager::new(peekaboo_core::Profile::default()),
                policy,
            ) {
                Ok(format) => {
                    let payload = json!({
                        "path": out,
                        "format": format!("{format:?}"),
                        "metadata_stripped": !policy.keep_exif,
                        "metadata": policy.label(),
                    });
                    if return_image {
                        match encode_image_content(
                            Path::new(out),
                            512,
                            None,
                            peekaboo_core::Profile::default(),
                            permissions.image_limits(),
                        ) {
                            Ok(png) => ToolResult::json_with_image(payload, &png),
                            Err(result) => result,
                        }
                    } else {
                        ToolResult::json(payload)
                    }
                }
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "rename" => {
            let from = match arg_str(&args, "from") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let to = match arg_str(&args, "to") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::rename_image(Path::new(from), Path::new(to)) {
                Ok(()) => ToolResult::json(json!({ "from": from, "to": to })),
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "batch" => {
            // Permission gate above already verified permissions.allow_writes() because
            // `batch` is a write tool; tool arguments cannot grant write permission.
            let profile_name = match args.get("profile") {
                None | Some(Value::Null) => "default",
                Some(Value::String(s)) => s.as_str(),
                Some(_) => return ToolResult::error("invalid string argument 'profile'"),
            };
            let Some(profile) = peekaboo_core::Profile::parse(profile_name) else {
                return ToolResult::error(format!(
                    "unknown profile '{profile_name}' (expected lean, default or roomy)"
                ));
            };
            let plan_result = match args.get("plan") {
                Some(Value::String(path)) if !path.is_empty() => {
                    match std::fs::read_to_string(path) {
                        Ok(text) => peekaboo_core::batch::parse_plan(&text),
                        Err(e) => {
                            return ToolResult::error(format!("cannot read plan '{path}': {e}"));
                        }
                    }
                }
                Some(obj @ Value::Object(_)) => {
                    serde_json::from_value::<peekaboo_core::batch::Plan>(obj.clone())
                        .map_err(|e| format!("invalid batch plan object: {e}"))
                }
                _ => {
                    return ToolResult::error(
                        "invalid or missing argument 'plan' (expected plan file path string or {operations: [...]} object)",
                    );
                }
            };
            let plan = match plan_result {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let return_image = match arg_bool(&args, "return_image") {
                Ok(b) => b,
                Err(e) => return ToolResult::error(e),
            };
            let report = peekaboo_core::batch::run_batch_plan(&plan, true, profile);
            let had_errors = report.had_errors();
            let mut value = serde_json::to_value(report).unwrap();
            value["schema_version"] = json!(1);
            if had_errors {
                let payload = json!({
                    "error": format!("batch completed with errors (profile '{}')", profile.name()),
                    "dry_run": value["dry_run"],
                    "results": value["results"],
                    "schema_version": 1,
                });
                ToolResult {
                    content: vec![crate::protocol::Content::text(payload.to_string())],
                    is_error: true,
                }
            } else if return_image {
                let first_output = value["results"]
                    .as_array()
                    .and_then(|results| {
                        results.iter().find_map(|result| {
                            result["detail"]
                                .as_str()
                                .map(Path::new)
                                .filter(|path| path.is_file())
                        })
                    })
                    .map(|p| p.to_path_buf());
                match first_output {
                    Some(path) => {
                        match encode_image_content(
                            &path,
                            512,
                            None,
                            peekaboo_core::Profile::default(),
                            permissions.image_limits(),
                        ) {
                            Ok(png) => ToolResult::json_with_image(value, &png),
                            Err(result) => result,
                        }
                    }
                    None => ToolResult::json(value),
                }
            } else {
                ToolResult::json(value)
            }
        }
        "browse_groups" => {
            let axis = match args.get("by") {
                None | Some(Value::Null) => peekaboo_core::GroupAxis::Directory,
                Some(Value::String(token)) => match peekaboo_core::GroupAxis::parse(token) {
                    Some(axis) => axis,
                    None => {
                        return ToolResult::error(format!(
                            "invalid grouping axis '{token}' (expected directory, capture-date, format, resolution, camera or tags)"
                        ));
                    }
                },
                Some(_) => return ToolResult::error("'by' must be a string"),
            };
            let path = match index_path_arg(&args) {
                Ok(path) => path,
                Err(e) => return ToolResult::error(e),
            };
            let index = match peekaboo_core::Index::open(&path) {
                Ok(index) => index,
                Err(e) => return index_tool_error(&e),
            };
            let mut value = serde_json::to_value(index.group(axis)).unwrap();
            value["index"] = json!(path.display().to_string());
            ToolResult::json(with_schema_version(value))
        }
        "collections" => {
            let path = match index_path_arg(&args) {
                Ok(path) => path,
                Err(e) => return ToolResult::error(e),
            };
            let index = match peekaboo_core::Index::open(&path) {
                Ok(index) => index,
                Err(e) => return index_tool_error(&e),
            };
            match args.get("name") {
                None | Some(Value::Null) => {
                    let collections: Vec<Value> = index
                        .collections()
                        .values()
                        .map(|collection| collection_summary_json(&index, collection))
                        .collect();
                    ToolResult::json(with_schema_version(json!({
                        "index": path.display().to_string(),
                        "collections": collections,
                    })))
                }
                Some(Value::String(name)) if !name.is_empty() => {
                    match collection_show_json(&index, name) {
                        Ok(mut value) => {
                            value["index"] = json!(path.display().to_string());
                            ToolResult::json(with_schema_version(value))
                        }
                        Err(e) => index_tool_error(&e),
                    }
                }
                Some(_) => ToolResult::error("invalid string argument 'name'"),
            }
        }
        "find_similar" => {
            let reference = match arg_str(&args, "path") {
                Ok(p) => PathBuf::from(p),
                Err(e) => return ToolResult::error(e),
            };
            let limit = match args.get("limit") {
                None | Some(Value::Null) => 20_usize,
                Some(Value::Number(n)) => match n.as_u64().and_then(|v| usize::try_from(v).ok()) {
                    Some(v @ 1..=100) => v,
                    _ => return ToolResult::error("'limit' must be an integer between 1 and 100"),
                },
                Some(_) => {
                    return ToolResult::error("'limit' must be an integer between 1 and 100");
                }
            };
            let (collection, under) = match parse_scope_args(&args) {
                Ok(scope) => scope,
                Err(e) => return ToolResult::error(e),
            };
            let index_path = match index_path_arg(&args) {
                Ok(path) => path,
                Err(e) => return ToolResult::error(e),
            };
            let index = match peekaboo_core::Index::open(&index_path) {
                Ok(index) => index,
                Err(e) => return index_tool_error(&e),
            };
            if index.get(&reference).is_none() {
                return ToolResult::error("reference path is not in the index");
            }
            let similar: Vec<Value> = index
                .find_similar(&reference, limit)
                .into_iter()
                .filter(|(path, _, _)| within_scope(&index, path, collection.as_deref(), under.as_deref()))
                .map(|(path, hash, distance)| {
                    json!({ "path": path.display().to_string(), "hash": hash, "distance": distance })
                })
                .collect();
            let hashed = index.live().filter(|record| record.phash.is_some()).count();
            let live = index.live().count();
            ToolResult::json(with_schema_version(json!({
                "reference": reference.display().to_string(),
                "results": similar,
                "hashed": hashed,
                "live": live,
                "hint": (hashed < live).then_some("Run CLI `peekaboo index hashes` to compute hashes for images that do not have one yet."),
            })))
        }
        "find_duplicates" => {
            let max_distance = match args.get("max_distance") {
                None | Some(Value::Null) => 4_u32,
                Some(Value::Number(n)) => match n.as_u64().and_then(|v| u32::try_from(v).ok()) {
                    Some(v @ 0..=32) => v,
                    _ => {
                        return ToolResult::error(
                            "'max_distance' must be an integer between 0 and 32",
                        );
                    }
                },
                Some(_) => {
                    return ToolResult::error("'max_distance' must be an integer between 0 and 32");
                }
            };
            let (collection, under) = match parse_scope_args(&args) {
                Ok(scope) => scope,
                Err(e) => return ToolResult::error(e),
            };
            let index_path = match index_path_arg(&args) {
                Ok(path) => path,
                Err(e) => return ToolResult::error(e),
            };
            let index = match peekaboo_core::Index::open(&index_path) {
                Ok(index) => index,
                Err(e) => return index_tool_error(&e),
            };
            let groups: Vec<Value> = index
                .find_duplicates(max_distance)
                .into_iter()
                .map(|members| {
                    Value::Array(
                        members
                            .into_iter()
                            .filter(|(path, _, _)| within_scope(&index, path, collection.as_deref(), under.as_deref()))
                            .map(|(path, hash, _)| json!({ "path": path.display().to_string(), "hash": hash }))
                            .collect(),
                    )
                })
                .filter(|group| group.as_array().map(|members| members.len() > 1).unwrap_or(false))
                .collect();
            let hashed = index.live().filter(|record| record.phash.is_some()).count();
            let live = index.live().count();
            ToolResult::json(with_schema_version(json!({
                "max_distance": max_distance,
                "groups": groups,
                "hashed": hashed,
                "live": live,
                "hint": (hashed < live).then_some("Run CLI `peekaboo index hashes` to compute hashes for images that do not have one yet."),
            })))
        }
        "sidecar_status" => {
            let sidecars: Vec<Value> = [
                &peekaboo_sidecar::AGENT,
                &peekaboo_sidecar::RETOUCH,
                &peekaboo_sidecar::UPSCALE,
                &peekaboo_sidecar::BGREMOVE,
            ]
            .into_iter()
            .map(peekaboo_sidecar::status_json)
            .collect();
            ToolResult::json(with_schema_version(json!({ "sidecars": sidecars })))
        }
        "collection_edit" => {
            let action = match arg_str(&args, "action") {
                Ok(a) => a,
                Err(e) => return ToolResult::error(e),
            };
            let name = match arg_str(&args, "name") {
                Ok(n) => n,
                Err(e) => return ToolResult::error(e),
            };
            let paths = match parse_paths_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let path = match index_path_arg(&args) {
                Ok(path) => path,
                Err(e) => return ToolResult::error(e),
            };
            let mut index = match peekaboo_core::Index::open(&path) {
                Ok(index) => index,
                Err(e) => return index_tool_error(&e),
            };
            let result = match action {
                "create" => {
                    if paths.is_empty() {
                        return ToolResult::error("'paths' must not be empty for create");
                    }
                    index
                        .create_collection(name, paths)
                        .map(|count| ("create", count, count))
                }
                "add" => {
                    if paths.is_empty() {
                        return ToolResult::error("'paths' must not be empty for add");
                    }
                    index.add_to_collection(name, paths).map(|added| {
                        let count = index.collection(name).map_or(0, |c| c.paths.len());
                        ("add", added, count)
                    })
                }
                "remove" => {
                    if paths.is_empty() {
                        return ToolResult::error("'paths' must not be empty for remove");
                    }
                    index.remove_from_collection(name, paths).map(|removed| {
                        let count = index.collection(name).map_or(0, |c| c.paths.len());
                        ("remove", removed, count)
                    })
                }
                "delete" => index
                    .delete_collection(name)
                    .map(|removed| ("delete", removed, 0)),
                other => {
                    return ToolResult::error(format!(
                        "invalid collection action '{other}' (expected create, add, remove or delete)"
                    ));
                }
            };
            match result {
                Ok((action, changed, count)) => {
                    if let Err(e) = index.save() {
                        return index_tool_error(&e);
                    }
                    ToolResult::json(with_schema_version(json!({
                        "index": path.display().to_string(),
                        "action": action,
                        "name": name,
                        "changed": changed,
                        "count": count,
                    })))
                }
                Err(e) => index_tool_error(&e),
            }
        }
        "collection_export" => {
            let name = match arg_str(&args, "name") {
                Ok(n) => n,
                Err(e) => return ToolResult::error(e),
            };
            let to = match arg_str(&args, "to") {
                Ok(t) => t,
                Err(e) => return ToolResult::error(e),
            };
            let force = match args.get("force") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(flag)) => *flag,
                Some(_) => return ToolResult::error("'force' must be a boolean"),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let path = match index_path_arg(&args) {
                Ok(path) => path,
                Err(e) => return ToolResult::error(e),
            };
            let index = match peekaboo_core::Index::open(&path) {
                Ok(index) => index,
                Err(e) => return index_tool_error(&e),
            };
            let plan = match index.collection_export_plan(name, Path::new(to)) {
                Ok(plan) => plan,
                Err(e) => return index_tool_error(&e),
            };
            if !plan.operations.is_empty()
                && let Err(e) = std::fs::create_dir_all(to)
            {
                return ToolResult::structured_error("io_error", e.to_string());
            }
            let report = peekaboo_core::batch::run_batch_plan_with_options(
                &plan,
                true,
                profile,
                peekaboo_core::batch::BatchOptions { force },
            );
            let had_errors = report.had_errors();
            let mut value = serde_json::to_value(report).unwrap();
            value["index"] = json!(path.display().to_string());
            value["collection"] = json!(name);
            value["to"] = json!(to);
            value["force"] = json!(force);
            if had_errors {
                let payload = json!({
                    "error": format!("collection export completed with errors (profile '{}')", profile.name()),
                    "collection": name,
                    "to": to,
                    "results": value["results"],
                    "schema_version": 1,
                });
                ToolResult {
                    content: vec![crate::protocol::Content::text(payload.to_string())],
                    is_error: true,
                }
            } else {
                ToolResult::json(with_schema_version(value))
            }
        }
        "measure_ruler" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let from = match arg_point(&args, "from") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let to = match arg_point(&args, "to") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::measure_ruler_with_profile(Path::new(path), from, to, profile) {
                Ok(result) => {
                    ToolResult::json(with_schema_version(serde_json::to_value(result).unwrap()))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "measure_palette" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let top = match arg_top(&args) {
                Ok(v) => v,
                Err(e) => return ToolResult::error(e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::palette_region_with_profile(Path::new(path), region, top, profile)
            {
                Ok(result) => {
                    ToolResult::json(with_schema_version(serde_json::to_value(result).unwrap()))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "measure_stats" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::region_stats_with_profile(Path::new(path), region, profile) {
                Ok(result) => {
                    ToolResult::json(with_schema_version(serde_json::to_value(result).unwrap()))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "measure_diff" => {
            let a = match arg_str(&args, "a") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let b = match arg_str(&args, "b") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let region = match parse_region_arg(&args) {
                Ok(r) => r,
                Err(e) => return region_argument_error(&e),
            };
            let profile = match parse_profile_arg(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::diff_highlight_with_profile(
                Path::new(a),
                Path::new(b),
                region,
                profile,
            ) {
                Ok(result) => {
                    ToolResult::json(with_schema_version(serde_json::to_value(result).unwrap()))
                }
                Err(e) => core_error(e.as_ref()),
            }
        }
        "pack_list" => {
            let root = match pack_root_arg(&args) {
                Ok(root) => root,
                Err(e) => return e,
            };
            match peekaboo_sidecar::packstore::list_packs(&root) {
                Ok(packs) => ToolResult::json(with_schema_version(json!({ "packs": packs }))),
                Err(e) => ToolResult::structured_error("invalid_argument", e),
            }
        }
        "pack_status" => {
            let root = match pack_root_arg(&args) {
                Ok(root) => root,
                Err(e) => return e,
            };
            if let Ok(name) = arg_str(&args, "name") {
                return match pack_status_value(&root, name) {
                    Ok(entry) => ToolResult::json(with_schema_version(entry)),
                    Err(e) => e,
                };
            }
            let packs = match peekaboo_sidecar::packstore::list_packs(&root) {
                Ok(packs) => packs,
                Err(e) => return ToolResult::structured_error("invalid_argument", e),
            };
            let packs: Vec<Value> = packs
                .into_iter()
                .map(|mut pack| {
                    let quarantined = pack["quarantined"].as_bool().unwrap_or(false);
                    let reason = pack["reason"].clone();
                    if let Some(object) = pack.as_object_mut() {
                        object.insert(
                            "quarantine_reason".to_string(),
                            if quarantined { reason } else { Value::Null },
                        );
                    }
                    pack
                })
                .collect();
            ToolResult::json(with_schema_version(json!({ "packs": packs })))
        }
        "pack_install" => {
            let root = match pack_root_arg(&args) {
                Ok(root) => root,
                Err(e) => return e,
            };
            if let Err(e) =
                check_write_scope(permissions, &json!({ "dir": root.display().to_string() }))
            {
                return e;
            }
            let name = match arg_str(&args, "name") {
                Ok(name) => name,
                Err(e) => return ToolResult::error(e),
            };
            let allow_download = match arg_bool(&args, "allow_download") {
                Ok(b) => b,
                Err(e) => return ToolResult::error(e),
            };
            let from_local = match args.get("from_local") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) if !text.is_empty() => Some(text.as_str()),
                Some(_) => return ToolResult::error("invalid string argument 'from_local'"),
            };
            let result = match (from_local, allow_download) {
                (Some(source), false) => {
                    if let Err(e) = check_write_scope(permissions, &json!({ "path": source })) {
                        return e;
                    }
                    peekaboo_sidecar::packstore::install_local(&root, name, Path::new(source))
                }
                (None, true) => {
                    if !permissions.download_allowed() {
                        return ToolResult::structured_error(
                            "write_denied",
                            "pack downloads require the host --allow-download flag in addition to 'allow_download: true'",
                        );
                    }
                    peekaboo_sidecar::packstore::install_download(&root, name)
                }
                (Some(_), true) => {
                    return ToolResult::structured_error(
                        "invalid_argument",
                        "pass either 'from_local' or 'allow_download: true', not both",
                    );
                }
                (None, false) => {
                    return ToolResult::structured_error(
                        "invalid_argument",
                        "pack_install requires 'from_local' or explicit 'allow_download: true'",
                    );
                }
            };
            match result {
                Ok(installed) => ToolResult::json(with_schema_version(installed)),
                Err(err) => pack_entry_error(err),
            }
        }
        "pack_run" => {
            let root = match pack_root_arg(&args) {
                Ok(root) => root,
                Err(e) => return e,
            };
            if let Err(e) =
                check_write_scope(permissions, &json!({ "dir": root.display().to_string() }))
            {
                return e;
            }
            let name = match arg_str(&args, "name") {
                Ok(name) => name,
                Err(e) => return ToolResult::error(e),
            };
            let request = match args.get("request") {
                Some(Value::Object(_)) => args.get("request").unwrap(),
                _ => return ToolResult::error("missing or invalid object argument 'request'"),
            };
            // The pack's declared output path (if any) must stay inside --scope.
            for key in ["out", "output"] {
                if let Some(text) = request.get(key).and_then(Value::as_str)
                    && let Err(e) = check_write_scope(permissions, &json!({ "out": text }))
                {
                    return e;
                }
            }
            match peekaboo_sidecar::packstore::run_pack(&root, name, request) {
                Ok((version, reply)) => ToolResult::json(with_schema_version(json!({
                    "pack": name,
                    "version": version,
                    "reply": reply,
                }))),
                Err(err) => pack_entry_error(err),
            }
        }
        "pack_reset" => {
            let root = match pack_root_arg(&args) {
                Ok(root) => root,
                Err(e) => return e,
            };
            if let Err(e) =
                check_write_scope(permissions, &json!({ "dir": root.display().to_string() }))
            {
                return e;
            }
            let name = match arg_str(&args, "name") {
                Ok(name) => name,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_sidecar::packstore::reset_quarantine(&root, name) {
                Ok(reset) => match pack_status_value(&root, name) {
                    Ok(entry) => ToolResult::json(with_schema_version(json!({
                        "pack": name,
                        "quarantine_reset": reset,
                        "status": entry,
                    }))),
                    Err(e) => e,
                },
                Err(err) => pack_entry_error(err),
            }
        }
        "watch_events" => {
            let dir_str = match arg_str(&args, "dir") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let dir = Path::new(dir_str);
            if !dir.is_dir() {
                return ToolResult::structured_error(
                    "invalid_argument",
                    format!("watch directory '{dir_str}' does not exist"),
                );
            }
            let bounded =
                |key: &str, default: u64, min: u64, max: u64| -> Result<u64, ToolResult> {
                    match args.get(key) {
                        None | Some(Value::Null) => Ok(default),
                        Some(v) => match v.as_u64() {
                            Some(n) if (min..=max).contains(&n) => Ok(n),
                            _ => Err(ToolResult::error(format!(
                                "invalid integer argument '{key}' ({min}..={max})"
                            ))),
                        },
                    }
                };
            let interval_ms = match bounded("interval_ms", 200, 10, 60_000) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let max_events = match bounded("max_events", 20, 1, 1000) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let timeout_ms = match bounded("timeout_ms", 5000, 1, 600_000) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let once = match arg_bool(&args, "once") {
                Ok(v) => v,
                Err(e) => return ToolResult::error(e),
            };
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
            let mut state = if once {
                peekaboo_core::watch::WatchState::new()
            } else {
                match peekaboo_core::watch::baseline(dir) {
                    Ok(state) => state,
                    Err(e) => {
                        return ToolResult::structured_error("invalid_argument", e.to_string());
                    }
                }
            };
            let mut events = Vec::new();
            loop {
                for event in peekaboo_core::watch::poll(dir, &mut state, once) {
                    events.push(event);
                    if events.len() as u64 >= max_events {
                        return ToolResult::json(with_schema_version(json!({
                            "dir": dir_str,
                            "events": events,
                            "emitted": events.len(),
                            "timeout": false,
                        })));
                    }
                }
                let now = std::time::Instant::now();
                if once || now >= deadline {
                    break;
                }
                std::thread::sleep(
                    std::time::Duration::from_millis(interval_ms)
                        .min(deadline.saturating_duration_since(now)),
                );
            }
            ToolResult::json(with_schema_version(json!({
                "dir": dir_str,
                "events": events,
                "emitted": events.len(),
                "timeout": !once,
            })))
        }
        _ => ToolResult::error(format!("unknown tool '{name}'")),
    }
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
        let dir = std::env::temp_dir().join(format!("peekaboo-mcp-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read_only_call(name: &str, args: Option<&Value>) -> ToolResult {
        call(name, args, &Permissions::new(false), &Sidecars::default())
    }

    #[test]
    fn catalogue_lists_only_read_only_and_opt_in_write_tools() {
        let specs = catalogue();
        assert_eq!(specs.len(), 36);
        assert_eq!(specs.iter().filter(|s| s.writes).count(), 12);
        let read_only: Vec<_> = specs.iter().filter(|s| !s.writes).map(|s| s.name).collect();
        assert_eq!(
            read_only,
            vec![
                "view_image",
                "image_info",
                "list_images",
                "formats",
                "budget",
                "compare_images",
                "pick_color",
                "inspect",
                "exif",
                "histogram",
                "ocr",
                "browse_groups",
                "collections",
                "find_similar",
                "find_duplicates",
                "sidecar_status",
                "measure_ruler",
                "measure_palette",
                "measure_stats",
                "measure_diff",
                "plan_edits",
                "pack_list",
                "pack_status",
                "watch_events"
            ]
        );
        let write_names: Vec<_> = specs.iter().filter(|s| s.writes).map(|s| s.name).collect();
        assert_eq!(
            write_names,
            vec![
                "thumbnail",
                "convert",
                "rename",
                "batch",
                "collection_edit",
                "collection_export",
                "retouch_image",
                "upscale_image",
                "remove_background",
                "pack_install",
                "pack_run",
                "pack_reset"
            ]
        );
        let list = tools_list_with_omitted(&[]);
        let tools = list["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 36);
        // Every tool advertises MCP readOnlyHint/destructiveHint annotations (M2-14).
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let is_write = matches!(
                name,
                "thumbnail"
                    | "convert"
                    | "rename"
                    | "batch"
                    | "collection_edit"
                    | "collection_export"
                    | "retouch_image"
                    | "upscale_image"
                    | "remove_background"
                    | "pack_install"
                    | "pack_run"
                    | "pack_reset"
            );
            let destructive = matches!(
                name,
                "thumbnail" | "convert" | "rename" | "batch" | "collection_export" | "pack_run"
            );
            assert_eq!(tool["annotations"]["readOnlyHint"], !is_write, "{tool}");
            assert_eq!(
                tool["annotations"]["destructiveHint"], destructive,
                "{tool}"
            );
        }
    }

    #[test]
    fn quarantined_ocr_tool_is_omitted_from_tools_list() {
        // A quarantined sidecar pack (M4-06) is not advertised to agents.
        let list = tools_list_with_omitted(&["ocr"]);
        let tools = list["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 35);
        assert!(tools.iter().all(|tool| tool["name"] != "ocr"), "{list}");

        // Read-only tools still list ocr when no quarantine is active.
        let healthy = tools_list_with_omitted(&[]);
        let tools = healthy["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 36);
        assert!(tools.iter().any(|tool| tool["name"] == "ocr"), "{healthy}");

        // AGENT-17: the AI edit packs follow the same quarantine omission rule.
        let list = tools_list_with_omitted(&[
            "plan_edits",
            "retouch_image",
            "upscale_image",
            "remove_background",
        ]);
        let tools = list["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 32);
        for name in [
            "plan_edits",
            "retouch_image",
            "upscale_image",
            "remove_background",
        ] {
            assert!(tools.iter().all(|tool| tool["name"] != name), "{list}");
        }
    }

    #[test]
    fn measure_tools_cover_ruler_palette_stats_and_diff() {
        let dir = temp_dir("measure");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let small = dir.join("small.png");
        image::RgbaImage::from_fn(8, 6, |x, y| {
            if (x, y) == (0, 0) {
                image::Rgba([0, 0, 0, 255])
            } else if y == 5 {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([100, 150, 200, 255])
            }
        })
        .save(&a)
        .unwrap();
        image::RgbaImage::from_fn(8, 6, |x, y| {
            if (x, y) == (3, 2) {
                image::Rgba([250, 150, 200, 255])
            } else if (x, y) == (0, 0) {
                image::Rgba([0, 0, 0, 255])
            } else if y == 5 {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([100, 150, 200, 255])
            }
        })
        .save(&b)
        .unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]))
            .save(&small)
            .unwrap();
        let a_s = a.display().to_string();
        let b_s = b.display().to_string();
        let small_s = small.display().to_string();

        let ruler = read_only_call(
            "measure_ruler",
            Some(&json!({"path": a_s, "from": {"x": 1, "y": 1}, "to": {"x": 4, "y": 5}})),
        );
        assert!(!ruler.is_error, "{}", ruler.content[0].text);
        let rv: Value = serde_json::from_str(&ruler.content[0].text).unwrap();
        assert_eq!(rv["schema_version"], 1);
        assert_eq!(rv["distance"], 5.0);
        assert_eq!(rv["angle_deg"], 53.13);

        let oob = read_only_call(
            "measure_ruler",
            Some(&json!({"path": a_s, "from": {"x": 0, "y": 0}, "to": {"x": 8, "y": 0}})),
        );
        assert!(oob.is_error);
        let ev: Value = serde_json::from_str(&oob.content[0].text).unwrap();
        assert_eq!(ev["error"]["code"], "invalid_argument");

        let pal = read_only_call(
            "measure_palette",
            Some(&json!({"path": a_s, "region": {"x": 0, "y": 0, "w": 1, "h": 1}, "top": 2})),
        );
        assert!(!pal.is_error, "{}", pal.content[0].text);
        let pv: Value = serde_json::from_str(&pal.content[0].text).unwrap();
        assert_eq!(pv["total_pixels"], 1);
        assert_eq!(pv["colors"][0]["hex"], "#000000");

        let stats = read_only_call("measure_stats", Some(&json!({"path": a_s})));
        assert!(!stats.is_error, "{}", stats.content[0].text);
        let sv: Value = serde_json::from_str(&stats.content[0].text).unwrap();
        assert_eq!(sv["total_pixels"], 48);
        assert_eq!(sv["clipped_pixels"], 9);
        assert_eq!(sv["clipping_percent"], 18.75);

        let zero = read_only_call(
            "measure_stats",
            Some(&json!({"path": a_s, "region": {"x": 0, "y": 0, "w": 0, "h": 4}})),
        );
        assert!(zero.is_error);
        let zv: Value = serde_json::from_str(&zero.content[0].text).unwrap();
        assert_eq!(zv["error"]["code"], "invalid_argument");

        let diff = read_only_call("measure_diff", Some(&json!({"a": a_s, "b": b_s})));
        assert!(!diff.is_error, "{}", diff.content[0].text);
        let dv: Value = serde_json::from_str(&diff.content[0].text).unwrap();
        assert_eq!(dv["changed_pixels"], 1);
        assert_eq!(dv["bounding_box"]["x"], 3);
        assert_eq!(dv["bounding_box"]["y"], 2);

        let identical = read_only_call("measure_diff", Some(&json!({"a": a_s, "b": a_s})));
        assert!(!identical.is_error);
        let iv: Value = serde_json::from_str(&identical.content[0].text).unwrap();
        assert_eq!(iv["changed_pixels"], 0);
        assert!(iv["bounding_box"].is_null());

        let different_size = read_only_call("measure_diff", Some(&json!({"a": a_s, "b": small_s})));
        assert!(different_size.is_error);
        let dsv: Value = serde_json::from_str(&different_size.content[0].text).unwrap();
        assert_eq!(dsv["error"]["code"], "invalid_argument");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn image_info_and_list_images_use_header_only_core() {
        let dir = temp_dir("info");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(24, 16, |_, _| image::Rgb([9, 8, 7]))
            .save(&png)
            .unwrap();
        std::fs::write(dir.join("notes.txt"), b"ignore me").unwrap();

        let info = read_only_call("image_info", Some(&json!({"path": png})));
        assert!(!info.is_error);
        let v: Value = serde_json::from_str(&info.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["dimensions"]["display"]["width"], 24);
        assert_eq!(v["dimensions"]["display"]["height"], 16);

        let listed = read_only_call("list_images", Some(&json!({"dir": dir})));
        assert!(!listed.is_error);
        let v: Value = serde_json::from_str(&listed.content[0].text).unwrap();
        assert_eq!(v["images"].as_array().unwrap().len(), 1);
        assert_eq!(v["order_id"], "peekaboo-natural-v1");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn list_images_uses_shared_natural_order_and_sort_modes() {
        let dir = temp_dir("sort");
        for name in ["img10.png", "img2.png", "img1.png", "img02.png"] {
            image::RgbImage::from_pixel(8, 8, image::Rgb([20, 30, 40]))
                .save(dir.join(name))
                .unwrap();
        }
        let names = |args: Value| -> Vec<String> {
            let out = read_only_call("list_images", Some(&args));
            assert!(!out.is_error, "{}", out.content[0].text);
            let v: Value = serde_json::from_str(&out.content[0].text).unwrap();
            v["images"]
                .as_array()
                .unwrap()
                .iter()
                .map(|img| {
                    std::path::Path::new(img["path"].as_str().unwrap())
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        };
        assert_eq!(
            names(json!({"dir": dir})),
            vec!["img1.png", "img2.png", "img02.png", "img10.png"]
        );
        assert_eq!(
            names(json!({"dir": dir, "sort": "name-bytes"})),
            vec!["img02.png", "img1.png", "img10.png", "img2.png"]
        );
        let bad = read_only_call("list_images", Some(&json!({"dir": dir, "sort": "bogus"})));
        assert!(bad.is_error);
        assert!(bad.content[0].text.contains("invalid sort"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compare_images_and_pick_color_return_stable_json_fields() {
        let dir = temp_dir("analysis");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let mut pixels = image::RgbaImage::from_pixel(20, 10, image::Rgba([10, 20, 30, 255]));
        pixels.save(&a).unwrap();
        pixels.put_pixel(4, 5, image::Rgba([200, 100, 50, 255]));
        pixels.save(&b).unwrap();

        let compared = read_only_call("compare_images", Some(&json!({"a": a, "b": b})));
        assert!(!compared.is_error, "{}", compared.content[0].text);
        let v: Value = serde_json::from_str(&compared.content[0].text).unwrap();
        assert_eq!(v["same_dimensions"], true);
        assert_eq!(v["identical"], false);
        assert_eq!(v["pixels"]["changed_pixels"], 1);
        assert_eq!(v["pixels"]["max_channel_delta"], 190);
        // VIEW-03: bounding box of the differing source pixels.
        assert_eq!(
            v["pixels"]["changed_bbox"],
            json!({"x": 4, "y": 5, "w": 1, "h": 1})
        );
        assert_eq!(v["a"]["width"], 20);
        assert_eq!(v["b"]["height"], 10);

        let sampled = read_only_call("pick_color", Some(&json!({"path": b, "x": 4, "y": 5})));
        assert!(!sampled.is_error, "{}", sampled.content[0].text);
        let v: Value = serde_json::from_str(&sampled.content[0].text).unwrap();
        assert_eq!(v["x"], 4);
        assert_eq!(v["y"], 5);
        assert_eq!(v["r"], 200);
        assert_eq!(v["g"], 100);
        assert_eq!(v["b"], 50);
        assert_eq!(v["a"], 255);
        assert_eq!(v["hex"], "#c86432");

        // inspect is the magnifier/channel-view JSON equivalent: grid, centre pixel and
        // channel isolation over the same bounded region-read pipeline.
        let inspected = read_only_call(
            "inspect",
            Some(&json!({"path": b, "x": 4, "y": 5, "size": 3, "channel": "g"})),
        );
        assert!(!inspected.is_error, "{}", inspected.content[0].text);
        let v: Value = serde_json::from_str(&inspected.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["channel"], "g");
        assert_eq!(v["pixel"]["rgba"], json!([200, 100, 50, 255]));
        assert_eq!(v["pixel"]["hex"], "#c86432");
        assert_eq!(v["pixel"]["isolated"], json!([100, 100, 100, 255]));
        assert_eq!(v["grid"]["width"], 3);
        assert_eq!(v["grid"]["height"], 3);
        assert_eq!(v["pixels"].as_array().unwrap().len(), 9);
        assert_eq!(v["pixels"][4], json!([100, 100, 100, 255]));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn histogram_returns_exact_census_by_default_and_flags_stride_sampling() {
        let dir = temp_dir("histogram");
        let png = dir.join("h.png");
        let mut img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 30, 255]));
        img.put_pixel(0, 0, image::Rgba([250, 0, 100, 255]));
        img.save(&png).unwrap();

        let exact = read_only_call("histogram", Some(&json!({"path": png})));
        assert!(!exact.is_error, "{}", exact.content[0].text);
        let v: Value = serde_json::from_str(&exact.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["bins"], 256);
        assert_eq!(v["approximate"], false);
        assert_eq!(v["sampled_pixels"], 64);
        assert_eq!(v["red"][10], 63);
        assert_eq!(v["red"][250], 1);

        let sub = read_only_call(
            "histogram",
            Some(&json!({"path": png, "stride": 2, "buckets": 4})),
        );
        assert!(!sub.is_error, "{}", sub.content[0].text);
        let s: Value = serde_json::from_str(&sub.content[0].text).unwrap();
        assert_eq!(s["bins"], 4);
        assert_eq!(s["approximate"], true);
        assert_eq!(s["sampled_pixels"], 16);
        assert_eq!(
            s["luma"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_u64)
                .sum::<u64>(),
            16
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exif_and_formats_work_read_only_without_allow_writes() {
        let dir = temp_dir("exif-formats");
        let jpg = dir.join("a.jpg");
        image::RgbImage::from_pixel(16, 12, image::Rgb([5, 6, 7]))
            .save(&jpg)
            .unwrap();
        let png = dir.join("b.png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
            .save(&png)
            .unwrap();

        let exif = read_only_call("exif", Some(&json!({"path": jpg})));
        assert!(!exif.is_error, "{}", exif.content[0].text);
        let v: Value = serde_json::from_str(&exif.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert!(v["entries"].is_array());

        // Non-JPEG returns empty EXIF entries, matching CLI `exif`.
        let png_exif = read_only_call("exif", Some(&json!({"path": png})));
        assert!(!png_exif.is_error);
        let v: Value = serde_json::from_str(&png_exif.content[0].text).unwrap();
        assert_eq!(v["entries"].as_array().unwrap().len(), 0);

        assert!(read_only_call("exif", Some(&json!({"path": dir.join("missing.jpg")}))).is_error);

        let fmts = read_only_call("formats", Some(&json!({})));
        assert!(!fmts.is_error, "{}", fmts.content[0].text);
        let v: Value = serde_json::from_str(&fmts.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["platform"], std::env::consts::OS);
        assert!(v["formats"].as_array().unwrap().len() >= 2);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn batch_mcp_requires_allow_writes_and_executes_shared_plan_with_structured_errors() {
        let dir = temp_dir("batch-mcp");
        let src = dir.join("src.png");
        image::RgbImage::from_pixel(20, 12, image::Rgb([30, 60, 90]))
            .save(&src)
            .unwrap();
        let dst = dir.join("out.jpg");
        let plan_obj = json!({
            "operations": [
                {"op": "convert", "path": src, "out": dst}
            ]
        });

        // Without host --allow-writes the batch tool is refused and writes nothing.
        let denied = read_only_call("batch", Some(&json!({"plan": plan_obj})));
        assert!(denied.is_error);
        assert!(denied.content[0].text.contains("--allow-writes"));
        assert!(!dst.exists(), "denied batch must not write files");

        // Tool arguments cannot smuggle write permission.
        let denied_extra = read_only_call(
            "batch",
            Some(&json!({"plan": plan_obj, "allow_writes": true})),
        );
        assert!(denied_extra.is_error || !dst.exists());
        assert!(!dst.exists());

        let perms = Permissions::new(true);
        let ok = call(
            "batch",
            Some(&json!({"plan": plan_obj})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!ok.is_error, "{}", ok.content[0].text);
        let v: Value = serde_json::from_str(&ok.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["dry_run"], false);
        assert_eq!(v["results"][0]["status"], "ok");
        assert!(dst.exists());

        // Plan file path string also works (same as CLI `batch <plan.json>`).
        let dst2 = dir.join("out2.png");
        let plan_path = dir.join("plan.json");
        std::fs::write(
            &plan_path,
            json!({"operations": [{"op": "resize", "path": src, "out": dst2, "size": 8}]})
                .to_string(),
        )
        .unwrap();
        let via_file = call(
            "batch",
            Some(&json!({"plan": plan_path, "profile": "lean"})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!via_file.is_error, "{}", via_file.content[0].text);
        assert!(dst2.exists());

        // Partial failure returns isError=true with machine-readable JSON results.
        let mixed = call(
            "batch",
            Some(&json!({
                "plan": {
                    "operations": [
                        {"op": "bogus"},
                        {"op": "resize", "path": src, "out": dir.join("out3.png"), "size": 6}
                    ]
                }
            })),
            &perms,
            &Sidecars::default(),
        );
        assert!(mixed.is_error);
        let e: Value = serde_json::from_str(&mixed.content[0].text).unwrap();
        assert!(
            e["error"]
                .as_str()
                .unwrap()
                .contains("batch completed with errors")
        );
        assert_eq!(e["results"][0]["status"], "error");
        assert_eq!(e["results"][1]["status"], "ok");
        assert!(dir.join("out3.png").exists());

        // Bad plan/profile arguments fail fast with clear errors.
        assert!(
            call(
                "batch",
                Some(&json!({"plan": 42})),
                &perms,
                &Sidecars::default()
            )
            .is_error
        );
        assert!(
            call(
                "batch",
                Some(&json!({"plan": plan_obj, "profile": "huge"})),
                &perms,
                &Sidecars::default()
            )
            .is_error
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ocr_fails_clearly_when_the_optional_sidecar_is_absent() {
        let _guard = crate::ocr::ENV_LOCK.lock().unwrap();
        let result = read_only_call("ocr", Some(&json!({"path": "photo.png"})));
        assert!(result.is_error);
        assert!(result.content[0].text.contains("peekaboo-ocr"));
        assert!(result.content[0].text.contains("PEEKABOO_OCR_BIN"));

        let configured = call(
            "ocr",
            Some(&json!({"path": "photo.png"})),
            &Permissions::new(false),
            &Sidecars {
                ocr: Some(std::path::PathBuf::from("/nonexistent/peekaboo-ocr")),
            },
        );
        assert!(configured.is_error);
        assert!(
            configured.content[0]
                .text
                .contains("not found or is not executable")
        );
    }

    /// AGENT-17: reads the structured error code from a failed tool result.
    fn ai_error_code(result: &ToolResult) -> String {
        let v: Value = serde_json::from_str(&result.content[0].text).unwrap();
        v["error"]["code"].as_str().unwrap_or_default().to_string()
    }

    #[test]
    fn ai_edit_tools_require_write_opt_in_and_fail_clearly_without_backends() {
        let _guard = crate::ocr::ENV_LOCK.lock().unwrap();
        let dir = temp_dir("ai-gate");
        let png = dir.join("src.png");
        image::RgbImage::from_pixel(16, 12, image::Rgb([5, 6, 7]))
            .save(&png)
            .unwrap();

        // plan_edits is read-only: reachable without --allow-writes, and the missing
        // backend surfaces the structured pack_missing error.
        let plan = read_only_call(
            "plan_edits",
            Some(&json!({"path": png, "instruction": "blur the corner"})),
        );
        assert!(plan.is_error);
        assert_eq!(ai_error_code(&plan), "pack_missing");

        // The three write tools are gated behind --allow-writes before anything runs.
        let denied = read_only_call(
            "retouch_image",
            Some(&json!({"path": png, "mode": "erase", "prompt": "remove"})),
        );
        assert!(denied.is_error);
        assert_eq!(ai_error_code(&denied), "write_denied");
        for (name, args) in [
            ("upscale_image", json!({"path": png, "mode": "denoise"})),
            ("remove_background", json!({"path": png})),
        ] {
            let denied = read_only_call(name, Some(&args));
            assert!(denied.is_error);
            assert_eq!(ai_error_code(&denied), "write_denied", "{name}");
        }

        // Unknown modes fail fast with invalid_argument.
        let perms = Permissions::new(true);
        let bad = call(
            "upscale_image",
            Some(&json!({"path": png, "mode": "sharpen"})),
            &perms,
            &Sidecars::default(),
        );
        assert!(bad.is_error);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn fake_backend(dir: &Path, filename: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(filename);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn retouch_and_plan_tools_drive_local_backends_end_to_end() {
        let _guard = crate::ocr::ENV_LOCK.lock().unwrap();
        let dir = temp_dir("ai-e2e");
        let png = dir.join("src.png");
        image::RgbImage::from_pixel(16, 12, image::Rgb([5, 6, 7]))
            .save(&png)
            .unwrap();
        let template = dir.join("template.png");
        image::RgbImage::from_pixel(2, 2, image::Rgb([40, 50, 60]))
            .save(&template)
            .unwrap();

        // retouch: the fake backend copies the template beside the source and
        // answers the line-JSON protocol; the tool returns output + image block.
        let out = dir.join("src-retouch.png");
        let body = format!(
            r#"cat > /dev/null; cp '{tpl}' '{outp}'; printf '{{"schema_version":1,"event":"progress","progress":40,"stage":"mask"}}\n{{"schema_version":1,"event":"result","output":"{outp}","wall_ms":7}}\n'"#,
            tpl = template.display(),
            outp = out.display()
        );
        let backend = fake_backend(&dir, "peekaboo-retouch", &body);
        // SAFETY: ENV_LOCK serialises every test that reads or writes this variable.
        unsafe {
            std::env::set_var("PEEKABOO_RETOUCH_BIN", &backend);
        }
        let perms = Permissions::new(true);
        let result = call(
            "retouch_image",
            Some(&json!({"path": png, "mode": "erase", "prompt": "remove", "return_image": true})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!result.is_error, "{}", result.content[0].text);
        let v: Value = serde_json::from_str(&result.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["output"], out.display().to_string());
        // AGENT-12 canonical envelope fields are present alongside legacy keys.
        assert_eq!(v["output_path"], out.display().to_string());
        assert_eq!(v["schema_version"], 1);
        assert!(v["diff_summary"].is_string());
        assert!(v.get("confidence").is_some());
        assert!(v.get("timing_ms").is_some());
        assert_eq!(v["wall_ms"], 7);
        assert!(result.content.iter().any(|c| c.kind == "image"));
        assert!(out.is_file());

        // An explicit out that already exists is refused (never overwrite).
        let again = call(
            "retouch_image",
            Some(&json!({"path": png, "mode": "erase", "prompt": "remove", "out": out})),
            &perms,
            &Sidecars::default(),
        );
        assert!(again.is_error);
        assert!(again.content[0].text.contains("already exists"));

        // plan_edits with a fake agent backend returning a valid plan.
        let plan_json = r#"{"schema_version":1,"event":"plan","explanation":"pixelate corner","ops":[{"kind":"mosaic","x":0,"y":0,"width":8,"height":8,"block":8}]}"#;
        let body = format!(r#"cat > /dev/null; printf '{plan_json}\n'"#);
        let agent = fake_backend(&dir, "peekaboo-agent", &body);
        unsafe {
            std::env::set_var("PEEKABOO_AGENT_BIN", &agent);
        }
        let result = read_only_call(
            "plan_edits",
            Some(&json!({"path": png, "instruction": "pixelate the corner"})),
        );
        assert!(!result.is_error, "{}", result.content[0].text);
        let v: Value = serde_json::from_str(&result.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["explanation"], "pixelate corner");
        assert_eq!(v["ops"].as_array().unwrap().len(), 1);

        // An invalid plan (out-of-bounds rect) is rejected with invalid_plan.
        let bad_json = r#"{"schema_version":1,"event":"plan","explanation":"x","ops":[{"kind":"crop","x":0,"y":0,"width":999,"height":999}]}"#;
        let body = format!(r#"printf '{bad_json}\n'"#);
        let agent = fake_backend(&dir, "peekaboo-agent", &body);
        unsafe {
            std::env::set_var("PEEKABOO_AGENT_BIN", &agent);
        }
        let result = read_only_call(
            "plan_edits",
            Some(&json!({"path": png, "instruction": "crop everything"})),
        );
        assert!(result.is_error);
        assert_eq!(ai_error_code(&result), "invalid_plan");

        unsafe {
            std::env::remove_var("PEEKABOO_RETOUCH_BIN");
            std::env::remove_var("PEEKABOO_AGENT_BIN");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quarantined_edit_packs_are_omitted_from_tools_list_and_refused() {
        let _guard = crate::ocr::ENV_LOCK.lock().unwrap();
        let dir = temp_dir("ai-quarantine");
        let packs = dir.join("packs");
        std::fs::create_dir_all(packs.join("quarantine")).unwrap();
        let reason = "sidecar 'retouch' crashed 3 times within 300 seconds; run `peekaboo pack reset retouch` to allow launching it again";
        std::fs::write(
            packs.join("quarantine/retouch.json"),
            json!({
                "schema_version": 1,
                "name": "retouch",
                "crashes": [1, 2, 3],
                "quarantined": true,
                "reason": reason,
                "updated_secs": 3
            })
            .to_string(),
        )
        .unwrap();
        // SAFETY: ENV_LOCK serialises every test that reads or writes this variable.
        unsafe {
            std::env::set_var("PEEKABOO_PACKS_DIR", &packs);
        }

        // tools/list omits the quarantined pack's tool (M4-06 parity).
        let list = tools_list();
        let tools = list["tools"].as_array().unwrap();
        assert!(
            tools.iter().all(|tool| tool["name"] != "retouch_image"),
            "{list}"
        );
        assert!(tools.iter().any(|tool| tool["name"] == "plan_edits"));

        // A direct call with writes enabled is refused as pack_quarantined.
        let png = dir.join("src.png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
            .save(&png)
            .unwrap();
        let result = call(
            "retouch_image",
            Some(&json!({"path": png, "mode": "erase", "prompt": "x"})),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(result.is_error);
        assert_eq!(ai_error_code(&result), "pack_quarantined");
        assert!(result.content[0].text.contains("pack reset retouch"));

        unsafe {
            std::env::remove_var("PEEKABOO_PACKS_DIR");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_tool_requires_explicit_opt_in() {
        let dir = temp_dir("writes");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(32, 24, |_, _| image::Rgb([9, 8, 7]))
            .save(&png)
            .unwrap();
        let args = json!({"path": png, "size": 16});

        let denied = call(
            "thumbnail",
            Some(&args),
            &Permissions::new(false),
            &Sidecars::default(),
        );
        assert!(denied.is_error);
        assert!(denied.content[0].text.contains("--allow-writes"));

        let allowed = call(
            "thumbnail",
            Some(&args),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(!allowed.is_error, "{}", allowed.content[0].text);
        let v: Value = serde_json::from_str(&allowed.content[0].text).unwrap();
        assert!(Path::new(v["path"].as_str().unwrap()).exists());

        let denied_convert = call(
            "convert",
            Some(&json!({"path": png, "out": dir.join("b.png")})),
            &Permissions::new(false),
            &Sidecars::default(),
        );
        assert!(denied_convert.is_error);
        assert!(denied_convert.content[0].text.contains("--allow-writes"));
        let denied_rename = call(
            "rename",
            Some(&json!({"from": png, "to": dir.join("b.png")})),
            &Permissions::new(false),
            &Sidecars::default(),
        );
        assert!(denied_rename.is_error);
        assert!(denied_rename.content[0].text.contains("--allow-writes"));

        let allowed = Permissions::new(true);
        let converted = call(
            "convert",
            Some(&json!({"path": png, "out": dir.join("b.jpg")})),
            &allowed,
            &Sidecars::default(),
        );
        assert!(!converted.is_error, "{}", converted.content[0].text);
        let renamed = call(
            "rename",
            Some(&json!({"from": dir.join("b.jpg"), "to": dir.join("c.jpg")})),
            &allowed,
            &Sidecars::default(),
        );
        assert!(!renamed.is_error, "{}", renamed.content[0].text);
        assert!(dir.join("c.jpg").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_arguments_and_unknown_tools_fail_fast() {
        assert!(read_only_call("image_info", None).is_error);
        assert!(read_only_call("budget", Some(&json!({"profile": "huge"}))).is_error);
        assert!(read_only_call("thumbnail", Some(&json!({"path": "x", "size": 0}))).is_error);
        assert!(read_only_call("convert", None).is_error);
        assert!(read_only_call("compare_images", Some(&json!({"a": "only-one"}))).is_error);
        assert!(read_only_call("pick_color", Some(&json!({"path": "x", "x": 1}))).is_error);
        assert!(
            read_only_call("pick_color", Some(&json!({"path": "x", "x": -1, "y": 0}))).is_error
        );
        assert!(read_only_call("inspect", Some(&json!({"path": "x", "x": 0}))).is_error);
        assert!(
            read_only_call(
                "inspect",
                Some(&json!({"path": "x", "x": 0, "y": 0, "channel": "cmyk"}))
            )
            .is_error
        );
        assert!(read_only_call("histogram", None).is_error);
        assert!(read_only_call("histogram", Some(&json!({"path": "x", "stride": 0}))).is_error);
        assert!(read_only_call("histogram", Some(&json!({"path": "x", "buckets": 0}))).is_error);
        assert!(read_only_call("histogram", Some(&json!({"path": "x", "buckets": 257}))).is_error);
        assert!(
            read_only_call("histogram", Some(&json!({"path": "x", "profile": "huge"}))).is_error
        );
        let ok = read_only_call("budget", Some(&json!({"profile": "lean"})));
        let v: Value = serde_json::from_str(&ok.content[0].text).unwrap();
        assert_eq!(v["total_mb"], 96);
    }

    fn structured_error_code(result: &ToolResult) -> String {
        let v: Value = serde_json::from_str(&result.content[0].text).unwrap_or_else(|e| {
            panic!(
                "error text must be structured JSON: {e}: {}",
                result.content[0].text
            )
        });
        v["schema_version"].as_u64().unwrap();
        v["error"]["code"].as_str().unwrap().to_string()
    }

    #[test]
    fn region_parameter_contract_covers_in_bounds_out_of_bounds_and_missing_region() {
        let dir = temp_dir("region");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        image::RgbImage::from_fn(16, 8, |x, _| {
            image::Rgb(if x < 8 { [220, 30, 30] } else { [30, 30, 220] })
        })
        .save(&a)
        .unwrap();
        let mut b_img = image::RgbImage::from_pixel(16, 8, image::Rgb([0, 0, 0]));
        for (x, _y, px) in b_img.enumerate_pixels_mut() {
            *px = if x < 8 {
                image::Rgb([220, 30, 30])
            } else {
                image::Rgb([30, 30, 220])
            };
        }
        b_img.put_pixel(2, 2, image::Rgb([30, 200, 30]));
        b_img.put_pixel(12, 2, image::Rgb([230, 210, 30]));
        b_img.save(&b).unwrap();

        // Every matching tool exposes the same `region` parameter in its schema.
        let list = tools_list();
        let tools = list["tools"].as_array().unwrap();
        for name in ["compare_images", "pick_color", "histogram", "thumbnail"] {
            let tool = tools.iter().find(|t| t["name"] == name).unwrap();
            assert!(
                tool["inputSchema"]["properties"]["region"].is_object(),
                "{name} must expose a region parameter"
            );
            assert_eq!(
                tool["inputSchema"]["properties"]["region"]["required"],
                json!(["x", "y", "w", "h"])
            );
        }

        let region = json!({"x": 0, "y": 0, "w": 8, "h": 8});

        // compare_images: in-bounds region, missing region, out-of-bounds region.
        let cmp = read_only_call(
            "compare_images",
            Some(&json!({"a": a, "b": b, "region": region})),
        );
        assert!(!cmp.is_error, "{}", cmp.content[0].text);
        let v: Value = serde_json::from_str(&cmp.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["region"], region);
        assert_eq!(v["pixels"]["total_pixels"], 64);
        assert_eq!(v["pixels"]["changed_pixels"], 1);

        let cmp_missing = read_only_call("compare_images", Some(&json!({"a": a, "b": b})));
        assert!(!cmp_missing.is_error, "{}", cmp_missing.content[0].text);
        let v: Value = serde_json::from_str(&cmp_missing.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));
        assert_eq!(v["pixels"]["changed_pixels"], 2);

        let cmp_oob = read_only_call(
            "compare_images",
            Some(&json!({"a": a, "b": b, "region": {"x": 10, "y": 0, "w": 8, "h": 8}})),
        );
        assert!(cmp_oob.is_error);
        assert_eq!(structured_error_code(&cmp_oob), "invalid_argument");

        // pick_color: in-bounds region, point outside region, out-of-bounds, missing region.
        let pick = read_only_call(
            "pick_color",
            Some(&json!({"path": a, "x": 2, "y": 2, "region": region})),
        );
        assert!(!pick.is_error, "{}", pick.content[0].text);
        let v: Value = serde_json::from_str(&pick.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["region"], region);
        assert_eq!(v["r"], 220);

        let pick_missing = read_only_call("pick_color", Some(&json!({"path": a, "x": 12, "y": 2})));
        assert!(!pick_missing.is_error, "{}", pick_missing.content[0].text);
        let v: Value = serde_json::from_str(&pick_missing.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));

        let pick_outside = read_only_call(
            "pick_color",
            Some(&json!({"path": a, "x": 12, "y": 2, "region": region})),
        );
        assert!(pick_outside.is_error);
        assert_eq!(structured_error_code(&pick_outside), "invalid_argument");

        let pick_oob = read_only_call(
            "pick_color",
            Some(&json!({"path": a, "x": 12, "y": 2, "region": {"x": 10, "y": 0, "w": 8, "h": 8}})),
        );
        assert!(pick_oob.is_error);
        assert_eq!(structured_error_code(&pick_oob), "invalid_argument");

        // histogram: in-bounds region, missing region, out-of-bounds/non-positive/malformed.
        let hist = read_only_call("histogram", Some(&json!({"path": a, "region": region})));
        assert!(!hist.is_error, "{}", hist.content[0].text);
        let v: Value = serde_json::from_str(&hist.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["region"], region);
        assert_eq!(v["sampled_pixels"], 64);
        assert_eq!(v["red"][220], 64);

        let hist_missing = read_only_call("histogram", Some(&json!({"path": a})));
        assert!(!hist_missing.is_error, "{}", hist_missing.content[0].text);
        let v: Value = serde_json::from_str(&hist_missing.content[0].text).unwrap();
        assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));
        assert_eq!(v["sampled_pixels"], 128);

        for bad in [
            json!({"x": 10, "y": 0, "w": 8, "h": 8}),
            json!({"x": 0, "y": 0, "w": 0, "h": 8}),
            json!({"x": 0, "y": 0, "w": 8}),
            json!({"x": -1, "y": 0, "w": 8, "h": 8}),
            json!("0,0,8"),
            json!(42),
        ] {
            let out = read_only_call("histogram", Some(&json!({"path": a, "region": bad})));
            assert!(out.is_error, "bad region {bad} must fail");
            assert_eq!(
                structured_error_code(&out),
                "invalid_argument",
                "bad region {bad}"
            );
        }

        // String form is accepted too (same spelling as the CLI flag).
        let hist_str = read_only_call("histogram", Some(&json!({"path": a, "region": "8,0,8,8"})));
        assert!(!hist_str.is_error, "{}", hist_str.content[0].text);
        let v: Value = serde_json::from_str(&hist_str.content[0].text).unwrap();
        assert_eq!(v["region"], json!({"x": 8, "y": 0, "w": 8, "h": 8}));
        assert_eq!(v["blue"][220], 64);

        // thumbnail (write tool): in-bounds region, missing region, out-of-bounds region.
        let perms = Permissions::new(true);
        let out_path = dir.join("right_thumb.png");
        let thumb = call(
            "thumbnail",
            Some(&json!({
                "path": a,
                "size": 8,
                "out": out_path,
                "region": {"x": 8, "y": 0, "w": 8, "h": 8}
            })),
            &perms,
            &Sidecars::default(),
        );
        assert!(!thumb.is_error, "{}", thumb.content[0].text);
        let v: Value = serde_json::from_str(&thumb.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["region"], json!({"x": 8, "y": 0, "w": 8, "h": 8}));
        let written = image::open(&out_path).unwrap().to_rgb8();
        assert_eq!(written.dimensions(), (8, 8));
        assert!(written.pixels().all(|p| p[2] > 170 && p[0] < 90));

        let full_path = dir.join("full_thumb.png");
        let thumb_missing = call(
            "thumbnail",
            Some(&json!({"path": a, "size": 8, "out": full_path})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!thumb_missing.is_error, "{}", thumb_missing.content[0].text);
        let v: Value = serde_json::from_str(&thumb_missing.content[0].text).unwrap();
        assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));

        let oob_path = dir.join("oob_thumb.png");
        let thumb_oob = call(
            "thumbnail",
            Some(&json!({
                "path": a,
                "size": 8,
                "out": oob_path,
                "region": {"x": 10, "y": 0, "w": 8, "h": 8}
            })),
            &perms,
            &Sidecars::default(),
        );
        assert!(thumb_oob.is_error);
        assert_eq!(structured_error_code(&thumb_oob), "invalid_argument");
        assert!(
            !oob_path.exists(),
            "invalid region must not write a thumbnail"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn browse_groups_and_collections_are_index_backed_and_export_is_opt_in() {
        let dir = temp_dir("collections");
        let index_path = dir.join("index.jsonl");
        let one = dir.join("one");
        let two = dir.join("two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let a = one.join("a.png");
        let b = one.join("b.png");
        let c = two.join("a.png");
        for path in [&a, &b, &c] {
            image::RgbImage::from_pixel(6, 4, image::Rgb([10, 20, 30]))
                .save(path)
                .unwrap();
        }
        let original_a = std::fs::read(&a).unwrap();
        let original_b = std::fs::read(&b).unwrap();
        let original_c = std::fs::read(&c).unwrap();

        // Build the index through the same core entry point the CLI uses.
        let mut index = peekaboo_core::Index::new(&index_path);
        let options = peekaboo_core::ScanOptions {
            roots: vec![dir.clone()],
            ..Default::default()
        };
        index.refresh(&options).unwrap();
        let index_arg = index_path.to_string_lossy().into_owned();

        // Grouping is read-only and works without --allow-writes.
        let groups = read_only_call("browse_groups", Some(&json!({"index": index_arg})));
        assert!(!groups.is_error, "{}", groups.content[0].text);
        let v: Value = serde_json::from_str(&groups.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["by"], "directory");
        assert_eq!(v["total"], 3);
        assert_eq!(v["groups"].as_array().unwrap().len(), 2);
        assert_eq!(v["groups"][0]["overlays"]["formats"]["Png"], 2);

        let by_format = read_only_call(
            "browse_groups",
            Some(&json!({"index": index_arg, "by": "format"})),
        );
        assert!(!by_format.is_error, "{}", by_format.content[0].text);
        let v: Value = serde_json::from_str(&by_format.content[0].text).unwrap();
        assert_eq!(v["by"], "format");
        assert_eq!(v["groups"][0]["key"], "Png");
        assert_eq!(v["groups"][0]["count"], 3);

        let bad_axis = read_only_call(
            "browse_groups",
            Some(&json!({"index": index_arg, "by": "bogus"})),
        );
        assert!(bad_axis.is_error);

        // Collection edits require host --allow-writes.
        let denied = read_only_call(
            "collection_edit",
            Some(&json!({
                "index": index_arg,
                "action": "create",
                "name": "fav",
                "paths": [a, c]
            })),
        );
        assert!(denied.is_error);
        assert!(denied.content[0].text.contains("--allow-writes"));
        assert!(
            peekaboo_core::Index::open(&index_path)
                .unwrap()
                .collections()
                .is_empty()
        );

        let perms = Permissions::new(true);
        let created = call(
            "collection_edit",
            Some(&json!({
                "index": index_arg,
                "action": "create",
                "name": "fav",
                "paths": [a, c]
            })),
            &perms,
            &Sidecars::default(),
        );
        assert!(!created.is_error, "{}", created.content[0].text);
        let v: Value = serde_json::from_str(&created.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["action"], "create");
        assert_eq!(v["count"], 2);

        // Read back through the read-only tool.
        let listed = read_only_call("collections", Some(&json!({"index": index_arg})));
        assert!(!listed.is_error, "{}", listed.content[0].text);
        let v: Value = serde_json::from_str(&listed.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["collections"][0]["name"], "fav");
        assert_eq!(v["collections"][0]["count"], 2);

        let shown = read_only_call(
            "collections",
            Some(&json!({"index": index_arg, "name": "fav"})),
        );
        assert!(!shown.is_error, "{}", shown.content[0].text);
        let v: Value = serde_json::from_str(&shown.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["paths"].as_array().unwrap().len(), 2);

        let missing = read_only_call(
            "collections",
            Some(&json!({"index": index_arg, "name": "ghost"})),
        );
        assert!(missing.is_error);
        assert_eq!(structured_error_code(&missing), "invalid_argument");

        // Export is a write tool: refused without --allow-writes, never writes.
        let dest = dir.join("export");
        let denied_export = read_only_call(
            "collection_export",
            Some(&json!({"index": index_arg, "name": "fav", "to": dest})),
        );
        assert!(denied_export.is_error);
        assert!(!dest.exists());

        let exported = call(
            "collection_export",
            Some(&json!({"index": index_arg, "name": "fav", "to": dest})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!exported.is_error, "{}", exported.content[0].text);
        let v: Value = serde_json::from_str(&exported.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["results"].as_array().unwrap().len(), 2);
        assert_eq!(v["results"][0]["status"], "ok");
        // Same-named files from different folders get a deterministic suffix.
        assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), original_a);
        assert_eq!(std::fs::read(dest.join("a-2.png")).unwrap(), original_c);

        // A second export refuses to overwrite; force allows it.
        let again = call(
            "collection_export",
            Some(&json!({"index": index_arg, "name": "fav", "to": dest})),
            &perms,
            &Sidecars::default(),
        );
        assert!(again.is_error);
        let forced = call(
            "collection_export",
            Some(&json!({"index": index_arg, "name": "fav", "to": dest, "force": true})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!forced.is_error, "{}", forced.content[0].text);
        assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), original_a);

        // Delete the collection: only the index changes, every source file stays identical.
        let deleted = call(
            "collection_edit",
            Some(&json!({"index": index_arg, "action": "delete", "name": "fav"})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!deleted.is_error, "{}", deleted.content[0].text);
        let v: Value = serde_json::from_str(&deleted.content[0].text).unwrap();
        assert_eq!(v["changed"], 2);
        assert_eq!(std::fs::read(&a).unwrap(), original_a);
        assert_eq!(std::fs::read(&b).unwrap(), original_b);
        assert_eq!(std::fs::read(&c).unwrap(), original_c);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn decode_image_block(result: &ToolResult) -> image::RgbaImage {
        use base64::Engine;
        assert_eq!(result.content.len(), 2);
        assert_eq!(result.content[0].kind, "text");
        assert_eq!(result.content[1].kind, "image");
        assert_eq!(result.content[1].mime_type, Some("image/png"));
        let png = base64::engine::general_purpose::STANDARD
            .decode(result.content[1].data.as_deref().unwrap())
            .unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8()
    }

    #[test]
    fn view_image_returns_bounded_png_without_writing_to_disk() {
        let dir = temp_dir("view-image");
        let src = dir.join("sample.png");
        image::RgbaImage::from_pixel(40, 20, image::Rgba([12, 34, 56, 255]))
            .save(&src)
            .unwrap();
        let result = read_only_call("view_image", Some(&json!({"path": src, "size": 16})));
        assert!(!result.is_error, "{}", result.content[0].text);
        let meta: Value = serde_json::from_str(&result.content[0].text).unwrap();
        assert_eq!(meta["schema_version"], 1);
        assert_eq!(meta["mimeType"], "image/png");
        assert_eq!(meta["size"], 16);
        let pixels = decode_image_block(&result);
        assert_eq!(pixels.dimensions(), (16, 8));
        assert_eq!(pixels.get_pixel(0, 0).0, [12, 34, 56, 255]);
        // Read-only: no thumbnail or sidecar file created in the directory.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn view_image_respects_max_edge_and_max_bytes_and_region() {
        let dir = temp_dir("view-limits");
        let src = dir.join("sample.png");
        image::RgbaImage::from_pixel(40, 40, image::Rgba([200, 10, 20, 255]))
            .save(&src)
            .unwrap();
        let limits = ImageContentLimits {
            max_edge: 8,
            max_bytes: 1024 * 1024,
        };
        let perms = Permissions::with_limits(false, limits);
        let result = call(
            "view_image",
            Some(&json!({"path": src, "size": 64, "region": {"x": 10, "y": 10, "w": 20, "h": 20}})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!result.is_error, "{}", result.content[0].text);
        let meta: Value = serde_json::from_str(&result.content[0].text).unwrap();
        assert_eq!(meta["size"], 8);
        assert_eq!(decode_image_block(&result).dimensions(), (8, 8));

        let tight = Permissions::with_limits(
            false,
            ImageContentLimits {
                max_edge: 64,
                max_bytes: 16,
            },
        );
        let too_large = call(
            "view_image",
            Some(&json!({"path": src})),
            &tight,
            &Sidecars::default(),
        );
        assert!(too_large.is_error);
        let payload: Value = serde_json::from_str(&too_large.content[0].text).unwrap();
        assert_eq!(payload["error"]["code"], "image_too_large");

        let bad_region = read_only_call(
            "view_image",
            Some(&json!({"path": src, "region": {"x": 0, "y": 0, "w": 999, "h": 1}})),
        );
        assert!(bad_region.is_error);
        let payload: Value = serde_json::from_str(&bad_region.content[0].text).unwrap();
        assert_eq!(payload["error"]["code"], "invalid_argument");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_tools_optionally_return_image_for_visual_verification() {
        let dir = temp_dir("write-verify");
        let src = dir.join("src.png");
        image::RgbaImage::from_pixel(24, 16, image::Rgba([7, 8, 9, 255]))
            .save(&src)
            .unwrap();
        let perms = Permissions::new(true);
        let out = dir.join("out.jpg");
        let converted = call(
            "convert",
            Some(&json!({"path": src, "out": out, "return_image": true})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!converted.is_error, "{}", converted.content[0].text);
        assert_eq!(decode_image_block(&converted).dimensions(), (24, 16));

        let thumb = call(
            "thumbnail",
            Some(&json!({"path": src, "size": 8, "image_content": true})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!thumb.is_error, "{}", thumb.content[0].text);
        assert_eq!(decode_image_block(&thumb).dimensions(), (8, 5));

        // Without --allow-writes, write tools stay denied even when return_image is requested.
        let denied = read_only_call(
            "convert",
            Some(&json!({"path": src, "out": dir.join("denied.jpg"), "return_image": true})),
        );
        assert!(denied.is_error);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn url_argument_returns_structured_unsupported_input_without_download() {
        let result = read_only_call(
            "image_info",
            Some(&json!({"path": "https://example.com/a.png"})),
        );
        assert!(result.is_error);
        let payload: Value = serde_json::from_str(&result.content[0].text).unwrap();
        assert_eq!(payload["error"]["code"], "unsupported_input");
        assert!(
            payload["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--allow-download")
        );
    }

    #[test]
    fn scoped_permissions_filter_tools_list_and_refuse_out_of_scope_writes() {
        let dir = temp_dir("scoped");
        let allowed = dir.join("allowed");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let src = allowed.join("src.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&src)
            .unwrap();

        // Read-only host: no write tools advertised.
        let ro = tools_list_for_permissions(&Permissions::new(false));
        let names: Vec<_> = ro["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"view_image"));
        assert!(!names.contains(&"convert"));
        assert!(!names.contains(&"batch"));

        let perms = Permissions::new(true)
            .with_write_tools(vec!["convert".into()])
            .with_scopes(vec![allowed.clone()]);
        let filtered = tools_list_for_permissions(&perms);
        let names: Vec<_> = filtered["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"convert"));
        assert!(!names.contains(&"batch"));
        assert!(!names.contains(&"thumbnail"));

        // Tool-level deny returns structured write_denied.
        let denied_tool = call(
            "thumbnail",
            Some(&json!({"path": src})),
            &perms,
            &Sidecars::default(),
        );
        assert!(denied_tool.is_error);
        let payload: Value = serde_json::from_str(&denied_tool.content[0].text).unwrap();
        assert_eq!(payload["error"]["code"], "write_denied");

        // Out-of-scope output and traversal are refused.
        for target in [outside.join("out.png"), allowed.join("../outside/out.png")] {
            let denied = call(
                "convert",
                Some(&json!({"path": src, "out": target})),
                &perms,
                &Sidecars::default(),
            );
            assert!(denied.is_error);
            let payload: Value = serde_json::from_str(&denied.content[0].text).unwrap();
            assert_eq!(payload["error"]["code"], "write_denied");
        }
        assert!(!outside.join("out.png").exists());

        // In-scope output succeeds.
        let ok = call(
            "convert",
            Some(&json!({"path": src, "out": allowed.join("ok.png")})),
            &perms,
            &Sidecars::default(),
        );
        assert!(!ok.is_error, "{}", ok.content[0].text);
        assert!(allowed.join("ok.png").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn find_similar_and_find_duplicates_rank_stored_hashes_read_only() {
        let dir = temp_dir("phash-tools");
        let index_path = dir.join("index.jsonl");
        // b and c are byte-identical; a is a distinct horizontal gradient.
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let c = dir.join("c.png");
        let gradient = image::RgbaImage::from_fn(24, 16, |x, _| {
            let v = (255 - x * 255 / 23) as u8;
            image::Rgba([v, v, v, 255])
        });
        gradient.save(&a).unwrap();
        image::RgbImage::from_pixel(12, 10, image::Rgb([40, 50, 60]))
            .save(&b)
            .unwrap();
        image::RgbImage::from_pixel(12, 10, image::Rgb([40, 50, 60]))
            .save(&c)
            .unwrap();

        let mut index = peekaboo_core::Index::new(&index_path);
        index
            .refresh(&peekaboo_core::ScanOptions {
                roots: vec![dir.clone()],
                ..Default::default()
            })
            .unwrap();
        index.compute_perceptual_hashes(peekaboo_core::Profile::Default);
        index.save().unwrap();
        let index_arg = index_path.to_string_lossy().into_owned();

        // find_similar ranks c at distance 0 and never includes the reference.
        let similar = read_only_call(
            "find_similar",
            Some(&json!({"path": b, "index": index_arg, "limit": 5})),
        );
        assert!(!similar.is_error, "{}", similar.content[0].text);
        let v: Value = serde_json::from_str(&similar.content[0].text).unwrap();
        assert_eq!(v["hashed"], 3);
        assert_eq!(v["results"].as_array().unwrap().len(), 2);
        assert_eq!(v["results"][0]["path"], c.to_string_lossy().to_string());
        assert_eq!(v["results"][0]["distance"], 0);

        // Duplicate clusters pair the identical files only.
        let dupes = read_only_call(
            "find_duplicates",
            Some(&json!({"index": index_arg, "max_distance": 4})),
        );
        assert!(!dupes.is_error, "{}", dupes.content[0].text);
        let v: Value = serde_json::from_str(&dupes.content[0].text).unwrap();
        let groups = v["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].as_array().unwrap().len(), 2);

        // Scope filters restrict results to a directory or a collection.
        let scoped = read_only_call(
            "find_similar",
            Some(&json!({
                "path": b,
                "index": index_arg,
                "under": dir.join("no-such-subdir").to_string_lossy()
            })),
        );
        assert!(!scoped.is_error, "{}", scoped.content[0].text);
        let v: Value = serde_json::from_str(&scoped.content[0].text).unwrap();
        assert!(v["results"].as_array().unwrap().is_empty());

        // A collection scope keeps only members; single-member clusters vanish.
        let mut scoped_index = peekaboo_core::Index::open(&index_path).unwrap();
        scoped_index
            .create_collection("solo", vec![a.clone()])
            .unwrap();
        scoped_index.save().unwrap();
        let scoped_dupes = read_only_call(
            "find_duplicates",
            Some(&json!({"index": index_arg, "collection": "solo"})),
        );
        assert!(!scoped_dupes.is_error, "{}", scoped_dupes.content[0].text);
        let v: Value = serde_json::from_str(&scoped_dupes.content[0].text).unwrap();
        assert!(v["groups"].as_array().unwrap().is_empty());

        // Invalid limit / max_distance fail fast; unindexed reference errors.
        assert!(
            read_only_call(
                "find_similar",
                Some(&json!({"path": b, "index": index_arg, "limit": 0}))
            )
            .is_error
        );
        assert!(
            read_only_call(
                "find_duplicates",
                Some(&json!({"index": index_arg, "max_distance": 33}))
            )
            .is_error
        );
        assert!(
            read_only_call(
                "find_similar",
                Some(&json!({"path": dir.join("missing.png"), "index": index_arg}))
            )
            .is_error
        );

        // A missing hash for the reference yields empty results, not an error.
        // Simulate an index without hashes by using a fresh index file.
        let empty_index = dir.join("empty.jsonl");
        let mut empty = peekaboo_core::Index::new(&empty_index);
        empty
            .refresh(&peekaboo_core::ScanOptions {
                roots: vec![dir.clone()],
                ..Default::default()
            })
            .unwrap();
        empty.save().unwrap();
        let blank = read_only_call(
            "find_similar",
            Some(&json!({"path": a, "index": empty_index.to_string_lossy()})),
        );
        assert!(!blank.is_error, "{}", blank.content[0].text);
        let v: Value = serde_json::from_str(&blank.content[0].text).unwrap();
        assert!(v["results"].as_array().unwrap().is_empty());
        assert!(v["hint"].is_string());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn convert_and_thumbnail_expose_metadata_strip_and_icc_options() {
        let dir = temp_dir("meta-mcp");
        let src = dir.join("src.png");
        image::RgbImage::from_fn(16, 16, |x, _| image::Rgb([x as u8, 40, 80]))
            .save(&src)
            .unwrap();

        // Default convert strips metadata and reports it.
        let out = dir.join("out.png");
        let r = call(
            "convert",
            Some(&json!({"path": src, "out": out})),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(!r.is_error, "{}", r.content[0].text);
        let v: Value = serde_json::from_str(&r.content[0].text).unwrap();
        assert_eq!(v["metadata_stripped"].as_bool(), Some(true));
        assert_eq!(v["metadata"], "stripped");

        // Default thumbnail also reports stripped metadata; strip_metadata=false
        // on a source without EXIF fails loudly instead of silently ignoring it.
        let thumb = dir.join("thumb.png");
        let r = call(
            "thumbnail",
            Some(&json!({ "path": src, "out": thumb, "size": 8 })),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(!r.is_error, "{}", r.content[0].text);
        let v: Value = serde_json::from_str(&r.content[0].text).unwrap();
        assert_eq!(v["metadata_stripped"].as_bool(), Some(true));
        let r = call(
            "thumbnail",
            Some(&json!({
                "path": src, "out": dir.join("thumb_keep.png"), "size": 8, "strip_metadata": false
            })),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(r.is_error);

        // keep_icc on a profile-less source fails loudly without producing a file.
        let icc_out = dir.join("icc.png");
        let r = call(
            "convert",
            Some(&json!({"path": src, "out": icc_out, "keep_icc": true})),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(r.is_error);
        assert!(!icc_out.exists());

        // Wrong JSON type for strip_metadata is rejected.
        let r = call(
            "convert",
            Some(&json!({"path": src, "out": dir.join("bad.png"), "strip_metadata": "yes"})),
            &Permissions::new(true),
            &Sidecars::default(),
        );
        assert!(r.is_error);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sidecar_status_reports_all_backends_read_only() {
        let r = read_only_call("sidecar_status", Some(&json!({})));
        assert!(!r.is_error, "{}", r.content[0].text);
        let v: Value = serde_json::from_str(&r.content[0].text).unwrap();
        assert_eq!(v["schema_version"], 1);
        let entries = v["sidecars"].as_array().unwrap();
        assert_eq!(entries.len(), 4);
        let packs: Vec<&str> = entries
            .iter()
            .map(|entry| entry["pack"].as_str().unwrap())
            .collect();
        assert_eq!(packs, ["agent", "retouch", "upscale", "bgremove"]);
        let bg = entries.iter().find(|e| e["pack"] == "bgremove").unwrap();
        assert!(bg["installed"].is_boolean());
        assert!(bg["quarantined"].is_boolean());
        assert!(
            bg["install_hint"]
                .as_str()
                .unwrap()
                .contains("bgremove-rembg")
        );
        assert!(bg["binary_path"].is_null() || bg["binary_path"].is_string());
    }
}
