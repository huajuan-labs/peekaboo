//! Measurement and sampling tools (VIEW-06): ruler, region palette, region statistics and a
//! bounded diff-highlight report/export.
//!
//! All reads are read-only on the source files and honour [`DecodeLimits`] plus the
//! [`QuotaManager`] reservations. PNG and baseline JPEG inputs stream forward in RGBA bands
//! via [`RowStream`]; palette and statistics accumulators are fixed-size so even a full-image
//! request never allocates a full frame. Interlaced PNG / progressive JPEG (and other formats)
//! fall back to `decode_limited` under the active `DecodeLimits`.
//!
//! The optional diff export writes a new PNG through the batch staging path
//! (`create_staging_file` → fsync → rename), refuses to overwrite either input, and requires
//! an explicit `force` flag to replace an existing destination.

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Profile;
use crate::batch::{StagingFile, canonical_path, create_staging_file, finish_staging};
use crate::cache::{RawTileDecoder, TileCache, TileGrid};
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
use crate::inspect::luma_u8;
use crate::quota::{Category, QuotaManager, Reservation};
use crate::region::{Region, RegionError};
use crate::streaming::RowStream;

/// Bits kept per RGB channel when quantising colours for palette extraction (5 bits/channel).
pub const PALETTE_BUCKET_BITS: u32 = 5;
const PALETTE_BUCKET_SHIFT: u32 = 8 - PALETTE_BUCKET_BITS;
const PALETTE_CHANNELS: usize = 1 << PALETTE_BUCKET_BITS;
pub const PALETTE_BUCKETS: usize = PALETTE_CHANNELS * PALETTE_CHANNELS * PALETTE_CHANNELS;
/// Upper bound on colours returned by one palette call.
pub const PALETTE_MAX_TOP_N: usize = 64;
/// Colour used for changed pixels in a diff highlight PNG.
pub const DIFF_HIGHLIGHT_RGBA: [u8; 4] = [255, 48, 48, 255];
/// Factor applied to unchanged pixels in a diff highlight PNG (`/ 4`).
const DIFF_DIM_DIVISOR: u8 = 4;

/// Invalid measurement argument (out-of-bounds point or bad `top_n`). Maps to
/// `invalid_argument` on the CLI and MCP surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasureError {
    message: String,
}

impl MeasureError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        "invalid_argument"
    }
}

impl fmt::Display for MeasureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for MeasureError {}

/// Returns the [`MeasureError`] inside `err`, unwrapping a [`ProfileError`] if present.
pub fn measure_error_of<'a>(err: &'a (dyn Error + 'static)) -> Option<&'a MeasureError> {
    if let Some(measure) = err.downcast_ref::<MeasureError>() {
        return Some(measure);
    }
    if let Some(profile) = err.downcast_ref::<ProfileError>() {
        return measure_error_of(profile.inner.as_ref());
    }
    None
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// Source-pixel coordinate after EXIF orientation normalisation (origin top-left).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

impl Point {
    /// Parses the CLI spelling `X,Y` (whitespace around numbers allowed).
    pub fn parse(text: &str) -> Result<Self, MeasureError> {
        let parts: Vec<&str> = text.split(',').collect();
        if parts.len() != 2 {
            return Err(MeasureError::new(format!(
                "invalid point '{text}' (expected X,Y)"
            )));
        }
        let mut values = [0_i64; 2];
        for (slot, part) in values.iter_mut().zip(parts) {
            *slot = part
                .trim()
                .parse::<i64>()
                .map_err(|_| MeasureError::new(format!("invalid point '{text}' (expected X,Y)")))?;
        }
        if values[0] < 0 || values[1] < 0 {
            return Err(MeasureError::new(format!(
                "point coordinates must be non-negative, got ({}, {})",
                values[0], values[1]
            )));
        }
        let x = u32::try_from(values[0])
            .map_err(|_| MeasureError::new(format!("point x {} exceeds u32 range", values[0])))?;
        let y = u32::try_from(values[1])
            .map_err(|_| MeasureError::new(format!("point y {} exceeds u32 range", values[1])))?;
        Ok(Self { x, y })
    }

    fn validate(&self, width: u32, height: u32) -> Result<(), RegionError> {
        if self.x >= width || self.y >= height {
            return Err(RegionError::new(format!(
                "point ({}, {}) is outside the {width}x{height} image",
                self.x, self.y
            )));
        }
        Ok(())
    }
}

/// Euclidean distance and angle between two source-pixel points on one image.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RulerResult {
    pub from: Point,
    pub to: Point,
    pub dx: i64,
    pub dy: i64,
    /// Pixel distance, rounded to 3 decimals.
    pub distance: f64,
    /// Angle in degrees from the positive x-axis, in `(-180, 180]`, rounded to 3 decimals.
    pub angle_deg: f64,
}

/// Measures the ruler distance and angle between two display-oriented source pixels.
/// Both points must lie inside the image; out-of-bounds points are a structured
/// `invalid_argument` error, never clamped.
pub fn measure_ruler(
    path: &Path,
    from: Point,
    to: Point,
    limits: DecodeLimits,
) -> Result<RulerResult, Box<dyn Error>> {
    let info = inspect_limited(path, limits)?;
    from.validate(info.width, info.height)?;
    to.validate(info.width, info.height)?;
    let dx = i64::from(to.x) - i64::from(from.x);
    let dy = i64::from(to.y) - i64::from(from.y);
    let distance = ((dx as f64).powi(2) + (dy as f64).powi(2)).sqrt();
    let angle_deg = if dx == 0 && dy == 0 {
        0.0
    } else {
        (dy as f64).atan2(dx as f64).to_degrees()
    };
    Ok(RulerResult {
        from,
        to,
        dx,
        dy,
        distance: round3(distance),
        angle_deg: round3(angle_deg),
    })
}

/// [`measure_ruler`] under an explicit memory profile; errors name the profile used.
pub fn measure_ruler_with_profile(
    path: &Path,
    from: Point,
    to: Point,
    profile: Profile,
) -> Result<RulerResult, Box<dyn Error>> {
    measure_ruler(path, from, to, DecodeLimits::for_profile(profile))
        .map_err(|e| ProfileError::wrap(profile, e))
}

/// One quantised colour with its occurrence count in the sampled region.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaletteColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
    pub hex: String,
    pub count: u64,
    pub ratio: f64,
}

