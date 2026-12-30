//! Quota-bounded RGB + luma histogram computed from tiles or streaming bands.
//!
//! Prepared tile directories ([`histogram_tiles`]) mmap one tile at a time through
//! [`TileCache::with_tile`], never decoding the original image. Raw PNG/JPEG files
//! ([`histogram_file_with_profile`]) stream bounded RGBA bands via [`RowStream`], reserving
//! band scratch in `Category::DecodeBuffers` and never allocating a full frame. Interlaced
//! PNG / progressive JPEG inputs fall back to `decode_limited` under `DecodeLimits`.

use std::error::Error;
use std::path::Path;

use serde::Serialize;

use crate::ImageInfo;
use crate::Profile;
use crate::analysis::PROBE_TILE_SIZE;
use crate::cache::{RawTileDecoder, RegionDecoder, TileCache, TileDecoder, TileGrid};
use crate::color::{ColorSpace, SrgbTransform, read_header};
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
use crate::display_color::RenderingIntent;
use crate::quota::QuotaManager;
use crate::region::Region;
use crate::streaming::RowStream;

/// Number of bins per channel.
pub const HISTOGRAM_BINS: usize = 256;
/// Maximum number of evenly spaced tiles read by the GUI's approximate histogram
/// ([`histogram_tiles_sampled`]). Keeps mmap page touches and I/O bounded on huge images.
pub const GUI_HISTOGRAM_MAX_TILES: usize = 16;
/// Pixel stride per axis inside each sampled tile for the GUI's approximate histogram.
pub const GUI_HISTOGRAM_STRIDE: usize = 4;

/// 256-bin RGB + luma histogram. Field names are part of the public JSON contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Histogram {
    pub bins: usize,
    /// Region actually sampled, in display-oriented source pixels (whole image by default).
    pub region: Region,
    pub sampled_pixels: u64,
    /// `true` when not every tile or every `stride`-th pixel was visited (e.g. GUI
    /// tile-sampled histogram, or an explicit `stride > 1`); `false` for a full census.
    pub approximate: bool,
    pub red: Vec<u64>,
    pub green: Vec<u64>,
    pub blue: Vec<u64>,
    pub luma: Vec<u64>,
    /// Peak resident bytes in the tile cache (prepared tiles / fallback) or peak RGBA band
    /// bytes (streaming file histogram) while computing the histogram.
    pub peak_bytes: usize,
    /// Colour space of the binned values: `raw` by default, or the normalised space
    /// (`srgb`, `display-p3`, `adobe-rgb`, `rgb-icc`, `unmanaged`) under `--color-space srgb`.
    pub color_space: String,
    /// True when `--color-space srgb` was requested but the profile is unsupported.
    pub color_unmanaged: bool,
}

impl Histogram {
    fn new(region: Region) -> Self {
        Self {
            bins: HISTOGRAM_BINS,
            region,
            sampled_pixels: 0,
            approximate: false,
            red: vec![0; HISTOGRAM_BINS],
            green: vec![0; HISTOGRAM_BINS],
            blue: vec![0; HISTOGRAM_BINS],
            luma: vec![0; HISTOGRAM_BINS],
            peak_bytes: 0,
            color_space: "raw".to_string(),
            color_unmanaged: false,
        }
    }

