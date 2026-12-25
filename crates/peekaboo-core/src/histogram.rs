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
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
use crate::quota::QuotaManager;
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
}

impl Histogram {
    fn new() -> Self {
        Self {
            bins: HISTOGRAM_BINS,
            sampled_pixels: 0,
            approximate: false,
            red: vec![0; HISTOGRAM_BINS],
            green: vec![0; HISTOGRAM_BINS],
            blue: vec![0; HISTOGRAM_BINS],
            luma: vec![0; HISTOGRAM_BINS],
            peak_bytes: 0,
        }
    }

    /// Accumulates an RGBA band starting at `global_row_start`, sampling global rows and
    /// columns divisible by `stride`.
    fn accumulate_band(&mut self, rgba: &[u8], width: usize, global_row_start: u32, stride: usize) {
        let stride = stride.max(1);
        let band_rows = rgba.len() / (width.max(1) * 4);
        for row in 0..band_rows {
            let gy = global_row_start as usize + row;
            if !gy.is_multiple_of(stride) {
                continue;
            }
            let row_slice = &rgba[row * width * 4..(row + 1) * width * 4];
            for pixel in row_slice.chunks_exact(4).step_by(stride) {
                self.push_pixel(pixel);
            }
        }
    }

    fn push_pixel(&mut self, pixel: &[u8]) {
        let (r, g, b) = (pixel[0], pixel[1], pixel[2]);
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
        for row in (0..height).step_by(stride) {
            for col in (0..width).step_by(stride) {
                let i = (row * width + col) * 4;
                if let Some(pixel) = rgba.get(i..i + 4) {
                    self.push_pixel(pixel);
                }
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
    let mut hist = Histogram::new();
    let (nx, ny) = (cache.grid().tile_count_x(), cache.grid().tile_count_y());
    for ty in 0..ny {
        for tx in 0..nx {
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
    let mut hist = Histogram::new();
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
    histogram_file_with_quota(
        path,
        stride,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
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
    let stride = stride.max(1);
    let info: ImageInfo = inspect_limited(path, limits)?;
    if let Some(mut stream) = RowStream::open(path, limits, quota)? {
        let mut hist = Histogram::new();
        let width = info.width as usize;
        let mut next_row = 0_u32;
        while let Some(band) = stream.next_band()? {
            hist.accumulate_band(band, width, next_row, stride);
            next_row += (band.len() / (width * 4)) as u32;
            hist.peak_bytes = hist.peak_bytes.max(band.len());
        }
        if next_row != info.height {
            return Err(Box::new(DecodeError::Stream(format!(
                "streamed {next_row} rows but header declared {}",
                info.height
            ))));
        }
        hist.approximate = stride > 1;
        return Ok(hist);
    }

    // Interlaced PNG / progressive JPEG fallback: bounded by DecodeLimits, one cached tile.
    let rgba = decode_limited(path, limits)?.to_rgba8();
    let grid = TileGrid::new(info.width, info.height, PROBE_TILE_SIZE);
    let decoder = RegionDecoder::new(info.width, info.height, rgba.into_raw())?;
    let tile_quota = PROBE_TILE_SIZE as usize * PROBE_TILE_SIZE as usize * 4;
    let mut cache = TileCache::new(grid, decoder, tile_quota);
    histogram_from_tiles(&mut cache, stride)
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
}
