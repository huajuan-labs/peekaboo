//! Inspection tools for the viewer (VIEW-02): channel isolation, magnifier pixel
//! grids, minimap geometry and the shared `inspect` JSON report.
//!
//! Everything here is pure data or geometry: no windowing, no full-frame allocation.
//! Magnifier grids are sampled from prepared tiles through [`TileCache::with_tile`]
//! (or from a bounded region read for files), channel isolation works in place on
//! RGBA buffers, and minimap geometry only transforms coordinates.

use std::error::Error;
use std::fmt;
use std::path::Path;

use serde::Serialize;

use crate::Profile;
use crate::cache::{TileCache, TileDecoder};
use crate::decode::{DecodeLimits, inspect_limited};
use crate::region::{Region, RegionError, read_region_rgba_with_profile};
use crate::viewport::Viewport;

/// Default magnifier grid side in source pixels (odd, keeps the hovered pixel centred).
pub const MAGNIFIER_DEFAULT_SIZE: u32 = 15;
/// Largest accepted magnifier grid side in source pixels.
pub const MAGNIFIER_MAX_SIZE: u32 = 33;
/// Minimum magnification of the magnifier patch, in logical pixels per source pixel.
pub const MAGNIFIER_MIN_SCALE: u32 = 8;
/// Default logical cell size (one source pixel) in the magnifier patch.
pub const MAGNIFIER_CELL_LOGICAL: u32 = 10;
/// Longest edge of the downscaled minimap raster.
pub const MINIMAP_MAX_EDGE: u32 = 192;

/// Grid line colour drawn between magnifier cells (kept neutral so channel isolation
/// stays readable).
const MAGNIFIER_GRID_RGB: [u8; 3] = [22, 22, 26];
/// Centre-cell outline colour drawn by the magnifier.
const MAGNIFIER_CENTER_RGB: [u8; 3] = [245, 245, 247];

/// One displayable colour channel (VIEW-02).
///
/// `Rgb` is the normal image. The other variants isolate a single channel as a grey
/// image: `Red`/`Green`/`Blue` repeat that channel, `Alpha` shows opacity as grey and
/// `Luma` shows Rec.601 luma (`(299R + 587G + 114B) / 1000`, the same integer formula
/// as the histogram).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Channel {
    #[default]
    #[serde(rename = "rgb")]
    Rgb,
    #[serde(rename = "r")]
    Red,
    #[serde(rename = "g")]
    Green,
    #[serde(rename = "b")]
    Blue,
    #[serde(rename = "a")]
    Alpha,
    #[serde(rename = "luma")]
    Luma,
}

impl Channel {
    pub const ALL: [Channel; 6] = [
        Channel::Rgb,
        Channel::Red,
        Channel::Green,
        Channel::Blue,
        Channel::Alpha,
        Channel::Luma,
    ];

    /// Short CLI/JSON token (`rgb`, `r`, `g`, `b`, `a`, `luma`).
    pub const fn token(self) -> &'static str {
        match self {
            Self::Rgb => "rgb",
            Self::Red => "r",
            Self::Green => "g",
            Self::Blue => "b",
            Self::Alpha => "a",
            Self::Luma => "luma",
        }
    }

    /// English display name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Red => "Red",
            Self::Green => "Green",
            Self::Blue => "Blue",
            Self::Alpha => "Alpha",
            Self::Luma => "Luma",
        }
    }

    /// Parses CLI/JSON channel spellings, case-insensitively.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "rgb" | "all" | "color" | "colour" => Some(Self::Rgb),
            "r" | "red" => Some(Self::Red),
            "g" | "green" => Some(Self::Green),
            "b" | "blue" => Some(Self::Blue),
            "a" | "alpha" | "opacity" => Some(Self::Alpha),
            "l" | "luma" | "luminance" | "y" => Some(Self::Luma),
            _ => None,
        }
    }

    /// Next channel in the viewer cycle: RGB → R → G → B → Alpha → Luma → RGB.
    pub const fn cycle(self) -> Self {
        match self {
            Self::Rgb => Self::Red,
            Self::Red => Self::Green,
            Self::Green => Self::Blue,
            Self::Blue => Self::Alpha,
            Self::Alpha => Self::Luma,
            Self::Luma => Self::Rgb,
        }
    }

    /// True when this isolates a channel rather than showing the full RGB image.
    pub const fn is_isolated(self) -> bool {
        !matches!(self, Self::Rgb)
    }
}

/// Rec.601 luma with the histogram's integer formula.
pub fn luma_u8(r: u8, g: u8, b: u8) -> u8 {
    ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000) as u8
}

/// Isolates `channel` from one RGBA pixel. `Rgb` returns the pixel unchanged.
pub const fn isolate_pixel(px: [u8; 4], channel: Channel) -> [u8; 4] {
    match channel {
        Channel::Rgb => px,
        Channel::Red => [px[0], px[0], px[0], 255],
        Channel::Green => [px[1], px[1], px[1], 255],
        Channel::Blue => [px[2], px[2], px[2], 255],
        Channel::Alpha => [px[3], px[3], px[3], 255],
        Channel::Luma => {
            let y = ((299 * px[0] as u32 + 587 * px[1] as u32 + 114 * px[2] as u32) / 1000) as u8;
            [y, y, y, 255]
        }
    }
}

/// Isolates `channel` in place over a contiguous row-major RGBA buffer.
pub fn isolate_rgba_in_place(rgba: &mut [u8], channel: Channel) {
    if !channel.is_isolated() {
        return;
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        let out = isolate_pixel([px[0], px[1], px[2], px[3]], channel);
        px.copy_from_slice(&out);
    }
}

