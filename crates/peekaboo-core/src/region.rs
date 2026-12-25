//! Region-of-interest (ROI) reads shared by the CLI and MCP surfaces.
//!
//! A [`Region`] is expressed in source-image pixels after EXIF orientation normalisation
//! (origin top-left, `x` right, `y` down), matching the view-state contract in
//! `docs/VIEWING.md` §4.2. Regions are validated against the display dimensions before any
//! pixel is decoded: non-positive sizes, negative origins, integer overflow and
//! out-of-bounds rectangles all fail with [`RegionError`] (machine code
//! `invalid_argument`) and are never silently clamped.
//!
//! Two read paths exist:
//! - [`read_region_tiles`] reads only the prepared tiles that intersect the region through a
//!   one-tile [`TileCache`], so untouched tile files are never mapped or decoded.
//! - [`read_region_rgba`] streams raw PNG / baseline JPEG bands up to the region's last row
//!   and copies only the covering columns, reserving band scratch in `QuotaManager`.

use std::error::Error;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Profile;
use crate::cache::{RawTileDecoder, TileCache, TileGrid};
use crate::decode::{DecodeError, DecodeLimits, ProfileError, decode_limited, inspect_limited};
use crate::quota::QuotaManager;
use crate::streaming::RowStream;

/// Machine-readable error code reported for invalid, non-positive or out-of-bounds regions.
pub const REGION_ERROR_CODE: &str = "invalid_argument";

/// Invalid region argument or out-of-bounds region. Maps to the structured
/// `invalid_argument` error code on the CLI and MCP surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionError {
    message: String,
}

impl RegionError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// Stable machine-readable code (`invalid_argument`).
    pub fn code(&self) -> &'static str {
        REGION_ERROR_CODE
    }
}

impl fmt::Display for RegionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for RegionError {}

/// Returns the [`RegionError`] inside `err`, unwrapping a [`ProfileError`] if present.
pub fn region_error_of<'a>(err: &'a (dyn Error + 'static)) -> Option<&'a RegionError> {
    if let Some(region) = err.downcast_ref::<RegionError>() {
        return Some(region);
    }
    if let Some(profile) = err.downcast_ref::<ProfileError>() {
        return region_error_of(profile.inner.as_ref());
    }
    None
}

/// Axis-aligned pixel rectangle in display-oriented source-image coordinates.
///
/// Field names (`x`, `y`, `w`, `h`) are part of the public JSON contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Region {
    /// Builds a region from signed integers, rejecting negative origins and non-positive
    /// sizes with an `invalid_argument` [`RegionError`].
    pub fn new(x: i64, y: i64, w: i64, h: i64) -> Result<Self, RegionError> {
        if x < 0 || y < 0 {
            return Err(RegionError::new(format!(
                "region origin must be non-negative, got x={x} y={y}"
            )));
        }
        if w < 1 || h < 1 {
            return Err(RegionError::new(format!(
                "region width and height must be at least 1, got w={w} h={h}"
            )));
        }
        let to_u32 = |value: i64, name: &str| {
            u32::try_from(value)
                .map_err(|_| RegionError::new(format!("region {name} {value} exceeds u32 range")))
        };
        Ok(Self {
            x: to_u32(x, "x")?,
            y: to_u32(y, "y")?,
            w: to_u32(w, "w")?,
            h: to_u32(h, "h")?,
        })
    }

    /// Parses the CLI spelling `X,Y,W,H` (whitespace around numbers allowed).
    pub fn parse(text: &str) -> Result<Self, RegionError> {
        let parts: Vec<&str> = text.split(',').collect();
        if parts.len() != 4 {
            return Err(RegionError::new(format!(
                "invalid region '{text}' (expected X,Y,W,H)"
            )));
        }
        let mut values = [0_i64; 4];
        for (slot, part) in values.iter_mut().zip(parts) {
            *slot = part.trim().parse::<i64>().map_err(|_| {
                RegionError::new(format!("invalid region '{text}' (expected X,Y,W,H)"))
            })?;
        }
        Self::new(values[0], values[1], values[2], values[3])
    }

    /// The whole `width x height` image as a region.
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            w: width,
            h: height,
        }
    }

    /// True when `(x, y)` lies inside the half-open rectangle.
    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x
            && y >= self.y
            && u64::from(x) < u64::from(self.x) + u64::from(self.w)
            && u64::from(y) < u64::from(self.y) + u64::from(self.h)
    }

    /// Pixel area of the region (`w * h` as `u64`).
    pub fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }

    /// Validates the region against display dimensions. Out-of-bounds regions are rejected,
    /// never clamped.
    pub fn validate(&self, width: u32, height: u32) -> Result<(), RegionError> {
        if self.w == 0 || self.h == 0 {
            return Err(RegionError::new(format!(
                "region width and height must be at least 1, got w={} h={}",
                self.w, self.h
            )));
        }
        let right = u64::from(self.x) + u64::from(self.w);
        let bottom = u64::from(self.y) + u64::from(self.h);
        if right > u64::from(width) || bottom > u64::from(height) {
            return Err(RegionError::new(format!(
                "region ({}, {}, {}, {}) is outside the {width}x{height} image",
                self.x, self.y, self.w, self.h
            )));
        }
        Ok(())
    }

    /// Inclusive tile index range `(tx0, ty0, tx1, ty1)` covering this region in `grid`.
    /// Caller must have validated the region against the grid's image dimensions.
    pub fn covering_tiles(&self, grid: &TileGrid) -> (u32, u32, u32, u32) {
        let tx0 = self.x / grid.tile_size;
        let ty0 = self.y / grid.tile_size;
        let tx1 = (u64::from(self.x) + u64::from(self.w) - 1) / u64::from(grid.tile_size);
        let ty1 = (u64::from(self.y) + u64::from(self.h) - 1) / u64::from(grid.tile_size);
        (
            tx0,
            ty0,
            (tx1 as u32).min(grid.tile_count_x().saturating_sub(1)),
            (ty1 as u32).min(grid.tile_count_y().saturating_sub(1)),
        )
    }
}

