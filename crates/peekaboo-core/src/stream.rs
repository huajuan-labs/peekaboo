//! Streaming display: render only the visible tiles plus a ring of neighbours.
//!
//! [`StreamRenderer`] ties the viewport, the tile cache and the framebuffer together.
//! One [`StreamRenderer::render`] call:
//!
//! 1. uses the overview image below [`OVERVIEW_ZOOM_THRESHOLD`] (resident tiles are kept),
//! 2. otherwise prefetches the one-tile ring around the visible tiles (best effort),
//! 3. blits every visible tile inside `TileCache::with_tile` (load → draw → release),
//! 4. releases every tile outside the visible-plus-neighbours keep set.
//!
//! A 50 MP image therefore never triggers a full-frame decode: only the tiles that
//! intersect the viewport and their immediate neighbours are ever decoded or resident.

use std::io;
use std::ops::Deref;

use crate::cache::{TileCache, TileData, TileDecoder, TileGrid};
use crate::display_color::{DerivedTileCache, DisplayColorPass};
use crate::render::{
    BACKGROUND_RGB, Framebuffer, blit_overview, blit_overview_clipped, blit_tile, blit_tile_clipped,
};
use crate::viewport::{ImageRect, PixelRect, Viewport};

/// Zoom below which the overview image is drawn instead of full-resolution tiles.
pub const OVERVIEW_ZOOM_THRESHOLD: f32 = 0.6;

/// Tiles kept around the visible range: one-tile ring.
pub const NEIGHBOUR_RADIUS: u32 = 1;

/// Maximum neighbour-ring tiles returned by [`StreamRenderer::prefetch_plan`] per pass.
pub const MAX_PREFETCH_PER_PASS: usize = 8;

/// Colour of the placeholder drawn where an individual tile failed to decode.
/// Distinct from [`BACKGROUND_RGB`] so a missing tile is never mistaken for letterboxing.
pub const PLACEHOLDER_RGB: [u8; 3] = [140, 42, 42];

/// Per-render statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamStats {
    /// Tiles intersecting the viewport this frame.
    pub visible_tiles: usize,
    /// Tiles actually blitted this frame (0 when the overview was used).
    pub drawn_tiles: usize,
    /// Tiles resident in the cache after the render (visible + neighbours).
    pub resident_tiles: usize,
    /// True when the low-zoom overview path was taken.
    pub overview_used: bool,
}

/// One tile that failed to decode during a render pass (M1-24).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileRenderError {
    pub tx: u32,
    pub ty: u32,
    pub message: String,
}

/// Outcome of a render pass: frame statistics plus per-tile failures.
///
/// A missing or corrupt tile does not abort the frame: the affected tile region is
/// painted with [`PLACEHOLDER_RGB`] and the error is reported here so the shell can
/// show it instead of uploading an unexplained half-drawn frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderReport {
    pub stats: StreamStats,
    pub tile_errors: Vec<TileRenderError>,
}

impl Deref for RenderReport {
    type Target = StreamStats;

    fn deref(&self) -> &Self::Target {
        &self.stats
    }
}

impl RenderReport {
    fn with_errors(stats: StreamStats, tile_errors: &[TileRenderError]) -> Self {
        Self {
            stats,
            tile_errors: tile_errors.to_vec(),
        }
    }
}

/// Expands a visible tile range `(tx0, ty0, tx1, ty1)` by `radius` tiles and clamps it to
/// the tile grid.
pub fn expand_tile_range(
    visible: (u32, u32, u32, u32),
    grid: &TileGrid,
    radius: u32,
) -> (u32, u32, u32, u32) {
    let tx0 = visible.0.saturating_sub(radius);
    let ty0 = visible.1.saturating_sub(radius);
    let tx1 = visible
        .2
        .saturating_add(radius)
        .min(grid.tile_count_x() - 1);
    let ty1 = visible
        .3
        .saturating_add(radius)
        .min(grid.tile_count_y() - 1);
    (tx0, ty0, tx1, ty1)
}

/// Smallest rectangle containing both optional rectangles.
fn union_rects(a: Option<PixelRect>, b: Option<PixelRect>) -> Option<PixelRect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

/// Returns up to four disjoint rectangles covering `outer \ inner`.
fn subtract_rect(outer: PixelRect, inner: PixelRect) -> Vec<PixelRect> {
    let Some(overlap) = outer.intersect(inner) else {
        return vec![outer];
    };
    let mut out = Vec::with_capacity(4);
    if overlap.y0 > outer.y0 {
        out.push(PixelRect {
            x0: outer.x0,
            y0: outer.y0,
            x1: outer.x1,
            y1: overlap.y0,
        });
    }
    if overlap.y1 < outer.y1 {
        out.push(PixelRect {
            x0: outer.x0,
            y0: overlap.y1,
            x1: outer.x1,
            y1: outer.y1,
        });
    }
    if overlap.x0 > outer.x0 {
        out.push(PixelRect {
            x0: outer.x0,
            y0: overlap.y0,
            x1: overlap.x0,
            y1: overlap.y1,
        });
    }
    if overlap.x1 < outer.x1 {
        out.push(PixelRect {
            x0: overlap.x1,
            y0: overlap.y0,
            x1: outer.x1,
            y1: overlap.y1,
        });
    }
    out
}

/// Shifts the RGBA pixels of `dst` by `(dx, dy)` in place, copying from `src`
/// (already offset by `-dx, -dy`). Rows are visited in the order dictated by the
/// sign of `dy` so a source row is never overwritten before it is read; `copy_within`
/// handles the horizontal overlap within each row. No temporary allocation.
fn shift_rgba_rows(rgba: &mut [u8], fb_w: u32, dst: PixelRect, dx: i32, dy: i32) {
    let stride = fb_w as usize * 4;
    let row_bytes = dst.width() as usize * 4;
    let src_x0 = dst.x0 as i64 - dx as i64;
    let ys: Vec<u32> = if dy > 0 {
        (dst.y0..dst.y1).rev().collect()
    } else {
        (dst.y0..dst.y1).collect()
    };
    for y in ys {
        let src_y = y as i64 - dy as i64;
        let src_start = (src_y as usize * stride) + src_x0 as usize * 4;
        let src_end = src_start + row_bytes;
        let dst_start = y as usize * stride + dst.x0 as usize * 4;
        rgba.copy_within(src_start..src_end, dst_start);
    }
}

/// Identifies the last rendered frame for dirty-rect decisions.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FrameKey {
    fb_w: u32,
    fb_h: u32,
    viewport: Viewport,
    scale_factor: f32,
    overview_used: bool,
    pass_hash: u64,
}

/// Streaming tile renderer: viewport + LRU tile cache + framebuffer.
pub struct StreamRenderer<D: TileDecoder> {
    grid: TileGrid,
    pub cache: TileCache<D>,
    /// Total tile-cache cap shared by raw and derived tiles (M3-09).
    base_quota_bytes: usize,
    neighbour_radius: u32,
    startup_prefetch: bool,
    /// When true the neighbour ring is decoded off the UI thread via
    /// [`StreamRenderer::prefetch_plan`] + [`StreamRenderer::backfill_tile`] instead of
    /// synchronously inside `render_dirty` / `render` (M1-30).
    background_prefetch: bool,
    /// Keep set of the last rendered frame; stale background backfills outside it are dropped.
    keep_range: Option<(u32, u32, u32, u32)>,
    warmed_up: bool,
    /// Draw the overview regardless of zoom (used while tiles are still being prepared).
    force_overview: bool,
    /// Display colour pass (M3-09); no-op by default.
    color_pass: DisplayColorPass,
    /// Derived tiles for the active pass, inside the existing tile-cache cap.
    derived: DerivedTileCache,
    /// Transformed overview raster for the active pass, computed once per pass hash.
    derived_overview: Option<(u64, Vec<u8>)>,
    stats: StreamStats,
    last_frame: Option<FrameKey>,
    last_tile_errors: Vec<TileRenderError>,
}

impl<D: TileDecoder> StreamRenderer<D> {
    pub fn new(grid: TileGrid, decoder: D, quota_bytes: usize) -> Self {
        Self {
            grid,
            cache: TileCache::new(grid, decoder, quota_bytes),
            base_quota_bytes: quota_bytes,
            neighbour_radius: NEIGHBOUR_RADIUS,
            startup_prefetch: false,
            background_prefetch: false,
            keep_range: None,
            warmed_up: false,
            force_overview: false,
            color_pass: DisplayColorPass::noop(),
            derived: DerivedTileCache::new(quota_bytes),
            derived_overview: None,
            stats: StreamStats::default(),
            last_frame: None,
            last_tile_errors: Vec::new(),
        }
    }

    /// Sets the display colour pass. A changed pass bumps the generation and drops only
    /// derived entries — raw tiles and disk cache are untouched, and the next frame is
    /// marked dirty so the new transform is painted.
    pub fn set_color_pass(&mut self, pass: DisplayColorPass) {
        if self.color_pass != pass {
            // Keep raw and derived tiles inside the same existing cap: reserve 40% of
            // the cap for derived tiles whenever a non-no-op pass is active.
            let derived_reserve = if pass.is_noop() {
                0
            } else {
                (self.base_quota_bytes * 2) / 5
            };
            self.cache
                .set_quota(self.base_quota_bytes.saturating_sub(derived_reserve));
            self.derived.clear();
            self.derived.set_quota(derived_reserve);
            self.color_pass = pass;
            self.derived_overview = None;
            self.last_frame = None;
        }
    }

    pub fn color_pass(&self) -> &DisplayColorPass {
        &self.color_pass
    }

    /// Ensures tile `(tx, ty)` (and its display-transformed derived form, when a pass
    /// applies) is resident without touching the framebuffer. Used for prefetch and
    /// deterministic tone-map benchmark walks.
    pub fn prepare_tile(&mut self, tx: u32, ty: u32) -> io::Result<()> {
        self.with_color_tile(tx, ty, |_| {}).map(|_| ())
    }