/// Top-N colours of a region. Colours are quantised to 5 bits per RGB channel
/// (32,768 fixed buckets) and averaged within each bucket, so memory is bounded regardless
/// of image size.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaletteResult {
    pub region: Region,
    pub total_pixels: u64,
    /// Bits per RGB channel kept in the fixed-size bucket table.
    pub bucket_bits: u32,
    pub top_n: usize,
    pub colors: Vec<PaletteColor>,
    pub peak_bytes: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct PaletteBucket {
    count: u64,
    r_sum: u64,
    g_sum: u64,
    b_sum: u64,
    a_sum: u64,
}

struct PaletteAccumulator {
    buckets: Vec<PaletteBucket>,
    region: Region,
    total_pixels: u64,
    peak_bytes: usize,
    _reservation: Reservation,
}

impl PaletteAccumulator {
    fn new(region: Region, quota: &QuotaManager) -> Result<Self, Box<dyn Error>> {
        let bytes = PALETTE_BUCKETS * std::mem::size_of::<PaletteBucket>();
        let reservation = quota
            .reserve(Category::Misc, bytes)
            .map_err(|e| DecodeError::from_quota(quota, e))?;
        Ok(Self {
            buckets: vec![PaletteBucket::default(); PALETTE_BUCKETS],
            region,
            total_pixels: 0,
            peak_bytes: bytes,
            _reservation: reservation,
        })
    }

    fn push_row(&mut self, row: &[u8]) {
        for px in row.as_chunks::<4>().0 {
            let idx = ((usize::from(px[0] >> PALETTE_BUCKET_SHIFT)) << 10)
                | ((usize::from(px[1] >> PALETTE_BUCKET_SHIFT)) << 5)
                | usize::from(px[2] >> PALETTE_BUCKET_SHIFT);
            let bucket = &mut self.buckets[idx];
            bucket.count += 1;
            bucket.r_sum += u64::from(px[0]);
            bucket.g_sum += u64::from(px[1]);
            bucket.b_sum += u64::from(px[2]);
            bucket.a_sum += u64::from(px[3]);
            self.total_pixels += 1;
        }
    }

    fn finish(self, top_n: usize) -> PaletteResult {
        let mut present: Vec<(usize, &PaletteBucket)> = self
            .buckets
            .iter()
            .enumerate()
            .filter(|(_, bucket)| bucket.count > 0)
            .collect();
        present.sort_by(|(ia, a), (ib, b)| {
            b.count.cmp(&a.count).then_with(|| {
                let hex_a = bucket_hex(a);
                let hex_b = bucket_hex(b);
                hex_a.cmp(&hex_b).then(ia.cmp(ib))
            })
        });
        let colors = present
            .into_iter()
            .take(top_n)
            .map(|(_, bucket)| {
                let (r, g, b, a) = (
                    (bucket.r_sum / bucket.count) as u8,
                    (bucket.g_sum / bucket.count) as u8,
                    (bucket.b_sum / bucket.count) as u8,
                    (bucket.a_sum / bucket.count) as u8,
                );
                PaletteColor {
                    r,
                    g,
                    b,
                    a,
                    hex: format!("#{r:02x}{g:02x}{b:02x}"),
                    count: bucket.count,
                    ratio: round6(bucket.count as f64 / self.total_pixels as f64),
                }
            })
            .collect();
        PaletteResult {
            region: self.region,
            total_pixels: self.total_pixels,
            bucket_bits: PALETTE_BUCKET_BITS,
            top_n,
            colors,
            peak_bytes: self.peak_bytes,
        }
    }
}

fn bucket_hex(bucket: &PaletteBucket) -> String {
    let r = (bucket.r_sum / bucket.count) as u8;
    let g = (bucket.g_sum / bucket.count) as u8;
    let b = (bucket.b_sum / bucket.count) as u8;
    format!("{r:02x}{g:02x}{b:02x}")
}

fn validate_top_n(top_n: usize) -> Result<(), MeasureError> {
    if top_n == 0 || top_n > PALETTE_MAX_TOP_N {
        return Err(MeasureError::new(format!(
            "top_n must be between 1 and {PALETTE_MAX_TOP_N}, got {top_n}"
        )));
    }
    Ok(())
}

/// Statistics of one region: luma mean/median/min/max plus clipping percentages.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RegionStats {
    pub region: Region,
    pub total_pixels: u64,
    /// Mean BT.709 luma in `0..=255`.
    pub luma_mean: f64,
    /// Median BT.709 luma from the 256-bin histogram (lower median on even counts).
    pub luma_median: f64,
    pub luma_min: u8,
    pub luma_max: u8,
    /// Pixels with at least one of R/G/B equal to 0.
    pub clipped_black_pixels: u64,
    /// Pixels with at least one of R/G/B equal to 255.
    pub clipped_white_pixels: u64,
    /// Pixels that are black-clipped or white-clipped.
    pub clipped_pixels: u64,
    /// Percentage of pixels that are clipped (`0..=100`), rounded to 3 decimals.
    pub clipping_percent: f64,
    pub peak_bytes: usize,
}