/// RGBA pixels of a decoded region plus the region actually used and peak scratch bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionPixels {
    pub region: Region,
    /// Row-major RGBA, `region.w * region.h * 4` bytes.
    pub rgba: Vec<u8>,
    /// Peak decode scratch bytes: band length on the streaming path, tile-cache residency
    /// on the tile path, or the decoded frame length on a full-frame fallback.
    pub peak_bytes: usize,
}

impl RegionPixels {
    pub fn width(&self) -> u32 {
        self.region.w
    }

    pub fn height(&self) -> u32 {
        self.region.h
    }
}

/// Reads `region` (or the whole image when `None`) from a raw PNG/JPEG file.
///
/// PNG and baseline JPEG stream through [`RowStream`] bands up to the region's last row,
/// copying only the covering columns; the output buffer is `w * h * 4` bytes checked against
/// `limits`. Interlaced PNG / progressive JPEG fall back to `decode_limited` under `limits`.
/// Coordinates are in display-oriented source pixels (EXIF orientation normalised).
pub fn read_region_rgba(
    path: &Path,
    region: Option<Region>,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<RegionPixels, Box<dyn Error>> {
    let info = inspect_limited(path, limits)?;
    let eff = region.unwrap_or_else(|| Region::full(info.width, info.height));
    eff.validate(info.width, info.height)?;
    let out_bytes = eff.w as usize * eff.h as usize * 4;
    limits.check_alloc(out_bytes as u64)?;
    let mut rgba = vec![0_u8; out_bytes];

    let Some(mut stream) = RowStream::open(path, limits, quota)? else {
        // Interlaced PNG / progressive JPEG / other formats: bounded full decode fallback.
        let frame = decode_limited(path, limits)?.to_rgba8();
        let frame_w = frame.width() as usize;
        let raw = frame.as_raw();
        let region_row = eff.w as usize * 4;
        for row in 0..eff.h as usize {
            let src = ((eff.y as usize + row) * frame_w + eff.x as usize) * 4;
            let dst = row * region_row;
            rgba[dst..dst + region_row].copy_from_slice(&raw[src..src + region_row]);
        }
        return Ok(RegionPixels {
            region: eff,
            rgba,
            peak_bytes: raw.len(),
        });
    };

    let width = stream.width() as usize;
    let row_bytes = width * 4;
    let region_row = eff.w as usize * 4;
    let region_bottom = u64::from(eff.y) + u64::from(eff.h);
    let mut next_row = 0_u32;
    let mut copied_rows = 0_u32;
    let mut peak_bytes = 0_usize;
    while let Some(band) = stream.next_band()? {
        peak_bytes = peak_bytes.max(band.len());
        let rows = band.len() / row_bytes;
        for r in 0..rows {
            let gy = u64::from(next_row) + r as u64;
            if gy < u64::from(eff.y) || gy >= region_bottom {
                continue;
            }
            let src = r * row_bytes + eff.x as usize * 4;
            let dst = (gy - u64::from(eff.y)) as usize * region_row;
            rgba[dst..dst + region_row].copy_from_slice(&band[src..src + region_row]);
            copied_rows += 1;
        }
        next_row += rows as u32;
        if u64::from(next_row) >= region_bottom {
            break;
        }
    }
    if copied_rows != eff.h {
        return Err(Box::new(DecodeError::Stream(format!(
            "region read copied {copied_rows} rows but expected {}",
            eff.h
        ))));
    }
    Ok(RegionPixels {
        region: eff,
        rgba,
        peak_bytes,
    })
}

/// Reads `region` from a prepared tile directory, mapping only the tiles that intersect it.
///
/// Each covering tile is fetched through a one-tile-at-a-time [`TileCache`] and released
/// before the next, so residency never exceeds `quota_bytes` and untouched tile files are
/// never opened. `limits` bounds the output buffer (`w * h * 4` bytes).
pub fn read_region_tiles(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    region: Region,
    limits: DecodeLimits,
) -> Result<RegionPixels, Box<dyn Error>> {
    let mut cache = TileCache::new(grid, RawTileDecoder::new(dir), quota_bytes);
    read_region_from_cache(&mut cache, region, limits)
}

/// [`read_region_tiles`] with the tile cache quota also reserved against `quota`
/// (`Category::TileCache`), keeping the read inside the selected memory profile.
pub fn read_region_tiles_with_quota(
    dir: &Path,
    grid: TileGrid,
    quota_bytes: usize,
    region: Region,
    limits: DecodeLimits,
    quota: &QuotaManager,
) -> Result<RegionPixels, Box<dyn Error>> {
    let mut cache = TileCache::new_with_quota(grid, RawTileDecoder::new(dir), quota_bytes, quota)?;
    read_region_from_cache(&mut cache, region, limits)
}

fn read_region_from_cache<D: crate::cache::TileDecoder>(
    cache: &mut TileCache<D>,
    region: Region,
    limits: DecodeLimits,
) -> Result<RegionPixels, Box<dyn Error>> {
    let grid = cache.grid();
    region.validate(grid.image_w, grid.image_h)?;
    let out_bytes = region.w as usize * region.h as usize * 4;
    limits.check_alloc(out_bytes as u64)?;
    let mut rgba = vec![0_u8; out_bytes];
    let region_row = region.w as usize * 4;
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
                for gy in iy0..iy1 {
                    let src = (gy - tile.y) as usize * tile_row + (ix0 - tile.x) as usize * 4;
                    let dst = (gy - region.y) as usize * region_row + (ix0 - region.x) as usize * 4;
                    rgba[dst..dst + cols].copy_from_slice(&tile.rgba.as_slice()[src..src + cols]);
                }
            })?;
            cache.retain_tiles(|_, _| false);
        }
    }
    Ok(RegionPixels {
        region,
        rgba,
        peak_bytes: cache.peak_bytes,
    })
}

