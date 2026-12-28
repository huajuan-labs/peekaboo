//! Software framebuffer and tile blitting.
//!
//! The renderer owns a plain RGBA8 framebuffer sized to the physical canvas and paints
//! image data into it with nearest-neighbour sampling. Tiles are passed in as borrowed
//! [`TileRef`]s so the same code works with in-memory test tiles and with the LRU tile
//! cache. Nothing here touches the filesystem, threads or any UI crate.

use crate::viewport::{ImageRect, PixelRect, Rotation, Viewport};

/// Background colour of the letterbox around the image (design token `bg-canvas`).
pub const BACKGROUND_RGB: [u8; 3] = [5, 5, 6];

/// RGBA8 framebuffer sized to the physical canvas.
#[derive(Debug)]
pub struct Framebuffer {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    dirty: Option<PixelRect>,
    reservation: Option<crate::quota::Reservation>,
}

impl Clone for Framebuffer {
    fn clone(&self) -> Self {
        // A pixel-wise copy is untracked like `Framebuffer::new`; the caller's tracked
        // allocation stays bound to the original framebuffer's reservation.
        Self {
            width: self.width,
            height: self.height,
            rgba: self.rgba.clone(),
            dirty: self.dirty,
            reservation: None,
        }
    }
}

impl PartialEq for Framebuffer {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.rgba == other.rgba
    }
}