    /// Number of derived display-transformed tiles currently resident.
    pub fn derived_tile_count(&self) -> usize {
        self.derived.len()
    }

    /// Bytes held by derived display-transformed tiles.
    pub fn derived_used_bytes(&self) -> usize {
        self.derived.used_bytes()
    }

    /// Runs `f` with the display-transformed tile for `(tx, ty)` pinned.
    /// A no-op pass goes straight to the raw cache with no derived allocation.
    fn with_color_tile<R>(
        &mut self,
        tx: u32,
        ty: u32,
        f: impl FnOnce(&TileData) -> R,
    ) -> io::Result<R> {
        if self.color_pass.is_noop() {
            return self.cache.with_tile(tx, ty, f);
        }
        let hash = self.color_pass.pass_hash();
        if self.derived.contains(tx, ty, hash) {
            return self
                .derived
                .with_tile(tx, ty, hash, f)
                .ok_or_else(|| io::Error::other("derived tile disappeared"));
        }
        let (tw, th) = self.grid.tile_dims(tx, ty);
        let tile_bytes = tw as usize * th as usize * 4;
        let budget = self
            .base_quota_bytes
            .saturating_sub(self.cache.used_bytes().saturating_add(tile_bytes));
        self.derived.set_quota(budget);
        let derived = &mut self.derived;
        let pass = &self.color_pass;
        let mut overflow = None;
        self.cache.with_tile(tx, ty, |raw| {
            let Some(transformed) = pass.apply_to_tile(raw) else {
                return;
            };
            if transformed.byte_len() <= derived.quota_bytes() {
                derived.insert(tx, ty, hash, transformed);
            } else {
                // Derived quota cannot hold this tile; use it directly without caching.
                overflow = Some(transformed);
            }
        })?;
        if let Some(tile) = overflow {
            return Ok(f(&tile));
        }
        self.derived
            .with_tile(tx, ty, hash, f)
            .ok_or_else(|| io::Error::other("derived tile was just inserted"))
    }

    /// Returns the overview raster for the active colour pass, transforming it once per
    /// pass hash into a bounded derived buffer. A no-op pass returns the original slice.
    fn color_overview<'a>(
        &'a mut self,
        overview: Option<(&'a [u8], (u32, u32))>,
    ) -> Option<(&'a [u8], (u32, u32))> {
        let (rgba, dims) = overview?;
        if self.color_pass.is_noop() {
            return Some((rgba, dims));
        }
        let hash = self.color_pass.pass_hash();
        if self
            .derived_overview
            .as_ref()
            .is_some_and(|(cached, _)| *cached == hash)
        {
            return self
                .derived_overview
                .as_ref()
                .map(|(_, buf)| (buf.as_slice(), dims));
        }
        let mut buf = Vec::with_capacity(rgba.len());
        buf.extend_from_slice(rgba);
        self.color_pass.transform_rgba8(&mut buf);
        self.derived_overview = Some((hash, buf));
        self.derived_overview
            .as_ref()
            .map(|(_, buf)| (buf.as_slice(), dims))
    }

    /// Forces the overview blit regardless of zoom (or restores the zoom threshold).
    ///
    /// Used for the reduced first-frame preview while the ingest pipeline is still writing
    /// tiles; clearing it makes the next render refine to full-resolution tiles.
    pub fn set_force_overview(&mut self, enabled: bool) {
        self.force_overview = enabled;
    }

    pub fn force_overview(&self) -> bool {
        self.force_overview
    }

    /// Prefetches the neighbour ring on the very first frame (eager startup).
    ///
    /// Default is lazy: the first frame loads only visible tiles, so the 1:1 loaded
    /// footprint is just the visible set; the neighbour ring is prefetched from the
    /// first viewport change onward.
    pub fn with_startup_prefetch(mut self, enabled: bool) -> Self {
        self.startup_prefetch = enabled;
        self
    }

    fn prefetch_ring(&self) -> bool {
        (self.startup_prefetch || self.warmed_up) && !self.background_prefetch
    }

    /// Fast path for a pure integer-pixel translation of an unchanged view: scroll the
    /// existing framebuffer pixels in place and return only the newly exposed strips
    /// that still need tile blits (M1-30). Returns `None` when the transform is not a
    /// verifiable integer shift (zoom, rotation, fractional or drifting pan).
    fn scroll_pan(
        &self,
        fb: &mut Framebuffer,
        prev: &Viewport,
        next: &Viewport,
        scale_factor: f32,
    ) -> Option<(PixelRect, Vec<PixelRect>)> {
        use crate::viewport::Rotation;
        if prev.zoom != next.zoom
            || prev.rotation != Rotation::None
            || next.rotation != Rotation::None
        {
            return None;
        }
        let (fb_w, fb_h) = (fb.width(), fb.height());
        let (ox, oy) = prev.image_to_fb(0.0, 0.0, fb_w, fb_h, scale_factor);
        let (nx, ny) = next.image_to_fb(0.0, 0.0, fb_w, fb_h, scale_factor);
        let dx = (nx - ox).round() as i32;
        let dy = (ny - oy).round() as i32;
        if (nx - ox - dx as f32).abs() > 0.01
            || (ny - oy - dy as f32).abs() > 0.01
            || (dx == 0 && dy == 0)
        {
            return None;
        }
        let old_dest = self.image_dest_rect(prev, (fb_w, fb_h), scale_factor)?;
        let new_dest = self.image_dest_rect(next, (fb_w, fb_h), scale_factor)?;
        let full = PixelRect::full(fb_w, fb_h)?;
        let shifted_old = PixelRect {
            x0: (old_dest.x0 as i64 + dx as i64).clamp(0, fb_w as i64) as u32,
            y0: (old_dest.y0 as i64 + dy as i64).clamp(0, fb_h as i64) as u32,
            x1: (old_dest.x1 as i64 + dx as i64).clamp(0, fb_w as i64) as u32,
            y1: (old_dest.y1 as i64 + dy as i64).clamp(0, fb_h as i64) as u32,
        };
        let copy_dst = new_dest.intersect(shifted_old)?.intersect(full)?;
        if copy_dst.is_empty() {
            return None;
        }
        // Guard against f32 rounding flips at source-pixel boundaries on a coarse grid.
        for y in (copy_dst.y0..copy_dst.y1)
            .step_by(16)
            .chain(std::iter::once(copy_dst.y1 - 1))
        {
            for x in (copy_dst.x0..copy_dst.x1)
                .step_by(16)
                .chain(std::iter::once(copy_dst.x1 - 1))
            {
                let (ax, ay) =
                    prev.fb_to_image(x as f32 + 0.5, y as f32 + 0.5, fb_w, fb_h, scale_factor);
                let (bx, by) = next.fb_to_image(
                    (x as i64 + dx as i64) as f32 + 0.5,
                    (y as i64 + dy as i64) as f32 + 0.5,
                    fb_w,
                    fb_h,
                    scale_factor,
                );
                if ax.floor() != bx.floor() || ay.floor() != by.floor() {
                    return None;
                }
            }
        }
        let rgba = fb.rgba_mut();
        shift_rgba_rows(rgba, fb_w, copy_dst, dx, dy);
        fb.mark_dirty(copy_dst);
        let dirty = union_rects(Some(old_dest), Some(new_dest))?.intersect(full)?;
        let exposed = subtract_rect(dirty, copy_dst);
        Some((dirty, exposed))
    }

    /// Enables off-UI-thread neighbour-ring prefetch: `render_dirty` and `render` stop
    /// decoding neighbour tiles synchronously, and the shell schedules
    /// [`StreamRenderer::prefetch_plan`] on a background executor and backfills results
    /// through [`StreamRenderer::backfill_tile`] (M1-30).
    pub fn with_background_prefetch(mut self, enabled: bool) -> Self {
        self.background_prefetch = enabled;
        self
    }

    pub fn background_prefetch(&self) -> bool {
        self.background_prefetch
    }

    /// Neighbour-ring tiles around `viewport` that are not resident yet, closest first.
    ///
    /// Pure geometry plus a cache lookup: no decoding, no framebuffer access. The shell
    /// decodes these tiles off the UI thread and backfills them via `backfill_tile`.
    pub fn prefetch_plan(
        &self,
        viewport: &Viewport,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
        overview_used: bool,
    ) -> Vec<(u32, u32)> {
        if overview_used {
            return Vec::new();
        }
        let Some(visible) = viewport.visible_tile_range(
            self.grid.tile_size,
            self.grid.image_w,
            self.grid.image_h,
            fb_w,
            fb_h,
            scale_factor,
        ) else {
            return Vec::new();
        };
        let keep = expand_tile_range(visible, &self.grid, self.neighbour_radius);
        let hash = self.color_pass.pass_hash();
        let mut plan = Vec::new();
        for ty in keep.1..=keep.3 {
            for tx in keep.0..=keep.2 {
                let is_visible =
                    tx >= visible.0 && tx <= visible.2 && ty >= visible.1 && ty <= visible.3;
                if is_visible {
                    continue;
                }
                let resident = if self.color_pass.is_noop() {
                    self.cache.contains(tx, ty)
                } else {
                    self.derived.contains(tx, ty, hash)
                };
                if !resident {
                    let dx = if tx < visible.0 {
                        visible.0 - tx
                    } else {
                        tx.saturating_sub(visible.2)
                    };
                    let dy = if ty < visible.1 {
                        visible.1 - ty
                    } else {
                        ty.saturating_sub(visible.3)
                    };
                    plan.push((dx + dy, tx, ty));
                }
            }
        }
        plan.sort_unstable_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
        plan.into_iter()
            .take(MAX_PREFETCH_PER_PASS)
            .map(|(_, tx, ty)| (tx, ty))
            .collect()
    }

    /// Backfills a tile decoded off the UI thread into the bounded cache without touching
    /// the framebuffer. Returns `false` when the tile is stale (outside the last keep set),
    /// invalid, or does not fit the quota.
    pub fn backfill_tile(&mut self, tx: u32, ty: u32, tile: TileData) -> bool {
        if !self.background_prefetch {
            return false;
        }
        if self
            .keep_range
            .is_none_or(|keep| tx < keep.0 || tx > keep.2 || ty < keep.1 || ty > keep.3)
        {
            return false;
        }
        self.cache.insert_decoded(tx, ty, tile).is_ok()
    }

