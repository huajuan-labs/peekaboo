//! Headless core for Peekaboo. Must stay free of UI, windowing and networking crates.

pub mod analysis;
pub mod batch;
pub mod browse;
pub mod cache;
pub mod cache_policy;
pub mod color;
pub mod compare_view;
pub mod decode;
pub mod display_color;
pub mod edit;
pub mod exif;
pub mod formats;
pub mod histogram;
pub mod index;
pub mod info_schema;
pub mod ingest;
pub mod inspect;
pub mod measure;
pub mod meta;
pub mod ops;
pub mod phash;
pub mod prefetch;
pub mod prepared;
pub mod quota;
pub mod region;
pub mod render;
pub mod scan;
pub mod sort;
pub mod stream;
pub mod streaming;
pub mod strip;
pub mod thumb;
pub mod view_state;
pub mod viewport;
pub mod watch;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod resample_quality;

pub use analysis::{
    ColorSample, CompareResult, PixelDiff, compare_images, compare_images_region_with_profile,
    compare_images_with_profile, compare_images_with_quota, pick_color,
    pick_color_region_with_color_space, pick_color_region_with_color_space_and_intent,
    pick_color_region_with_profile, pick_color_region_with_quota_and_color_space,
    pick_color_region_with_quota_and_color_space_and_intent, pick_color_with_profile,
    pick_color_with_quota,
};
pub use browse::{
    BrowseContext, BrowseFilter, BrowseGroup, BrowseItem, BrowseModel, BrowseView, DEFAULT_CELL_H,
    DEFAULT_CELL_W, DEFAULT_OVERSCAN_ROWS, columns_for_width,
};
pub use cache::{
    DEFAULT_CACHE_QUOTA_BYTES, RawTileDecoder, RegionDecoder, TileCache, TileData, TileDecoder,
    TileGrid,
};
pub use cache_policy::{
    CACHE_BUDGET_SCHEMA, CacheBudgets, CacheEvictionReport, CacheKind, CachePurge, CacheStats,
    CategoryStats, DEFAULT_INDEX_CAP_BYTES, DEFAULT_THUMBS_CAP_BYTES, DEFAULT_TILE_TTL_SECS,
    DEFAULT_TILES_CAP_BYTES, THUMBS_DIR, cache_root, cache_stats, disk_thumbnail_path,
    enforce_budgets, enforce_tiles_budget, purge_cache, safe_thumb_key, write_disk_thumbnail,
};
pub use color::{
    ColorSpace, IccProfileInfo, MAX_ICC_BYTES, MAX_ICC_TAG_BYTES, SrgbTransform, ToneCurve,
    color_info_from_header, extract_icc_from_header, parse_icc,
};
pub use compare_view::{
    CompareConfig, CompareMode, ComparePanes, ComposeStats, SPLIT_DEFAULT, SPLIT_KEY_STEP,
    clamp_split, compare_panes, compose_in_place, nudge_split, pane_viewport,
    split_fraction_from_x, split_x,
};
pub use decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
pub use display_color::{
    ColorTag, DerivedTileCache, DisplayColorPass, DisplayProfile, HdrMode, RenderingIntent, fnv1a64,
};
pub use edit::{
    ADJUST_MAX, ADJUST_MIN, Adjust, AdjustLut, EditError, EditFrame, EditOp, EditRect, EditStack,
    EditedImage, FlipAxis as EditFlipAxis, MIN_MOSAIC_BLOCK, RedactColor, adjust_lut,
    apply_adjust_rgba, apply_mosaic_rgba, apply_ops_to_rgba, apply_redact_rgba, compose_from_tiles,
};
pub use exif::{ExifData, ExifEntry, read_exif};
pub use formats::{
    FormatCapability, OptionalFormat, format_capabilities, format_capabilities_for_packs,
    formats_for_pack, pack_unavailable_reason, sniff_format, sniff_path,
};
pub use histogram::{
    GUI_HISTOGRAM_MAX_TILES, GUI_HISTOGRAM_STRIDE, HISTOGRAM_BINS, Histogram, histogram_file,
    histogram_file_region_with_color_space, histogram_file_region_with_color_space_and_intent,
    histogram_file_region_with_profile, histogram_file_region_with_quota_and_color_space,
    histogram_file_region_with_quota_and_color_space_and_intent, histogram_file_with_profile,
    histogram_file_with_quota, histogram_file_with_stride, histogram_from_tiles,
    histogram_from_tiles_region, histogram_tiles, histogram_tiles_region, histogram_tiles_sampled,
};
pub use index::{
    Collection, DEFAULT_INDEX_FILE, GROUP_UNKNOWN, GROUP_UNTAGGED, Group, GroupAxis, GroupOverlays,
    GroupReport, INDEX_FORMAT, INDEX_SCHEMA_VERSION, Index, IndexError, IndexRecord, IndexRefresh,
};
pub use info_schema::{
    ColorInfoV1, DimensionsV1, DpiV1, ExifSubsetV1, FingerprintV1, FramesV1,
    IMAGE_INFO_SCHEMA_NAME, IMAGE_INFO_SCHEMA_VERSION, ImageInfoV1, SizeV1, image_info_v1,
    image_info_v1_from_parts, image_info_v1_limited,
};
pub use ingest::{
    CacheEviction, DEFAULT_CACHE_MAX_BYTES, INGEST_TILE_SIZE, IngestCache, IngestFirstFrame,
    PREVIEW_MAX_EDGE, SourceFingerprint, default_cache_root, ingest_first_frame,
    ingest_first_frame_with_preview, ingest_image,
};
pub use inspect::{
    Channel, InspectPixel, InspectPoint, InspectRect, InspectReport, InspectSize,
    MAGNIFIER_CELL_LOGICAL, MAGNIFIER_DEFAULT_SIZE, MAGNIFIER_MAX_SIZE, MAGNIFIER_MIN_SCALE,
    MINIMAP_MAX_EDGE, MagnifierPatch, MinimapLayout, PixelGrid, downscale_rgba,
    inspect_grid_from_file, isolate_pixel, isolate_rect_in_place, isolate_rgba_in_place, luma_u8,
    magnifier_patch, magnifier_window, minimap_layout, normalize_magnifier_side, sample_grid,
    sample_grid_from_overview,
};
pub use measure::{
    DIFF_HIGHLIGHT_RGBA, DiffExport, DiffHighlight, MeasureError, PALETTE_BUCKET_BITS,
    PALETTE_BUCKETS, PALETTE_MAX_TOP_N, PaletteColor, PaletteResult, Point, RegionStats,
    RulerResult, diff_highlight, diff_highlight_with_profile, export_diff_highlight_with_profile,
    measure_error_of, measure_ruler, measure_ruler_with_profile, palette_region,
    palette_region_with_profile, palette_tiles, region_stats, region_stats_tiles,
    region_stats_with_profile,
};
pub use meta::{MetaPolicy, SourceMetadata};
pub use ops::{
    convert_image, convert_image_with_policy, convert_image_with_policy_profile,
    convert_image_with_profile, convert_image_with_quota, rename_image,
};
pub use prefetch::{
    BucketInsert, L1_DWELL, L1_MAX_NEIGHBOURS, L2_DWELL, PREFETCH_PREVIEW_MAX_EDGE, PrefetchBucket,
    PrefetchPlan, PrefetchPolicy, PrefetchTier, TravelDirection, l0_metadata, plan_prefetch,
};
pub use prepared::PreparedImage;
pub use quota::{Category, QuotaError, QuotaManager, Reservation};
pub use region::{
    REGION_ERROR_CODE, Region, RegionError, RegionPixels, read_region_rgba,
    read_region_rgba_with_profile, read_region_tiles, read_region_tiles_with_quota,
    region_error_of,
};
pub use render::{BACKGROUND_RGB, Framebuffer, StagingFrame, TileRef, blit_overview, blit_tile};
pub use scan::{
    ExifSummary, L0Entry, L1_HEADER_BYTES, L1Entry, L2Entry, LayerElapsed, LayeredScan,
    MAX_THUMB_SIZE, ScanEntry, ScanError, ScanEvent, ScanLayer, ScanOptions, ScanReport, ScanStats,
    SkipStats, parse_layers, scan_report,
};
pub use sort::{
    NATURAL_ORDER_ID, SortEntry, SortMode, SortOutcome, compare_entries, natural_compare,
    natural_path_compare, natural_relative_compare, sort_entries,
};
pub use stream::{
    NEIGHBOUR_RADIUS, OVERVIEW_ZOOM_THRESHOLD, PLACEHOLDER_RGB, RenderReport, StreamRenderer,
    StreamStats, TileRenderError,
};
pub use streaming::RowStream;
pub use strip::{
    FolderGroup, StripScan, StripScanStats, ThumbnailCache, ThumbnailCacheStats, ThumbnailStrip,
    is_supported_image_name,
};
pub use thumb::{
    ThumbnailImage, ThumbnailOutcome, default_thumb_path, thumbnail_rgba, thumbnail_rgba_region,
    write_thumbnail, write_thumbnail_region_with_policy, write_thumbnail_region_with_profile,
    write_thumbnail_with_meta, write_thumbnail_with_profile,
};
pub use viewport::{ImageRect, PixelRect, Rotation, Viewport, ZOOM_STEP};