    /// Accumulates the pixels of an RGBA band starting at `global_row_start` that fall inside
    /// `region`. `stride` subsamples region-local rows and columns (origin at the region's
    /// top-left corner). Returns how many rows of the band lie inside the region.
    #[allow(clippy::too_many_arguments)]
    fn accumulate_region_band(
        &mut self,
        rgba: &[u8],
        width: usize,
        global_row_start: u32,
        stride: usize,
        region: Region,
        transform: Option<&SrgbTransform>,
        intent: RenderingIntent,
    ) -> u32 {
        let stride = stride.max(1);
        let width = width.max(1);
        let band_rows = rgba.len() / (width * 4);
        let region_bottom = u64::from(region.y) + u64::from(region.h);
        let mut rows_in_region = 0_u32;
        for row in 0..band_rows {
            let gy = u64::from(global_row_start) + row as u64;
            if gy < u64::from(region.y) || gy >= region_bottom {
                continue;
            }
            rows_in_region += 1;
            let local_row = (gy - u64::from(region.y)) as usize;
            if !local_row.is_multiple_of(stride) {
                continue;
            }
            let row_slice = &rgba[row * width * 4..(row + 1) * width * 4];
            let start = (region.x as usize).min(width);
            let end = (u64::from(region.x) + u64::from(region.w)).min(width as u64) as usize;
            if start >= end {
                continue;
            }
            // M1-32: accumulate one contiguous row slice with fixed-size RGBA chunks;
            // no per-pixel bounds-checked `get(i..i + 4)` in the inner loop.
            for px in row_slice[start * 4..end * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .step_by(stride)
            {
                self.push_rgba(px, transform, intent);
            }
        }
        rows_in_region
    }

    /// Accumulates the part of a decoded tile that intersects `region`, sampling region-local
    /// rows and columns by `stride`.
    fn accumulate_tile_region(
        &mut self,
        tile: &crate::cache::TileData,
        stride: usize,
        region: Region,
        transform: Option<&SrgbTransform>,
        intent: RenderingIntent,
    ) {
        let stride = stride.max(1);
        let rgba = tile.rgba.as_slice();
        let region_right = u64::from(region.x) + u64::from(region.w);
        let region_bottom = u64::from(region.y) + u64::from(region.h);
        let x0 = region.x.max(tile.x);
        let y0 = region.y.max(tile.y);
        let x1 = region_right
            .min(u64::from(tile.x) + u64::from(tile.width))
            .min(u64::from(u32::MAX)) as u32;
        let y1 = region_bottom
            .min(u64::from(tile.y) + u64::from(tile.height))
            .min(u64::from(u32::MAX)) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Region-local sampling starts at the first column >= x0 with
        // `(gx - region.x) % stride == 0`; from there the sampled columns form a
        // uniform stride over one contiguous slice of each tile row.
        let first_local_col =
            (u64::from(x0) - u64::from(region.x)).div_ceil(stride as u64) as usize * stride;
        let first_gx = u64::from(region.x) + first_local_col as u64;
        if first_gx >= u64::from(x1) {
            return;
        }
        let first_col_in_tile = (first_gx - u64::from(tile.x)) as usize;
        let end_col_in_tile = (u64::from(x1) - u64::from(tile.x)) as usize;
        let tile_w = tile.width as usize;
        let tile_row_bytes = tile_w * 4;
        for gy in y0..y1 {
            let local_row = (gy - region.y) as usize;
            if !local_row.is_multiple_of(stride) {
                continue;
            }
            let row_base = (gy - tile.y) as usize * tile_row_bytes;
            let row_slice = &rgba[row_base + first_col_in_tile * 4..row_base + end_col_in_tile * 4];
            for px in row_slice.as_chunks::<4>().0.iter().step_by(stride) {
                self.push_rgba(px, transform, intent);
            }
        }
    }

    fn push_rgba(
        &mut self,
        pixel: &[u8; 4],
        transform: Option<&SrgbTransform>,
        intent: RenderingIntent,
    ) {
        let (r, g, b) = match transform {
            Some(t) => t.convert_rgba8_with_intent(pixel[0], pixel[1], pixel[2], intent),
            None => (pixel[0], pixel[1], pixel[2]),
        };
        let y = ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000) as u8;
        self.red[usize::from(r)] += 1;
        self.green[usize::from(g)] += 1;
        self.blue[usize::from(b)] += 1;
        self.luma[usize::from(y)] += 1;
        self.sampled_pixels += 1;
    }

    /// Accumulates every `stride`-th pixel in both axes of a `width x height` RGBA tile.
    fn accumulate(&mut self, rgba: &[u8], width: usize, height: usize, stride: usize) {
        let stride = stride.max(1);
        let row_bytes = width.saturating_mul(4);
        if row_bytes == 0 {
            return;
        }
        let max_row = (rgba.len() / row_bytes).min(height);
        for row in (0..max_row).step_by(stride) {
            let start = row * row_bytes;
            let end = (start + row_bytes).min(rgba.len());
            for px in rgba[start..end].as_chunks::<4>().0.iter().step_by(stride) {
                self.push_rgba(px, None, RenderingIntent::RelativeColorimetric);
            }
        }
    }