    /// Axis-aligned pixel footprint of the whole image, expanded to be a superset of every
    /// pixel that the blit routines can write under their pixel-centre sampling (`dx + 0.5`).
    ///
    /// [`Viewport::tile_dest_rect`] rounds both edges with `ceil`, which can exclude the
    /// leftmost/topmost column that centre sampling actually paints when the transformed
    /// edge lands on a fraction. If the dirty rect used that tighter bound, a 1 px line of
    /// stale pixels would survive zoom/pan/rotate and show up as ghosting. Floor the min
    /// edges and ceil the max edges here so the damaged region always covers the paint.
    fn image_dest_rect(
        &self,
        viewport: &Viewport,
        fb_size: (u32, u32),
        scale_factor: f32,
    ) -> Option<PixelRect> {
        let (fb_w, fb_h) = fb_size;
        let corners = [
            (0.0_f32, 0.0_f32),
            (self.grid.image_w as f32, 0.0_f32),
            (self.grid.image_w as f32, self.grid.image_h as f32),
            (0.0_f32, self.grid.image_h as f32),
        ];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (ix, iy) in corners {
            let (fx, fy) = viewport.image_to_fb(ix, iy, fb_w, fb_h, scale_factor);
            min_x = min_x.min(fx);
            min_y = min_y.min(fy);
            max_x = max_x.max(fx);
            max_y = max_y.max(fy);
        }
        if max_x <= 0.0 || max_y <= 0.0 || min_x >= fb_w as f32 || min_y >= fb_h as f32 {
            return None;
        }
        let x0 = (min_x.floor() as i64).clamp(0, fb_w as i64) as u32;
        let y0 = (min_y.floor() as i64).clamp(0, fb_h as i64) as u32;
        let x1 = (max_x.ceil() as i64).clamp(0, fb_w as i64) as u32;
        let y1 = (max_y.ceil() as i64).clamp(0, fb_h as i64) as u32;
        let rect = PixelRect { x0, y0, x1, y1 };
        if rect.is_empty() { None } else { Some(rect) }
    }

    /// Renders only what changed since the previous [`StreamRenderer::render_dirty`] call.
    ///
    /// - An unchanged frame (same framebuffer size, viewport, scale and overview mode) with
    ///   no externally damaged pixels does nothing: `drawn_tiles == 0` and
    ///   `fb.dirty_rect()` stays `None` (nothing to upload).
    /// - A changed viewport repaints only the union of the old and new image rectangles:
    ///   that region is cleared, only tiles intersecting it are blitted (clipped to it), and
    ///   `Framebuffer` marks exactly the repainted region dirty.
    /// - Pending damage on the framebuffer itself (for example a `clear_region` or
    ///   `mark_dirty` from the shell) is repaired on the next call without repainting the
    ///   rest of the canvas.
    /// - A missing or corrupt tile does not abort the frame: its region is painted with
    ///   [`PLACEHOLDER_RGB`] and reported in [`RenderReport::tile_errors`].
    pub fn render_dirty(
        &mut self,
        fb: &mut Framebuffer,
        viewport: &Viewport,
        scale_factor: f32,
        overview: Option<(&[u8], (u32, u32))>,
    ) -> RenderReport {
        let overview_used =
            (self.force_overview || viewport.zoom < OVERVIEW_ZOOM_THRESHOLD) && overview.is_some();
        let (fb_w, fb_h) = (fb.width(), fb.height());
        let (image_w, image_h) = (self.grid.image_w, self.grid.image_h);
        let key = FrameKey {
            fb_w,
            fb_h,
            viewport: *viewport,
            scale_factor,
            overview_used,
            pass_hash: self.color_pass.pass_hash(),
        };
        let pending = fb.dirty_rect();
        if self.last_frame == Some(key) && pending.is_none() {
            self.stats = StreamStats {
                visible_tiles: self.stats.visible_tiles,
                drawn_tiles: 0,
                resident_tiles: self.cache.len(),
                overview_used,
            };
            return RenderReport::with_errors(self.stats, &self.last_tile_errors);
        }

        // Tile-level dirty repaint (M1-30): a pure integer-pixel pan scrolls the existing
        // framebuffer in place and restricts tile blits to the newly exposed strips.
        // Anything else (zoom, rotation, external damage, first frame) falls back to the
        // union of the old and new image rectangles.
        let (dirty, repaint_rects) = if self.last_frame == Some(key) {
            // Same view, but the framebuffer was damaged externally: repair only that region.
            (pending, pending.into_iter().collect::<Vec<_>>())
        } else if let Some(prev) = self.last_frame
            && pending.is_none()
            && prev.fb_w == fb_w
            && prev.fb_h == fb_h
            && prev.scale_factor == scale_factor
            && prev.overview_used == overview_used
            && prev.pass_hash == self.color_pass.pass_hash()
            && !overview_used
            && self.last_tile_errors.is_empty()
            && let Some((dirty, exposed)) =
                self.scroll_pan(fb, &prev.viewport, viewport, scale_factor)
        {
            (Some(dirty), exposed)
        } else {
            let dirty = match self.last_frame {
                Some(prev)
                    if prev.fb_w == fb_w
                        && prev.fb_h == fb_h
                        && prev.scale_factor == scale_factor
                        && prev.overview_used == overview_used =>
                {
                    let moved = if prev.viewport == *viewport {
                        None
                    } else {
                        let old = self.image_dest_rect(&prev.viewport, (fb_w, fb_h), scale_factor);
                        let new = self.image_dest_rect(viewport, (fb_w, fb_h), scale_factor);
                        union_rects(old, new)
                    };
                    union_rects(moved, pending)
                }
                _ => union_rects(PixelRect::full(fb_w, fb_h), pending),
            };
            (dirty, dirty.into_iter().collect::<Vec<_>>())
        };

        let Some(dirty) = dirty else {
            self.last_frame = Some(key);
            self.stats = StreamStats {
                visible_tiles: 0,
                drawn_tiles: 0,
                resident_tiles: self.cache.len(),
                overview_used,
            };
            return RenderReport::with_errors(self.stats, &self.last_tile_errors);
        };

        if overview_used {
            fb.clear_region(BACKGROUND_RGB, dirty);
            let (ov, ov_size) = self
                .color_overview(overview)
                .expect("overview_used implies an overview");
            blit_overview_clipped(
                fb,
                viewport,
                ov,
                ov_size,
                (image_w, image_h),
                scale_factor,
                Some(dirty),
            );
            // Keep resident tiles across the overview threshold (M1-30 / ZOOM-01):
            // zooming out to fit and back in must not re-decode the visible level.
            // Quota eviction in `TileCache::with_tile` still bounds memory.
            self.keep_range = None;
            self.last_frame = Some(key);
            self.stats = StreamStats {
                visible_tiles: 0,
                drawn_tiles: 0,
                resident_tiles: self.cache.len(),
                overview_used: true,
            };
            self.last_tile_errors.clear();
            return RenderReport::with_errors(self.stats, &self.last_tile_errors);
        }

        // When the image covers the whole dirty region every pixel is overwritten by a tile
        // below (or its placeholder), so the background clear is skipped on the panning
        // hot path (M1-22 / M1-30). With exposed strips only uncovered strips are cleared.
        let image_dest = self.image_dest_rect(viewport, (fb_w, fb_h), scale_factor);
        let covers_dirty = image_dest
            .and_then(|dest| dest.intersect(dirty))
            .is_some_and(|overlap| overlap == dirty);
        if !covers_dirty {
            for rect in &repaint_rects {
                if image_dest
                    .and_then(|dest| dest.intersect(*rect))
                    .is_some_and(|overlap| overlap == *rect)
                {
                    continue;
                }
                fb.clear_region(BACKGROUND_RGB, *rect);
            }
        }
        let Some(visible) = viewport.visible_tile_range(
            self.grid.tile_size,
            self.grid.image_w,
            self.grid.image_h,
            fb_w,
            fb_h,
            scale_factor,
        ) else {
            self.cache.retain_tiles(|_, _| false);
            self.keep_range = None;
            self.last_frame = Some(key);
            self.stats = StreamStats::default();
            self.last_tile_errors.clear();
            return RenderReport::with_errors(self.stats, &self.last_tile_errors);
        };

        let keep = expand_tile_range(visible, &self.grid, self.neighbour_radius);
        self.keep_range = Some(keep);
        if self.prefetch_ring() {
            for ty in keep.1..=keep.3 {
                for tx in keep.0..=keep.2 {
                    let is_visible =
                        tx >= visible.0 && tx <= visible.2 && ty >= visible.1 && ty <= visible.3;
                    if !is_visible {
                        let _ = self.with_color_tile(tx, ty, |_| {});
                    }
                }
            }
        }

        let mut drawn = 0;
        let mut tile_errors = Vec::new();
        for ty in visible.1..=visible.3 {
            for tx in visible.0..=visible.2 {
                let (x, y) = self.grid.tile_origin(tx, ty);
                let (w, h) = self.grid.tile_dims(tx, ty);
                let Some(dest) =
                    viewport.tile_dest_rect(ImageRect::new(x, y, w, h), (fb_w, fb_h), scale_factor)
                else {
                    continue;
                };
                let clips: Vec<PixelRect> = repaint_rects
                    .iter()
                    .filter_map(|rect| dest.intersect(*rect))
                    .collect();
                if clips.is_empty() {
                    continue;
                }
                let blitted = self.with_color_tile(tx, ty, |tile| {
                    let expected = tile.width as usize * tile.height as usize * 4;
                    if tile.rgba.len() != expected {
                        return false;
                    }
                    for clip in &clips {
                        blit_tile_clipped(fb, viewport, tile.as_ref(), scale_factor, Some(*clip));
                    }
                    true
                });
                match blitted {
                    Ok(true) => drawn += 1,
                    Ok(false) => {
                        for clip in &clips {
                            fb.clear_region(PLACEHOLDER_RGB, *clip);
                        }
                        tile_errors.push(TileRenderError {
                            tx,
                            ty,
                            message: "tile buffer has an unexpected size".into(),
                        });
                    }
                    Err(err) => {
                        for clip in &clips {
                            fb.clear_region(PLACEHOLDER_RGB, *clip);
                        }
                        tile_errors.push(TileRenderError {
                            tx,
                            ty,
                            message: err.to_string(),
                        });
                    }
                }
            }
        }

        self.cache
            .retain_tiles(|tx, ty| tx >= keep.0 && tx <= keep.2 && ty >= keep.1 && ty <= keep.3);
        self.warmed_up = true;

        let visible_tiles = ((visible.2 - visible.0 + 1) * (visible.3 - visible.1 + 1)) as usize;
        self.last_frame = Some(key);
        self.stats = StreamStats {
            visible_tiles,
            drawn_tiles: drawn,
            resident_tiles: self.cache.len(),
            overview_used: false,
        };
        self.last_tile_errors = tile_errors;
        RenderReport::with_errors(self.stats, &self.last_tile_errors)
    }