use serde::Serialize;
use std::error::Error;
use std::path::Path;

/// Header-only image metadata. Field names are part of the public JSON contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageInfo {
    pub path: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub color_type: String,
    pub bytes: u64,
}

/// Memory profile: the set of caps the quota manager enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// 96 MB total.
    Lean,
    /// 140 MB total (default).
    #[default]
    Default,
    /// 256 MB total.
    Roomy,
}

impl Profile {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "lean" => Some(Profile::Lean),
            "default" => Some(Profile::Default),
            "roomy" => Some(Profile::Roomy),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Profile::Lean => "lean",
            Profile::Default => "default",
            Profile::Roomy => "roomy",
        }
    }

    /// Profile whose `decode_buffers_mb` matches `limits` (used by legacy limit-based APIs).
    pub fn for_decode_limits(limits: DecodeLimits) -> Self {
        if limits.max_alloc_bytes <= Profile::Lean.budget_decode_mb() * 1024 * 1024 {
            Profile::Lean
        } else if limits.max_alloc_bytes >= Profile::Roomy.budget_decode_mb() * 1024 * 1024 {
            Profile::Roomy
        } else {
            Profile::Default
        }
    }

    fn budget_decode_mb(self) -> u64 {
        u64::from(Budget::for_profile(self).decode_buffers_mb)
    }
}