/// Isolates `channel` in place over `rect` inside a row-major RGBA buffer `width` pixels
/// wide (a framebuffer or tile). Coordinates outside the buffer are ignored. No
/// allocation: the framebuffer keeps its original bytes outside `rect`.
pub fn isolate_rect_in_place(
    rgba: &mut [u8],
    width: usize,
    rect: crate::PixelRect,
    channel: Channel,
) {
    if !channel.is_isolated() || width == 0 {
        return;
    }
    let height = rgba.len() / (width * 4);
    let x0 = (rect.x0 as usize).min(width);
    let x1 = (rect.x1 as usize).min(width);
    let y0 = (rect.y0 as usize).min(height);
    let y1 = (rect.y1 as usize).min(height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let stride = width * 4;
    for y in y0..y1 {
        let row = &mut rgba[y * stride + x0 * 4..y * stride + x1 * 4];
        for px in row.as_chunks_mut::<4>().0 {
            let out = isolate_pixel([px[0], px[1], px[2], px[3]], channel);
            px.copy_from_slice(&out);
        }
    }
}

/// Source pixels sampled around a coordinate for the magnifier (raw, not isolated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelGrid {
    pub image_width: u32,
    pub image_height: u32,
    /// Grid origin in source pixels (top-left sampled pixel).
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA source pixels, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

impl PixelGrid {
    /// Pixel at grid-local `(lx, ly)`.
    pub fn pixel(&self, lx: u32, ly: u32) -> Option<[u8; 4]> {
        if lx >= self.width || ly >= self.height {
            return None;
        }
        let i = (ly as usize * self.width as usize + lx as usize) * 4;
        self.rgba
            .get(i..i + 4)
            .map(|px| [px[0], px[1], px[2], px[3]])
    }

    /// Pixel at absolute source coordinate `(x, y)` when it lies inside the grid.
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x < self.x || y < self.y {
            return None;
        }
        self.pixel(x - self.x, y - self.y)
    }

    /// Grid-local position of absolute source coordinate `(x, y)`.
    pub fn local_of(&self, x: u32, y: u32) -> Option<(u32, u32)> {
        if x < self.x || y < self.y || x >= self.x + self.width || y >= self.y + self.height {
            return None;
        }
        Some((x - self.x, y - self.y))
    }

    /// True when absolute source coordinate `(x, y)` lies inside the grid.
    pub fn contains(&self, x: u32, y: u32) -> bool {
        self.local_of(x, y).is_some()
    }
}

/// Magnified, optionally gridded patch built from a [`PixelGrid`] for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MagnifierPatch {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

impl MagnifierPatch {
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba
            .get(i..i + 4)
            .map(|px| [px[0], px[1], px[2], px[3]])
    }
}

/// Validates a magnifier side length: `1..=MAGNIFIER_MAX_SIZE`, reduced to an odd
/// number so the hovered pixel sits at the centre of the grid.
pub fn normalize_magnifier_side(side: u32) -> Result<u32, RegionError> {
    if side == 0 || side > MAGNIFIER_MAX_SIZE {
        return Err(RegionError::new(format!(
            "magnifier size {side} is outside 1..={MAGNIFIER_MAX_SIZE}"
        )));
    }
    Ok(if side.is_multiple_of(2) {
        side - 1
    } else {
        side
    })
}

/// Window of source pixels shown by the magnifier: `(x, y, w, h)` inside `bounds`
/// (`(x, y, w, h)`), centred on `(cx, cy)` and clamped so it never leaves the bounds.
/// Small images/bounds yield a smaller grid instead of padding.
pub fn magnifier_window(
    cx: u32,
    cy: u32,
    side: u32,
    bounds: (u32, u32, u32, u32),
) -> (u32, u32, u32, u32) {
    let (bx, by, bw, bh) = bounds;
    if bw == 0 || bh == 0 {
        return (bx, by, 0, 0);
    }
    let side = side.clamp(1, MAGNIFIER_MAX_SIZE);
    let side = if side.is_multiple_of(2) {
        side - 1
    } else {
        side
    };
    let w = side.min(bw);
    let h = side.min(bh);
    let max_x = bx + bw - w;
    let max_y = by + bh - h;
    let x = cx.saturating_sub(w / 2).clamp(bx, max_x.max(bx));
    let y = cy.saturating_sub(h / 2).clamp(by, max_y.max(by));
    (x, y, w, h)
}

/// Samples a magnifier grid from `cache`, decoding only the tiles covering the window
/// and leaving them in the cache for the renderer to reuse.
pub fn sample_grid<D: TileDecoder>(
    cache: &mut TileCache<D>,
    cx: u32,
    cy: u32,
    side: u32,
    bounds: Option<Region>,
) -> Result<PixelGrid, Box<dyn Error>> {
    let grid = cache.grid();
    let (image_w, image_h) = (grid.image_w, grid.image_h);
    let eff = bounds.unwrap_or_else(|| Region::full(image_w, image_h));
    eff.validate(image_w, image_h)?;
    if cx >= image_w || cy >= image_h {
        return Err(RegionError::new(format!(
            "pixel ({cx}, {cy}) is outside the {image_w}x{image_h} image"
        ))
        .into());
    }
    if !eff.contains(cx, cy) {
        return Err(RegionError::new(format!(
            "pixel ({cx}, {cy}) is outside region ({}, {}, {}, {})",
            eff.x, eff.y, eff.w, eff.h
        ))
        .into());
    }
    let side = normalize_magnifier_side(side)?;
    let (x, y, width, height) = magnifier_window(cx, cy, side, (eff.x, eff.y, eff.w, eff.h));
    let region = Region {
        x,
        y,
        w: width,
        h: height,
    };
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    let region_row = width as usize * 4;
    let region_right = u64::from(x) + u64::from(width);
    let region_bottom = u64::from(y) + u64::from(height);
    let (tx0, ty0, tx1, ty1) = region.covering_tiles(&grid);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            cache.with_tile(tx, ty, |tile| {
                let ix0 = x.max(tile.x);
                let iy0 = y.max(tile.y);
                let ix1 = region_right.min(u64::from(tile.x) + u64::from(tile.width)) as u32;
                let iy1 = region_bottom.min(u64::from(tile.y) + u64::from(tile.height)) as u32;
                if ix0 >= ix1 || iy0 >= iy1 {
                    return;
                }
                let tile_row = tile.width as usize * 4;
                let cols = (ix1 - ix0) as usize * 4;
                let src_rgba = tile.rgba.as_slice();
                for gy in iy0..iy1 {
                    let src = (gy - tile.y) as usize * tile_row + (ix0 - tile.x) as usize * 4;
                    let dst = (gy - y) as usize * region_row + (ix0 - x) as usize * 4;
                    rgba[dst..dst + cols].copy_from_slice(&src_rgba[src..src + cols]);
                }
            })?;
        }
    }
    Ok(PixelGrid {
        image_width: image_w,
        image_height: image_h,
        x,
        y,
        width,
        height,
        rgba,
    })
}