    pub fn grid(&self) -> TileGrid {
        self.grid
    }

    /// Number of neighbour rings kept around the visible range (default 1).
    pub fn with_neighbour_radius(mut self, radius: u32) -> Self {
        self.neighbour_radius = radius;
        self
    }

    /// Statistics of the last [`StreamRenderer::render`] call.
    pub fn stats(&self) -> StreamStats {
        self.stats
    }

    /// Renders one frame into `fb`.
    ///
    /// `overview` is `Some((rgba, (overview_w, overview_h)))` when a downscaled overview
    /// is available; it is drawn below [`OVERVIEW_ZOOM_THRESHOLD`]. Returns the frame
    /// statistics.
    pub fn render(
        &mut self,
        fb: &mut Framebuffer,
        viewport: &Viewport,
        scale_factor: f32,
        overview: Option<(&[u8], (u32, u32))>,
    ) -> RenderReport {
        fb.clear(BACKGROUND_RGB);
        let (fb_w, fb_h) = (fb.width(), fb.height());
        let (image_w, image_h) = (self.grid.image_w, self.grid.image_h);
        let overview_used =
            (self.force_overview || viewport.zoom < OVERVIEW_ZOOM_THRESHOLD) && overview.is_some();
        let key = FrameKey {
            fb_w,
            fb_h,
            viewport: *viewport,
            scale_factor,
            overview_used,
            pass_hash: self.color_pass.pass_hash(),
        };

        if overview_used && let Some((ov, ov_size)) = self.color_overview(overview) {
            blit_overview(fb, viewport, ov, ov_size, (image_w, image_h), scale_factor);
            // Keep resident tiles across the overview threshold (M1-30 / ZOOM-01):
            // zooming out to fit and back in must not re-decode the visible level.
            // Quota eviction in `TileCache::with_tile` still bounds memory.
            self.keep_range = None;
            self.last_frame = Some(key);
            self.stats = StreamStats {
                visible_tiles: 0,
                drawn_tiles: 0,
                resident_tiles: self.cache.len(),
                overview_used: true,
            };
            self.last_tile_errors.clear();
            return RenderReport::with_errors(self.stats, &self.last_tile_errors);
        }

        let Some(visible) = viewport.visible_tile_range(
            self.grid.tile_size,
            self.grid.image_w,
            self.grid.image_h,
            fb_w,
            fb_h,
            scale_factor,
        ) else {
            self.cache.retain_tiles(|_, _| false);
            self.keep_range = None;
            self.last_frame = Some(key);
            self.stats = StreamStats::default();
            self.last_tile_errors.clear();
            return RenderReport::with_errors(self.stats, &self.last_tile_errors);
        };

        let keep = expand_tile_range(visible, &self.grid, self.neighbour_radius);
        self.keep_range = Some(keep);

        // Prefetch the neighbour ring first (best effort): decoding errors on tiles that
        // are not visible must not fail the frame, and drawing the visible tiles
        // afterwards re-touches them so the LRU keeps the visible set even under a tight
        // quota. Skipped on the very first frame unless eager startup was requested.
        if self.prefetch_ring() {
            for ty in keep.1..=keep.3 {
                for tx in keep.0..=keep.2 {
                    let is_visible =
                        tx >= visible.0 && tx <= visible.2 && ty >= visible.1 && ty <= visible.3;
                    if !is_visible {
                        let _ = self.with_color_tile(tx, ty, |_| {});
                    }
                }
            }
        }

        let mut drawn = 0;
        let mut tile_errors = Vec::new();
        for ty in visible.1..=visible.3 {
            for tx in visible.0..=visible.2 {
                let (x, y) = self.grid.tile_origin(tx, ty);
                let (w, h) = self.grid.tile_dims(tx, ty);
                let dest =
                    viewport.tile_dest_rect(ImageRect::new(x, y, w, h), (fb_w, fb_h), scale_factor);
                let blitted = self.with_color_tile(tx, ty, |tile| {
                    let expected = tile.width as usize * tile.height as usize * 4;
                    if tile.rgba.len() != expected {
                        return false;
                    }
                    let _ = blit_tile(fb, viewport, tile.as_ref(), scale_factor);
                    true
                });
                match blitted {
                    Ok(true) => drawn += 1,
                    Ok(false) => {
                        if let Some(dest) = dest {
                            fb.clear_region(PLACEHOLDER_RGB, dest);
                        }
                        tile_errors.push(TileRenderError {
                            tx,
                            ty,
                            message: "tile buffer has an unexpected size".into(),
                        });
                    }
                    Err(err) => {
                        if let Some(dest) = dest {
                            fb.clear_region(PLACEHOLDER_RGB, dest);
                        }
                        tile_errors.push(TileRenderError {
                            tx,
                            ty,
                            message: err.to_string(),
                        });
                    }
                }
            }
        }

        // Only visible tiles plus neighbours stay resident.
        self.cache
            .retain_tiles(|tx, ty| tx >= keep.0 && tx <= keep.2 && ty >= keep.1 && ty <= keep.3);
        self.warmed_up = true;

        let visible_tiles = ((visible.2 - visible.0 + 1) * (visible.3 - visible.1 + 1)) as usize;
        self.last_frame = Some(key);
        self.stats = StreamStats {
            visible_tiles,
            drawn_tiles: drawn,
            resident_tiles: self.cache.len(),
            overview_used: false,
        };
        self.last_tile_errors = tile_errors;
        RenderReport::with_errors(self.stats, &self.last_tile_errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{RegionDecoder, TileData, TileGrid};
    use std::cell::RefCell;
    use std::io;
    use std::rc::Rc;

    /// Synthesises tiles on the fly and records which tiles were decoded.
    struct CountingDecoder {
        decoded: Rc<RefCell<Vec<(u32, u32)>>>,
    }

    impl CountingDecoder {
        fn new() -> Self {
            Self {
                decoded: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn log(&self) -> Rc<RefCell<Vec<(u32, u32)>>> {
            Rc::clone(&self.decoded)
        }
    }

    impl TileDecoder for CountingDecoder {
        fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
            let (x, y) = grid.tile_origin(tx, ty);
            let (width, height) = grid.tile_dims(tx, ty);
            let mut rgba = vec![0_u8; width as usize * height as usize * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                px[0] = (tx as u8).wrapping_mul(13).wrapping_add(20);
                px[1] = (ty as u8).wrapping_mul(7).wrapping_add(30);
                px[2] = 180;
                px[3] = 255;
            }
            self.decoded.borrow_mut().push((tx, ty));
            Ok(TileData {
                x,
                y,
                width,
                height,
                rgba: rgba.into(),
            })
        }
    }

    fn solid_2x2_image() -> (TileGrid, RegionDecoder) {
        let (w, h) = (1024_u32, 1024_u32);
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let tx = x / 512;
                let ty = y / 512;
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (tx * 100 + 20) as u8;
                rgba[i + 1] = (ty * 100 + 30) as u8;
                rgba[i + 2] = 200;
                rgba[i + 3] = 255;
            }
        }
        let grid = TileGrid::new(w, h, 512);
        (grid, RegionDecoder::new(w, h, rgba).unwrap())
    }

    #[test]
    fn dirty_rect_skips_unchanged_frames_and_repaints_only_changed_region() {
        let (grid, decoder) = solid_2x2_image();
        let mut renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let (fb_w, fb_h) = (2000_u32, 1200_u32);
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 1.0;
        let scale = 1.0_f32;

        let stats = renderer.render_dirty(&mut fb, &vp, scale, None);
        assert!(stats.drawn_tiles > 0);
        assert_eq!(
            fb.take_dirty_rect(),
            PixelRect::full(fb_w, fb_h),
            "first frame paints the full canvas"
        );

        // Identical frame: nothing is re-rendered and nothing is marked for upload.
        let stats = renderer.render_dirty(&mut fb, &vp, scale, None);
        assert_eq!(stats.drawn_tiles, 0);
        assert_eq!(fb.dirty_rect(), None);

        // Pan: the existing framebuffer scrolls in place and only the newly exposed
        // right-hand strip's tiles are blitted (M1-30).
        let mut moved = vp;
        moved.center_x += 10.0;
        let stats = renderer.render_dirty(&mut fb, &moved, scale, None);
        assert_eq!(
            stats.drawn_tiles, 0,
            "the exposed 10 px strip is letterbox background; no tiles are blitted"
        );
        let dirty = fb.take_dirty_rect().expect("pan marks the changed region");
        assert!(dirty.width() < fb_w, "letterbox columns stay untouched");
        assert_eq!((dirty.y0, dirty.y1), (88, 1112));

        // Partial repaint matches a full repaint of the same viewport pixel for pixel.
        let (grid2, decoder2) = solid_2x2_image();
        let mut full_renderer =
            StreamRenderer::new(grid2, decoder2, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let mut full_fb = Framebuffer::new(fb_w, fb_h);
        full_renderer.render(&mut full_fb, &moved, scale, None);
        assert_eq!(fb.rgba(), full_fb.rgba());
    }

    #[test]
    fn dirty_repair_redraws_only_the_damaged_tile_and_restores_pixels() {
        let (grid, decoder) = solid_2x2_image();
        let mut renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let (fb_w, fb_h) = (2000_u32, 1200_u32);
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 1.0;
        let scale = 1.0_f32;

        renderer.render_dirty(&mut fb, &vp, scale, None);
        assert_eq!(fb.take_dirty_rect(), PixelRect::full(fb_w, fb_h));

        // Damage a 20x20 patch that lies inside tile (0, 0) only: image rect is
        // x 488..1512, y 88..1112, tile (0, 0) is x 488..1000, y 88..600.
        let damage = PixelRect {
            x0: 500,
            y0: 100,
            x1: 520,
            y1: 120,
        };
        for y in damage.y0..damage.y1 {
            for x in damage.x0..damage.x1 {
                let i = ((y * fb_w + x) * 4) as usize;
                fb.rgba_mut()[i..i + 4].copy_from_slice(&[9, 9, 9, 255]);
            }
        }
        fb.mark_dirty(damage);

        let stats = renderer.render_dirty(&mut fb, &vp, scale, None);
        assert_eq!(stats.drawn_tiles, 1, "only the damaged tile is re-blitted");
        assert_eq!(fb.take_dirty_rect(), Some(damage));
        assert_eq!(fb.pixel(510, 110), Some([20, 30, 200, 255]));
        assert_eq!(fb.pixel(600, 200), Some([20, 30, 200, 255]));

        // The repaired frame matches a fresh full render and then goes idle again.
        let (grid2, decoder2) = solid_2x2_image();
        let mut fresh =
            StreamRenderer::new(grid2, decoder2, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let mut full_fb = Framebuffer::new(fb_w, fb_h);
        fresh.render(&mut full_fb, &vp, scale, None);
        assert_eq!(fb.rgba(), full_fb.rgba());
        let idle = renderer.render_dirty(&mut fb, &vp, scale, None);
        assert_eq!(idle.drawn_tiles, 0);
        assert_eq!(fb.dirty_rect(), None);
    }

    #[test]
    fn idle_frames_decode_and_draw_nothing() {
        let grid = TileGrid::new(8688, 5792, 512);
        let decoder = CountingDecoder::new();
        let decoded_log = decoder.log();
        let mut renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let mut fb = Framebuffer::new(3024, 1964);
        let mut vp = Viewport::new(8688, 5792);
        vp.zoom = 3.0;

        let first = renderer.render_dirty(&mut fb, &vp, 2.0, None);
        assert_eq!(
            first.drawn_tiles, 2,
            "lazy startup draws only visible tiles"
        );
        assert!(fb.take_dirty_rect().is_some());
        let decoded_at_start = decoded_log.borrow().len();

        for _ in 0..10 {
            let stats = renderer.render_dirty(&mut fb, &vp, 2.0, None);
            assert_eq!(stats.drawn_tiles, 0);
            assert_eq!(stats.resident_tiles, 2);
            assert_eq!(fb.dirty_rect(), None, "idle frames mark nothing for upload");
        }
        assert_eq!(
            decoded_log.borrow().len(),
            decoded_at_start,
            "idle frames decode no tiles"
        );
    }

    #[test]
    fn dirty_repaint_matches_full_render_across_zoom_rotate_and_overview() {
        let (img_w, img_h) = (1024_u32, 1024_u32);
        let (fb_w, fb_h) = (800_u32, 600_u32);
        let scale = 1.0_f32;
        let (ow, oh) = (64_u32, 48_u32);
        let overview: Vec<u8> = (0..ow * oh)
            .flat_map(|i| [(i % 251) as u8, ((i * 7) % 251) as u8, 180, 255])
            .collect();

        let mut fit = Viewport::new(img_w, img_h);
        fit.fit(img_w, img_h, fb_w, fb_h, scale);
        assert!(fit.zoom < OVERVIEW_ZOOM_THRESHOLD);
        let mut actual = Viewport::new(img_w, img_h);
        actual.zoom = 1.0;
        let mut zoomed = actual;
        zoomed.zoom = 3.0;
        let mut rotated = zoomed;
        rotated.rotation = crate::viewport::Rotation::Cw90;
        let mut rotated_fit = Viewport::new(img_w, img_h);
        rotated_fit.rotation = crate::viewport::Rotation::Cw90;
        rotated_fit.fit(img_w, img_h, fb_w, fb_h, scale);

        let (grid, decoder) = solid_2x2_image();
        let mut renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let mut fb = Framebuffer::new(fb_w, fb_h);

        for (i, view) in [fit, actual, zoomed, rotated, rotated_fit]
            .iter()
            .enumerate()
        {
            let stats = renderer.render_dirty(&mut fb, view, scale, Some((&overview, (ow, oh))));
            assert!(
                stats.drawn_tiles > 0 || stats.overview_used,
                "view {i} drew nothing"
            );
            assert!(
                fb.take_dirty_rect().is_some(),
                "view {i} marks a dirty rect"
            );

            let idle = renderer.render_dirty(&mut fb, view, scale, Some((&overview, (ow, oh))));
            assert_eq!(idle.drawn_tiles, 0);
            assert_eq!(fb.dirty_rect(), None, "view {i} idle repeat is clean");

            let (grid2, decoder2) = solid_2x2_image();
            let mut fresh =
                StreamRenderer::new(grid2, decoder2, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
            let mut full_fb = Framebuffer::new(fb_w, fb_h);
            fresh.render(&mut full_fb, view, scale, Some((&overview, (ow, oh))));
            assert_eq!(
                fb.rgba(),
                full_fb.rgba(),
                "view {i} partial repaint diverged from a full render"
            );
        }
    }

    #[test]
    fn expand_tile_range_adds_a_ring_and_clamps() {
        let grid = TileGrid::new(8688, 5792, 512); // 17 x 12 tiles
        assert_eq!(expand_tile_range((7, 5, 8, 5), &grid, 1), (6, 4, 9, 6));
        assert_eq!(expand_tile_range((0, 0, 0, 0), &grid, 1), (0, 0, 1, 1));
        assert_eq!(
            expand_tile_range((16, 11, 16, 11), &grid, 1),
            (15, 10, 16, 11)
        );
        assert_eq!(expand_tile_range((7, 5, 8, 5), &grid, 0), (7, 5, 8, 5));
    }

    /// Acceptance: a 50 MP image (8688x5792, 204 tiles of 512 px) at 300 % zoom on a
    /// 3024x1964 framebuffer must decode only the visible tiles and their one-tile ring —
    /// never the whole image.
    #[test]
    fn fifty_mp_image_decodes_only_visible_tiles_and_neighbours() {
        let grid = TileGrid::new(8688, 5792, 512);
        assert_eq!(grid.tile_count(), 204);
        let decoder = CountingDecoder::new();
        let decoded_log = decoder.log();
        let mut renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let (fb_w, fb_h) = (3024_u32, 1964_u32);
        let scale = 2.0_f32;
        let mut vp = Viewport::new(8688, 5792);
        vp.zoom = 3.0;
        let mut fb = Framebuffer::new(fb_w, fb_h);

        // Lazy startup: the first frame loads only the visible tiles.
        let stats = renderer.render(&mut fb, &vp, scale, None);

        // Visible: image area 504 x 327 px around the centre -> tiles (7..8, 5).
        assert_eq!(stats.visible_tiles, 2);
        assert_eq!(stats.drawn_tiles, 2);
        assert!(!stats.overview_used);
        assert_eq!(stats.resident_tiles, 2);
        assert_eq!(decoded_log.borrow().len(), 2);
        assert!(renderer.cache.contains(7, 5) && renderer.cache.contains(8, 5));

        // From the next frame on the one-tile ring is prefetched: (6..9, 4..6) = 12 tiles.
        let stats = renderer.render(&mut fb, &vp, scale, None);
        assert_eq!(stats.resident_tiles, 12);
        let keep = expand_tile_range((7, 5, 8, 5), &grid, 1);
        let keys = renderer.cache.resident_keys();
        assert_eq!(keys.len(), 12);
        for &(tx, ty) in &keys {
            assert!(
                tx >= keep.0 && tx <= keep.2 && ty >= keep.1 && ty <= keep.3,
                "resident tile ({tx}, {ty}) outside visible+neighbours"
            );
        }

        // Never a full-frame decode: 12 tiles decoded (visible + ring), not 204.
        let decoded = decoded_log.borrow();
        assert!(decoded.len() <= 12, "decoded {} tiles", decoded.len());
        assert_ne!(decoded.len(), grid.tile_count());
        assert!(
            decoded
                .iter()
                .all(|&(tx, ty)| tx >= keep.0 && tx <= keep.2 && ty >= keep.1 && ty <= keep.3)
        );
        assert!(renderer.cache.used_bytes() <= renderer.cache.quota_bytes());
    }

    #[test]
    fn eager_startup_prefetches_the_neighbour_ring_on_the_first_frame() {
        let grid = TileGrid::new(8688, 5792, 512);
        let decoder = CountingDecoder::new();
        let decoded_log = decoder.log();
        let mut renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES)
                .with_startup_prefetch(true);
        let mut vp = Viewport::new(8688, 5792);
        vp.zoom = 3.0;
        let mut fb = Framebuffer::new(3024, 1964);

        let stats = renderer.render(&mut fb, &vp, 2.0, None);
        assert_eq!(stats.visible_tiles, 2);
        assert_eq!(stats.resident_tiles, 12);
        assert_eq!(decoded_log.borrow().len(), 12);
    }

    /// After panning far away, the old tiles are released: only the new visible tiles and
    /// their neighbours stay resident.
    #[test]
    fn panning_releases_tiles_outside_the_new_visible_plus_neighbours() {
        let grid = TileGrid::new(8688, 5792, 512);
        let mut renderer = StreamRenderer::new(
            grid,
            CountingDecoder::new(),
            crate::cache::DEFAULT_CACHE_QUOTA_BYTES,
        );
        let (fb_w, fb_h) = (3024_u32, 1964_u32);
        let scale = 2.0_f32;
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut vp = Viewport::new(8688, 5792);
        vp.zoom = 3.0;

        renderer.render(&mut fb, &vp, scale, None);
        assert!(renderer.cache.contains(7, 5));

        // Pan to the top-left corner of the image.
        vp.center_x = 300.0;
        vp.center_y = 200.0;
        let stats = renderer.render(&mut fb, &vp, scale, None);
        let visible = vp
            .visible_tile_range(512, 8688, 5792, fb_w, fb_h, scale)
            .unwrap();
        let keep = expand_tile_range(visible, &grid, 1);
        let keys = renderer.cache.resident_keys();
        assert_eq!(keys.len(), stats.resident_tiles);
        assert!(!keys.is_empty());
        for &(tx, ty) in &keys {
            assert!(
                tx >= keep.0 && tx <= keep.2 && ty >= keep.1 && ty <= keep.3,
                "stale tile ({tx}, {ty}) stayed resident after panning to {keep:?}"
            );
        }
        for ty in visible.1..=visible.3 {
            for tx in visible.0..=visible.2 {
                assert!(
                    renderer.cache.contains(tx, ty),
                    "visible ({tx}, {ty}) not resident"
                );
            }
        }
    }

    #[test]
    fn overview_zoom_uses_the_overview_and_keeps_resident_tiles() {
        let (grid, decoder) = solid_2x2_image();
        let mut renderer = StreamRenderer::new(grid, decoder, 4 * 1024 * 1024);
        let (fb_w, fb_h) = (400_u32, 200_u32);
        let mut vp = Viewport::new(1024, 1024);
        vp.fit(1024, 1024, fb_w, fb_h, 2.0);
        assert!(vp.zoom < OVERVIEW_ZOOM_THRESHOLD);

        // Warm the cache with a tile first, so the overview path has tiles to keep.
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut zoomed = vp;
        zoomed.zoom = 1.0;
        renderer.render(&mut fb, &zoomed, 2.0, None);
        let warm = renderer.cache.len();
        assert!(warm > 0);

        let (ow, oh) = (128_u32, 128_u32);
        let overview: Vec<u8> = [0_u8, 255, 0, 255]
            .iter()
            .copied()
            .cycle()
            .take((ow * oh * 4) as usize)
            .collect();
        let stats = renderer.render(&mut fb, &vp, 2.0, Some((&overview, (ow, oh))));
        assert!(stats.overview_used);
        assert_eq!(stats.drawn_tiles, 0);
        assert_eq!(stats.resident_tiles, warm);
        assert_eq!(renderer.cache.len(), warm);
        assert_eq!(fb.pixel(200, 100), Some([0, 255, 0, 255]));
        assert_eq!(
            fb.pixel(2, 100),
            Some([BACKGROUND_RGB[0], BACKGROUND_RGB[1], BACKGROUND_RGB[2], 255])
        );
    }

    /// Eviction-before-draw regression at the streaming layer: four visible tiles with a
    /// one-tile quota still draw every pixel (load → draw → release), and only the last
    /// drawn tile stays resident.
    #[test]
    fn visible_tiles_larger_than_quota_are_all_drawn_and_only_visible_stay_resident() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4;
        let mut renderer = StreamRenderer::new(grid, decoder, tile_bytes);
        let (fb_w, fb_h) = (900_u32, 900_u32);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 3.0;
        vp.center_x = 512.13;
        vp.center_y = 512.07;
        let mut fb = Framebuffer::new(fb_w, fb_h);

        let stats = renderer.render(&mut fb, &vp, 1.0, None);
        assert_eq!(stats.visible_tiles, 4);
        assert_eq!(stats.drawn_tiles, 4);
        assert_eq!(stats.resident_tiles, 1);
        assert_eq!(renderer.cache.evictions, 3);
        assert!(renderer.cache.used_bytes() <= tile_bytes);

        let bg = [BACKGROUND_RGB[0], BACKGROUND_RGB[1], BACKGROUND_RGB[2], 255];
        assert!(fb.rgba().as_chunks::<4>().0.iter().all(|px| *px != bg));
        assert_eq!(fb.pixel(225, 225), Some([20, 30, 200, 255]));
        assert_eq!(fb.pixel(675, 225), Some([120, 30, 200, 255]));
        assert_eq!(fb.pixel(225, 675), Some([20, 130, 200, 255]));
        assert_eq!(fb.pixel(675, 675), Some([120, 130, 200, 255]));
    }

    #[test]
    fn offscreen_viewport_releases_all_tiles() {
        let (grid, decoder) = solid_2x2_image();
        let mut renderer = StreamRenderer::new(grid, decoder, 4 * 1024 * 1024);
        let mut fb = Framebuffer::new(200, 200);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 1.0;
        renderer.render(&mut fb, &vp, 1.0, None);
        assert!(!renderer.cache.is_empty());

        vp.center_x = 5000.0;
        vp.center_y = 5000.0;
        let stats = renderer.render(&mut fb, &vp, 1.0, None);
        assert_eq!(stats.stats, StreamStats::default());
        assert!(stats.tile_errors.is_empty());
        assert!(renderer.cache.is_empty());
    }

    #[test]
    fn dirty_sequence_matches_full_render_across_zoom_pan_rotate_and_overview() {
        let (fb_w, fb_h, scale) = (800_u32, 600_u32, 1.0_f32);
        let ov_w = 256_u32;
        let ov_h = 256_u32;
        let mut overview = vec![0_u8; (ov_w * ov_h * 4) as usize];
        for y in 0..ov_h {
            for x in 0..ov_w {
                let i = ((y * ov_w + x) * 4) as usize;
                overview[i] = (x % 251) as u8;
                overview[i + 1] = (y % 241) as u8;
                overview[i + 2] = 210;
                overview[i + 3] = 255;
            }
        }
        let ov = Some((overview.as_slice(), (ov_w, ov_h)));

        let mut viewports = Vec::new();
        let mut vp = Viewport::new(1024, 1024);
        for zoom in [0.35, 0.55, 0.65, 0.9, 1.0, 1.4, 2.2, 0.45, 0.8, 1.2] {
            vp.zoom = zoom;
            vp.center_x = 512.0 + zoom * 40.0;
            vp.center_y = 512.0 - zoom * 30.0;
            viewports.push(vp);
            vp.rotation = vp.rotation.rotated_cw(1);
        }

        let (grid, decoder) = solid_2x2_image();
        let mut dirty_renderer =
            StreamRenderer::new(grid, decoder, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
        let mut fb = Framebuffer::new(fb_w, fb_h);

        for (step, vp) in viewports.iter().enumerate() {
            dirty_renderer.render_dirty(&mut fb, vp, scale, ov);
            let _ = fb.take_dirty_rect();

            let (grid2, decoder2) = solid_2x2_image();
            let mut fresh =
                StreamRenderer::new(grid2, decoder2, crate::cache::DEFAULT_CACHE_QUOTA_BYTES);
            let mut full_fb = Framebuffer::new(fb_w, fb_h);
            fresh.render(&mut full_fb, vp, scale, ov);

            if fb.rgba() != full_fb.rgba() {
                let mut diffs = 0;
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0, 0);
                for y in 0..fb_h {
                    for x in 0..fb_w {
                        let i = ((y * fb_w + x) * 4) as usize;
                        if fb.rgba()[i..i + 4] != full_fb.rgba()[i..i + 4] {
                            diffs += 1;
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
                let mut sample = Vec::new();
                for y in 0..fb_h {
                    for x in 0..fb_w {
                        let i = ((y * fb_w + x) * 4) as usize;
                        if fb.rgba()[i..i + 4] != full_fb.rgba()[i..i + 4] {
                            sample.push((x, y, fb.rgba()[i], full_fb.rgba()[i]));
                            if sample.len() >= 12 {
                                break;
                            }
                        }
                    }
                    if sample.len() >= 12 {
                        break;
                    }
                }
                panic!(
                    "dirty render diverged at step {step} (zoom={}, rotation={:?}, overview_used={}): {diffs} px differ in rect ({min_x},{min_y})..({max_x},{max_y}), sample={sample:?}",
                    vp.zoom,
                    vp.rotation,
                    dirty_renderer.force_overview() || vp.zoom < OVERVIEW_ZOOM_THRESHOLD
                );
            }
        }
    }

    /// M1-24: a missing tile (`Err` from the decoder) and a corrupt tile (wrong buffer
    /// size) degrade to `PLACEHOLDER_RGB` in their own regions, are reported in
    /// `RenderReport::tile_errors`, do not stop healthy tiles from drawing, and clear
    /// once a later render succeeds.
    #[test]
    fn missing_and_corrupt_tiles_degrade_to_placeholder_and_report_errors() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FlakyDecoder {
            missing: (u32, u32),
            short_buffer: (u32, u32),
            broken: Arc<AtomicBool>,
        }

        impl TileDecoder for FlakyDecoder {
            fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
                let (x, y) = grid.tile_origin(tx, ty);
                let (width, height) = grid.tile_dims(tx, ty);
                if self.broken.load(Ordering::Relaxed) {
                    if (tx, ty) == self.missing {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            "tile_0_0.rgba: No such file or directory",
                        ));
                    }
                    if (tx, ty) == self.short_buffer {
                        return Ok(TileData {
                            x,
                            y,
                            width,
                            height,
                            rgba: vec![0_u8; 64].into(),
                        });
                    }
                }
                Ok(TileData {
                    x,
                    y,
                    width,
                    height,
                    rgba: vec![[10, 200, 30, 255]; width as usize * height as usize]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<u8>>()
                        .into(),
                })
            }
        }

        let grid = TileGrid::new(1024, 1024, 512);
        let broken = Arc::new(AtomicBool::new(true));
        let decoder = FlakyDecoder {
            missing: (0, 0),
            short_buffer: (1, 1),
            broken: Arc::clone(&broken),
        };
        let mut renderer = StreamRenderer::new(grid, decoder, 16 * 1024 * 1024);
        let mut fb = Framebuffer::new(1400, 1200);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 1.0;
        vp.center_x = 512.0;
        vp.center_y = 512.0;

        let report = renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(report.tile_errors.len(), 2, "two bad tiles reported");
        assert_eq!(report.drawn_tiles, 2, "two healthy tiles still drawn");
        let messages: String = report
            .tile_errors
            .iter()
            .map(|err| format!("{}:{} {};", err.tx, err.ty, err.message))
            .collect();
        assert!(messages.contains("No such file or directory"), "{messages}");
        assert!(messages.contains("decoded to 64 bytes"), "{messages}");

        for (tx, ty) in [(0, 0), (1, 1)] {
            let (x, y) = grid.tile_origin(tx, ty);
            let (w, h) = grid.tile_dims(tx, ty);
            let dest = vp
                .tile_dest_rect(ImageRect::new(x, y, w, h), (1400, 1200), 1.0)
                .expect("tile visible");
            let cx = (dest.x0 + dest.x1) / 2;
            let cy = (dest.y0 + dest.y1) / 2;
            assert_eq!(
                fb.pixel(cx, cy),
                Some([
                    PLACEHOLDER_RGB[0],
                    PLACEHOLDER_RGB[1],
                    PLACEHOLDER_RGB[2],
                    255
                ]),
                "placeholder painted for tile ({tx}, {ty})"
            );
        }

        // An idle frame (after the shell uploads the dirty region) keeps reporting the
        // unresolved failures (placeholder still on canvas).
        assert!(fb.take_dirty_rect().is_some());
        let idle = renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(idle.drawn_tiles, 0);
        assert_eq!(idle.tile_errors, report.tile_errors);

        // Recovery: once tiles decode cleanly again, a repaint clears placeholders and errors.
        broken.store(false, Ordering::Relaxed);
        renderer.render(&mut fb, &vp, 1.0, None);
        let clean = renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert!(clean.tile_errors.is_empty());
        let healthy = fb.pixel(300, 300).expect("inside image");
        assert_eq!(healthy, [10, 200, 30, 255]);
    }

    /// ZOOM-01 / M1-30: entering the overview path and returning to the sharp level
    /// keeps resident tiles (no re-decode), while quota eviction still bounds memory.
    #[test]
    fn render_dirty_keeps_resident_tiles_across_overview_transition() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4;
        let mut renderer = StreamRenderer::new(grid, decoder, 4 * tile_bytes);
        let (fb_w, fb_h) = (1400_u32, 1200_u32);
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut sharp = Viewport::new(1024, 1024);
        sharp.zoom = 1.5;
        sharp.center_x = 512.13;
        sharp.center_y = 512.07;
        let mut fit = Viewport::new(1024, 1024);
        fit.zoom = 0.4;
        assert!(fit.zoom < OVERVIEW_ZOOM_THRESHOLD);
        let (ow, oh) = (128_u32, 128_u32);
        let overview: Vec<u8> = [0_u8, 255, 0, 255]
            .iter()
            .copied()
            .cycle()
            .take((ow * oh * 4) as usize)
            .collect();

        let first = renderer.render_dirty(&mut fb, &sharp, 1.0, Some((&overview, (ow, oh))));
        assert!(!first.overview_used);
        let warm = first.resident_tiles;
        assert!(warm > 0);
        let misses_after_first = renderer.cache.misses;
        let _ = fb.take_dirty_rect();

        let ov = renderer.render_dirty(&mut fb, &fit, 1.0, Some((&overview, (ow, oh))));
        assert!(ov.overview_used);
        assert_eq!(ov.drawn_tiles, 0);
        assert_eq!(
            ov.resident_tiles, warm,
            "overview must not flush resident tiles"
        );
        assert_eq!(renderer.cache.misses, misses_after_first);
        let _ = fb.take_dirty_rect();

        let back = renderer.render_dirty(&mut fb, &sharp, 1.0, Some((&overview, (ow, oh))));
        assert!(!back.overview_used);
        assert_eq!(back.resident_tiles, warm);
        assert_eq!(
            renderer.cache.misses, misses_after_first,
            "returning to the sharp level reuses resident tiles"
        );
        assert!(renderer.cache.used_bytes() <= renderer.cache.quota_bytes());
    }