    /// Sums `bins` channels into `out_bins` equal-width buckets, conserving the total
    /// pixel count in each channel. Returns four vectors of length `out_bins`.
    pub fn buckets(&self, out_bins: usize) -> (Vec<u64>, Vec<u64>, Vec<u64>, Vec<u64>) {
        let out_bins = out_bins.max(1);
        let mut result = (
            vec![0; out_bins],
            vec![0; out_bins],
            vec![0; out_bins],
            vec![0; out_bins],
        );
        for (channel, out) in [
            (&self.red, &mut result.0),
            (&self.green, &mut result.1),
            (&self.blue, &mut result.2),
            (&self.luma, &mut result.3),
        ] {
            for (i, &value) in channel.iter().enumerate() {
                let bucket = i * out_bins / self.bins;
                out[bucket] += value;
            }
        }
        result
    }
}

/// Accumulates a histogram over every tile in `cache`'s grid, fetching one tile at a
/// time and releasing it before the next so residency never exceeds the cache quota.
/// `stride` subsamples pixels within each tile (1 = every pixel).
pub fn histogram_from_tiles<D: TileDecoder>(
    cache: &mut TileCache<D>,
    stride: usize,
) -> Result<Histogram, Box<dyn Error>> {
    let grid = cache.grid();
    histogram_from_tiles_region(cache, stride, Region::full(grid.image_w, grid.image_h))
}

/// Accumulates a histogram over only the tiles intersecting `region`, clipping each tile's
/// contribution to the region rectangle. Untouched tiles are never decoded and each covering
/// tile is released before the next, so residency stays within the cache quota.
pub fn histogram_from_tiles_region<D: TileDecoder>(
    cache: &mut TileCache<D>,
    stride: usize,
    region: Region,
) -> Result<Histogram, Box<dyn Error>> {
    let grid = cache.grid();
    region.validate(grid.image_w, grid.image_h)?;
    let stride = stride.max(1);
    let mut hist = Histogram::new(region);
    let (tx0, ty0, tx1, ty1) = region.covering_tiles(&grid);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            cache.with_tile(tx, ty, |tile| {
                hist.accumulate_tile_region(
                    tile,
                    stride,
                    region,
                    None,
                    RenderingIntent::RelativeColorimetric,
                );
            })?;
            cache.retain_tiles(|_, _| false);
        }
    }
    hist.peak_bytes = cache.peak_bytes;
    hist.approximate = stride > 1;
    Ok(hist)
}

/// Computes a bounded, approximate histogram for GUI display from at most `max_tiles`
/// evenly spaced tiles across the grid (row-major stratified indices `i * total / k`,
/// `k = clamp(max_tiles, 1, total)`), subsampling pixels by `stride` within each tile.
///
/// Only the selected tiles are mmap'd and each is released before reading the next, so
/// cache residency never exceeds one tile's bytes and untouched tiles never fault into
/// `phys_footprint`. `approximate` is `true` unless all tiles were visited with `stride == 1`.
pub fn histogram_tiles_sampled(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    max_tiles: usize,
    stride: usize,
) -> Result<Histogram, Box<dyn Error>> {
    let mut cache = TileCache::new(grid, RawTileDecoder::new(dir), quota_bytes);
    let nx = grid.tile_count_x() as usize;
    let ny = grid.tile_count_y() as usize;
    let total = nx.saturating_mul(ny);
    if total == 0 {
        return Err("tile grid has zero tiles".into());
    }
    let k = max_tiles.clamp(1, total);
    let stride = stride.max(1);
    let mut hist = Histogram::new(Region::full(grid.image_w, grid.image_h));
    for i in 0..k {
        let index = i * total / k;
        let tx = (index % nx) as u32;
        let ty = (index / nx) as u32;
        cache.with_tile(tx, ty, |tile| {
            hist.accumulate(
                tile.rgba.as_slice(),
                tile.width as usize,
                tile.height as usize,
                stride,
            );
        })?;
        cache.retain_tiles(|_, _| false);
    }
    hist.peak_bytes = cache.peak_bytes;
    hist.approximate = k < total || stride > 1;
    Ok(hist)
}