/// Nearest-neighbour sampling of a magnifier window from a reduced overview raster
/// (used while only the first-frame preview exists). Approximate by construction: the
/// overview is a downscaled image.
pub fn sample_grid_from_overview(
    overview_rgba: &[u8],
    overview_size: (u32, u32),
    image_size: (u32, u32),
    cx: u32,
    cy: u32,
    side: u32,
    bounds: Option<Region>,
) -> Result<PixelGrid, Box<dyn Error>> {
    let (ow, oh) = overview_size;
    let (image_w, image_h) = image_size;
    if ow == 0 || oh == 0 || image_w == 0 || image_h == 0 {
        return Err(RegionError::new("empty overview or image size").into());
    }
    if overview_rgba.len() < ow as usize * oh as usize * 4 {
        return Err(
            RegionError::new("overview pixel buffer is shorter than its dimensions").into(),
        );
    }
    let eff = bounds.unwrap_or_else(|| Region::full(image_w, image_h));
    eff.validate(image_w, image_h)?;
    if cx >= image_w || cy >= image_h {
        return Err(RegionError::new(format!(
            "pixel ({cx}, {cy}) is outside the {image_w}x{image_h} image"
        ))
        .into());
    }
    if !eff.contains(cx, cy) {
        return Err(RegionError::new(format!(
            "pixel ({cx}, {cy}) is outside region ({}, {}, {}, {})",
            eff.x, eff.y, eff.w, eff.h
        ))
        .into());
    }
    let side = normalize_magnifier_side(side)?;
    let (x, y, width, height) = magnifier_window(cx, cy, side, (eff.x, eff.y, eff.w, eff.h));
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    for ly in 0..height {
        let sy = y + ly;
        let oy =
            ((u64::from(sy) * u64::from(oh)) / u64::from(image_h)).min(u64::from(oh - 1)) as u32;
        for lx in 0..width {
            let sx = x + lx;
            let ox = ((u64::from(sx) * u64::from(ow)) / u64::from(image_w)).min(u64::from(ow - 1))
                as u32;
            let src = (oy as usize * ow as usize + ox as usize) * 4;
            let dst = (ly as usize * width as usize + lx as usize) * 4;
            rgba[dst..dst + 4].copy_from_slice(&overview_rgba[src..src + 4]);
        }
    }
    Ok(PixelGrid {
        image_width: image_w,
        image_height: image_h,
        x,
        y,
        width,
        height,
        rgba,
    })
}

/// Builds the magnified patch for `grid`: each source pixel becomes a `cell_px × cell_px`
/// block with `channel` isolated, optional 1 px grid lines between cells and a 1 px
/// outline around the centre pixel (the hovered one) when `highlight_center` is set.
pub fn magnifier_patch(
    grid: &PixelGrid,
    channel: Channel,
    cell_px: u32,
    draw_grid: bool,
    highlight_center: bool,
) -> MagnifierPatch {
    let cell = cell_px.max(1);
    let width = grid.width * cell;
    let height = grid.height * cell;
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    let stride = width as usize * 4;
    for gy in 0..grid.height {
        for gx in 0..grid.width {
            let src = grid.pixel(gx, gy).unwrap_or([0, 0, 0, 255]);
            let px = isolate_pixel(src, channel);
            for dy in 0..cell {
                let row = (gy * cell + dy) as usize * stride + (gx * cell) as usize * 4;
                for dx in 0..cell {
                    let i = row + dx as usize * 4;
                    rgba[i..i + 4].copy_from_slice(&px);
                }
            }
        }
    }
    if draw_grid && cell >= 4 {
        for gy in 0..grid.height {
            for gx in 0..grid.width {
                // 1 px line on the right and bottom edge of every cell.
                let x = (gx + 1) * cell - 1;
                let y = (gy + 1) * cell - 1;
                for dy in 0..cell {
                    let i = ((gy * cell + dy) as usize * width as usize + x as usize) * 4;
                    rgba[i..i + 3].copy_from_slice(&MAGNIFIER_GRID_RGB);
                    rgba[i + 3] = 255;
                }
                for dx in 0..cell {
                    let i = (y as usize * width as usize + (gx * cell + dx) as usize) * 4;
                    rgba[i..i + 3].copy_from_slice(&MAGNIFIER_GRID_RGB);
                    rgba[i + 3] = 255;
                }
            }
        }
    }
    if highlight_center {
        let center = grid.local_of(grid.x + grid.width / 2, grid.y + grid.height / 2);
        if let Some((cx, cy)) = center {
            let x0 = cx * cell;
            let y0 = cy * cell;
            let x1 = x0 + cell - 1;
            let y1 = y0 + cell - 1;
            let mut put = |x: u32, y: u32| {
                if x < width && y < height {
                    let i = (y as usize * width as usize + x as usize) * 4;
                    rgba[i..i + 3].copy_from_slice(&MAGNIFIER_CENTER_RGB);
                    rgba[i + 3] = 255;
                }
            };
            for x in x0..=x1 {
                put(x, y0);
                put(x, y1);
            }
            for y in y0..=y1 {
                put(x0, y);
                put(x1, y);
            }
        }
    }
    MagnifierPatch {
        width,
        height,
        rgba,
    }
}