    /// M1-30: a pan smaller than one tile blits only the already resident visible
    /// tiles and triggers no new tile decode.
    #[test]
    fn sub_tile_pan_does_not_decode_new_tiles() {
        let (grid, decoder) = solid_2x2_image();
        let mut renderer = StreamRenderer::new(grid, decoder, 16 * 1024 * 1024);
        let (fb_w, fb_h) = (600_u32, 600_u32);
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 2.0;
        vp.center_x = 512.0;
        vp.center_y = 512.0;

        let first = renderer.render_dirty(&mut fb, &vp, 1.0, None);
        let initial_drawn = first.drawn_tiles;
        let initial_misses = renderer.cache.misses;
        assert!(initial_drawn > 0);
        assert_eq!(initial_misses as usize, first.resident_tiles);
        let _ = fb.take_dirty_rect();

        vp.pan_by(20.0, 0.0);
        let pan = renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(
            pan.drawn_tiles, 2,
            "only tiles touching the newly exposed strips are blitted"
        );
        assert!(
            pan.drawn_tiles < initial_drawn,
            "pan blits fewer than all visible tiles"
        );
        assert_eq!(
            renderer.cache.misses, initial_misses,
            "a 20 px pan inside the same tiles must not decode anything new"
        );
        assert!(
            fb.take_dirty_rect().is_some(),
            "scrolled pixels are uploaded"
        );

        // Pixel-for-pixel equivalence with a full render after the scroll.
        let (grid2, decoder2) = solid_2x2_image();
        let mut fresh = StreamRenderer::new(grid2, decoder2, 16 * 1024 * 1024);
        let mut full_fb = Framebuffer::new(fb_w, fb_h);
        fresh.render(&mut full_fb, &vp, 1.0, None);
        assert_eq!(fb.rgba(), full_fb.rgba());
    }