struct StatsAccumulator {
    luma_hist: [u64; 256],
    luma_sum: u64,
    luma_min: u8,
    luma_max: u8,
    clipped_black: u64,
    clipped_white: u64,
    clipped_union: u64,
    peak_bytes: usize,
}

impl StatsAccumulator {
    fn new(peak_bytes: usize) -> Self {
        Self {
            luma_hist: [0; 256],
            luma_sum: 0,
            luma_min: 255,
            luma_max: 0,
            clipped_black: 0,
            clipped_white: 0,
            clipped_union: 0,
            peak_bytes,
        }
    }

    fn push_row(&mut self, row: &[u8]) {
        for px in row.as_chunks::<4>().0 {
            let (r, g, b) = (px[0], px[1], px[2]);
            let luma = luma_u8(r, g, b);
            self.luma_hist[usize::from(luma)] += 1;
            self.luma_sum += u64::from(luma);
            self.luma_min = self.luma_min.min(luma);
            self.luma_max = self.luma_max.max(luma);
            let black = r == 0 || g == 0 || b == 0;
            let white = r == 255 || g == 255 || b == 255;
            if black {
                self.clipped_black += 1;
            }
            if white {
                self.clipped_white += 1;
            }
            if black || white {
                self.clipped_union += 1;
            }
        }
    }

    fn finish(self, region: Region, mut peak_bytes: usize) -> RegionStats {
        peak_bytes = peak_bytes.max(self.peak_bytes);
        let total = region.area();
        let luma_mean = if total == 0 {
            0.0
        } else {
            round3(self.luma_sum as f64 / total as f64)
        };
        let target = total.div_ceil(2).max(1);
        let mut cumulative = 0_u64;
        let mut luma_median = 0.0;
        for (bin, count) in self.luma_hist.iter().enumerate() {
            cumulative += count;
            if cumulative >= target {
                luma_median = bin as f64;
                break;
            }
        }
        RegionStats {
            region,
            total_pixels: total,
            luma_mean,
            luma_median,
            luma_min: self.luma_min,
            luma_max: self.luma_max,
            clipped_black_pixels: self.clipped_black,
            clipped_white_pixels: self.clipped_white,
            clipped_pixels: self.clipped_union,
            clipping_percent: if total == 0 {
                0.0
            } else {
                round3(self.clipped_union as f64 * 100.0 / total as f64)
            },
            peak_bytes,
        }
    }
}

/// Visits each row of `region` (top-to-bottom, `region.w * 4` bytes per call) from a raw
/// PNG/JPEG file, streaming bands where possible. Returns peak scratch bytes.
fn for_each_region_row_stream(
    path: &Path,
    region: Region,
    limits: DecodeLimits,
    quota: &QuotaManager,
    visit: &mut impl FnMut(&[u8]),
) -> Result<usize, Box<dyn Error>> {
    let info = inspect_limited(path, limits)?;
    region.validate(info.width, info.height)?;
    let row_bytes = region.w as usize * 4;
    limits.check_alloc(row_bytes as u64)?;
    if let Some(mut stream) = RowStream::open(path, limits, quota)? {
        let stream_w = stream.width() as usize;
        let full_row_bytes = stream_w * 4;
        let col_start = region.x as usize * 4;
        let first_row = region.y;
        let last_row = region.y + region.h;
        let mut current_row = 0_u32;
        let mut peak_bytes = 0_usize;
        while current_row < last_row {
            let band = stream.next_band()?.ok_or_else(|| {
                Box::new(DecodeError::Stream(
                    "image stream ended before the region's last row".into(),
                )) as Box<dyn Error>
            })?;
            peak_bytes = peak_bytes.max(band.len());
            let rows = band.len() / full_row_bytes;
            if rows == 0 {
                return Err(Box::new(DecodeError::Stream(
                    "image stream returned zero rows".into(),
                )));
            }
            for r in 0..rows {
                let gy = current_row + r as u32;
                if gy >= first_row && gy < last_row {
                    let start = r * full_row_bytes + col_start;
                    visit(&band[start..start + row_bytes]);
                }
            }
            current_row += rows as u32;
        }
        return Ok(peak_bytes);
    }
    let rgba = decode_limited(path, limits)?.to_rgba8();
    let full_row_bytes = info.width as usize * 4;
    let raw = rgba.as_raw();
    for gy in region.y..region.y + region.h {
        let start = gy as usize * full_row_bytes + region.x as usize * 4;
        visit(&raw[start..start + row_bytes]);
    }
    Ok(raw.len())
}