/// Computes a histogram over a prepared tile directory (`tile_{tx}_{ty}.rgba`,
/// `<dir>/` as used by [`crate::PreparedImage`]) without decoding the original image.
///
/// Tiles are mmap'd one at a time through [`RawTileDecoder`] and released after
/// accumulation. `quota_bytes` is the tile-cache quota (one tile requires at least
/// `tile_size² * 4` bytes); `stride` subsamples pixels within each tile (1 = every pixel).
/// This is the GUI path: the histogram stays inside the memory profile's tile-cache cap.
pub fn histogram_tiles(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    stride: usize,
) -> Result<Histogram, Box<dyn Error>> {
    let mut cache = TileCache::new(grid, RawTileDecoder::new(dir), quota_bytes);
    histogram_from_tiles(&mut cache, stride)
}

/// [`histogram_tiles`] restricted to `region`: only the covering tiles are mapped and read.
pub fn histogram_tiles_region(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    stride: usize,
    region: Region,
) -> Result<Histogram, Box<dyn Error>> {
    let mut cache = TileCache::new(grid, RawTileDecoder::new(dir), quota_bytes);
    histogram_from_tiles_region(&mut cache, stride, region)
}

/// Computes a full-resolution histogram of a PNG/JPEG file under the default profile.
/// Streams bands without full-frame allocation for non-interlaced PNG and baseline JPEG.
pub fn histogram_file(path: &Path) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_with_stride(path, 1)
}

/// Same as [`histogram_file`], subsampling every `stride`-th pixel in each axis.
pub fn histogram_file_with_stride(path: &Path, stride: usize) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_with_quota(
        path,
        stride,
        DecodeLimits::default(),
        &QuotaManager::new(Profile::Default),
    )
}

/// [`histogram_file`] under an explicit memory profile; errors name the profile used.
pub fn histogram_file_with_profile(
    path: &Path,
    stride: usize,
    profile: Profile,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_profile(path, stride, None, profile)
}

/// [`histogram_file_with_profile`] restricted to `region` (whole image when `None`).
/// The region is validated against display dimensions; out-of-bounds regions fail with a
/// structured `invalid_argument` [`crate::RegionError`] and are never clamped.
pub fn histogram_file_region_with_profile(
    path: &Path,
    stride: usize,
    region: Option<Region>,
    profile: Profile,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_color_space(path, stride, region, profile, ColorSpace::Raw)
}

/// [`histogram_file_region_with_profile`] with explicit `color_space` (`raw` or `srgb`, M3-04).
pub fn histogram_file_region_with_color_space(
    path: &Path,
    stride: usize,
    region: Option<Region>,
    profile: Profile,
    color_space: ColorSpace,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_color_space_and_intent(
        path,
        stride,
        region,
        profile,
        color_space,
        RenderingIntent::RelativeColorimetric,
    )
}