    /// M1-30: neighbour-ring prefetch is a pure plan plus bounded backfill; no decoding
    /// happens inside `render_dirty` when background prefetch is enabled.
    #[test]
    fn background_prefetch_plan_and_backfill_respect_keep_ring_and_quota() {
        let grid = TileGrid::new(8688, 5792, 512);
        let decoder = CountingDecoder::new();
        let decoded_log = decoder.log();
        let mut renderer =
            StreamRenderer::new(grid, decoder, 16 * 1024 * 1024).with_background_prefetch(true);
        let (fb_w, fb_h) = (3024_u32, 1964_u32);
        let scale = 2.0_f32;
        let mut vp = Viewport::new(8688, 5792);
        vp.zoom = 3.0;
        let mut fb = Framebuffer::new(fb_w, fb_h);

        let first = renderer.render_dirty(&mut fb, &vp, scale, None);
        assert_eq!(first.visible_tiles, 2);
        assert_eq!(first.drawn_tiles, 2);
        assert_eq!(first.resident_tiles, 2, "no synchronous ring decode");
        assert_eq!(decoded_log.borrow().len(), 2);
        let _ = fb.take_dirty_rect();

        let plan = renderer.prefetch_plan(&vp, fb_w, fb_h, scale, false);
        assert_eq!(
            plan.len(),
            MAX_PREFETCH_PER_PASS,
            "bounded per pass even though the ring has 10 uncached tiles"
        );
        assert_eq!(plan[0], (6, 5), "closest neighbour comes first");
        assert_eq!(
            renderer.prefetch_plan(&vp, fb_w, fb_h, scale, true).len(),
            0,
            "overview path requests no background tiles"
        );

        // Backfill a planned tile: no framebuffer dirty mark and no synchronous decode.
        let (tx, ty) = plan[0];
        assert!(renderer.backfill_tile(tx, ty, test_tile(&grid, tx, ty)));
        assert!(renderer.cache.contains(tx, ty));
        assert_eq!(fb.dirty_rect(), None, "backfill never repaints");
        assert_eq!(
            decoded_log.borrow().len(),
            2,
            "no decode inside render_dirty"
        );

        // A tile outside the last keep ring is dropped as stale.
        assert!(!renderer.backfill_tile(0, 0, test_tile(&grid, 0, 0)));

        // A very small quota still bounds resident tiles after backfill.
        let mut tight = StreamRenderer::new(grid, CountingDecoder::new(), 4 * 1024 * 1024)
            .with_background_prefetch(true);
        tight.render_dirty(&mut fb, &vp, scale, None);
        for &(tx, ty) in &plan {
            tight.backfill_tile(tx, ty, test_tile(&grid, tx, ty));
        }
        assert!(tight.cache.used_bytes() <= tight.cache.quota_bytes());
    }