/// Visits each contiguous RGBA segment of `region` (top-to-bottom, left-to-right) from a
/// prepared tile directory, keeping at most one tile resident in a quota-bounded [`TileCache`]
/// at a time. Segments are zero-copy slices of the resident tile.
fn for_each_region_row_tiles(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    region: Region,
    limits: DecodeLimits,
    quota: &QuotaManager,
    visit: &mut impl FnMut(&[u8]),
) -> Result<usize, Box<dyn Error>> {
    region.validate(grid.image_w, grid.image_h)?;
    let row_bytes = region.w as usize * 4;
    limits.check_alloc(row_bytes as u64)?;
    let mut cache = TileCache::new_with_quota(grid, RawTileDecoder::new(dir), quota_bytes, quota)?;
    let region_right = u64::from(region.x) + u64::from(region.w);
    let region_bottom = u64::from(region.y) + u64::from(region.h);
    let (tx0, ty0, tx1, ty1) = region.covering_tiles(&grid);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            cache.with_tile(tx, ty, |tile| {
                let ix0 = region.x.max(tile.x);
                let iy0 = region.y.max(tile.y);
                let ix1 = (region_right.min(u64::from(tile.x) + u64::from(tile.width))) as u32;
                let iy1 = (region_bottom.min(u64::from(tile.y) + u64::from(tile.height))) as u32;
                if ix0 >= ix1 || iy0 >= iy1 {
                    return;
                }
                let tile_row = tile.width as usize * 4;
                let cols = (ix1 - ix0) as usize * 4;
                let rgba = tile.rgba.as_slice();
                for gy in iy0..iy1 {
                    let src = (gy - tile.y) as usize * tile_row + (ix0 - tile.x) as usize * 4;
                    visit(&rgba[src..src + cols]);
                }
            })?;
            cache.retain_tiles(|_, _| false);
        }
    }
    Ok(cache.peak_bytes.max(row_bytes))
}