/// Box-averages `rgba` (`w × h`) down so its longest edge is at most `max_edge`.
/// Returns `(rgba, width, height)`; images already within `max_edge` are cloned as-is.
pub fn downscale_rgba(rgba: &[u8], w: u32, h: u32, max_edge: u32) -> (Vec<u8>, u32, u32) {
    let max_edge = max_edge.max(1);
    if w == 0 || h == 0 || rgba.len() < w as usize * h as usize * 4 {
        return (Vec::new(), 0, 0);
    }
    let longest = w.max(h);
    if longest <= max_edge {
        return (rgba[..w as usize * h as usize * 4].to_vec(), w, h);
    }
    let nw = ((u64::from(w) * u64::from(max_edge)) / u64::from(longest)).max(1) as u32;
    let nh = ((u64::from(h) * u64::from(max_edge)) / u64::from(longest)).max(1) as u32;
    let mut out = vec![0_u8; nw as usize * nh as usize * 4];
    let src_w = w as usize;
    for dy in 0..nh {
        let sy0 = (u64::from(dy) * u64::from(h) / u64::from(nh)) as usize;
        let sy1 = (((u64::from(dy) + 1) * u64::from(h) / u64::from(nh)) as usize)
            .max(sy0 + 1)
            .min(h as usize);
        for dx in 0..nw {
            let sx0 = (u64::from(dx) * u64::from(w) / u64::from(nw)) as usize;
            let sx1 = (((u64::from(dx) + 1) * u64::from(w) / u64::from(nw)) as usize)
                .max(sx0 + 1)
                .min(w as usize);
            let mut acc = [0_u64; 4];
            let mut count = 0_u64;
            for sy in sy0..sy1 {
                let row = sy * src_w * 4;
                for sx in sx0..sx1 {
                    let i = row + sx * 4;
                    for c in 0..4 {
                        acc[c] += u64::from(rgba[i + c]);
                    }
                    count += 1;
                }
            }
            let count = count.max(1);
            let dst = (dy as usize * nw as usize + dx as usize) * 4;
            for c in 0..4 {
                out[dst + c] = ((acc[c] + count / 2) / count) as u8;
            }
        }
    }
    (out, nw, nh)
}

/// Geometry mapping the whole image and the current viewport into a minimap box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapLayout {
    pub source_w: u32,
    pub source_h: u32,
    pub box_w: f32,
    pub box_h: f32,
    /// Fitted image rectangle inside the box (letterboxed, centred), in box-local px.
    pub image_x: f32,
    pub image_y: f32,
    pub image_w: f32,
    pub image_h: f32,
}

/// Fits an `image_w × image_h` image inside a `box_w × box_h` minimap box (contain).
pub fn minimap_layout(image_w: u32, image_h: u32, box_w: f32, box_h: f32) -> MinimapLayout {
    let box_w = box_w.max(0.0);
    let box_h = box_h.max(0.0);
    if image_w == 0 || image_h == 0 || box_w <= 0.0 || box_h <= 0.0 {
        return MinimapLayout {
            source_w: image_w,
            source_h: image_h,
            box_w,
            box_h,
            image_x: 0.0,
            image_y: 0.0,
            image_w: 0.0,
            image_h: 0.0,
        };
    }
    let scale = (box_w / image_w as f32).min(box_h / image_h as f32);
    let iw = image_w as f32 * scale;
    let ih = image_h as f32 * scale;
    MinimapLayout {
        source_w: image_w,
        source_h: image_h,
        box_w,
        box_h,
        image_x: (box_w - iw) * 0.5,
        image_y: (box_h - ih) * 0.5,
        image_w: iw,
        image_h: ih,
    }
}

impl MinimapLayout {
    /// Source-image coordinate → minimap box-local point.
    pub fn image_to_box(&self, ix: f32, iy: f32) -> (f32, f32) {
        if self.source_w == 0 || self.source_h == 0 {
            return (self.image_x, self.image_y);
        }
        (
            self.image_x + ix * self.image_w / self.source_w as f32,
            self.image_y + iy * self.image_h / self.source_h as f32,
        )
    }

    /// Minimap box-local point → source-image coordinate, clamped to the image bounds.
    /// Used for click-to-jump.
    pub fn box_to_image(&self, mx: f32, my: f32) -> (f32, f32) {
        if self.image_w <= 0.0 || self.image_h <= 0.0 {
            return (0.0, 0.0);
        }
        let ix = ((mx - self.image_x) / self.image_w * self.source_w as f32)
            .clamp(0.0, self.source_w as f32);
        let iy = ((my - self.image_y) / self.image_h * self.source_h as f32)
            .clamp(0.0, self.source_h as f32);
        (ix, iy)
    }

    /// Visible viewport rectangle `(x, y, w, h)` in minimap box-local px, clamped to the
    /// fitted image rectangle with a 2 px minimum so it stays visible when zoomed out.
    pub fn viewport_rect(
        &self,
        viewport: &Viewport,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> (f32, f32, f32, f32) {
        if self.image_w <= 0.0 || self.image_h <= 0.0 {
            return (self.image_x, self.image_y, 0.0, 0.0);
        }
        let (left, top, right, bottom) = viewport.visible_rect(fb_w, fb_h, scale_factor);
        let sw = self.source_w as f32;
        let sh = self.source_h as f32;
        let left = left.clamp(0.0, sw);
        let top = top.clamp(0.0, sh);
        let right = right.clamp(0.0, sw);
        let bottom = bottom.clamp(0.0, sh);
        let sx = self.image_w / sw;
        let sy = self.image_h / sh;
        let mut x = self.image_x + left * sx;
        let mut y = self.image_y + top * sy;
        let mut w = (right - left) * sx;
        let mut h = (bottom - top) * sy;
        let min_w = 2.0_f32.min(self.image_w);
        let min_h = 2.0_f32.min(self.image_h);
        if w < min_w {
            let cx = x + w * 0.5;
            w = min_w;
            x = (cx - w * 0.5).clamp(self.image_x, self.image_x + self.image_w - w);
        }
        if h < min_h {
            let cy = y + h * 0.5;
            h = min_h;
            y = (cy - h * 0.5).clamp(self.image_y, self.image_y + self.image_h - h);
        }
        (x, y, w, h)
    }
}

/// Image dimensions in the inspect report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct InspectSize {
    pub width: u32,
    pub height: u32,
}