impl Eq for Framebuffer {}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            rgba: vec![0; width as usize * height as usize * 4],
            dirty: PixelRect::full(width, height),
            reservation: None,
        }
    }

    /// Builds a framebuffer whose RGBA buffer is reserved in `Category::Framebuffer` of `qm`.
    ///
    /// # Errors
    /// [`crate::quota::QuotaError`] when the reservation exceeds the framebuffer category cap
    /// or the profile total.
    pub fn new_with_quota(
        width: u32,
        height: u32,
        qm: &crate::quota::QuotaManager,
    ) -> Result<Self, crate::quota::QuotaError> {
        let bytes = width as usize * height as usize * 4;
        let reservation = qm.reserve(crate::quota::Category::Framebuffer, bytes)?;
        Ok(Self {
            width,
            height,
            rgba: vec![0; bytes],
            dirty: PixelRect::full(width, height),
            reservation: Some(reservation),
        })
    }

    /// Rectangle changed since the caller last took it, if any.
    pub fn dirty_rect(&self) -> Option<PixelRect> {
        self.dirty
    }

    /// Returns the dirty rectangle and clears the pending mark.
    pub fn take_dirty_rect(&mut self) -> Option<PixelRect> {
        self.dirty.take()
    }

    /// Forgets any pending dirty mark (call after uploading the region).
    pub fn clear_dirty(&mut self) {
        self.dirty = None;
    }

    /// Marks `rect` (clamped to the framebuffer) as changed, merging with the pending mark.
    pub fn mark_dirty(&mut self, rect: PixelRect) {
        let Some(rect) = rect.clamp(self.width, self.height) else {
            return;
        };
        self.dirty = Some(match self.dirty {
            Some(existing) => existing.union(rect),
            None => rect,
        });
    }

    /// Marks the whole framebuffer as changed.
    pub fn mark_all_dirty(&mut self) {
        if let Some(full) = PixelRect::full(self.width, self.height) {
            self.mark_dirty(full);
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub fn rgba_mut(&mut self) -> &mut [u8] {
        &mut self.rgba
    }

    /// Resizes the framebuffer; the contents become undefined (zeroed) when the size changes.
    /// On a quota-tracked framebuffer a resize that would exceed quota is refused (no-op);
    /// use [`Framebuffer::resize_checked`] to observe the error explicitly.
    pub fn resize(&mut self, width: u32, height: u32) {
        let _ = self.resize_checked(width, height);
    }

    /// Resizes the framebuffer and, when quota-tracked, resizes its `Category::Framebuffer`
    /// reservation atomically before allocating.
    ///
    /// # Errors
    /// [`crate::quota::QuotaError`] when the new size exceeds the framebuffer cap or profile total.
    pub fn resize_checked(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(), crate::quota::QuotaError> {
        if self.width != width || self.height != height {
            if let Some(guard) = self.reservation.as_mut() {
                guard.resize(width as usize * height as usize * 4)?;
            }
            self.width = width;
            self.height = height;
            self.rgba.resize(width as usize * height as usize * 4, 0);
            self.dirty = None;
            self.mark_all_dirty();
        }
        Ok(())
    }

    /// Fills the framebuffer with an opaque colour.
    pub fn clear(&mut self, rgb: [u8; 3]) {
        let fill = [rgb[0], rgb[1], rgb[2], 255];
        for px in self.rgba.as_chunks_mut::<4>().0 {
            *px = fill;
        }
        self.mark_all_dirty();
    }

    /// Fills only `rect` (clamped to the framebuffer) with an opaque colour and marks it
    /// dirty; pixels outside the rectangle are untouched.
    pub fn clear_region(&mut self, rgb: [u8; 3], rect: PixelRect) {
        let Some(rect) = rect.clamp(self.width, self.height) else {
            return;
        };
        let fill = [rgb[0], rgb[1], rgb[2], 255];
        for y in rect.y0..rect.y1 {
            let start = ((y * self.width + rect.x0) * 4) as usize;
            let end = ((y * self.width + rect.x1) * 4) as usize;
            for px in self.rgba[start..end].as_chunks_mut::<4>().0 {
                *px = fill;
            }
        }
        self.mark_dirty(rect);
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = ((y * self.width + x) * 4) as usize;
        Some([
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ])
    }

    fn put(&mut self, x: u32, y: u32, px: [u8; 4]) {
        let i = ((y * self.width + x) * 4) as usize;
        self.rgba[i..i + 4].copy_from_slice(&px);
    }
}

/// Persistent BGRA upload staging frame paired with a [`Framebuffer`].
///
/// Mirrors the shell's dirty-row RGBA → BGRA staging buffer and reserves its bytes against
/// `Category::UiShell` (window/surface upload buffers) for the lifetime of the staging frame.
pub struct StagingFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    reservation: crate::quota::Reservation,
}

impl StagingFrame {
    /// Allocates a quota-accounted staging frame of `width x height` RGBA-sized pixels.
    ///
    /// # Errors
    /// [`crate::quota::QuotaError`] when the reservation exceeds `ui_shell` or profile total.
    pub fn new(
        width: u32,
        height: u32,
        qm: &crate::quota::QuotaManager,
    ) -> Result<Self, crate::quota::QuotaError> {
        let bytes = width as usize * height as usize * 4;
        let reservation = qm.reserve(crate::quota::Category::UiShell, bytes)?;
        Ok(Self {
            width,
            height,
            bgra: vec![0; bytes],
            reservation,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn bytes(&self) -> usize {
        self.bgra.len()
    }

    pub fn bgra(&self) -> &[u8] {
        &self.bgra
    }

    /// Resizes staging storage and its reservation atomically before allocating.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), crate::quota::QuotaError> {
        if self.width != width || self.height != height {
            self.reservation
                .resize(width as usize * height as usize * 4)?;
            self.width = width;
            self.height = height;
            self.bgra.resize(width as usize * height as usize * 4, 0);
        }
        Ok(())
    }

    /// Copies only `fb`'s dirty rows into the BGRA staging frame and clears `fb`'s dirty mark.
    pub fn upload_from(
        &mut self,
        fb: &mut Framebuffer,
    ) -> Result<Option<PixelRect>, crate::quota::QuotaError> {
        self.resize(fb.width(), fb.height())?;
        let dirty = fb.take_dirty_rect();
        if let Some(rect) = dirty {
            let stride = self.width as usize * 4;
            let src = fb.rgba();
            for y in rect.y0..rect.y1 {
                let start = y as usize * stride + rect.x0 as usize * 4;
                let end = y as usize * stride + rect.x1 as usize * 4;
                let dst = &mut self.bgra[start..end];
                dst.copy_from_slice(&src[start..end]);
                for px in dst.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
            }
        }
        Ok(dirty)
    }
}

/// Borrowed RGBA8 tile positioned in image space (`x`, `y` = image-pixel origin).
#[derive(Debug, Clone, Copy)]
pub struct TileRef<'a> {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

impl<'a> TileRef<'a> {
    /// # Panics
    /// Panics if `rgba.len()` is not `width * height * 4`.
    pub fn new(x: u32, y: u32, width: u32, height: u32, rgba: &'a [u8]) -> Self {
        assert_eq!(
            rgba.len(),
            width as usize * height as usize * 4,
            "tile buffer must be width * height * 4 bytes"
        );
        Self {
            x,
            y,
            width,
            height,
            rgba,
        }
    }

    /// Reference helper used by byte-identical parity tests against `fb_to_image`.
    #[cfg(test)]
    fn pixel(&self, sx: u32, sy: u32) -> [u8; 4] {
        let i = ((sy * self.width + sx) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

/// Blits one tile into the framebuffer with nearest-neighbour sampling.
///
/// The destination rectangle comes from [`Viewport::tile_dest_rect`] (`ceil` on both
/// edges), so adjacent tiles abut exactly: no 1 px seam, no hole, no overlap, at any
/// fractional pan offset and under quarter-turn rotation. Pixels are clipped to the
/// framebuffer. Returns the framebuffer rectangle touched, or `None` when the tile is
/// off-screen or empty.
pub fn blit_tile(
    fb: &mut Framebuffer,
    viewport: &Viewport,
    tile: TileRef<'_>,
    scale_factor: f32,
) -> Option<PixelRect> {
    blit_tile_clipped(fb, viewport, tile, scale_factor, None)
}

/// Like [`blit_tile`], but only writes pixels inside `clip` (intersected with the
/// framebuffer). Returns the framebuffer rectangle actually written, or `None`.
pub fn blit_tile_clipped(
    fb: &mut Framebuffer,
    viewport: &Viewport,
    tile: TileRef<'_>,
    scale_factor: f32,
    clip: Option<PixelRect>,
) -> Option<PixelRect> {
    if tile.width == 0 || tile.height == 0 {
        return None;
    }
    let rect = viewport.tile_dest_rect(
        ImageRect::new(tile.x, tile.y, tile.width, tile.height),
        (fb.width, fb.height),
        scale_factor,
    )?;
    let rect = match clip {
        Some(clip) => rect.intersect(clip)?,
        None => rect,
    };
    let (fb_w, fb_h) = (fb.width, fb.height);
    let tile_w = tile.width as i64;
    let tile_h = tile.height as i64;
    // M1-22 / M1-32: quarter-turn rotations are separable in framebuffer axes, so every
    // rotation uses one row plan: resolve the axis-independent source coordinate once per
    // destination column as runs, then compute the other coordinate once per row (instead
    // of calling `fb_to_image` for every pixel). The arithmetic order matches `fb_to_image`
    // exactly so output stays byte-identical.
    let ppi = viewport.pixels_per_image(scale_factor);
    let half_w = fb_w as f32 * 0.5;
    let half_h = fb_h as f32 * 0.5;
    let center_x = viewport.center_x;
    let center_y = viewport.center_y;
    let stride = fb_w as usize * 4;
    let max_sx = tile_w - 1;
    let max_sy = tile_h - 1;
    let tile_row_bytes = tile.width as usize * 4;
    let rect_w = rect.width() as usize;
    let row_bytes = rect_w * 4;
    let rgba = &mut fb.rgba;
    match viewport.rotation {
        // `ix` depends only on dx, `iy` only on dy: runs of source x, one source y per row.
        Rotation::None | Rotation::Cw180 => {
            let (x_sign, y_sign) = if viewport.rotation == Rotation::None {
                (1.0_f32, 1.0_f32)
            } else {
                (-1.0_f32, -1.0_f32)
            };
            let mut runs: Vec<(usize, usize)> = Vec::new();
            for dx in rect.x0..rect.x1 {
                let ix = center_x + x_sign * (((dx as f32 + 0.5) - half_w) / ppi);
                let sx = ((ix.floor() as i64) - tile.x as i64).clamp(0, max_sx) as usize;
                let s = sx * 4;
                match runs.last_mut() {
                    Some((last, count)) if *last == s => *count += 1,
                    _ => runs.push((s, 1)),
                }
            }
            let mut previous: Option<(i64, usize)> = None;
            for dy in rect.y0..rect.y1 {
                let iy = center_y + y_sign * (((dy as f32 + 0.5) - half_h) / ppi);
                let sy = ((iy.floor() as i64) - tile.y as i64).clamp(0, max_sy);
                let dst_start = dy as usize * stride + rect.x0 as usize * 4;
                if let Some((prev_sy, prev_start)) = previous
                    && prev_sy == sy
                {
                    // Same source row as the previous destination row: repeat the row we
                    // just produced instead of blitting it again.
                    rgba.copy_within(prev_start..prev_start + row_bytes, dst_start);
                } else {
                    let src_row = &tile.rgba
                        [sy as usize * tile_row_bytes..(sy as usize + 1) * tile_row_bytes];
                    let dst_row = &mut rgba[dst_start..dst_start + row_bytes];
                    let mut chunks = dst_row.as_chunks_mut::<4>().0.iter_mut();
                    for &(s, count) in &runs {
                        let pixel = [src_row[s], src_row[s + 1], src_row[s + 2], src_row[s + 3]];
                        for px in chunks.by_ref().take(count) {
                            *px = pixel;
                        }
                    }
                }
                previous = Some((sy, dst_start));
            }
        }
        // `iy` depends only on dx, `ix` only on dy: runs of source y, one source x per row.
        Rotation::Cw90 | Rotation::Cw270 => {
            let (col_sign, row_sign) = if viewport.rotation == Rotation::Cw90 {
                (-1.0_f32, 1.0_f32)
            } else {
                (1.0_f32, -1.0_f32)
            };
            let mut runs: Vec<(usize, usize)> = Vec::new();
            for dx in rect.x0..rect.x1 {
                let iy = center_y + col_sign * (((dx as f32 + 0.5) - half_w) / ppi);
                let sy = ((iy.floor() as i64) - tile.y as i64).clamp(0, max_sy) as usize;
                let s = sy * tile_row_bytes;
                match runs.last_mut() {
                    Some((last, count)) if *last == s => *count += 1,
                    _ => runs.push((s, 1)),
                }
            }
            for dy in rect.y0..rect.y1 {
                let ix = center_x + row_sign * (((dy as f32 + 0.5) - half_h) / ppi);
                let sx = ((ix.floor() as i64) - tile.x as i64).clamp(0, max_sx) as usize;
                let row_base = sx * 4;
                let dst_start = dy as usize * stride + rect.x0 as usize * 4;
                let dst_row = &mut rgba[dst_start..dst_start + row_bytes];
                let mut chunks = dst_row.as_chunks_mut::<4>().0.iter_mut();
                for &(s, count) in &runs {
                    for px in chunks.by_ref().take(count) {
                        px.copy_from_slice(&tile.rgba[row_base + s..row_base + s + 4]);
                    }
                }
            }
        }
    }
    fb.mark_dirty(rect);
    Some(rect)
}

/// Draws the downscaled overview image (used below ~60 % zoom) with nearest-neighbour
/// sampling; pixels outside the image keep whatever is already in the framebuffer
/// (clear with [`BACKGROUND_RGB`] first for letterbox bars). Returns the number of
/// framebuffer pixels written.
pub fn blit_overview(
    fb: &mut Framebuffer,
    viewport: &Viewport,
    overview: &[u8],
    overview_size: (u32, u32),
    image_size: (u32, u32),
    scale_factor: f32,
) -> usize {
    blit_overview_clipped(
        fb,
        viewport,
        overview,
        overview_size,
        image_size,
        scale_factor,
        None,
    )
}

/// Like [`blit_overview`], but only writes pixels inside `clip` (intersected with the
/// framebuffer). Returns the number of framebuffer pixels written.
#[allow(clippy::too_many_arguments)]
pub fn blit_overview_clipped(
    fb: &mut Framebuffer,
    viewport: &Viewport,
    overview: &[u8],
    overview_size: (u32, u32),
    image_size: (u32, u32),
    scale_factor: f32,
    clip: Option<PixelRect>,
) -> usize {
    let (ow, oh) = overview_size;
    let (iw, ih) = image_size;
    if ow == 0 || oh == 0 || iw == 0 || ih == 0 {
        return 0;
    }
    assert_eq!(
        overview.len(),
        ow as usize * oh as usize * 4,
        "overview buffer must be width * height * 4 bytes"
    );
    let (fb_w, fb_h) = (fb.width, fb.height);
    let region = match clip {
        Some(clip) => match clip.clamp(fb_w, fb_h) {
            Some(region) => region,
            None => return 0,
        },
        None => PixelRect {
            x0: 0,
            y0: 0,
            x1: fb_w,
            y1: fb_h,
        },
    };
    let sx = ow as f32 / iw as f32;
    let sy = oh as f32 / ih as f32;

    // ZOOM-01: fast path for the common unrotated overview view. Derives the horizontal
    // image span once per frame and steps the overview sample coordinate in f64, avoiding
    // per-pixel rotation dispatch, bounds checks and dirty-rect accumulation. Parity with
    // the generic `fb_to_image` loop is enforced by a unit test.
    if viewport.rotation == Rotation::None {
        let ppi = viewport.pixels_per_image(scale_factor);
        let half_w = fb_w as f32 * 0.5;
        let half_h = fb_h as f32 * 0.5;
        let cx = viewport.center_x as f64;
        let inv_ppi = 1.0 / ppi as f64;
        let du = sx as f64 / ppi as f64;
        // Horizontal span where `0 <= ix < iw` (so the inner loop needs no bounds check).
        let x_start = (region.x0 as f64)
            .max((half_w as f64 - 0.5 - cx * ppi as f64).ceil())
            .max(0.0) as u32;
        let x_end = (region.x1 as f64)
            .min((half_w as f64 - 0.5 + (iw as f64 - cx) * ppi as f64).ceil())
            .min(fb_w as f64) as u32;
        let rgba = fb.rgba_mut();
        let stride = fb_w as usize * 4;
        let mut min_x = u32::MAX;
        let mut min_y = u32::MAX;
        let mut max_x = 0_u32;
        let mut max_y = 0_u32;
        let mut written = 0_usize;
        if x_start < x_end {
            for dy in region.y0..region.y1 {
                let iy = (dy as f32 + 0.5 - half_h) / ppi + viewport.center_y;
                if iy < 0.0 || iy >= ih as f32 {
                    continue;
                }
                let oy = ((iy * sy).floor() as i64).clamp(0, oh as i64 - 1) as usize;
                let src_row = &overview[oy * ow as usize * 4..(oy + 1) * ow as usize * 4];
                let dst_start = dy as usize * stride + x_start as usize * 4;
                let dst_end = dy as usize * stride + x_end as usize * 4;
                let mut u = (cx + (x_start as f64 + 0.5 - half_w as f64) * inv_ppi) * sx as f64;
                for (dst, _) in rgba[dst_start..dst_end]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(x_start..x_end)
                {
                    let ox = (u.floor() as i64).clamp(0, ow as i64 - 1) as usize;
                    dst.copy_from_slice(&src_row[ox * 4..ox * 4 + 4]);
                    u += du;
                }
                min_x = min_x.min(x_start);
                max_x = x_end;
                min_y = min_y.min(dy);
                max_y = dy + 1;
                written += (x_end - x_start) as usize;
            }
        }
        if written > 0 {
            fb.mark_dirty(PixelRect {
                x0: min_x,
                y0: min_y,
                x1: max_x,
                y1: max_y,
            });
        }
        return written;
    }

    let mut written = 0;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0;
    let mut max_y = 0;
    for dy in region.y0..region.y1 {
        for dx in region.x0..region.x1 {
            let (ix, iy) =
                viewport.fb_to_image(dx as f32 + 0.5, dy as f32 + 0.5, fb_w, fb_h, scale_factor);
            if ix < 0.0 || ix >= iw as f32 || iy < 0.0 || iy >= ih as f32 {
                continue;
            }
            let ox = ((ix * sx).floor() as i64).clamp(0, ow as i64 - 1) as u32;
            let oy = ((iy * sy).floor() as i64).clamp(0, oh as i64 - 1) as u32;
            let i = ((oy * ow + ox) * 4) as usize;
            fb.put(
                dx,
                dy,
                [
                    overview[i],
                    overview[i + 1],
                    overview[i + 2],
                    overview[i + 3],
                ],
            );
            min_x = min_x.min(dx);
            min_y = min_y.min(dy);
            max_x = max_x.max(dx + 1);
            max_y = max_y.max(dy + 1);
            written += 1;
        }
    }
    if written > 0 {
        fb.mark_dirty(PixelRect {
            x0: min_x,
            y0: min_y,
            x1: max_x,
            y1: max_y,
        });
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::Rotation;

    const SCALE: f32 = 2.0;
    const BG: [u8; 4] = [BACKGROUND_RGB[0], BACKGROUND_RGB[1], BACKGROUND_RGB[2], 255];

    fn all_rotations() -> [Rotation; 4] {
        [
            Rotation::None,
            Rotation::Cw90,
            Rotation::Cw180,
            Rotation::Cw270,
        ]
    }

    /// 2x2 tiles of 512 px, each a unique solid colour: R = tx*100+20, G = ty*100+30.
    fn tiles_2x2() -> Vec<Vec<u8>> {
        let mut tiles = Vec::new();
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let mut data = vec![0_u8; 512 * 512 * 4];
                for px in data.as_chunks_mut::<4>().0 {
                    px[0] = (tx * 100 + 20) as u8;
                    px[1] = (ty * 100 + 30) as u8;
                    px[2] = 200;
                    px[3] = 255;
                }
                tiles.push(data);
            }
        }
        tiles
    }

    fn draw_tiles(
        fb: &mut Framebuffer,
        vp: &Viewport,
        tiles: &[Vec<u8>],
        img_w: u32,
        img_h: u32,
        tile: u32,
    ) {
        fb.clear(BACKGROUND_RGB);
        let range = vp
            .visible_tile_range(tile, img_w, img_h, fb.width(), fb.height(), SCALE)
            .expect("image intersects framebuffer");
        for ty in range.1..=range.3 {
            for tx in range.0..=range.2 {
                let idx = (ty * 2 + tx) as usize;
                let x0 = tx * tile;
                let y0 = ty * tile;
                let tw = (img_w - x0).min(tile);
                let th = (img_h - y0).min(tile);
                let tref = TileRef::new(x0, y0, tw, th, &tiles[idx]);
                blit_tile(fb, vp, tref, SCALE).expect("visible tile has a destination rect");
            }
        }
    }

    #[test]
    fn framebuffer_resize_and_clear() {
        let mut fb = Framebuffer::new(4, 3);
        assert_eq!(fb.rgba().len(), 4 * 3 * 4);
        fb.clear([1, 2, 3]);
        assert_eq!(fb.pixel(3, 2), Some([1, 2, 3, 255]));
        assert_eq!(fb.pixel(4, 0), None);
        fb.resize(2, 2);
        assert_eq!((fb.width(), fb.height(), fb.rgba().len()), (2, 2, 16));
        fb.resize(2, 2);
        assert_eq!(fb.rgba().len(), 16);
    }

    /// Regression for the 1 px seam bug plus fit / 1:1 / rotate / fractional pan, now
    /// through the real blitter: every pixel whose centre maps inside the image gets tile
    /// data (never the background), letterbox pixels stay background.
    #[test]
    fn tiled_blit_has_no_seams_or_holes_across_fit_1to1_rotation_and_fractional_pan() {
        let (img_w, img_h, tile) = (1024_u32, 1024_u32, 512_u32);
        let (fb_w, fb_h) = (640_u32, 480_u32);
        let tiles = tiles_2x2();

        for rot in all_rotations() {
            let mut vps = [
                // 300 % fractional pan
                {
                    let mut vp = Viewport::new(img_w, img_h);
                    vp.zoom = 3.0;
                    vp.center_x = 512.13;
                    vp.center_y = 512.07;
                    vp.rotation = rot;
                    vp
                },
                // 1:1 fractional pan
                {
                    let mut vp = Viewport::new(img_w, img_h);
                    vp.zoom = 1.0;
                    vp.center_x = 511.37;
                    vp.center_y = 300.61;
                    vp.rotation = rot;
                    vp
                },
                // fit
                {
                    let mut vp = Viewport::new(img_w, img_h);
                    vp.rotation = rot;
                    vp.fit(img_w, img_h, fb_w, fb_h, SCALE);
                    vp
                },
            ];
            vps.iter_mut()
                .for_each(|vp| vp.clamp_center(img_w, img_h, fb_w, fb_h, SCALE));

            for (i, vp) in vps.iter().enumerate() {
                let mut fb = Framebuffer::new(fb_w, fb_h);
                draw_tiles(&mut fb, vp, &tiles, img_w, img_h, tile);
                for y in 0..fb_h {
                    for x in 0..fb_w {
                        let (ix, iy) =
                            vp.fb_to_image(x as f32 + 0.5, y as f32 + 0.5, fb_w, fb_h, SCALE);
                        let inside =
                            ix >= 0.0 && ix < img_w as f32 && iy >= 0.0 && iy < img_h as f32;
                        let got = fb.pixel(x, y).unwrap();
                        if inside {
                            assert_ne!(
                                got, BG,
                                "scenario {i} rot {rot:?}: background seam/hole at ({x}, {y})"
                            );
                            assert_eq!(got[3], 255);
                        } else {
                            assert_eq!(
                                got, BG,
                                "scenario {i} rot {rot:?}: letterbox pixel ({x}, {y}) painted"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Colour check for rotation: with the whole 2x2 image fitted, a clockwise quarter
    /// turn moves top-left -> top-right, top-right -> bottom-right, etc.
    #[test]
    fn rotation_moves_tile_quadrants_clockwise() {
        let (img_w, img_h, tile) = (1024_u32, 1024_u32, 512_u32);
        let tiles = tiles_2x2();
        let (fb_w, fb_h) = (400_u32, 400_u32);
        let mut vp = Viewport::new(img_w, img_h);
        vp.fit(img_w, img_h, fb_w, fb_h, SCALE);
        let mut fb = Framebuffer::new(fb_w, fb_h);

        let probe = |fb: &Framebuffer| {
            [
                fb.pixel(100, 100).unwrap(),
                fb.pixel(300, 100).unwrap(),
                fb.pixel(300, 300).unwrap(),
                fb.pixel(100, 300).unwrap(),
            ]
        };
        let tl = [20, 30, 200, 255]; // tile (0, 0)
        let tr = [120, 30, 200, 255]; // tile (1, 0)
        let br = [120, 130, 200, 255]; // tile (1, 1)
        let bl = [20, 130, 200, 255]; // tile (0, 1)

        // No rotation: TL, TR, BR, BL.
        draw_tiles(&mut fb, &vp, &tiles, img_w, img_h, tile);
        assert_eq!(probe(&fb), [tl, tr, br, bl]);

        // 90° clockwise: BL, TL, TR, BR.
        vp.rotation = Rotation::Cw90;
        draw_tiles(&mut fb, &vp, &tiles, img_w, img_h, tile);
        assert_eq!(probe(&fb), [bl, tl, tr, br]);

        // 180°: BR, BL, TL, TR.
        vp.rotation = Rotation::Cw180;
        draw_tiles(&mut fb, &vp, &tiles, img_w, img_h, tile);
        assert_eq!(probe(&fb), [br, bl, tl, tr]);

        // 270° clockwise: TR, BR, BL, TL.
        vp.rotation = Rotation::Cw270;
        draw_tiles(&mut fb, &vp, &tiles, img_w, img_h, tile);
        assert_eq!(probe(&fb), [tr, br, bl, tl]);
    }

    #[test]
    fn blit_tile_clips_to_framebuffer_edges() {
        let tile = vec![255_u8; 512 * 512 * 4];
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 4.0;
        vp.center_x = 10.0;
        vp.center_y = 10.0;
        let mut fb = Framebuffer::new(200, 150);
        fb.clear(BACKGROUND_RGB);
        let rect = blit_tile(&mut fb, &vp, TileRef::new(0, 0, 512, 512, &tile), SCALE)
            .expect("tile overlaps the framebuffer");
        assert!(rect.x1 <= 200 && rect.y1 <= 150);
        assert_eq!(fb.rgba().len(), 200 * 150 * 4);
        // Image (0, 0) lands at framebuffer (20, -5): clipped at the top, painted from x=20.
        assert_eq!(rect.x0, 20);
        assert_eq!(fb.pixel(0, 0), Some(BG), "clipped region stays untouched");
        assert_eq!(fb.pixel(20, 0), Some([255, 255, 255, 255]));
        assert_eq!(fb.pixel(199, 149), Some([255, 255, 255, 255]));

        // A tile far outside the framebuffer is skipped.
        assert!(
            blit_tile(
                &mut fb,
                &vp,
                TileRef::new(1000, 1000, 24, 24, &vec![0; 24 * 24 * 4]),
                SCALE
            )
            .is_none()
        );
    }

    #[test]
    fn overview_blit_draws_the_image_with_letterbox_bars() {
        let (img_w, img_h) = (1024_u32, 1024_u32);
        let (ow, oh) = (128_u32, 128_u32);
        let overview: Vec<u8> = [255_u8, 0, 0, 255]
            .iter()
            .copied()
            .cycle()
            .take((ow * oh * 4) as usize)
            .collect();
        let (fb_w, fb_h) = (400_u32, 200_u32);
        let mut vp = Viewport::new(img_w, img_h);
        vp.fit(img_w, img_h, fb_w, fb_h, SCALE);
        assert!(
            vp.zoom < 0.6,
            "fit of 1024 into 200 logical px is an overview zoom"
        );

        let mut fb = Framebuffer::new(fb_w, fb_h);
        fb.clear(BACKGROUND_RGB);
        let written = blit_overview(&mut fb, &vp, &overview, (ow, oh), (img_w, img_h), SCALE);
        assert_eq!(fb.pixel(200, 100), Some([255, 0, 0, 255]));
        assert_eq!(
            fb.pixel(2, 100),
            Some(BG),
            "left letterbox bar stays background"
        );
        assert_eq!(
            fb.pixel(397, 100),
            Some(BG),
            "right letterbox bar stays background"
        );
        assert!(written > 0 && written < (fb_w * fb_h) as usize);
    }
    #[test]
    fn unrotated_row_fast_path_matches_the_per_pixel_reference() {
        // M1-22: the unrotated blit hoists row mapping and slice writes; it must stay
        // byte-identical to the generic fb_to_image/put loop at any zoom, offset or clip.
        let (tw, th) = (37u32, 23u32);
        let tile_x = 11u32;
        let tile_y = 7u32;
        let mut data = vec![0u8; (tw * th * 4) as usize];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i * 7 % 251) as u8;
            px[1] = (i * 13 % 239) as u8;
            px[2] = (i * 29 % 233) as u8;
            px[3] = 255;
        }
        let tile = TileRef::new(tile_x, tile_y, tw, th, &data);

        let viewports = [
            Viewport {
                zoom: 3.0,
                center_x: 24.5,
                center_y: 15.25,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 0.37,
                center_x: 20.13,
                center_y: 19.87,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 1.0,
                center_x: 0.0,
                center_y: 0.0,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 7.3,
                center_x: 30.01,
                center_y: 16.99,
                rotation: Rotation::None,
            },
        ];
        for (fb_w, fb_h) in [(160u32, 100u32), (101, 57), (64, 64)] {
            for vp in &viewports {
                for clip in [
                    None,
                    Some(PixelRect {
                        x0: 11,
                        y0: 9,
                        x1: 90,
                        y1: 55,
                    }),
                ] {
                    let mut fast = Framebuffer::new(fb_w, fb_h);
                    fast.clear(BACKGROUND_RGB);
                    let mut slow = Framebuffer::new(fb_w, fb_h);
                    slow.clear(BACKGROUND_RGB);

                    let fast_rect = blit_tile_clipped(&mut fast, vp, tile, 2.0, clip);

                    // Reference: the previous per-pixel fb_to_image + bounds-checked put loop.
                    let dest = vp.tile_dest_rect(
                        ImageRect::new(tile.x, tile.y, tile.width, tile.height),
                        (fb_w, fb_h),
                        2.0,
                    );
                    let slow_rect = dest.and_then(|r| match clip {
                        Some(c) => r.intersect(c),
                        None => Some(r),
                    });
                    if let Some(rect) = slow_rect {
                        for dy in rect.y0..rect.y1 {
                            for dx in rect.x0..rect.x1 {
                                let (ix, iy) = vp.fb_to_image(
                                    dx as f32 + 0.5,
                                    dy as f32 + 0.5,
                                    fb_w,
                                    fb_h,
                                    2.0,
                                );
                                let sx = (ix.floor() as i64 - tile.x as i64)
                                    .clamp(0, tile.width as i64 - 1)
                                    as u32;
                                let sy = (iy.floor() as i64 - tile.y as i64)
                                    .clamp(0, tile.height as i64 - 1)
                                    as u32;
                                slow.put(dx, dy, tile.pixel(sx, sy));
                            }
                        }
                        slow.mark_dirty(rect);
                    }

                    assert_eq!(
                        fast_rect, slow_rect,
                        "rect mismatch vp={vp:?} clip={clip:?}"
                    );
                    assert_eq!(
                        fast.rgba, slow.rgba,
                        "pixels mismatch vp={vp:?} clip={clip:?}"
                    );
                    assert_eq!(fast.dirty_rect(), slow.dirty_rect());
                }
            }
        }
    }

    #[test]
    fn rotated_row_plan_matches_the_per_pixel_reference() {
        // M1-32: the row plan hoists per-column/per-row float transforms for every
        // quarter-turn rotation; it must stay byte-identical to the generic fb_to_image
        // + bounds-checked put loop at any zoom, offset or clip.
        let (tw, th) = (37_u32, 23_u32);
        let tile_x = 11_u32;
        let tile_y = 7_u32;
        let mut data = vec![0_u8; (tw * th * 4) as usize];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i * 7 % 251) as u8;
            px[1] = (i * 13 % 239) as u8;
            px[2] = (i * 29 % 233) as u8;
            px[3] = 255;
        }
        let tile = TileRef::new(tile_x, tile_y, tw, th, &data);
        let viewports = [
            Viewport {
                zoom: 3.0,
                center_x: 24.5,
                center_y: 15.25,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 0.37,
                center_x: 20.13,
                center_y: 19.87,
                rotation: Rotation::Cw90,
            },
            Viewport {
                zoom: 1.0,
                center_x: 0.0,
                center_y: 0.0,
                rotation: Rotation::Cw180,
            },
            Viewport {
                zoom: 7.3,
                center_x: 30.01,
                center_y: 16.99,
                rotation: Rotation::Cw270,
            },
        ];
        for rot in all_rotations() {
            for vp in &viewports {
                for (fb_w, fb_h) in [(160_u32, 100_u32), (101, 57)] {
                    for clip in [
                        None,
                        Some(PixelRect {
                            x0: 11,
                            y0: 9,
                            x1: 90,
                            y1: 55,
                        }),
                    ] {
                        let mut vp = *vp;
                        vp.rotation = rot;
                        let mut fast = Framebuffer::new(fb_w, fb_h);
                        fast.clear(BACKGROUND_RGB);
                        let mut slow = fast.clone();

                        let fast_rect = blit_tile_clipped(&mut fast, &vp, tile, 2.0, clip);
                        let dest = vp.tile_dest_rect(
                            ImageRect::new(tile.x, tile.y, tile.width, tile.height),
                            (fb_w, fb_h),
                            2.0,
                        );
                        let slow_rect = dest.and_then(|r| match clip {
                            Some(c) => r.intersect(c),
                            None => Some(r),
                        });
                        if let Some(rect) = slow_rect {
                            for dy in rect.y0..rect.y1 {
                                for dx in rect.x0..rect.x1 {
                                    let (ix, iy) = vp.fb_to_image(
                                        dx as f32 + 0.5,
                                        dy as f32 + 0.5,
                                        fb_w,
                                        fb_h,
                                        2.0,
                                    );
                                    let sx = (ix.floor() as i64 - tile.x as i64)
                                        .clamp(0, tile.width as i64 - 1)
                                        as u32;
                                    let sy = (iy.floor() as i64 - tile.y as i64)
                                        .clamp(0, tile.height as i64 - 1)
                                        as u32;
                                    slow.put(dx, dy, tile.pixel(sx, sy));
                                }
                            }
                            slow.mark_dirty(rect);
                        }

                        assert_eq!(
                            fast_rect, slow_rect,
                            "rect mismatch vp={vp:?} clip={clip:?}"
                        );
                        assert_eq!(
                            fast.rgba, slow.rgba,
                            "pixels mismatch vp={vp:?} clip={clip:?}"
                        );
                        assert_eq!(fast.dirty_rect(), slow.dirty_rect());
                    }
                }
            }
        }
    }

    #[test]
    fn overview_fast_path_matches_the_per_pixel_reference() {
        // ZOOM-01: the unrotated overview fast path must stay byte-identical to the
        // generic fb_to_image/put loop at any zoom, centre, scale factor or clip.
        let (iw, ih) = (4096_u32, 3072_u32);
        let (ow, oh) = (64_u32, 48_u32);
        let mut overview = vec![0_u8; (ow * oh * 4) as usize];
        for (i, px) in overview.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i * 7 % 251) as u8;
            px[1] = (i * 13 % 239) as u8;
            px[2] = (i * 29 % 233) as u8;
            px[3] = 255;
        }
        let viewports = [
            Viewport {
                zoom: 0.2,
                center_x: 2048.0,
                center_y: 1536.0,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 0.43,
                center_x: 811.37,
                center_y: 2209.81,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 0.59,
                center_x: 3800.13,
                center_y: 77.91,
                rotation: Rotation::None,
            },
            Viewport {
                zoom: 1.1,
                center_x: 100.0,
                center_y: 2900.0,
                rotation: Rotation::None,
            },
        ];
        for (fb_w, fb_h) in [(160_u32, 100_u32), (101, 57)] {
            for scale in [1.0_f32, 2.0] {
                for vp in &viewports {
                    for clip in [
                        None,
                        Some(PixelRect {
                            x0: 11,
                            y0: 9,
                            x1: 90,
                            y1: 55,
                        }),
                    ] {
                        let mut fast = Framebuffer::new(fb_w, fb_h);
                        fast.clear(BACKGROUND_RGB);
                        let mut slow = fast.clone();
                        let region = clip
                            .map(|r| {
                                r.clamp(fb_w, fb_h).unwrap_or(PixelRect {
                                    x0: 0,
                                    y0: 0,
                                    x1: 0,
                                    y1: 0,
                                })
                            })
                            .unwrap_or(PixelRect {
                                x0: 0,
                                y0: 0,
                                x1: fb_w,
                                y1: fb_h,
                            });
                        let sx = ow as f32 / iw as f32;
                        let sy = oh as f32 / ih as f32;
                        let mut min_x = u32::MAX;
                        let mut min_y = u32::MAX;
                        let mut max_x = 0_u32;
                        let mut max_y = 0_u32;
                        let mut written = 0;
                        for dy in region.y0..region.y1 {
                            for dx in region.x0..region.x1 {
                                let (ix, iy) = vp.fb_to_image(
                                    dx as f32 + 0.5,
                                    dy as f32 + 0.5,
                                    fb_w,
                                    fb_h,
                                    scale,
                                );
                                if ix < 0.0 || ix >= iw as f32 || iy < 0.0 || iy >= ih as f32 {
                                    continue;
                                }
                                let ox = ((ix * sx).floor() as i64).clamp(0, ow as i64 - 1) as u32;
                                let oy = ((iy * sy).floor() as i64).clamp(0, oh as i64 - 1) as u32;
                                let i = ((oy * ow + ox) * 4) as usize;
                                slow.put(
                                    dx,
                                    dy,
                                    [
                                        overview[i],
                                        overview[i + 1],
                                        overview[i + 2],
                                        overview[i + 3],
                                    ],
                                );
                                min_x = min_x.min(dx);
                                min_y = min_y.min(dy);
                                max_x = max_x.max(dx + 1);
                                max_y = max_y.max(dy + 1);
                                written += 1;
                            }
                        }
                        if written > 0 {
                            slow.mark_dirty(PixelRect {
                                x0: min_x,
                                y0: min_y,
                                x1: max_x,
                                y1: max_y,
                            });
                        }
                        assert_eq!(
                            blit_overview_clipped(
                                &mut fast,
                                vp,
                                &overview,
                                (ow, oh),
                                (iw, ih),
                                scale,
                                clip
                            ),
                            written,
                            "written mismatch vp={vp:?} clip={clip:?}"
                        );
                        assert_eq!(
                            fast.rgba, slow.rgba,
                            "pixels mismatch vp={vp:?} clip={clip:?}"
                        );
                        assert_eq!(fast.dirty_rect(), slow.dirty_rect());
                    }
                }
            }
        }
    }
}