/// Extracts the top-N quantised colours of `region` (whole image when `None`) from a raw
/// PNG/JPEG file using bounded streaming bands under `limits` and `quota`.
pub fn palette_region(
    path: &Path,
    region: Option<Region>,
    top_n: usize,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<PaletteResult, Box<dyn Error>> {
    validate_top_n(top_n)?;
    let info = inspect_limited(path, limits)?;
    let eff = region.unwrap_or_else(|| Region::full(info.width, info.height));
    let mut acc = PaletteAccumulator::new(eff, quota)?;
    let mut peak_bytes = for_each_region_row_stream(path, eff, limits, quota, &mut |row| {
        acc.push_row(row);
    })?;
    peak_bytes = peak_bytes.max(acc.peak_bytes);
    let mut result = acc.finish(top_n);
    result.peak_bytes = peak_bytes;
    Ok(result)
}

/// [`palette_region`] under an explicit memory profile; errors name the profile used.
pub fn palette_region_with_profile(
    path: &Path,
    region: Option<Region>,
    top_n: usize,
    profile: Profile,
) -> Result<PaletteResult, Box<dyn Error>> {
    palette_region(
        path,
        region,
        top_n,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

/// [`palette_region`] from a prepared tile directory, reading only covering tiles through
/// a one-tile [`TileCache`] whose cap is also reserved in `quota`.
pub fn palette_tiles(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    region: Region,
    top_n: usize,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<PaletteResult, Box<dyn Error>> {
    validate_top_n(top_n)?;
    let mut acc = PaletteAccumulator::new(region, quota)?;
    let mut peak_bytes =
        for_each_region_row_tiles(dir, grid, quota_bytes, region, limits, quota, &mut |row| {
            acc.push_row(row)
        })?;
    peak_bytes = peak_bytes.max(acc.peak_bytes);
    let mut result = acc.finish(top_n);
    result.peak_bytes = peak_bytes;
    Ok(result)
}

/// Computes mean/median luma, min/max luma and clipping percentage for `region`
/// (whole image when `None`) from a raw PNG/JPEG file using bounded streaming bands.
pub fn region_stats(
    path: &Path,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<RegionStats, Box<dyn Error>> {
    let info = inspect_limited(path, limits)?;
    let eff = region.unwrap_or_else(|| Region::full(info.width, info.height));
    eff.validate(info.width, info.height)?;
    let mut acc = StatsAccumulator::new(0);
    let peak_bytes = for_each_region_row_stream(path, eff, limits, quota, &mut |row| {
        acc.push_row(row);
    })?;
    Ok(acc.finish(eff, peak_bytes))
}

/// [`region_stats`] under an explicit memory profile; errors name the profile used.
pub fn region_stats_with_profile(
    path: &Path,
    region: Option<Region>,
    profile: Profile,
) -> Result<RegionStats, Box<dyn Error>> {
    region_stats(
        path,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

/// [`region_stats`] from a prepared tile directory, reading only covering tiles under
/// a one-tile quota-bounded cache.
pub fn region_stats_tiles(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    region: Region,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<RegionStats, Box<dyn Error>> {
    let mut acc = StatsAccumulator::new(0);
    let peak_bytes =
        for_each_region_row_tiles(dir, grid, quota_bytes, region, limits, quota, &mut |row| {
            acc.push_row(row)
        })?;
    Ok(acc.finish(region, peak_bytes))
}

/// Bounding box and pixel-difference totals of a bounded diff highlight.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffHighlight {
    pub region: Region,
    pub total_pixels: u64,
    pub changed_pixels: u64,
    pub changed_ratio: f64,
    pub max_channel_delta: u8,
    /// Mean absolute RGBA channel delta per pixel (0..=255).
    pub mean_abs_delta: f64,
    /// Bounding box of changed pixels in absolute display-oriented source coordinates;
    /// `None` when the images are identical in the region.
    pub bounding_box: Option<Region>,
    pub peak_bytes: usize,
}

/// Result of [`export_diff_highlight_with_profile`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffExport {
    pub path: PathBuf,
    pub region: Region,
    pub highlight: DiffHighlight,
}

struct DiffAccumulator {
    changed_pixels: u64,
    max_channel_delta: u8,
    delta_sum: u128,
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    origin_x: u32,
    initialized: bool,
}

impl DiffAccumulator {
    fn new(region: Region) -> Self {
        Self {
            changed_pixels: 0,
            max_channel_delta: 0,
            delta_sum: 0,
            min_x: 0,
            min_y: 0,
            max_x: 0,
            max_y: 0,
            origin_x: region.x,
            initialized: false,
        }
    }

    /// Compares one row of `region` against `other`, accumulating stats and optionally
    /// producing a highlight RGBA row (red for changed, dimmed original for unchanged).
    fn push_row(&mut self, a: &[u8], b: &[u8], lx: u32, gy: u32, mut out: Option<&mut [u8]>) {
        for (i, (pa, pb)) in a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0.iter())
            .enumerate()
        {
            let mut differs = false;
            for c in 0..4 {
                let delta = pa[c].abs_diff(pb[c]);
                if delta != 0 {
                    differs = true;
                    self.max_channel_delta = self.max_channel_delta.max(delta);
                    self.delta_sum += u128::from(delta);
                }
            }
            if differs {
                self.changed_pixels += 1;
                let x = self.origin_x + lx + i as u32;
                if !self.initialized {
                    self.min_x = x;
                    self.max_x = x;
                    self.min_y = gy;
                    self.max_y = gy;
                    self.initialized = true;
                } else {
                    self.min_x = self.min_x.min(x);
                    self.max_x = self.max_x.max(x);
                    self.min_y = self.min_y.min(gy);
                    self.max_y = self.max_y.max(gy);
                }
            }
            if let Some(ref mut row) = out {
                let dst = i * 4;
                if differs {
                    row[dst..dst + 4].copy_from_slice(&DIFF_HIGHLIGHT_RGBA);
                } else {
                    row[dst] = pa[0] / DIFF_DIM_DIVISOR;
                    row[dst + 1] = pa[1] / DIFF_DIM_DIVISOR;
                    row[dst + 2] = pa[2] / DIFF_DIM_DIVISOR;
                    row[dst + 3] = 255;
                }
            }
        }
    }

    fn finish(self, region: Region, peak_bytes: usize) -> DiffHighlight {
        let total_pixels = region.area();
        let bounding_box = self.initialized.then(|| Region {
            x: self.min_x,
            y: self.min_y,
            w: self.max_x - self.min_x + 1,
            h: self.max_y - self.min_y + 1,
        });
        DiffHighlight {
            region,
            total_pixels,
            changed_pixels: self.changed_pixels,
            changed_ratio: round6(self.changed_pixels as f64 / total_pixels as f64),
            max_channel_delta: self.max_channel_delta,
            mean_abs_delta: round6(self.delta_sum as f64 / (total_pixels as f64 * 4.0)),
            bounding_box,
            peak_bytes,
        }
    }
}

fn validate_diff_pair(
    a: &Path,
    b: &Path,
    region: Option<Region>,
    limits: DecodeLimits,
) -> Result<Region, Box<dyn Error>> {
    let a_info = inspect_limited(a, limits)?;
    let b_info = inspect_limited(b, limits)?;
    if a_info.width != b_info.width || a_info.height != b_info.height {
        return Err(Box::new(MeasureError::new(format!(
            "diff requires identical dimensions, got {}x{} and {}x{}",
            a_info.width, a_info.height, b_info.width, b_info.height
        ))));
    }
    let eff = region.unwrap_or_else(|| Region::full(a_info.width, a_info.height));
    eff.validate(a_info.width, a_info.height)?;
    Ok(eff)
}

/// Streams a bounded diff highlight of `region` (whole image when `None`) across two images
/// of identical dimensions, reporting the differing-pixel count, bounding box and deltas as
/// JSON without a full-frame allocation. Read-only; export uses
/// [`export_diff_highlight_with_profile`].
pub fn diff_highlight(
    a: &Path,
    b: &Path,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<DiffHighlight, Box<dyn Error>> {
    let eff = validate_diff_pair(a, b, region, limits)?;
    let row_bytes = eff.w as usize * 4;
    limits.check_alloc(row_bytes as u64)?;
    let mut acc = DiffAccumulator::new(eff);
    let stream_a = RowStream::open(a, limits, quota)?;
    let stream_b = RowStream::open(b, limits, quota)?;
    let peak_bytes = match (stream_a, stream_b) {
        (Some(mut sa), Some(mut sb)) => {
            let full_row_bytes = sa.width() as usize * 4;
            let col_start = eff.x as usize * 4;
            let first_row = eff.y;
            let last_row = eff.y + eff.h;
            let mut current_row = 0_u32;
            let mut peak = 0_usize;
            while current_row < last_row {
                let ba = sa.next_band()?.ok_or_else(|| {
                    Box::new(DecodeError::Stream("stream A ended early".into())) as Box<dyn Error>
                })?;
                let bb = sb.next_band()?.ok_or_else(|| {
                    Box::new(DecodeError::Stream("stream B ended early".into())) as Box<dyn Error>
                })?;
                peak = peak.max(ba.len()).max(bb.len());
                let rows = ba.len().min(bb.len()) / full_row_bytes;
                if rows == 0 {
                    return Err(Box::new(DecodeError::Stream(
                        "image stream returned zero rows".into(),
                    )));
                }
                for r in 0..rows {
                    let gy = current_row + r as u32;
                    if gy >= first_row && gy < last_row {
                        let start = r * full_row_bytes + col_start;
                        acc.push_row(
                            &ba[start..start + row_bytes],
                            &bb[start..start + row_bytes],
                            0,
                            gy,
                            None,
                        );
                    }
                }
                current_row += rows as u32;
            }
            peak
        }
        (sa, sb) => {
            drop(sa);
            drop(sb);
            let a_rgba = decode_limited(a, limits)?.to_rgba8();
            let b_rgba = decode_limited(b, limits)?.to_rgba8();
            let full_row_bytes = a_rgba.width() as usize * 4;
            let ra = a_rgba.as_raw();
            let rb = b_rgba.as_raw();
            for gy in eff.y..eff.y + eff.h {
                let start = gy as usize * full_row_bytes + eff.x as usize * 4;
                acc.push_row(
                    &ra[start..start + row_bytes],
                    &rb[start..start + row_bytes],
                    0,
                    gy,
                    None,
                );
            }
            ra.len().max(rb.len())
        }
    };
    Ok(acc.finish(eff, peak_bytes))
}

/// [`diff_highlight`] under an explicit memory profile; errors name the profile used.
pub fn diff_highlight_with_profile(
    a: &Path,
    b: &Path,
    region: Option<Region>,
    profile: Profile,
) -> Result<DiffHighlight, Box<dyn Error>> {
    diff_highlight(
        a,
        b,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

/// Exports a diff-highlight PNG of `region` (whole image when `None`) through the opt-in
/// staging path: writes a hidden sibling staging file, fsyncs it and renames it to `out`.
/// Neither input file is ever opened for writing or replaced; `force` is required to replace
/// an existing destination. Uses `png::Encoder::stream_writer` row-by-row, so no full-frame
/// output buffer is allocated.
pub fn export_diff_highlight_with_profile(
    a: &Path,
    b: &Path,
    out: &Path,
    region: Option<Region>,
    profile: Profile,
    force: bool,
) -> Result<DiffExport, Box<dyn Error>> {
    let limits = DecodeLimits::for_profile(profile);
    let quota = QuotaManager::new(profile);
    let eff = validate_diff_pair(a, b, region, limits)?;
    let a_canon = canonical_path(a).map_err(MeasureError::new)?;
    let b_canon = canonical_path(b).map_err(MeasureError::new)?;
    let out_canon = canonical_path(out).map_err(MeasureError::new)?;
    if out_canon == a_canon || out_canon == b_canon {
        return Err(Box::new(MeasureError::new(
            "refusing to overwrite a diff input file",
        )));
    }
    if out.exists() && !force {
        return Err(Box::new(MeasureError::new(format!(
            "destination already exists: '{}' (use --force to replace)",
            out.display()
        ))));
    }
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }
    let row_bytes = eff.w as usize * 4;
    limits.check_alloc(row_bytes as u64)?;
    let StagingFile {
        path: staged,
        handle,
    } = create_staging_file(out).map_err(MeasureError::new)?;
    let result = (|| -> Result<DiffHighlight, Box<dyn Error>> {
        let mut acc = DiffAccumulator::new(eff);
        let file = File::create(&staged)?;
        let mut encoder = png::Encoder::new(BufWriter::new(file.try_clone()?), eff.w, eff.h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        let mut sw = writer.stream_writer().map_err(|e| e.to_string())?;
        let mut highlight_row = vec![0_u8; row_bytes];
        let stream_a = RowStream::open(a, limits, &quota)?;
        let stream_b = RowStream::open(b, limits, &quota)?;
        let peak_bytes = match (stream_a, stream_b) {
            (Some(mut sa), Some(mut sb)) => {
                let full_row_bytes = sa.width() as usize * 4;
                let col_start = eff.x as usize * 4;
                let first_row = eff.y;
                let last_row = eff.y + eff.h;
                let mut current_row = 0_u32;
                let mut peak = 0_usize;
                while current_row < last_row {
                    let ba = sa.next_band()?.ok_or_else(|| {
                        Box::new(DecodeError::Stream("stream A ended early".into()))
                            as Box<dyn Error>
                    })?;
                    let bb = sb.next_band()?.ok_or_else(|| {
                        Box::new(DecodeError::Stream("stream B ended early".into()))
                            as Box<dyn Error>
                    })?;
                    peak = peak.max(ba.len()).max(bb.len());
                    let rows = ba.len().min(bb.len()) / full_row_bytes;
                    if rows == 0 {
                        return Err(Box::new(DecodeError::Stream(
                            "image stream returned zero rows".into(),
                        )));
                    }
                    for r in 0..rows {
                        let gy = current_row + r as u32;
                        if gy >= first_row && gy < last_row {
                            let start = r * full_row_bytes + col_start;
                            acc.push_row(
                                &ba[start..start + row_bytes],
                                &bb[start..start + row_bytes],
                                0,
                                gy,
                                Some(&mut highlight_row),
                            );
                            sw.write_all(&highlight_row)
                                .map_err(|e| DecodeError::Stream(e.to_string()))?;
                        }
                    }
                    current_row += rows as u32;
                }
                peak
            }
            (sa, sb) => {
                drop(sa);
                drop(sb);
                let a_rgba = decode_limited(a, limits)?.to_rgba8();
                let b_rgba = decode_limited(b, limits)?.to_rgba8();
                let full_row_bytes = a_rgba.width() as usize * 4;
                let ra = a_rgba.as_raw();
                let rb = b_rgba.as_raw();
                for gy in eff.y..eff.y + eff.h {
                    let start = gy as usize * full_row_bytes + eff.x as usize * 4;
                    acc.push_row(
                        &ra[start..start + row_bytes],
                        &rb[start..start + row_bytes],
                        0,
                        gy,
                        Some(&mut highlight_row),
                    );
                    sw.write_all(&highlight_row)
                        .map_err(|e| DecodeError::Stream(e.to_string()))?;
                }
                ra.len().max(rb.len())
            }
        };
        sw.finish()
            .map_err(|e| DecodeError::Stream(e.to_string()))?;
        writer
            .finish()
            .map_err(|e| DecodeError::Stream(e.to_string()))?;
        file.sync_all()?;
        drop(file);
        Ok(acc.finish(eff, peak_bytes))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
        return result.map(|_| unreachable!());
    }
    finish_staging(&staged, handle, out, force).map_err(MeasureError::new)?;
    Ok(DiffExport {
        path: out.to_path_buf(),
        region: eff,
        highlight: result?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::region::region_error_of;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-measure-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path, width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) {
        let mut img = image::RgbaImage::new(width, height);
        for (x, y, px) in img.enumerate_pixels_mut() {
            px.0 = pixel(x, y);
        }
        img.save(path).unwrap();
    }

    #[test]
    fn ruler_reports_distance_angle_and_rejects_out_of_bounds() {
        let dir = temp_dir("ruler");
        let png = dir.join("r.png");
        write_png(&png, 10, 8, |_, _| [0, 0, 0, 255]);
        let limits = DecodeLimits::default();
        let r = measure_ruler(&png, Point { x: 1, y: 1 }, Point { x: 4, y: 5 }, limits).unwrap();
        assert_eq!(r.dx, 3);
        assert_eq!(r.dy, 4);
        assert_eq!(r.distance, 5.0);
        assert_eq!(r.angle_deg, 53.13);

        let zero = measure_ruler(&png, Point { x: 2, y: 2 }, Point { x: 2, y: 2 }, limits).unwrap();
        assert_eq!(zero.distance, 0.0);
        assert_eq!(zero.angle_deg, 0.0);

        let vertical =
            measure_ruler(&png, Point { x: 2, y: 6 }, Point { x: 2, y: 1 }, limits).unwrap();
        assert_eq!(vertical.angle_deg, -90.0);

        let err =
            measure_ruler(&png, Point { x: 0, y: 0 }, Point { x: 10, y: 0 }, limits).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        assert_eq!(Point::parse("-1,2").unwrap_err().code(), "invalid_argument");
        assert_eq!(
            Point::parse("1,2,3").unwrap_err().code(),
            "invalid_argument"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn palette_and_stats_cover_single_pixel_full_image_and_bad_bounds() {
        let dir = temp_dir("palette-stats");
        let png = dir.join("p.png");
        write_png(&png, 6, 4, |x, y| {
            if (x, y) == (0, 0) {
                [0, 0, 0, 255]
            } else if y == 3 {
                [255, 255, 255, 255]
            } else {
                [100, 150, 200, 255]
            }
        });
        let profile = Profile::Default;
        let qm = QuotaManager::new(profile);
        let limits = DecodeLimits::for_profile(profile);

        // Single-pixel region.
        let one = Region {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        };
        let pal = palette_region(&png, Some(one), 4, limits, &qm).unwrap();
        assert_eq!(pal.total_pixels, 1);
        assert_eq!(pal.colors.len(), 1);
        assert_eq!(pal.colors[0].hex, "#000000");
        assert_eq!(pal.colors[0].count, 1);
        let stats = region_stats(&png, Some(one), limits, &qm).unwrap();
        assert_eq!(stats.total_pixels, 1);
        assert_eq!(stats.luma_mean, 0.0);
        assert_eq!(stats.luma_median, 0.0);
        assert_eq!(stats.luma_min, 0);
        assert_eq!(stats.luma_max, 0);
        assert_eq!(stats.clipped_black_pixels, 1);
        assert_eq!(stats.clipping_percent, 100.0);

        // Full image: 6 white pixels clipped, 1 black pixel clipped, 17 unclipped.
        let full = palette_region_with_profile(&png, None, 2, profile).unwrap();
        assert_eq!(full.total_pixels, 24);
        assert_eq!(full.colors.len(), 2);
        assert_eq!(full.colors[0].hex, "#6496c8");
        assert_eq!(full.colors[0].count, 17);
        assert_eq!(full.colors[1].hex, "#ffffff");
        assert_eq!(full.colors[1].count, 6);
        let stats = region_stats_with_profile(&png, None, profile).unwrap();
        assert_eq!(stats.total_pixels, 24);
        assert_eq!(stats.clipped_black_pixels, 1);
        assert_eq!(stats.clipped_white_pixels, 6);
        assert_eq!(stats.clipped_pixels, 7);
        assert_eq!(stats.clipping_percent, 29.167);
        assert!(
            f64::from(stats.luma_min) <= stats.luma_median
                && stats.luma_median <= f64::from(stats.luma_max)
        );
        assert_eq!(qm.used_bytes(Category::Misc), 0);

        // Out-of-bounds and non-positive regions never clamp.
        let oob = Region {
            x: 4,
            y: 0,
            w: 4,
            h: 2,
        };
        let err = palette_region(&png, Some(oob), 4, limits, &qm).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        let err = region_stats(&png, Some(oob), limits, &qm).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        let zero = Region {
            x: 0,
            y: 0,
            w: 0,
            h: 1,
        };
        assert!(palette_region(&png, Some(zero), 4, limits, &qm).is_err());
        assert_eq!(
            measure_error_of(
                palette_region(&png, None, 0, limits, &qm)
                    .unwrap_err()
                    .as_ref()
            )
            .unwrap()
            .code(),
            "invalid_argument"
        );
        assert_eq!(
            measure_error_of(
                palette_region(&png, None, PALETTE_MAX_TOP_N + 1, limits, &qm)
                    .unwrap_err()
                    .as_ref()
            )
            .unwrap()
            .code(),
            "invalid_argument"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn palette_and_stats_from_tiles_read_only_covering_tiles() {
        let dir = temp_dir("tiles");
        let grid = TileGrid::new(8, 8, 4);
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let mut tile = vec![0_u8; 4 * 4 * 4];
                for (i, px) in tile.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let lx = (i % 4) as u32;
                    let ly = (i / 4) as u32;
                    px.copy_from_slice(&[
                        (tx * 64 + lx * 8) as u8,
                        (ty * 64 + ly * 8) as u8,
                        0,
                        255,
                    ]);
                }
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), tile).unwrap();
            }
        }
        let region = Region {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        };
        let quota_bytes = 4 * 4 * 4;
        let qm = QuotaManager::new(Profile::Lean);
        let limits = DecodeLimits::for_profile(Profile::Lean);
        let pal = palette_tiles(&dir, grid, quota_bytes, region, 4, limits, &qm).unwrap();
        assert_eq!(pal.total_pixels, 4);
        assert_eq!(pal.colors.len(), 4);
        let hexes: Vec<&str> = pal.colors.iter().map(|c| c.hex.as_str()).collect();
        assert_eq!(hexes, vec!["#080800", "#081000", "#100800", "#101000"]);
        let stats = region_stats_tiles(&dir, grid, quota_bytes, region, limits, &qm).unwrap();
        assert_eq!(stats.total_pixels, 4);
        assert!(
            f64::from(stats.luma_min) <= stats.luma_median
                && stats.luma_median <= f64::from(stats.luma_max)
        );
        assert!(stats.peak_bytes <= quota_bytes.max(4 * 4));
        assert_eq!(qm.used_bytes(Category::TileCache), 0);

        let oob = Region {
            x: 6,
            y: 6,
            w: 4,
            h: 4,
        };
        let err = palette_tiles(&dir, grid, quota_bytes, oob, 4, limits, &qm).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn diff_highlight_and_export_report_bbox_and_never_touch_inputs() {
        let dir = temp_dir("diff");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let out = dir.join("diff.png");
        write_png(&a, 8, 6, |_, _| [10, 20, 30, 255]);
        write_png(&b, 8, 6, |x, y| {
            if (x, y) == (3, 2) || (x, y) == (5, 4) {
                [250, 20, 30, 255]
            } else {
                [10, 20, 30, 255]
            }
        });
        let a_bytes = std::fs::read(&a).unwrap();
        let b_bytes = std::fs::read(&b).unwrap();
        let profile = Profile::Default;
        let qm = QuotaManager::new(profile);
        let limits = DecodeLimits::for_profile(profile);

        let report = diff_highlight(&a, &b, None, limits, &qm).unwrap();
        assert_eq!(report.changed_pixels, 2);
        assert_eq!(report.total_pixels, 48);
        assert_eq!(report.max_channel_delta, 240);
        assert_eq!(
            report.bounding_box,
            Some(Region {
                x: 3,
                y: 2,
                w: 3,
                h: 3
            })
        );
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), 0);

        let identical = diff_highlight(&a, &a, None, limits, &qm).unwrap();
        assert_eq!(identical.changed_pixels, 0);
        assert_eq!(identical.bounding_box, None);

        let region = Region {
            x: 4,
            y: 3,
            w: 4,
            h: 3,
        };
        let region_report = diff_highlight_with_profile(&a, &b, Some(region), profile).unwrap();
        assert_eq!(region_report.changed_pixels, 1);
        assert_eq!(
            region_report.bounding_box,
            Some(Region {
                x: 5,
                y: 4,
                w: 1,
                h: 1
            })
        );

        let exported =
            export_diff_highlight_with_profile(&a, &b, &out, None, profile, false).unwrap();
        assert_eq!(exported.path, out);
        assert_eq!(exported.highlight.changed_pixels, 2);
        let img = image::open(&out).unwrap().to_rgba8();
        assert_eq!((img.width(), img.height()), (8, 6));
        assert_eq!(img.get_pixel(3, 2).0, DIFF_HIGHLIGHT_RGBA);
        assert_eq!(img.get_pixel(5, 4).0, DIFF_HIGHLIGHT_RGBA);
        assert_eq!(img.get_pixel(0, 0).0, [2, 5, 7, 255]);
        assert_eq!(std::fs::read(&a).unwrap(), a_bytes);
        assert_eq!(std::fs::read(&b).unwrap(), b_bytes);

        // Refuses to overwrite an existing destination without force, and never an input.
        assert!(export_diff_highlight_with_profile(&a, &b, &out, None, profile, false).is_err());
        assert!(export_diff_highlight_with_profile(&a, &b, &a, None, profile, true).is_err());
        assert!(export_diff_highlight_with_profile(&a, &b, &out, None, profile, true).is_ok());

        let different = dir.join("different.png");
        write_png(&different, 8, 5, |_, _| [0, 0, 0, 255]);
        let err = diff_highlight(&a, &different, None, limits, &qm).unwrap_err();
        assert_eq!(
            measure_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        let oob = Region {
            x: 7,
            y: 5,
            w: 2,
            h: 1,
        };
        let err = diff_highlight(&a, &b, Some(oob), limits, &qm).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