    fn test_tile(grid: &TileGrid, tx: u32, ty: u32) -> TileData {
        let (x, y) = grid.tile_origin(tx, ty);
        let (width, height) = grid.tile_dims(tx, ty);
        let mut rgba = vec![0_u8; width as usize * height as usize * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[0] = (tx as u8).wrapping_mul(13).wrapping_add(20);
            px[1] = (ty as u8).wrapping_mul(7).wrapping_add(30);
            px[2] = 180;
            px[3] = 255;
        }
        TileData {
            x,
            y,
            width,
            height,
            rgba: rgba.into(),
        }
    }

    // --- M3-09: display colour pass and generation-tagged derived tiles ---

    use crate::color::SrgbTransform;
    use crate::display_color::{ColorTag, DisplayColorPass, DisplayProfile};
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn be32(v: u32) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = be32(data.len() as u32);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&out[4..]).to_be_bytes());
        out
    }

    fn icc_desc_profile(name: &str) -> Vec<u8> {
        let mut desc = Vec::from(&b"desc"[..]);
        desc.extend_from_slice(&[0; 4]);
        desc.extend_from_slice(&be32(name.len() as u32 + 1));
        desc.extend_from_slice(name.as_bytes());
        desc.push(0);
        desc.extend_from_slice(&be32(0));
        desc.extend_from_slice(&[0; 72]);
        let mut icc = vec![0_u8; 144];
        icc[12..16].copy_from_slice(b"mntr");
        icc[16..20].copy_from_slice(b"RGB ");
        icc[20..24].copy_from_slice(b"XYZ ");
        icc[128..132].copy_from_slice(&be32(1));
        icc[132..136].copy_from_slice(b"desc");
        icc[136..140].copy_from_slice(&be32(144));
        icc[140..144].copy_from_slice(&be32(desc.len() as u32));
        icc.extend_from_slice(&desc);
        let size = icc.len() as u32;
        icc[0..4].copy_from_slice(&size.to_be_bytes());
        icc
    }

    /// Bounded PNG header carrying a Display P3 ICC `iCCP` chunk.
    fn p3_png_header() -> Vec<u8> {
        let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        let mut ihdr = be32(64);
        ihdr.extend_from_slice(&be32(64));
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        let mut iccp = b"ICC Profile\0\0".to_vec();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&icc_desc_profile("Display P3")).unwrap();
        iccp.extend_from_slice(&encoder.finish().unwrap());
        out.extend_from_slice(&png_chunk(b"iCCP", &iccp));
        out
    }

    struct SolidDecoder {
        pixel: [u8; 4],
        decodes: Rc<RefCell<usize>>,
    }

    impl SolidDecoder {
        fn new(pixel: [u8; 4]) -> (Self, Rc<RefCell<usize>>) {
            let decodes = Rc::new(RefCell::new(0));
            (
                Self {
                    pixel,
                    decodes: Rc::clone(&decodes),
                },
                decodes,
            )
        }
    }

    impl TileDecoder for SolidDecoder {
        fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
            *self.decodes.borrow_mut() += 1;
            let (x, y) = grid.tile_origin(tx, ty);
            let (width, height) = grid.tile_dims(tx, ty);
            let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
            for _ in 0..width * height {
                rgba.extend_from_slice(&self.pixel);
            }
            Ok(TileData {
                x,
                y,
                width,
                height,
                rgba: rgba.into(),
            })
        }
    }

    fn assert_near(actual: [u8; 4], expected: [u8; 4], tolerance: i32) {
        for i in 0..3 {
            assert!(
                (i32::from(actual[i]) - i32::from(expected[i])).abs() <= tolerance,
                "channel {i}: got {} expected {} (±{tolerance})",
                actual[i],
                expected[i]
            );
        }
        assert_eq!(actual[3], expected[3]);
    }

    #[test]
    fn wide_gamut_golden_fixture_matches_srgb_reference_within_tolerance() {
        let header = p3_png_header();
        let tag = ColorTag::from_header(&header);
        assert!(tag.icc_hash.is_some());
        assert!(
            tag.icc_name
                .as_deref()
                .is_some_and(|n| n.contains("Display P3"))
        );
        let (er, eg, eb) = SrgbTransform::from_header(&header).convert_rgba8(180, 120, 90);
        let expected = [er, eg, eb, 255];
        let source = [180_u8, 120, 90, 255];
        let pass = DisplayColorPass::build(&tag, DisplayProfile::Srgb, 1, false);
        assert!(!pass.is_noop());

        let (grid, _) = solid_2x2_image();
        let tiny = TileGrid::new(64, 64, 32);
        let (decoder, decodes) = SolidDecoder::new(source);
        let mut renderer = StreamRenderer::new(tiny, decoder, 1024 * 1024);
        renderer.set_color_pass(pass);
        let mut fb = Framebuffer::new(64, 64);
        let mut vp = Viewport::new(64, 64);
        vp.actual_size();
        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(*decodes.borrow(), 4);
        assert_eq!(renderer.derived_tile_count(), 4);
        for y in [0, 16, 32, 48] {
            for x in [0, 16, 32, 48] {
                assert_near(fb.pixel(x, y).unwrap(), expected, 1);
            }
        }
        assert!(
            renderer.cache.used_bytes() + renderer.derived_used_bytes()
                <= renderer.cache.quota_bytes()
        );

        // Overview path: the derived overview is transformed once per pass hash.
        let mut ov = Vec::new();
        for _ in 0..(16 * 16) {
            ov.extend_from_slice(&source);
        }
        let mut ov_fb = Framebuffer::new(64, 64);
        renderer.set_force_overview(true);
        renderer.render_dirty(&mut ov_fb, &vp, 1.0, Some((&ov, (16, 16))));
        assert_near(ov_fb.pixel(32, 32).unwrap(), expected, 1);
        let _ = grid;
    }

    #[test]
    fn generation_bump_drops_only_derived_tiles_without_raw_redecode() {
        let header = p3_png_header();
        let tag = ColorTag::from_header(&header);
        let (er, eg, eb) = SrgbTransform::from_header(&header).convert_rgba8(180, 120, 90);
        let expected = [er, eg, eb, 255];
        let (decoder, decodes) = SolidDecoder::new([180, 120, 90, 255]);
        let mut renderer = StreamRenderer::new(TileGrid::new(64, 64, 32), decoder, 1024 * 1024);
        renderer.set_color_pass(DisplayColorPass::build(
            &tag,
            DisplayProfile::Srgb,
            1,
            false,
        ));
        let mut fb = Framebuffer::new(64, 64);
        let mut vp = Viewport::new(64, 64);
        vp.actual_size();
        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        let raw_bytes = renderer.cache.used_bytes();
        let raw_len = renderer.cache.len();
        let raw_misses = renderer.cache.misses;
        assert_eq!(renderer.derived_tile_count(), 4);
        assert_eq!(*decodes.borrow(), 4);

        // A display profile change bumps generation and drops only derived entries.
        renderer.set_color_pass(DisplayColorPass::build(
            &tag,
            DisplayProfile::Srgb,
            2,
            false,
        ));
        assert_eq!(renderer.derived_tile_count(), 0);
        assert_eq!(renderer.derived_used_bytes(), 0);
        assert_eq!(renderer.cache.len(), raw_len);
        assert_eq!(renderer.cache.used_bytes(), raw_bytes);
        assert_eq!(renderer.cache.misses, raw_misses);
        assert_eq!(*decodes.borrow(), 4);

        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(
            *decodes.borrow(),
            4,
            "generation bump must not re-decode raw tiles"
        );
        assert_eq!(renderer.cache.misses, raw_misses);
        assert_eq!(renderer.derived_tile_count(), 4);
        assert_near(fb.pixel(16, 16).unwrap(), expected, 1);
    }

    #[test]
    fn noop_pass_allocates_no_derived_tiles_or_buffers() {
        let (decoder, decodes) = SolidDecoder::new([180, 120, 90, 255]);
        let mut renderer = StreamRenderer::new(TileGrid::new(64, 64, 32), decoder, 1024 * 1024);
        assert!(renderer.color_pass().is_noop());
        let mut fb = Framebuffer::new(64, 64);
        let mut vp = Viewport::new(64, 64);
        vp.actual_size();
        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(*decodes.borrow(), 4);
        assert_eq!(renderer.derived_tile_count(), 0);
        assert_eq!(renderer.derived_used_bytes(), 0);
        assert_eq!(fb.pixel(16, 16), Some([180, 120, 90, 255]));
    }

    #[test]
    fn hdr_tone_map_runs_in_derived_tile_cache_and_is_opt_in() {
        use crate::display_color::HdrMode;
        let tag = ColorTag {
            icc_hash: Some(77),
            icc_name: Some("PQ HDR".into()),
            color_space: Some("Rec.2020".into()),
            hdr_mode: HdrMode::Pq,
            bits_per_channel: Some(10),
        };
        let (decoder, decodes) = SolidDecoder::new([220, 180, 140, 255]);
        let mut renderer = StreamRenderer::new(TileGrid::new(64, 64, 32), decoder, 1024 * 1024);
        let mut fb = Framebuffer::new(64, 64);
        let mut vp = Viewport::new(64, 64);
        vp.actual_size();
        // Default off: raw pixels, no derived tiles.
        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(fb.pixel(16, 16), Some([220, 180, 140, 255]));
        assert_eq!(renderer.derived_tile_count(), 0);
        assert_eq!(*decodes.borrow(), 4);

        let on = DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 1, false, true);
        renderer.set_color_pass(on);
        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(*decodes.borrow(), 4, "tone map must reuse raw tiles");
        assert_eq!(renderer.derived_tile_count(), 4);
        assert!(
            renderer.cache.used_bytes() + renderer.derived_used_bytes()
                <= renderer.cache.quota_bytes()
        );
        let mapped = fb.pixel(16, 16).unwrap();
        assert_ne!(mapped, [220, 180, 140, 255]);
        assert_eq!(mapped[3], 255);
    }

    #[test]
    fn unsupported_hdr_transfer_leaves_frame_untransformed() {
        use crate::display_color::HdrMode;
        let tag = ColorTag {
            icc_hash: Some(78),
            icc_name: Some("HDR custom".into()),
            color_space: Some("Rec.2020".into()),
            hdr_mode: HdrMode::Unsupported,
            bits_per_channel: Some(10),
        };
        let (decoder, _) = SolidDecoder::new([210, 160, 120, 255]);
        let mut renderer = StreamRenderer::new(TileGrid::new(64, 64, 32), decoder, 1024 * 1024);
        let pass = DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 1, false, true);
        assert!(pass.color_unmanaged);
        renderer.set_color_pass(pass);
        let mut fb = Framebuffer::new(64, 64);
        let mut vp = Viewport::new(64, 64);
        vp.actual_size();
        renderer.render_dirty(&mut fb, &vp, 1.0, None);
        assert_eq!(fb.pixel(16, 16), Some([210, 160, 120, 255]));
        assert_eq!(renderer.derived_tile_count(), 0);
    }
}