/// [`read_region_rgba`] under an explicit memory profile; errors name `profile`.
pub fn read_region_rgba_with_profile(
    path: &Path,
    region: Option<Region>,
    profile: Profile,
) -> Result<RegionPixels, Box<dyn Error>> {
    read_region_rgba(
        path,
        region,
        DecodeLimits::for_profile(profile),
        &QuotaManager::new(profile),
    )
    .map_err(|e| ProfileError::wrap(profile, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-region-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn region_parses_and_rejects_non_positive_malformed_and_out_of_bounds() {
        let r = Region::parse("10, 20, 30, 40").unwrap();
        assert_eq!(
            r,
            Region {
                x: 10,
                y: 20,
                w: 30,
                h: 40
            }
        );
        assert!(r.contains(10, 20));
        assert!(r.contains(39, 59));
        assert!(!r.contains(40, 20));
        assert!(!r.contains(10, 60));
        assert_eq!(r.area(), 1200);
        r.validate(40, 60).unwrap();
        r.validate(39, 59).unwrap_err();
        assert!(r.validate(40, 60).is_ok());

        for bad in [
            "0,0,0,4", "0,0,4,0", "-1,0,4,4", "0,-1,4,4", "1,2,3", "a,b,c,d",
        ] {
            let err = Region::parse(bad).unwrap_err();
            assert_eq!(err.code(), "invalid_argument");
        }
        let negative_w = Region::parse("0,0,-3,4").unwrap_err();
        assert!(negative_w.to_string().contains("at least 1"));
        let err = r.validate(39, 60).unwrap_err();
        assert_eq!(err.code(), "invalid_argument");
        assert!(err.to_string().contains("outside the 39x60 image"));
        let overflow = Region {
            x: u32::MAX,
            y: 0,
            w: 2,
            h: 1,
        };
        assert!(overflow.validate(u32::MAX, 10).is_err());
    }

    #[test]
    fn covering_tiles_only_returns_intersecting_tiles() {
        let grid = TileGrid::new(8688, 5792, 512); // 17 x 12 tiles
        let r = Region {
            x: 7000,
            y: 4000,
            w: 1000,
            h: 800,
        };
        assert_eq!(r.covering_tiles(&grid), (13, 7, 15, 9));
        let edge = Region {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        };
        assert_eq!(edge.covering_tiles(&grid), (0, 0, 0, 0));
        let corner = Region {
            x: 8687,
            y: 5791,
            w: 1,
            h: 1,
        };
        assert_eq!(corner.covering_tiles(&grid), (16, 11, 16, 11));
    }

    #[test]
    fn read_region_rgba_returns_exact_region_pixels_and_rejects_bad_bounds() {
        let dir = temp_dir("rgba");
        let png = dir.join("pixels.png");
        let mut img = image::RgbaImage::new(40, 30);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([x as u8, y as u8, (x + y) as u8, 255]);
        }
        img.save(&png).unwrap();
        let limits = DecodeLimits::default();
        let qm = QuotaManager::new(Profile::Default);

        let region = Region {
            x: 5,
            y: 7,
            w: 10,
            h: 6,
        };
        let pixels = read_region_rgba(&png, Some(region), limits, &qm).unwrap();
        assert_eq!(pixels.region, region);
        assert_eq!(pixels.width(), 10);
        assert_eq!(pixels.height(), 6);
        assert_eq!(pixels.rgba.len(), 10 * 6 * 4);
        for ly in 0..6u32 {
            for lx in 0..10u32 {
                let i = ((ly * 10 + lx) * 4) as usize;
                assert_eq!(
                    &pixels.rgba[i..i + 4],
                    &[5 + lx as u8, 7 + ly as u8, (12 + lx + ly) as u8, 255],
                    "local ({lx},{ly})"
                );
            }
        }
        assert!(pixels.peak_bytes > 0);
        assert_eq!(qm.used_bytes(crate::Category::DecodeBuffers), 0);

        // Whole image when no region is supplied.
        let full = read_region_rgba(&png, None, limits, &qm).unwrap();
        assert_eq!(full.region, Region::full(40, 30));
        assert_eq!(full.rgba.len(), 40 * 30 * 4);

        // Out-of-bounds and non-positive regions are structured errors, never clamped.
        let oob = Region {
            x: 35,
            y: 0,
            w: 10,
            h: 4,
        };
        let err = read_region_rgba(&png, Some(oob), limits, &qm).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        let zero = Region {
            x: 0,
            y: 0,
            w: 0,
            h: 4,
        };
        let err = read_region_rgba(&png, Some(zero), limits, &qm).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_region_tiles_maps_only_covering_tiles() {
        let dir = temp_dir("tiles");
        // 16x16 image in 4x4 tiles -> 4x4 = 16 tiles.
        let grid = TileGrid::new(16, 16, 4);
        for ty in 0..4u32 {
            for tx in 0..4u32 {
                let mut tile = vec![0u8; 4 * 4 * 4];
                for (i, px) in tile.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let lx = (i % 4) as u32;
                    let ly = (i / 4) as u32;
                    px.copy_from_slice(&[
                        (tx * 4 + lx) as u8,
                        (ty * 4 + ly) as u8,
                        tx as u8 * 16 + ty as u8,
                        255,
                    ]);
                }
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), tile).unwrap();
            }
        }
        // Region covers tiles (1,1)..(2,2): delete every tile outside that 2x2 block so any
        // attempt to read a non-covering tile fails with a missing-file error.
        let region = Region {
            x: 5,
            y: 6,
            w: 6,
            h: 5,
        };
        let (tx0, ty0, tx1, ty1) = region.covering_tiles(&grid);
        assert_eq!((tx0, ty0, tx1, ty1), (1, 1, 2, 2));
        for ty in 0..4u32 {
            for tx in 0..4u32 {
                if !(tx0..=tx1).contains(&tx) || !(ty0..=ty1).contains(&ty) {
                    std::fs::remove_file(dir.join(format!("tile_{tx}_{ty}.rgba"))).unwrap();
                }
            }
        }
        let quota = 4 * 4 * 4; // one tile resident
        let limits = DecodeLimits::default();
        let pixels = read_region_tiles(&dir, grid, quota, region, limits).unwrap();
        assert_eq!(pixels.region, region);
        assert_eq!(pixels.rgba.len(), 6 * 5 * 4);
        assert!(pixels.peak_bytes <= quota);
        for ly in 0..5u32 {
            for lx in 0..6u32 {
                let gx = region.x + lx;
                let gy = region.y + ly;
                let i = ((ly * 6 + lx) * 4) as usize;
                assert_eq!(
                    &pixels.rgba[i..i + 4],
                    &[
                        gx as u8,
                        gy as u8,
                        (gx / 4) as u8 * 16 + (gy / 4) as u8,
                        255
                    ],
                    "pixel ({gx},{gy})"
                );
            }
        }

        // Profile quota variant reserves the tile-cache cap and releases it on return.
        let qm = QuotaManager::new(Profile::Lean);
        let profiled =
            read_region_tiles_with_quota(&dir, grid, quota, region, limits, &qm).unwrap();
        assert_eq!(profiled, pixels);
        assert_eq!(qm.used_bytes(crate::Category::TileCache), 0);

        let oob = Region {
            x: 12,
            y: 12,
            w: 8,
            h: 8,
        };
        let err = read_region_tiles(&dir, grid, quota, oob, limits).unwrap_err();
        assert_eq!(
            region_error_of(err.as_ref()).unwrap().code(),
            "invalid_argument"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_region_rgba_uses_display_coordinates_for_oriented_jpeg() {
        let dir = temp_dir("orient");
        for value in 2..=8_u8 {
            let path = dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&path, 64, 48, value);
            let (ew, eh) = crate::test_support::oriented_dims(64, 48, value);
            let expected = crate::test_support::expected_quadrants(value);
            // Top-left quadrant region in display orientation.
            let region = Region {
                x: 2,
                y: 2,
                w: ew / 2 - 4,
                h: eh / 2 - 4,
            };
            let pixels =
                read_region_rgba_with_profile(&path, Some(region), Profile::Default).unwrap();
            let want = expected.get_pixel(0, 0).0;
            for ly in [0, region.h / 2, region.h - 1] {
                for lx in [0, region.w / 2, region.w - 1] {
                    let i = ((ly * region.w + lx) * 4) as usize;
                    let got = &pixels.rgba[i..i + 3];
                    assert!(
                        got.iter()
                            .zip(want.iter())
                            .all(|(a, b)| a.abs_diff(*b) <= 45),
                        "orientation {value} pixel ({lx},{ly}): got {got:?}, want {want:?}"
                    );
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