/// Hovered / sampled coordinate in the inspect report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct InspectPoint {
    pub x: u32,
    pub y: u32,
}

/// Sampled grid rectangle in the inspect report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct InspectRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Centre pixel of the inspect report: raw source RGBA and the isolated value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectPixel {
    pub x: u32,
    pub y: u32,
    /// Raw source RGBA at `(x, y)`.
    pub rgba: [u8; 4],
    /// `#rrggbb` of the raw source pixel.
    pub hex: String,
    /// RGBA after isolating `channel` (`rgb` leaves the pixel unchanged).
    pub isolated: [u8; 4],
}

/// JSON report of `inspect`: the CLI/MCP equivalent of the GUI magnifier and channel view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectReport {
    pub path: String,
    pub image: InspectSize,
    pub at: InspectPoint,
    pub grid: InspectRect,
    pub channel: Channel,
    pub pixel: InspectPixel,
    /// Row-major sampled pixels, channel-isolated (`rgb` keeps source RGBA).
    pub pixels: Vec<[u8; 4]>,
}

/// Samples a source-pixel grid around `(x, y)` from an image file under `profile`,
/// isolating `channel` in the reported pixels. The file is read through the bounded
/// region reader (streaming bands for PNG/baseline JPEG); only the grid window is
/// decoded into the output buffer.
pub fn inspect_grid_from_file(
    path: &Path,
    x: u32,
    y: u32,
    side: u32,
    channel: Channel,
    bounds: Option<Region>,
    profile: Profile,
) -> Result<InspectReport, Box<dyn Error>> {
    let side = normalize_magnifier_side(side)?;
    let limits = DecodeLimits::for_profile(profile);
    let info = inspect_limited(path, limits)?;
    let (image_w, image_h) = (info.width, info.height);
    let eff = bounds.unwrap_or_else(|| Region::full(image_w, image_h));
    eff.validate(image_w, image_h)?;
    if x >= image_w || y >= image_h {
        return Err(RegionError::new(format!(
            "pixel ({x}, {y}) is outside the {image_w}x{image_h} image"
        ))
        .into());
    }
    if !eff.contains(x, y) {
        return Err(RegionError::new(format!(
            "pixel ({x}, {y}) is outside region ({}, {}, {}, {})",
            eff.x, eff.y, eff.w, eff.h
        ))
        .into());
    }
    let (gx, gy, gw, gh) = magnifier_window(x, y, side, (eff.x, eff.y, eff.w, eff.h));
    let region = Region {
        x: gx,
        y: gy,
        w: gw,
        h: gh,
    };
    let sampled = read_region_rgba_with_profile(path, Some(region), profile)?;
    let raw = sampled.rgba;
    let mut pixels = Vec::with_capacity((gw * gh) as usize);
    for chunk in raw.as_chunks::<4>().0 {
        let px = [chunk[0], chunk[1], chunk[2], chunk[3]];
        pixels.push(isolate_pixel(px, channel));
    }
    let local_x = (x - gx) as usize;
    let local_y = (y - gy) as usize;
    let center_index = local_y * gw as usize + local_x;
    let center = raw
        .get(center_index * 4..center_index * 4 + 4)
        .map(|px| [px[0], px[1], px[2], px[3]])
        .unwrap_or([0, 0, 0, 255]);
    let report = InspectReport {
        path: path.display().to_string(),
        image: InspectSize {
            width: image_w,
            height: image_h,
        },
        at: InspectPoint { x, y },
        grid: InspectRect {
            x: gx,
            y: gy,
            width: gw,
            height: gh,
        },
        channel,
        pixel: InspectPixel {
            x,
            y,
            rgba: center,
            hex: format!("#{:02x}{:02x}{:02x}", center[0], center[1], center[2]),
            isolated: isolate_pixel(center, channel),
        },
        pixels,
    };
    Ok(report)
}