/// Memory budget policy in MB, enforced by [`QuotaManager`]. Field names are part of the
/// public JSON contract of `peekaboo budget`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Budget {
    pub profile: &'static str,
    pub ui_shell_mb: u32,
    pub framebuffer_mb: u32,
    pub tile_cache_mb: u32,
    pub decode_buffers_mb: u32,
    pub thumbnail_cache_mb: u32,
    pub misc_mb: u32,
    pub total_mb: u32,
    /// Dedicated L1 neighbour-prefetch bucket cap (lean 4 / default 12 / roomy 24 MB).
    /// Accounted separately from `QuotaManager` categories so prefetch never evicts
    /// tile-cache, framebuffer or thumbnail reservations and can be reclaimed in one step.
    pub prefetch_bucket_mb: u32,
    pub note: &'static str,
}

impl Budget {
    /// Caps for one profile. QuotaManager components always sum to `total_mb`; the
    /// dedicated `prefetch_bucket_mb` is accounted separately (M1-34).
    pub fn for_profile(profile: Profile) -> Self {
        let (
            ui_shell_mb,
            framebuffer_mb,
            tile_cache_mb,
            decode_buffers_mb,
            thumbnail_cache_mb,
            misc_mb,
            total_mb,
        ) = match profile {
            Profile::Lean => (24, 8, 32, 16, 8, 8, 96),
            Profile::Default => (32, 12, 48, 24, 12, 12, 140),
            Profile::Roomy => (48, 24, 96, 48, 24, 16, 256),
        };
        Self {
            profile: profile.name(),
            ui_shell_mb,
            framebuffer_mb,
            tile_cache_mb,
            decode_buffers_mb,
            thumbnail_cache_mb,
            misc_mb,
            total_mb,
            prefetch_bucket_mb: PrefetchPolicy::for_profile(profile).bucket_mb,
            note: "Enforced by peekaboo_core::QuotaManager for tracked allocations via RAII reservations: quota-constructed Framebuffer (new_with_quota), StagingFrame (ui_shell category), TileCache::new_with_quota, ThumbnailCache::new_with_quota and streaming decode scratch for profile pixel commands. Reservations check category caps and the profile total; caches evict (LRU) or refuse with a profile-named QuotaError, never swapping. Neighbour prefetch (M1-34) spends only its separate prefetch_bucket_mb reservation and can be reclaimed in one step. Untracked legacy constructors remain bounded per allocation by DecodeLimits.",
        }
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::for_profile(Profile::Default)
    }
}

pub fn color_name(color: image::ColorType) -> &'static str {
    match color {
        image::ColorType::L8 => "L8",
        image::ColorType::La8 => "La8",
        image::ColorType::Rgb8 => "Rgb8",
        image::ColorType::Rgba8 => "Rgba8",
        image::ColorType::L16 => "L16",
        image::ColorType::La16 => "La16",
        image::ColorType::Rgb16 => "Rgb16",
        image::ColorType::Rgba16 => "Rgba16",
        image::ColorType::Rgb32F => "Rgb32F",
        image::ColorType::Rgba32F => "Rgba32F",
        _ => "unknown",
    }
}

/// Reads only the image header; no pixel buffer is decoded. Dimensions are checked against
/// the default [`DecodeLimits`] so crafted headers are rejected.
pub fn inspect(path: &Path) -> Result<ImageInfo, Box<dyn Error>> {
    Ok(inspect_limited(path, DecodeLimits::default())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_components_sum_to_total() {
        let b = Budget::default();
        assert_eq!(
            b.ui_shell_mb
                + b.framebuffer_mb
                + b.tile_cache_mb
                + b.decode_buffers_mb
                + b.thumbnail_cache_mb
                + b.misc_mb,
            b.total_mb
        );
    }
}