/// [`histogram_file_region_with_color_space`] with an explicit rendering intent (M3-11).
pub fn histogram_file_region_with_color_space_and_intent(
    path: &Path,
    stride: usize,
    region: Option<Region>,
    profile: Profile,
    color_space: ColorSpace,
    intent: RenderingIntent,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_quota_and_color_space_and_intent(
        path,
        stride,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
        color_space,
        intent,
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

/// [`histogram_file`] sharing a caller-supplied [`QuotaManager`] for band scratch reservations.
pub fn histogram_file_with_quota(
    path: &Path,
    stride: usize,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_quota(path, stride, None, limits, quota)
}

/// [`histogram_file_with_quota`] restricted to `region` (whole image when `None`).
///
/// Streaming reads skip rows before the region and stop after its last row; only the region's
/// columns are accumulated. `stride` subsamples region-local rows and columns.
pub fn histogram_file_region_with_quota(
    path: &Path,
    stride: usize,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_quota_and_color_space(
        path,
        stride,
        region,
        limits,
        quota,
        ColorSpace::Raw,
    )
}

/// [`histogram_file_region_with_quota`] with explicit `color_space` (M3-04).
pub fn histogram_file_region_with_quota_and_color_space(
    path: &Path,
    stride: usize,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
    color_space: ColorSpace,
) -> Result<Histogram, Box<dyn Error>> {
    histogram_file_region_with_quota_and_color_space_and_intent(
        path,
        stride,
        region,
        limits,
        quota,
        color_space,
        RenderingIntent::RelativeColorimetric,
    )
}

/// [`histogram_file_region_with_quota_and_color_space`] with an explicit rendering intent (M3-11).
pub fn histogram_file_region_with_quota_and_color_space_and_intent(
    path: &Path,
    stride: usize,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
    color_space: ColorSpace,
    intent: RenderingIntent,
) -> Result<Histogram, Box<dyn Error>> {
    let stride = stride.max(1);
    let transform = match color_space {
        ColorSpace::Raw => None,
        ColorSpace::Srgb => read_header(path).map(|header| SrgbTransform::from_header(&header)),
    };
    let info: ImageInfo = inspect_limited(path, limits)?;
    let eff = region.unwrap_or_else(|| Region::full(info.width, info.height));
    eff.validate(info.width, info.height)?;
    if let Some(mut stream) = RowStream::open(path, limits, quota)? {
        let mut hist = Histogram::new(eff);
        if let Some(t) = &transform {
            hist.color_space = match color_space {
                ColorSpace::Raw => "raw".to_string(),
                ColorSpace::Srgb => t.color_space.clone(),
            };
            hist.color_unmanaged = t.color_unmanaged;
        }
        let width = info.width as usize;
        let row_bytes = width * 4;
        let region_bottom = u64::from(eff.y) + u64::from(eff.h);
        let mut next_row = 0_u32;
        let mut region_rows = 0_u64;
        while let Some(band) = stream.next_band()? {
            let band_rows = band.len() / row_bytes;
            region_rows += u64::from(hist.accumulate_region_band(
                band,
                width,
                next_row,
                stride,
                eff,
                transform.as_ref(),
                intent,
            ));
            hist.peak_bytes = hist.peak_bytes.max(band.len());
            next_row += band_rows as u32;
            if u64::from(next_row) >= region_bottom {
                break;
            }
        }
        if region_rows != u64::from(eff.h) {
            return Err(Box::new(DecodeError::Stream(format!(
                "streamed {region_rows} rows of the region but expected {}",
                eff.h
            ))));
        }
        hist.approximate = stride > 1;
        return Ok(hist);
    }

    // Interlaced PNG / progressive JPEG fallback: bounded by DecodeLimits, one cached tile.
    let mut rgba = decode_limited(path, limits)?.to_rgba8();
    if let Some(t) = &transform {
        for px in rgba.as_mut().as_chunks_mut::<4>().0 {
            let (r, g, b) = t.convert_rgba8_with_intent(px[0], px[1], px[2], intent);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }
    let grid = TileGrid::new(info.width, info.height, PROBE_TILE_SIZE);
    let decoder = RegionDecoder::new(info.width, info.height, rgba.into_raw())?;
    let tile_quota = PROBE_TILE_SIZE as usize * PROBE_TILE_SIZE as usize * 4;
    let mut cache = TileCache::new(grid, decoder, tile_quota);
    let mut hist = histogram_from_tiles_region(&mut cache, stride, eff)?;
    if let Some(t) = &transform {
        hist.color_space = match color_space {
            ColorSpace::Raw => "raw".to_string(),
            ColorSpace::Srgb => t.color_space.clone(),
        };
        hist.color_unmanaged = t.color_unmanaged;
    }
    Ok(hist)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::RawTileDecoder;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-hist-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn histogram_file_counts_channels_and_respects_quota() {
        let dir = temp_dir("file");
        let png = dir.join("two.png");
        let mut img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 30, 255]));
        img.put_pixel(0, 0, image::Rgba([250, 0, 100, 255]));
        img.save(&png).unwrap();

        let hist = histogram_file(&png).unwrap();
        assert_eq!(hist.bins, 256);
        assert_eq!(hist.sampled_pixels, 64);
        assert_eq!(hist.red[10], 63);
        assert_eq!(hist.red[250], 1);
        assert_eq!(hist.green[200], 63);
        assert_eq!(hist.green[0], 1);
        assert_eq!(hist.blue[30], 63);
        assert_eq!(hist.blue[100], 1);
        assert_eq!(hist.luma.iter().sum::<u64>(), 64);
        assert!(hist.peak_bytes <= PROBE_TILE_SIZE as usize * PROBE_TILE_SIZE as usize * 4);
        let (r, g, b, y) = hist.buckets(4);
        assert_eq!(r.len(), 4);
        assert_eq!(r.iter().sum::<u64>(), 63 + 1);
        assert_eq!(g.len(), 4);
        assert_eq!(b.len(), 4);
        assert_eq!(y.iter().sum::<u64>(), 64);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn histogram_from_prepared_tiles_releases_tiles_between_reads() {
        let dir = temp_dir("tiles");
        let grid = TileGrid::new(16, 16, 8);
        for ty in 0..grid.tile_count_y() {
            for tx in 0..grid.tile_count_x() {
                let mut tile = vec![0u8; 8 * 8 * 4];
                for px in tile.as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&[120, 60, 240, 255]);
                }
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), tile).unwrap();
            }
        }
        let quota = 8 * 8 * 4; // exactly one tile
        let mut cache = TileCache::new(grid, RawTileDecoder::new(&dir), quota);
        let hist = histogram_from_tiles(&mut cache, 1).unwrap();
        assert_eq!(hist.sampled_pixels, 256);
        assert_eq!(hist.red[120], 256);
        assert_eq!(hist.green[60], 256);
        assert_eq!(hist.blue[240], 256);
        assert!(hist.peak_bytes <= quota);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn histogram_tiles_uses_mapped_tiles_and_handles_edge_tiles() {
        let dir = temp_dir("prepared");
        // 10x12 image with 8x8 tiles: four tiles, three of them smaller than 8x8.
        let grid = TileGrid::new(10, 12, 8);
        for ty in 0..grid.tile_count_y() {
            for tx in 0..grid.tile_count_x() {
                let (w, h) = grid.tile_dims(tx, ty);
                let mut tile = vec![0u8; (w * h * 4) as usize];
                for px in tile.as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&[tx as u8 * 50, ty as u8 * 60, 255, 255]);
                }
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), tile).unwrap();
            }
        }
        let quota = 8 * 8 * 4; // one full tile; the cache may never hold more
        let hist = histogram_tiles(&dir, grid, quota, 1).unwrap();
        assert_eq!(hist.sampled_pixels, 120);
        assert_eq!(hist.red[0], 96); // tx = 0: 8*12 pixels
        assert_eq!(hist.red[50], 24); // tx = 1: 2*12 pixels
        assert_eq!(hist.green[0], 80); // ty = 0: 10*8 pixels
        assert_eq!(hist.green[60], 40); // ty = 1: 10*4 pixels
        assert_eq!(hist.blue[255], 120);
        assert!(hist.peak_bytes <= quota);
        assert_eq!(hist.buckets(1).3, vec![120]);

        // Missing tile files surface as an error rather than a partial histogram.
        std::fs::remove_file(dir.join("tile_1_1.rgba")).unwrap();
        assert!(histogram_tiles(&dir, grid, quota, 1).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn histogram_stride_subsamples_without_changing_the_channel_contract() {
        let dir = temp_dir("stride");
        let png = dir.join("gradient.png");
        let mut img = image::RgbaImage::new(16, 8);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([x as u8 * 16, y as u8 * 32, 7, 255]);
        }
        img.save(&png).unwrap();

        let full = histogram_file(&png).unwrap();
        assert_eq!(full.sampled_pixels, 128);
        let sub = histogram_file_with_stride(&png, 2).unwrap();
        assert_eq!(sub.sampled_pixels, 32);
        assert_eq!(sub.red[0], 4); // x = 0, 2, 4, 6 across 8 rows
        assert_eq!(sub.green[0], 8); // y = 0 across 8 sampled cols
        assert_eq!(sub.green[64], 8);
        assert_eq!(sub.blue[7], 32);
        assert!(!full.approximate);
        assert!(sub.approximate);
        assert!(sub.peak_bytes <= PROBE_TILE_SIZE as usize * PROBE_TILE_SIZE as usize * 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sampled_tiles_histogram_reads_only_bounded_spread_subset() {
        let dir = temp_dir("sampled");
        // 64x64 px in 8x8 tiles -> 8x8 = 64 tiles, each a distinct flat colour.
        let grid = TileGrid::new(64, 64, 8);
        for ty in 0..grid.tile_count_y() {
            for tx in 0..grid.tile_count_x() {
                let value = (ty * 8 + tx) as u8;
                let tile = vec![value; 8 * 8 * 4];
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), tile).unwrap();
            }
        }
        let quota = 8 * 8 * 4; // one tile resident at a time

        // k = 8 of 64 tiles, stride 2: keep ONLY the 8 expected tile files; if the sampler
        // touches any other tile it must fail with a missing-file error.
        let expected: Vec<usize> = (0..8).map(|i| i * 64 / 8).collect();
        for ty in 0..8_u32 {
            for tx in 0..8_u32 {
                let idx = (ty * 8 + tx) as usize;
                if !expected.contains(&idx) {
                    std::fs::remove_file(dir.join(format!("tile_{tx}_{ty}.rgba"))).unwrap();
                }
            }
        }
        let hist = histogram_tiles_sampled(&dir, grid, quota, 8, 2).unwrap();
        assert!(hist.approximate);
        assert!(hist.peak_bytes <= quota);
        // Each 8x8 tile sampled with stride 2 contributes 4x4 = 16 pixels.
        assert_eq!(hist.sampled_pixels, 8 * 16);
        assert_eq!(hist.red.iter().sum::<u64>(), hist.sampled_pixels);
        assert_eq!(hist.luma.iter().sum::<u64>(), hist.sampled_pixels);
        let red_sum: u64 = hist.red.iter().enumerate().map(|(v, n)| v as u64 * n).sum();
        let expected_sum: u64 = expected.iter().map(|&i| i as u64 * 16).sum();
        assert_eq!(
            red_sum, expected_sum,
            "stratified indices must be evenly spread"
        );

        // With all 64 tiles present, k >= total and stride = 1 is an exact full census.
        for ty in 0..8_u32 {
            for tx in 0..8_u32 {
                let value = (ty * 8 + tx) as u8;
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), vec![value; 256]).unwrap();
            }
        }
        let exact = histogram_tiles_sampled(&dir, grid, quota, 64, 1).unwrap();
        assert!(!exact.approximate);
        assert_eq!(exact.sampled_pixels, 64 * 64);
        assert_eq!(
            exact,
            histogram_from_tiles(
                &mut TileCache::new(grid, RawTileDecoder::new(&dir), quota),
                1,
            )
            .unwrap()
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gui_sampled_defaults_stay_well_below_one_percent_of_50mp() {
        // 8688x5792 in 512px tiles (17x12 = 204 tiles): 16 tiles at stride 4 sample ~262k px.
        let grid = TileGrid::new(8688, 5792, 512);
        assert_eq!(grid.tile_count(), 204);
        let max_sampled = (GUI_HISTOGRAM_MAX_TILES as u64)
            * (512_u64.div_ceil(GUI_HISTOGRAM_STRIDE as u64)).pow(2);
        assert_eq!(max_sampled, 262_144);
        let total_pixels = u64::from(grid.image_w) * u64::from(grid.image_h);
        assert!(max_sampled < total_pixels / 100); // < 1% of 50 MP pixels
    }

    #[test]
    fn region_histogram_limits_counts_reports_region_and_rejects_bad_bounds() {
        let dir = temp_dir("region");
        let png = dir.join("gradient.png");
        let mut img = image::RgbaImage::new(16, 8);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([x as u8 * 10, y as u8 * 20, 7, 255]);
        }
        img.save(&png).unwrap();

        let region = Region {
            x: 4,
            y: 2,
            w: 6,
            h: 3,
        };
        let hist =
            histogram_file_region_with_profile(&png, 1, Some(region), crate::Profile::Default)
                .unwrap();
        assert_eq!(hist.region, region);
        assert_eq!(hist.sampled_pixels, 18);
        assert!(!hist.approximate);
        assert_eq!(hist.red.iter().sum::<u64>(), 18);
        assert_eq!(hist.green.iter().sum::<u64>(), 18);
        assert_eq!(hist.blue[7], 18);
        // Rows 2..5, columns 4..10: each sampled column value appears in all 3 rows.
        assert_eq!(hist.red[40], 3);
        assert_eq!(hist.red[50], 3);
        assert_eq!(hist.red[60], 3);
        assert_eq!(hist.red[90], 3);
        assert_eq!(hist.red[30], 0);
        assert_eq!(hist.green[40], 6); // y=2 -> 2*20
        assert_eq!(hist.green[60], 6); // y=3
        assert_eq!(hist.green[80], 6); // y=4

        // Stride is region-local: rows 0 and 2 of the region, columns 0, 2, 4 -> 6 pixels.
        let sub =
            histogram_file_region_with_profile(&png, 2, Some(region), crate::Profile::Default)
                .unwrap();
        assert!(sub.approximate);
        assert_eq!(sub.sampled_pixels, 6);
        assert_eq!(sub.red.iter().sum::<u64>(), 6);
        assert_eq!(sub.red[40], 2); // local col 0 -> x=4, rows y=2 and y=4
        assert_eq!(sub.red[60], 2); // local col 2 -> x=6
        assert_eq!(sub.red[80], 2); // local col 4 -> x=8

        // Missing region means the whole image is reported as the region used.
        let full =
            histogram_file_region_with_profile(&png, 1, None, crate::Profile::Default).unwrap();
        assert_eq!(full.region, Region::full(16, 8));
        assert_eq!(full.sampled_pixels, 128);

        // Out-of-bounds and non-positive regions are structured invalid_argument errors.
        let oob = Region {
            x: 12,
            y: 0,
            w: 5,
            h: 4,
        };
        let err = histogram_file_region_with_profile(&png, 1, Some(oob), crate::Profile::Default)
            .unwrap_err();
        assert_eq!(
            crate::region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        let zero = Region {
            x: 0,
            y: 0,
            w: 0,
            h: 4,
        };
        let err = histogram_file_region_with_profile(&png, 1, Some(zero), crate::Profile::Default)
            .unwrap_err();
        assert_eq!(
            crate::region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn region_tile_histogram_reads_only_covering_tiles_and_stays_within_profile_on_50mp() {
        use crate::cache::{TileData, TileDecoder, TilePixels};
        use std::cell::RefCell;
        use std::io;
        use std::rc::Rc;

        #[derive(Clone)]
        struct CountingDecoder {
            requests: Rc<RefCell<Vec<(u32, u32)>>>,
        }

        impl TileDecoder for CountingDecoder {
            fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
                self.requests.borrow_mut().push((tx, ty));
                let (x, y) = grid.tile_origin(tx, ty);
                let (w, h) = grid.tile_dims(tx, ty);
                Ok(TileData {
                    x,
                    y,
                    width: w,
                    height: h,
                    rgba: TilePixels::Owned(vec![120; w as usize * h as usize * 4]),
                })
            }
        }

        let grid = TileGrid::new(8688, 5792, 512); // 50 MP, 17 x 12 = 204 tiles
        assert_eq!(grid.tile_count(), 204);
        let region = Region {
            x: 7000,
            y: 4000,
            w: 1000,
            h: 800,
        };
        let quota = 512 * 512 * 4; // exactly one full tile (1 MiB)
        let requests = Rc::new(RefCell::new(Vec::new()));
        let decoder = CountingDecoder {
            requests: Rc::clone(&requests),
        };
        let qm = QuotaManager::new(crate::Profile::Lean);
        let mut cache = TileCache::new_with_quota(grid, decoder, quota, &qm).unwrap();
        let hist = histogram_from_tiles_region(&mut cache, 1, region).unwrap();
        let mut touched = requests.borrow().clone();
        touched.sort_unstable();
        let expected: Vec<(u32, u32)> = (13..=15)
            .flat_map(|tx| (7..=9).map(move |ty| (tx, ty)))
            .collect();
        let mut expected_sorted = expected.clone();
        expected_sorted.sort_unstable();
        assert_eq!(
            touched, expected_sorted,
            "only covering tiles may be decoded"
        );
        assert_eq!(hist.region, region);
        assert_eq!(hist.sampled_pixels, 1000 * 800);
        assert_eq!(hist.red[120], 1000 * 800);
        assert!(!hist.approximate);
        assert!(hist.peak_bytes <= quota);
        assert!(cache.peak_bytes <= quota);
        assert!(
            qm.used_bytes(crate::Category::TileCache) <= qm.cap_bytes(crate::Category::TileCache)
        );
        drop(cache);
        assert_eq!(qm.used_bytes(crate::Category::TileCache), 0);
    }
}