/// Formats a channel for UI labels (kept out of core UI code).
impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.token())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{RegionDecoder, TileGrid};
    use crate::render::Framebuffer;
    use crate::viewport::Rotation;

    fn sample_grid_cache(w: u32, h: u32, rgba: Vec<u8>) -> TileCache<RegionDecoder> {
        let grid = TileGrid::new(w, h, 4);
        let decoder = RegionDecoder::new(w, h, rgba).unwrap();
        TileCache::new(grid, decoder, 4 * 4 * 4 * 64)
    }

    fn test_pixels(w: u32, h: u32) -> Vec<u8> {
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (x * 10) as u8;
                rgba[i + 1] = (y * 10) as u8;
                rgba[i + 2] = 77;
                rgba[i + 3] = if (x + y) % 2 == 0 { 255 } else { 128 };
            }
        }
        rgba
    }

    #[test]
    fn channel_isolation_isolates_each_channel_as_grey() {
        let px = [10, 20, 30, 40];
        assert_eq!(isolate_pixel(px, Channel::Rgb), px);
        assert_eq!(isolate_pixel(px, Channel::Red), [10, 10, 10, 255]);
        assert_eq!(isolate_pixel(px, Channel::Green), [20, 20, 20, 255]);
        assert_eq!(isolate_pixel(px, Channel::Blue), [30, 30, 30, 255]);
        assert_eq!(isolate_pixel(px, Channel::Alpha), [40, 40, 40, 255]);
        let y = luma_u8(10, 20, 30);
        assert_eq!(y, ((299 * 10 + 587 * 20 + 114 * 30) / 1000) as u8);
        assert_eq!(isolate_pixel(px, Channel::Luma), [y, y, y, 255]);
        assert_eq!(Channel::parse("R"), Some(Channel::Red));
        assert_eq!(Channel::parse(" Luma "), Some(Channel::Luma));
        assert_eq!(Channel::parse("nope"), None);
        assert_eq!(
            Channel::Rgb.cycle().cycle().cycle().cycle().cycle().cycle(),
            Channel::Rgb
        );
        assert_eq!(
            Channel::ALL.iter().map(|c| c.token()).collect::<Vec<_>>(),
            vec!["rgb", "r", "g", "b", "a", "luma"]
        );
    }

    #[test]
    fn isolate_rect_in_place_only_touches_the_rect() {
        let mut rgba = vec![
            10, 20, 30, 255, 11, 21, 31, 255, 12, 22, 32, 255, 13, 23, 33, 255,
        ];
        let rect = crate::PixelRect {
            x0: 1,
            y0: 0,
            x1: 3,
            y1: 1,
        };
        isolate_rect_in_place(&mut rgba, 4, rect, Channel::Green);
        assert_eq!(&rgba[0..4], &[10, 20, 30, 255]);
        assert_eq!(&rgba[4..8], &[21, 21, 21, 255]);
        assert_eq!(&rgba[8..12], &[22, 22, 22, 255]);
        assert_eq!(&rgba[12..16], &[13, 23, 33, 255]);
        // Rgb is a no-op and out-of-range rects do not panic.
        let before = rgba.clone();
        isolate_rect_in_place(&mut rgba, 4, rect, Channel::Rgb);
        assert_eq!(rgba, before);
        let huge = crate::PixelRect {
            x0: 0,
            y0: 0,
            x1: 99,
            y1: 99,
        };
        isolate_rect_in_place(&mut rgba, 4, huge, Channel::Red);
        assert_eq!(&rgba[0..4], &[10, 10, 10, 255]);
    }

    #[test]
    fn magnifier_window_centres_and_clamps_to_bounds() {
        // Centred window.
        assert_eq!(
            magnifier_window(50, 50, 15, (0, 0, 100, 100)),
            (43, 43, 15, 15)
        );
        // Near the top-left corner the window shifts right/down instead of leaving the image.
        assert_eq!(magnifier_window(0, 0, 15, (0, 0, 100, 100)), (0, 0, 15, 15));
        assert_eq!(magnifier_window(3, 4, 15, (0, 0, 100, 100)), (0, 0, 15, 15));
        // Near the bottom-right corner.
        assert_eq!(
            magnifier_window(99, 99, 15, (0, 0, 100, 100)),
            (85, 85, 15, 15)
        );
        // Small images shrink the grid rather than padding.
        assert_eq!(magnifier_window(1, 1, 15, (0, 0, 3, 2)), (0, 0, 3, 2));
        // Even sizes are reduced to odd so the centre pixel is the hovered one.
        assert_eq!(magnifier_window(10, 10, 10, (0, 0, 100, 100)), (6, 6, 9, 9));
        // Bounds other than the full image (ROI reads) clip the window.
        assert_eq!(magnifier_window(10, 10, 15, (5, 5, 20, 20)), (5, 5, 15, 15));
        // The hovered pixel is always inside the window.
        let (x, y, w, h) = magnifier_window(7, 2, 9, (0, 0, 40, 40));
        assert!(x <= 7 && 7 < x + w && y <= 2 && 2 < y + h);
        assert!(normalize_magnifier_side(0).is_err());
        assert!(normalize_magnifier_side(MAGNIFIER_MAX_SIZE + 1).is_err());
        assert_eq!(normalize_magnifier_side(8).unwrap(), 7);
    }

    #[test]
    fn sample_grid_reads_source_pixels_from_covering_tiles_only() {
        let (w, h) = (10u32, 8u32);
        let rgba = test_pixels(w, h);
        let mut cache = sample_grid_cache(w, h, rgba.clone());
        let grid = sample_grid(&mut cache, 5, 4, 5, None).unwrap();
        assert_eq!((grid.image_width, grid.image_height), (w, h));
        assert_eq!((grid.x, grid.y, grid.width, grid.height), (3, 2, 5, 5));
        for ly in 0..5 {
            for lx in 0..5 {
                let sx = grid.x + lx;
                let sy = grid.y + ly;
                let expect = &rgba[((sy * w + sx) * 4) as usize..((sy * w + sx) * 4 + 4) as usize];
                assert_eq!(
                    grid.pixel(lx, ly),
                    Some([expect[0], expect[1], expect[2], expect[3]])
                );
                assert_eq!(grid.pixel_at(sx, sy), grid.pixel(lx, ly));
            }
        }
        // The sampled tiles stay resident for the renderer to reuse.
        assert!(!cache.is_empty());
        // Out-of-image and out-of-ROI coordinates are structured errors.
        assert!(sample_grid(&mut cache, 10, 0, 5, None).is_err());
        let roi = Region::new(0, 0, 4, 4).unwrap();
        let err = sample_grid(&mut cache, 6, 2, 5, Some(roi)).unwrap_err();
        assert!(crate::region::region_error_of(err.as_ref()).is_some());
        let clipped = sample_grid(&mut cache, 1, 1, 5, Some(roi)).unwrap();
        assert!(clipped.x + clipped.width <= 4 && clipped.y + clipped.height <= 4);
        assert!(clipped.contains(1, 1));
    }

    #[test]
    fn sample_grid_from_overview_maps_source_coordinates() {
        // 4x4 overview of an 8x8 image: each overview pixel covers 2x2 source pixels.
        let overview = test_pixels(4, 4);
        let grid = sample_grid_from_overview(&overview, (4, 4), (8, 8), 5, 5, 3, None).unwrap();
        assert_eq!((grid.x, grid.y, grid.width, grid.height), (4, 4, 3, 3));
        // Source (4,4) → overview (2,2) → r = 20, g = 20; source (6,6) → overview (3,3).
        assert_eq!(grid.pixel_at(4, 4), Some([20, 20, 77, 255]));
        assert_eq!(grid.pixel_at(6, 6), Some([30, 30, 77, 255]));
        assert!(sample_grid_from_overview(&overview, (4, 4), (8, 8), 8, 0, 3, None).is_err());
    }

    #[test]
    fn magnifier_patch_scales_cells_isolates_and_draws_grid_and_centre() {
        let rgba = test_pixels(5, 5);
        let grid = PixelGrid {
            image_width: 5,
            image_height: 5,
            x: 0,
            y: 0,
            width: 5,
            height: 5,
            rgba,
        };
        let patch = magnifier_patch(&grid, Channel::Red, 8, true, true);
        assert_eq!((patch.width, patch.height), (40, 40));
        // Cell (0,0) is source pixel (0,0) = [0, 0, 77, 255]; red isolated → [0,0,0,255].
        assert_eq!(patch.pixel(0, 0), Some([0, 0, 0, 255]));
        // Cell (1,2) interior (not on a grid line) is source pixel (1,2): r = 10.
        assert_eq!(patch.pixel(10, 18), Some([10, 10, 10, 255]));
        // Grid line on the right edge of cell (0,0).
        assert_eq!(patch.pixel(7, 2), Some([22, 22, 26, 255]));
        // Centre cell (2,2) is outlined: its top-left border pixel is the centre colour.
        assert_eq!(patch.pixel(2 * 8, 2 * 8), Some([245, 245, 247, 255]));
        // Interior of the centre cell is untouched (source pixel (2,2): r=20).
        assert_eq!(patch.pixel(2 * 8 + 3, 2 * 8 + 3), Some([20, 20, 20, 255]));
        // RGB keeps source colours.
        let rgb = magnifier_patch(&grid, Channel::Rgb, 4, false, false);
        assert_eq!((rgb.width, rgb.height), (20, 20));
        assert_eq!(rgb.pixel(0, 0), Some([0, 0, 77, 255]));
        assert_eq!(rgb.pixel(7, 11), Some([10, 20, 77, 128]));
        // Minimum scale is honoured by the constant; a tiny cell still produces a patch.
        const { assert!(MAGNIFIER_MIN_SCALE >= 8) };
        let tiny = magnifier_patch(&grid, Channel::Luma, 1, true, true);
        assert_eq!((tiny.width, tiny.height), (5, 5));
    }

    #[test]
    fn downscale_rgba_box_averages_and_preserves_small_images() {
        // 4x2 image: left half red-ish, right half blue-ish.
        let rgba = vec![
            200, 0, 0, 255, 200, 0, 0, 255, 0, 0, 200, 255, 0, 0, 200, 255, 200, 0, 0, 255, 200, 0,
            0, 255, 0, 0, 200, 255, 0, 0, 200, 255,
        ];
        let (out, w, h) = downscale_rgba(&rgba, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[0..4], &[200, 0, 0, 255]);
        assert_eq!(&out[4..8], &[0, 0, 200, 255]);
        let (same, sw, sh) = downscale_rgba(&rgba, 4, 2, 192);
        assert_eq!((sw, sh), (4, 2));
        assert_eq!(same, rgba);
        let (empty, ew, eh) = downscale_rgba(&[], 0, 0, 10);
        assert_eq!((ew, eh), (0, 0));
        assert!(empty.is_empty());
    }

    #[test]
    fn minimap_layout_fits_and_click_maps_back_to_image() {
        // Wide image letterboxed in a square box: 200x100 in 100x100 → 100x50 at y=25.
        let layout = minimap_layout(200, 100, 100.0, 100.0);
        assert_eq!((layout.image_x, layout.image_y), (0.0, 25.0));
        assert_eq!((layout.image_w, layout.image_h), (100.0, 50.0));
        assert_eq!(layout.image_to_box(100.0, 50.0), (50.0, 50.0));
        // Click-to-jump maps a box point back to the same source coordinate.
        let (ix, iy) = layout.box_to_image(25.0, 37.5);
        assert!((ix - 50.0).abs() < 1e-3 && (iy - 25.0).abs() < 1e-3);
        // Letterbox clicks clamp to the image edges.
        assert_eq!(layout.box_to_image(50.0, 0.0), (100.0, 0.0));
        assert_eq!(layout.box_to_image(-50.0, 500.0), (0.0, 100.0));
        // Tall image: 100x200 in 100x100 → 50x100 at x=25.
        let tall = minimap_layout(100, 200, 100.0, 100.0);
        assert_eq!((tall.image_x, tall.image_y), (25.0, 0.0));
        assert_eq!((tall.image_w, tall.image_h), (50.0, 100.0));
        // Degenerate sizes are safe.
        let zero = minimap_layout(0, 0, 100.0, 100.0);
        assert_eq!(zero.image_w, 0.0);
        assert_eq!(zero.box_to_image(10.0, 10.0), (0.0, 0.0));
    }

    #[test]
    fn minimap_viewport_rect_tracks_zoom_pan_and_rotation() {
        let layout = minimap_layout(200, 100, 100.0, 100.0);
        let mut viewport = Viewport::new(200, 100);
        // Whole image visible at fit: rect covers the fitted image rectangle.
        let fb_w = 1000;
        let fb_h = 500;
        viewport.zoom = 0.25;
        let (x, y, w, h) = layout.viewport_rect(&viewport, fb_w, fb_h, 2.0);
        assert!((x - layout.image_x).abs() < 1e-3);
        assert!((y - layout.image_y).abs() < 1e-3);
        assert!((w - layout.image_w).abs() < 1e-3);
        assert!((h - layout.image_h).abs() < 1e-3);
        // Zoom in at the centre: rect shrinks around the centre.
        viewport.zoom = 5.0;
        let (x, _y, w, h) = layout.viewport_rect(&viewport, fb_w, fb_h, 2.0);
        assert!(w < layout.image_w && h < layout.image_h);
        assert!((x + w / 2.0 - 50.0).abs() < 1e-3);
        // Pan to the right edge: the rect stays clamped inside the image.
        viewport.center_x = 200.0;
        let (x, _y, w, _h) = layout.viewport_rect(&viewport, fb_w, fb_h, 2.0);
        assert!((x + w - (layout.image_x + layout.image_w)).abs() < 1e-3);
        // Rotated 90°: the visible rect still stays within the image rectangle.
        viewport.center_x = 100.0;
        viewport.center_y = 50.0;
        viewport.rotation = Rotation::Cw90;
        let (x, y, w, h) = layout.viewport_rect(&viewport, fb_w, fb_h, 2.0);
        assert!(x >= layout.image_x - 1e-3 && y >= layout.image_y - 1e-3);
        assert!(x + w <= layout.image_x + layout.image_w + 1e-3);
        assert!(y + h <= layout.image_y + layout.image_h + 1e-3);
        // Extreme zoom-out still yields a visible minimum-size rectangle.
        viewport.zoom = 0.0001;
        viewport.rotation = Rotation::None;
        let (x, y, w, h) = layout.viewport_rect(&viewport, fb_w, fb_h, 2.0);
        assert!(w >= 2.0 - 1e-3 && h >= 2.0 - 1e-3);
        assert!(x >= layout.image_x - 1e-3 && x + w <= layout.image_x + layout.image_w + 1e-3);
        assert!(y >= layout.image_y - 1e-3 && y + h <= layout.image_y + layout.image_h + 1e-3);
    }

    #[test]
    fn inspect_grid_from_file_reports_center_rgba_and_isolated_pixels() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-inspect-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("grid.png");
        let mut img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
        img.put_pixel(3, 4, image::Rgba([100, 150, 200, 128]));
        img.save(&path).unwrap();

        let report =
            inspect_grid_from_file(&path, 3, 4, 5, Channel::Rgb, None, Profile::Default).unwrap();
        assert_eq!((report.image.width, report.image.height), (8, 8));
        assert_eq!(
            (
                report.grid.x,
                report.grid.y,
                report.grid.width,
                report.grid.height
            ),
            (1, 2, 5, 5)
        );
        assert_eq!(report.pixel.x, 3);
        assert_eq!(report.pixel.y, 4);
        assert_eq!(report.pixel.rgba, [100, 150, 200, 128]);
        assert_eq!(report.pixel.hex, "#6496c8");
        assert_eq!(report.pixel.isolated, [100, 150, 200, 128]);
        assert_eq!(report.pixels.len(), 25);
        // Row-major: index 2*5+2 is the centre pixel.
        assert_eq!(report.pixels[12], [100, 150, 200, 128]);
        assert_eq!(report.pixels[0], [10, 20, 30, 255]);

        // Channel isolation applies to the reported pixels and centre pixel.
        let red =
            inspect_grid_from_file(&path, 3, 4, 5, Channel::Red, None, Profile::Default).unwrap();
        assert_eq!(red.pixel.rgba, [100, 150, 200, 128]);
        assert_eq!(red.pixel.isolated, [100, 100, 100, 255]);
        assert_eq!(red.pixels[12], [100, 100, 100, 255]);
        assert_eq!(red.pixels[0], [10, 10, 10, 255]);
        assert_eq!(red.channel.token(), "r");

        // ROI bounds clip the grid and reject an `at` outside the region.
        let roi = Region::new(0, 0, 4, 4).unwrap();
        let clipped =
            inspect_grid_from_file(&path, 2, 2, 7, Channel::Rgb, Some(roi), Profile::Default)
                .unwrap();
        assert!(clipped.grid.x + clipped.grid.width <= 4);
        assert!(clipped.grid.y + clipped.grid.height <= 4);
        assert!(clipped.grid.width == 3 || clipped.grid.width == 4);
        let err = inspect_grid_from_file(&path, 6, 6, 5, Channel::Rgb, Some(roi), Profile::Default)
            .unwrap_err();
        assert!(crate::region::region_error_of(err.as_ref()).is_some());
        // Out-of-image coordinates and invalid sizes are invalid_argument errors.
        let err = inspect_grid_from_file(&path, 8, 0, 5, Channel::Rgb, None, Profile::Default)
            .unwrap_err();
        assert!(crate::region::region_error_of(err.as_ref()).is_some());
        let err = inspect_grid_from_file(&path, 0, 0, 0, Channel::Rgb, None, Profile::Default)
            .unwrap_err();
        assert!(crate::region::region_error_of(err.as_ref()).is_some());

        // Serialises with the documented JSON field names.
        let json = serde_json::to_value(&red).unwrap();
        assert_eq!(json["channel"], "r");
        assert_eq!(json["image"]["width"], 8);
        assert_eq!(json["at"]["x"], 3);
        assert_eq!(json["grid"]["width"], 5);
        assert_eq!(json["pixel"]["hex"], "#6496c8");
        assert_eq!(json["pixels"].as_array().unwrap().len(), 25);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn framebuffer_channel_isolation_matches_pixel_helper() {
        let mut fb = Framebuffer::new(3, 2);
        fb.clear([9, 8, 7]);
        let rect = crate::PixelRect {
            x0: 0,
            y0: 0,
            x1: 3,
            y1: 2,
        };
        isolate_rect_in_place(fb.rgba_mut(), 3, rect, Channel::Blue);
        assert_eq!(fb.pixel(1, 1), Some([7, 7, 7, 255]));
    }
}
