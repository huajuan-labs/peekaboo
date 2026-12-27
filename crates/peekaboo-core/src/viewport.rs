//! Pure viewport math: zoom, pan, quarter-turn rotation, fit and 1:1.
//!
//! Coordinates:
//! - **Image space**: `(image_w, image_h)` with the origin at the top-left, `+x` right, `+y` down.
//! - **Framebuffer space**: physical pixels `(fb_w, fb_h)` with the origin at the top-left.
//!   The canvas size in logical points is `(fb_w / scale, fb_h / scale)`.
//!
//! A [`Viewport`] maps image space onto the framebuffer: the image point
//! `(center_x, center_y)` lands at the framebuffer centre, scaled by
//! `pixels_per_image = zoom * scale`, rotated clockwise by `rotation` (quarter turns).
//! Nothing here touches the filesystem, threads or any UI crate.

/// Minimum zoom (logical screen pixels per image pixel).
pub const MIN_ZOOM: f32 = 0.02;
/// Maximum zoom.
pub const MAX_ZOOM: f32 = 8.0;
/// Default exponential zoom step for keyboard / toolbar zoom (ZOOM-01).
pub const ZOOM_STEP: f32 = 1.25;

/// Clockwise quarter-turn rotation of the displayed image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    None,
    Cw90,
    Cw180,
    Cw270,
}

impl Rotation {
    pub fn turns_cw(self) -> u8 {
        match self {
            Rotation::None => 0,
            Rotation::Cw90 => 1,
            Rotation::Cw180 => 2,
            Rotation::Cw270 => 3,
        }
    }

    pub fn from_turns(turns: u8) -> Self {
        match turns % 4 {
            0 => Rotation::None,
            1 => Rotation::Cw90,
            2 => Rotation::Cw180,
            _ => Rotation::Cw270,
        }
    }

    /// Rotation after `turns` more clockwise quarter turns.
    pub fn rotated_cw(self, turns: u8) -> Self {
        Self::from_turns(self.turns_cw() + turns)
    }

    /// True when width and height swap on screen (90° / 270°).
    pub fn swaps_axes(self) -> bool {
        matches!(self, Rotation::Cw90 | Rotation::Cw270)
    }

    /// Rotate an image-space offset `(x right, y down)` clockwise for display.
    pub fn rotate_offset(self, x: f32, y: f32) -> (f32, f32) {
        match self {
            Rotation::None => (x, y),
            Rotation::Cw90 => (-y, x),
            Rotation::Cw180 => (-x, -y),
            Rotation::Cw270 => (y, -x),
        }
    }

    /// Inverse of [`Rotation::rotate_offset`]: displayed offset → image-space offset.
    pub fn unrotate_offset(self, x: f32, y: f32) -> (f32, f32) {
        match self {
            Rotation::None => (x, y),
            Rotation::Cw90 => (y, -x),
            Rotation::Cw180 => (-x, -y),
            Rotation::Cw270 => (-y, x),
        }
    }
}

/// Half-open pixel rectangle in framebuffer space: `x0..x1`, `y0..y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl PixelRect {
    pub fn width(&self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    pub fn height(&self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    /// Full framebuffer rectangle (`None` when either dimension is zero).
    pub fn full(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            None
        } else {
            Some(Self {
                x0: 0,
                y0: 0,
                x1: width,
                y1: height,
            })
        }
    }

    /// Smallest rectangle containing both inputs.
    pub fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    /// Overlap of two rectangles, or `None` when they do not intersect.
    pub fn intersect(self, other: Self) -> Option<Self> {
        let rect = Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        };
        if rect.is_empty() { None } else { Some(rect) }
    }

    /// Clamps the rectangle to `[0, width] x [0, height]`.
    pub fn clamp(self, width: u32, height: u32) -> Option<Self> {
        self.intersect(Self {
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        })
    }
}

/// Axis-aligned image-space rectangle: origin `(x, y)`, size `(w, h)` in image pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl ImageRect {
    pub fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Zoom in logical screen pixels per image pixel (1.0 = 1:1, 3.0 = 300 %).
    pub zoom: f32,
    /// Image-space x coordinate shown at the canvas centre.
    pub center_x: f32,
    /// Image-space y coordinate shown at the canvas centre.
    pub center_y: f32,
    /// Clockwise quarter-turn rotation of the displayed image.
    pub rotation: Rotation,
}

impl Viewport {
    /// Centred viewport at 1:1 with no rotation.
    pub fn new(image_w: u32, image_h: u32) -> Self {
        Self {
            zoom: 1.0,
            center_x: image_w as f32 * 0.5,
            center_y: image_h as f32 * 0.5,
            rotation: Rotation::None,
        }
    }

    /// Physical framebuffer pixels per image pixel.
    pub fn pixels_per_image(&self, scale_factor: f32) -> f32 {
        (self.zoom * scale_factor).max(0.0001)
    }

    /// Image point → physical framebuffer point.
    pub fn image_to_fb(
        &self,
        ix: f32,
        iy: f32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> (f32, f32) {
        let ppi = self.pixels_per_image(scale_factor);
        let (rx, ry) = self
            .rotation
            .rotate_offset(ix - self.center_x, iy - self.center_y);
        (fb_w as f32 * 0.5 + rx * ppi, fb_h as f32 * 0.5 + ry * ppi)
    }

    /// Physical framebuffer point → image point.
    pub fn fb_to_image(
        &self,
        fx: f32,
        fy: f32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> (f32, f32) {
        let ppi = self.pixels_per_image(scale_factor);
        let (ux, uy) = self.rotation.unrotate_offset(
            (fx - fb_w as f32 * 0.5) / ppi,
            (fy - fb_h as f32 * 0.5) / ppi,
        );
        (self.center_x + ux, self.center_y + uy)
    }

    /// Image-space axis-aligned rect `(x, y, w, h)` → physical framebuffer bounds
    /// `(left, top, right, bottom)` (not clamped; handles rotation and zoom).
    pub fn image_rect_to_fb_bounds(
        &self,
        rect: (u32, u32, u32, u32),
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> (f32, f32, f32, f32) {
        let (rx, ry, rw, rh) = (rect.0 as f32, rect.1 as f32, rect.2 as f32, rect.3 as f32);
        let corners = [(rx, ry), (rx + rw, ry), (rx, ry + rh), (rx + rw, ry + rh)];
        let mut left = f32::INFINITY;
        let mut top = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for (ix, iy) in corners {
            let (fx, fy) = self.image_to_fb(ix, iy, fb_w, fb_h, scale_factor);
            left = left.min(fx);
            top = top.min(fy);
            right = right.max(fx);
            bottom = bottom.max(fy);
        }
        (left, top, right, bottom)
    }

    /// Physical framebuffer point → clamped integer source pixel (VIEW-02 magnifier
    /// hover). Returns `None` when the point maps outside the image.
    pub fn fb_point_to_image_pixel(
        &self,
        fx: f32,
        fy: f32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
        image_size: (u32, u32),
    ) -> Option<(u32, u32)> {
        let (image_w, image_h) = image_size;
        if image_w == 0 || image_h == 0 {
            return None;
        }
        let (ix, iy) = self.fb_to_image(fx, fy, fb_w, fb_h, scale_factor);
        if ix < 0.0 || iy < 0.0 || ix >= image_w as f32 || iy >= image_h as f32 {
            return None;
        }
        Some((
            (ix.floor() as u32).min(image_w - 1),
            (iy.floor() as u32).min(image_h - 1),
        ))
    }

    /// Two framebuffer points (e.g. mouse drag start/end) → clamped integer image rect
    /// `(x, y, w, h)` in source-image pixels. Returns `None` when the drag is degenerate
    /// or lies completely outside the image.
    pub fn fb_drag_to_image_rect(
        &self,
        a: (f32, f32),
        b: (f32, f32),
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
        image_size: (u32, u32),
    ) -> Option<(u32, u32, u32, u32)> {
        let (image_w, image_h) = image_size;
        if image_w == 0 || image_h == 0 {
            return None;
        }
        let (ax, ay) = self.fb_to_image(a.0, a.1, fb_w, fb_h, scale_factor);
        let (bx, by) = self.fb_to_image(b.0, b.1, fb_w, fb_h, scale_factor);
        let x0 = ax.min(bx).floor().clamp(0.0, image_w as f32) as u32;
        let y0 = ay.min(by).floor().clamp(0.0, image_h as f32) as u32;
        let x1 = ax.max(bx).ceil().clamp(0.0, image_w as f32) as u32;
        let y1 = ay.max(by).ceil().clamp(0.0, image_h as f32) as u32;
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
    }

    /// Axis-aligned image-space bounding box of the visible framebuffer:
    /// `(left, top, right, bottom)`. Under 90° / 270° rotation width and height swap.
    pub fn visible_rect(&self, fb_w: u32, fb_h: u32, scale_factor: f32) -> (f32, f32, f32, f32) {
        let corners = [
            (0.0, 0.0),
            (fb_w as f32, 0.0),
            (fb_w as f32, fb_h as f32),
            (0.0, fb_h as f32),
        ];
        let mut left = f32::INFINITY;
        let mut top = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for (fx, fy) in corners {
            let (ix, iy) = self.fb_to_image(fx, fy, fb_w, fb_h, scale_factor);
            left = left.min(ix);
            top = top.min(iy);
            right = right.max(ix);
            bottom = bottom.max(iy);
        }
        (left, top, right, bottom)
    }

    /// Drag the image by a logical-screen pointer delta: the image follows the pointer.
    pub fn pan_by(&mut self, dx_logical: f32, dy_logical: f32) {
        let (ux, uy) = self.rotation.unrotate_offset(dx_logical, dy_logical);
        let zoom = self.zoom.max(0.01);
        self.center_x -= ux / zoom;
        self.center_y -= uy / zoom;
    }

    /// Multiply the zoom by `factor`, keeping the image point under `anchor_logical`
    /// (logical canvas coordinates) fixed when an anchor is given.
    pub fn zoom_at(
        &mut self,
        factor: f32,
        anchor_logical: Option<(f32, f32)>,
        canvas_logical: (f32, f32),
        min_zoom: f32,
        max_zoom: f32,
    ) {
        let new_zoom = (self.zoom * factor).clamp(min_zoom, max_zoom);
        if let Some((ax, ay)) = anchor_logical {
            let lx = ax - canvas_logical.0 * 0.5;
            let ly = ay - canvas_logical.1 * 0.5;
            let (ux, uy) = self.rotation.unrotate_offset(lx, ly);
            let anchor_x = self.center_x + ux / self.zoom;
            let anchor_y = self.center_y + uy / self.zoom;
            self.center_x = anchor_x - ux / new_zoom;
            self.center_y = anchor_y - uy / new_zoom;
        }
        self.zoom = new_zoom;
    }

    /// Zoom that fits the whole (rotated) image inside the framebuffer.
    ///
    /// Callers must pass the **laid-out** canvas size: a zero-size rect clamps to
    /// [`MIN_ZOOM`] and must not be used to initialise the viewport.
    pub fn fit_zoom(
        &self,
        image_w: u32,
        image_h: u32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> f32 {
        self.fit_zoom_bounded(
            image_w,
            image_h,
            fb_w,
            fb_h,
            scale_factor,
            (MIN_ZOOM, MAX_ZOOM),
        )
    }

    /// Fit zoom clamped to caller-supplied bounds (used by the configurable
    /// zoom range in the viewer shell). `zoom_range` is `(min_zoom, max_zoom)`
    /// with `min_zoom <= max_zoom`.
    pub fn fit_zoom_bounded(
        &self,
        image_w: u32,
        image_h: u32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
        zoom_range: (f32, f32),
    ) -> f32 {
        let (min_zoom, max_zoom) = zoom_range;
        let (disp_w, disp_h) = if self.rotation.swaps_axes() {
            (image_h, image_w)
        } else {
            (image_w, image_h)
        };
        let sx = fb_w as f32 / scale_factor / disp_w.max(1) as f32;
        let sy = fb_h as f32 / scale_factor / disp_h.max(1) as f32;
        sx.min(sy).clamp(min_zoom, max_zoom)
    }

    /// Fit the whole image in the framebuffer and centre it (rotation is kept).
    pub fn fit(&mut self, image_w: u32, image_h: u32, fb_w: u32, fb_h: u32, scale_factor: f32) {
        self.fit_bounded(
            image_w,
            image_h,
            fb_w,
            fb_h,
            scale_factor,
            (MIN_ZOOM, MAX_ZOOM),
        );
    }

    /// Fit with caller-supplied zoom bounds, centring the image (rotation is kept).
    pub fn fit_bounded(
        &mut self,
        image_w: u32,
        image_h: u32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
        zoom_range: (f32, f32),
    ) {
        self.zoom = self.fit_zoom_bounded(image_w, image_h, fb_w, fb_h, scale_factor, zoom_range);
        self.center_x = image_w as f32 * 0.5;
        self.center_y = image_h as f32 * 0.5;
    }

    /// 1:1: one image pixel per logical screen pixel (2 physical pixels at scale 2).
    pub fn actual_size(&mut self) {
        self.zoom = 1.0;
    }

    /// 1:1 with the view centre snapped to whole image pixels. At 1:1 this makes
    /// every source pixel land on an exact integer multiple of physical pixels,
    /// so no interpolation blur is introduced by a fractional pan offset.
    pub fn actual_size_snapped(&mut self) {
        self.zoom = 1.0;
        self.center_x = self.center_x.round();
        self.center_y = self.center_y.round();
    }

    /// Zoom to an absolute target keeping `anchor_logical` (canvas-relative logical
    /// pixels) fixed when an anchor is given. Equivalent to `zoom_at` with the
    /// factor derived from the current zoom, with the target clamped first.
    pub fn zoom_to_at(
        &mut self,
        target_zoom: f32,
        anchor_logical: Option<(f32, f32)>,
        canvas_logical: (f32, f32),
        min_zoom: f32,
        max_zoom: f32,
    ) {
        let target = target_zoom.clamp(min_zoom, max_zoom);
        if self.zoom <= 0.0 {
            self.zoom = target;
            return;
        }
        let factor = target / self.zoom;
        self.zoom_at(factor, anchor_logical, canvas_logical, min_zoom, max_zoom);
    }

    pub fn rotate_cw(&mut self) {
        self.rotation = self.rotation.rotated_cw(1);
    }

    pub fn rotate_ccw(&mut self) {
        self.rotation = self.rotation.rotated_cw(3);
    }

    /// Clamps the view centre using the visible image extent for `(fb_w, fb_h, scale_factor)`
    /// (M1-25). When an axis is wider than the viewport, its edges never move inside the
    /// viewport; when an axis fits inside the viewport it is centred. Works at any
    /// quarter-turn rotation because `visible_rect` is measured in image-space axes.
    pub fn clamp_center(
        &mut self,
        image_w: u32,
        image_h: u32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) {
        if image_w == 0 || image_h == 0 {
            return;
        }
        let (left, top, right, bottom) = self.visible_rect(fb_w, fb_h, scale_factor);
        let half_w = ((right - left) * 0.5).max(0.0);
        let half_h = ((bottom - top) * 0.5).max(0.0);
        let iw = image_w as f32;
        let ih = image_h as f32;
        self.center_x = if half_w * 2.0 >= iw {
            iw * 0.5
        } else {
            self.center_x.clamp(half_w, iw - half_w)
        };
        self.center_y = if half_h * 2.0 >= ih {
            ih * 0.5
        } else {
            self.center_y.clamp(half_h, ih - half_h)
        };
    }

    /// Inclusive tile-index range intersecting the visible area, clamped to the image:
    /// `(tx0, ty0, tx1, ty1)`, or `None` when the image is completely off-screen.
    pub fn visible_tile_range(
        &self,
        tile_size: u32,
        image_w: u32,
        image_h: u32,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> Option<(u32, u32, u32, u32)> {
        let ts = tile_size.max(1);
        let (left, top, right, bottom) = self.visible_rect(fb_w, fb_h, scale_factor);
        let tx_max = image_w.div_ceil(ts);
        let ty_max = image_h.div_ceil(ts);
        if tx_max == 0 || ty_max == 0 || right <= 0.0 || bottom <= 0.0 {
            return None;
        }
        if left >= image_w as f32 || top >= image_h as f32 {
            return None;
        }
        let tx0 = (left.max(0.0) as u32 / ts).min(tx_max - 1);
        let ty0 = (top.max(0.0) as u32 / ts).min(ty_max - 1);
        let tx1 = ((right.max(0.0) as u32) / ts).min(tx_max - 1);
        let ty1 = ((bottom.max(0.0) as u32) / ts).min(ty_max - 1);
        Some((tx0, ty0, tx1, ty1))
    }

    /// Destination framebuffer rectangle for the image rectangle
    /// `[image_x0, image_x0 + tile_w) × [image_y0, image_y0 + tile_h)`.
    ///
    /// Both edges use `ceil`, so adjacent tiles abut exactly at any fractional pan offset
    /// and under quarter-turn rotation: no 1 px seam, no overlap. Returns `None` when the
    /// rectangle is completely outside the framebuffer.
    pub fn tile_dest_rect(
        &self,
        tile: ImageRect,
        fb_size: (u32, u32),
        scale_factor: f32,
    ) -> Option<PixelRect> {
        let (fb_w, fb_h) = fb_size;
        let x0 = tile.x as f32;
        let y0 = tile.y as f32;
        let x1 = (tile.x + tile.w) as f32;
        let y1 = (tile.y + tile.h) as f32;
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (ix, iy) in corners {
            let (fx, fy) = self.image_to_fb(ix, iy, fb_w, fb_h, scale_factor);
            min_x = min_x.min(fx);
            min_y = min_y.min(fy);
            max_x = max_x.max(fx);
            max_y = max_y.max(fy);
        }
        let fw = fb_w as f32;
        let fh = fb_h as f32;
        // Reject rectangles that do not intersect the framebuffer at all.
        if max_x <= 0.0 || max_y <= 0.0 || min_x >= fw || min_y >= fh {
            return None;
        }
        let x0 = (min_x.ceil() as i64).clamp(0, fb_w as i64) as u32;
        let y0 = (min_y.ceil() as i64).clamp(0, fb_h as i64) as u32;
        let x1 = (max_x.ceil() as i64).clamp(0, fb_w as i64) as u32;
        let y1 = (max_y.ceil() as i64).clamp(0, fb_h as i64) as u32;
        let rect = PixelRect { x0, y0, x1, y1 };
        if rect.is_empty() { None } else { Some(rect) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-3;

    fn all_rotations() -> [Rotation; 4] {
        [
            Rotation::None,
            Rotation::Cw90,
            Rotation::Cw180,
            Rotation::Cw270,
        ]
    }

    #[test]
    fn fit_zoom_bounded_respects_configured_limits() {
        let vp = Viewport::new(100, 100);
        assert_eq!(
            vp.fit_zoom_bounded(100, 100, 100, 100, 1.0, (0.05, 32.0)),
            1.0
        );
        assert_eq!(vp.fit_zoom_bounded(100, 100, 10, 10, 1.0, (0.5, 32.0)), 0.5);
        assert_eq!(
            vp.fit_zoom_bounded(100, 100, 3200, 3200, 1.0, (0.05, 16.0)),
            16.0
        );
        let mut vp = Viewport::new(100, 100);
        vp.fit_bounded(100, 100, 3200, 3200, 1.0, (0.05, 16.0));
        assert_eq!(vp.zoom, 16.0);
        assert_eq!((vp.center_x, vp.center_y), (50.0, 50.0));
    }

    #[test]
    fn fit_zoom_uses_laid_out_rect_and_never_sticks_at_the_clamp() {
        let vp = Viewport::new(8688, 5792);
        // 3024x1842 physical framebuffer on a 2x display: 1512x921 logical.
        let z = vp.fit_zoom(8688, 5792, 3024, 1842, 2.0);
        let expected = (1842.0 / 2.0 / 5792.0_f32).min(3024.0 / 2.0 / 8688.0_f32);
        assert!(
            (z - expected).abs() < 1e-5,
            "fit zoom should come from the laid-out rect: {z} vs {expected}"
        );
        assert!(
            z > MIN_ZOOM,
            "fit zoom must not be stuck at the clamp (frame-1 zero-size rect bug)"
        );
        // A zero-size rect is what the bug fed in: it clamps, so callers must wait for layout.
        assert_eq!(vp.fit_zoom(8688, 5792, 0, 0, 2.0), MIN_ZOOM);
    }

    #[test]
    fn fit_fits_the_displayed_image_for_every_rotation() {
        let (iw, ih, fb_w, fb_h, scale) = (8688_u32, 5792_u32, 3024_u32, 1842_u32, 2.0_f32);
        for rot in all_rotations() {
            let mut vp = Viewport::new(iw, ih);
            vp.rotation = rot;
            vp.fit(iw, ih, fb_w, fb_h, scale);
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for (ix, iy) in [
                (0.0, 0.0),
                (iw as f32, 0.0),
                (iw as f32, ih as f32),
                (0.0, ih as f32),
            ] {
                let (fx, fy) = vp.image_to_fb(ix, iy, fb_w, fb_h, scale);
                assert!(
                    (-EPS..=fb_w as f32 + EPS).contains(&fx)
                        && (-EPS..=fb_h as f32 + EPS).contains(&fy),
                    "rot {rot:?}: image corner ({ix}, {iy}) maps to ({fx}, {fy}) outside {fb_w}x{fb_h}"
                );
                min_x = min_x.min(fx);
                min_y = min_y.min(fy);
                max_x = max_x.max(fx);
                max_y = max_y.max(fy);
            }
            // Fitted: at least one axis touches the framebuffer edge.
            let touches_x = (min_x.abs() < 0.5 && (max_x - fb_w as f32).abs() < 0.5)
                || (min_x.abs() < 0.5 && max_x <= fb_w as f32 + EPS);
            let touches_y = min_y.abs() < 0.5 || (max_y - fb_h as f32).abs() < 0.5;
            assert!(
                touches_x || touches_y,
                "rot {rot:?}: fit left unused space on both axes"
            );
        }
    }

    #[test]
    fn actual_size_maps_one_image_pixel_to_scale_physical_pixels() {
        let (fb_w, fb_h, scale) = (3024_u32, 1842_u32, 2.0_f32);
        for rot in all_rotations() {
            let mut vp = Viewport::new(8688, 5792);
            vp.rotation = rot;
            vp.actual_size();
            assert_eq!(vp.zoom, 1.0);
            let a = vp.image_to_fb(100.0, 100.0, fb_w, fb_h, scale);
            let b = vp.image_to_fb(101.0, 100.0, fb_w, fb_h, scale);
            let c = vp.image_to_fb(100.0, 101.0, fb_w, fb_h, scale);
            let dx_ab = (b.0 - a.0).abs() + (b.1 - a.1).abs();
            let dx_ac = (c.0 - a.0).abs() + (c.1 - a.1).abs();
            assert!(
                (dx_ab - scale).abs() < EPS && (dx_ac - scale).abs() < EPS,
                "rot {rot:?}: 1 image px must be {scale} physical px (got {dx_ab}, {dx_ac})"
            );
        }
    }

    #[test]
    fn actual_size_snapped_lands_on_whole_physical_pixels() {
        let (fb_w, fb_h, scale) = (3024_u32, 1842_u32, 2.0_f32);
        for rot in all_rotations() {
            let mut vp = Viewport::new(8688, 5792);
            vp.rotation = rot;
            vp.zoom = 2.37;
            vp.center_x = 4344.37;
            vp.center_y = 2896.62;
            vp.actual_size_snapped();
            assert_eq!(vp.zoom, 1.0);
            assert_eq!((vp.center_x, vp.center_y), (4344.0, 2897.0));
            for (ix, iy) in [(0.0, 0.0), (100.0, 100.0), (101.0, 100.0), (100.0, 101.0)] {
                let (fx, fy) = vp.image_to_fb(ix, iy, fb_w, fb_h, scale);
                assert_eq!(fx.fract(), 0.0, "rot {rot:?}: fx={fx}");
                assert_eq!(fy.fract(), 0.0, "rot {rot:?}: fy={fy}");
            }
        }
    }

    #[test]
    fn zoom_to_at_keeps_anchor_and_respects_bounds() {
        let (fb_w, fb_h, scale) = (1600_u32, 1000_u32, 2.0_f32);
        let canvas = (fb_w as f32 / scale, fb_h as f32 / scale);
        let mut vp = Viewport::new(4000, 3000);
        vp.zoom = 0.4;
        vp.center_x = 2010.75;
        vp.center_y = 1503.25;
        let anchor = (600.0, 300.0);
        let anchor_phys = (anchor.0 * scale, anchor.1 * scale);
        let (ix, iy) = vp.fb_to_image(anchor_phys.0, anchor_phys.1, fb_w, fb_h, scale);
        vp.zoom_to_at(1.0, Some(anchor), canvas, MIN_ZOOM, MAX_ZOOM);
        assert_eq!(vp.zoom, 1.0);
        let (fx, fy) = vp.image_to_fb(ix, iy, fb_w, fb_h, scale);
        assert!((fx - anchor_phys.0).abs() < 0.01 && (fy - anchor_phys.1).abs() < 0.01);
        vp.zoom_to_at(100.0, None, canvas, MIN_ZOOM, MAX_ZOOM);
        assert_eq!(vp.zoom, MAX_ZOOM);
    }

    #[test]
    fn rotate_offsets_are_clockwise_and_invertible() {
        // Image right (1, 0) appears below the centre after a clockwise quarter turn.
        assert_eq!(Rotation::Cw90.rotate_offset(1.0, 0.0), (0.0, 1.0));
        assert_eq!(Rotation::Cw90.rotate_offset(0.0, 1.0), (-1.0, 0.0));
        assert_eq!(Rotation::Cw180.rotate_offset(1.0, 0.0), (-1.0, 0.0));
        assert_eq!(Rotation::Cw270.rotate_offset(1.0, 0.0), (0.0, -1.0));
        for rot in all_rotations() {
            let (rx, ry) = rot.rotate_offset(3.5, -7.25);
            let (ux, uy) = rot.unrotate_offset(rx, ry);
            assert!((ux - 3.5).abs() < EPS && (uy + 7.25).abs() < EPS);
        }
    }

    #[test]
    fn fb_to_image_inverts_image_to_fb() {
        let (fb_w, fb_h, scale) = (3024_u32, 1842_u32, 2.0_f32);
        for rot in all_rotations() {
            let mut vp = Viewport::new(8688, 5792);
            vp.zoom = 3.0;
            vp.rotation = rot;
            vp.center_x = 4344.3;
            vp.center_y = 2896.7;
            let (fx, fy) = vp.image_to_fb(1234.5, 4321.25, fb_w, fb_h, scale);
            let (ix, iy) = vp.fb_to_image(fx, fy, fb_w, fb_h, scale);
            assert!(
                (ix - 1234.5).abs() < EPS && (iy - 4321.25).abs() < EPS,
                "rot {rot:?}: roundtrip ({ix}, {iy})"
            );
        }
    }

    #[test]
    fn pan_under_rotation_moves_the_image_with_the_pointer() {
        let (fb_w, fb_h, scale) = (1600_u32, 1000_u32, 2.0_f32);
        for rot in all_rotations() {
            let mut vp = Viewport::new(4000, 3000);
            vp.zoom = 2.0;
            vp.rotation = rot;
            let (cx, cy) = (vp.center_x, vp.center_y);
            let before = vp.image_to_fb(cx, cy, fb_w, fb_h, scale);
            vp.pan_by(37.5, -12.25);
            let after = vp.image_to_fb(cx, cy, fb_w, fb_h, scale);
            // Dragging by logical (dx, dy) moves the image by (dx, dy) * scale physical px.
            assert!(
                (after.0 - before.0 - 37.5 * scale).abs() < EPS
                    && (after.1 - before.1 + 12.25 * scale).abs() < EPS,
                "rot {rot:?}: image moved by ({}, {})",
                after.0 - before.0,
                after.1 - before.1
            );
        }
    }

    #[test]
    fn zoom_at_keeps_the_anchor_image_point_fixed() {
        let (fb_w, fb_h, scale) = (1600_u32, 1000_u32, 2.0_f32);
        let canvas_logical = (fb_w as f32 / scale, fb_h as f32 / scale);
        for rot in all_rotations() {
            let mut vp = Viewport::new(8688, 5792);
            vp.zoom = 1.0;
            vp.rotation = rot;
            vp.center_x = 4000.0;
            vp.center_y = 2800.0;
            let anchor_logical = (900.0, 250.0);
            let anchor_phys = (anchor_logical.0 * scale, anchor_logical.1 * scale);
            let (ix, iy) = vp.fb_to_image(anchor_phys.0, anchor_phys.1, fb_w, fb_h, scale);
            vp.zoom_at(
                2.5,
                Some(anchor_logical),
                canvas_logical,
                MIN_ZOOM,
                MAX_ZOOM,
            );
            let (fx, fy) = vp.image_to_fb(ix, iy, fb_w, fb_h, scale);
            assert!(
                (fx - anchor_phys.0).abs() < 0.01 && (fy - anchor_phys.1).abs() < 0.01,
                "rot {rot:?}: anchor drifted to ({fx}, {fy}) vs ({}, {})",
                anchor_phys.0,
                anchor_phys.1
            );
        }
    }

    #[test]
    fn zoom_at_clamps_to_the_zoom_range() {
        let mut vp = Viewport::new(1000, 1000);
        vp.zoom_at(1000.0, None, (800.0, 600.0), MIN_ZOOM, MAX_ZOOM);
        assert_eq!(vp.zoom, MAX_ZOOM);
        vp.zoom_at(0.0001, None, (800.0, 600.0), MIN_ZOOM, MAX_ZOOM);
        assert_eq!(vp.zoom, MIN_ZOOM);
    }

    #[test]
    fn clamp_center_keeps_the_view_inside_the_image() {
        let mut vp = Viewport::new(1000, 800);
        vp.pan_by(-5000.0, -5000.0);
        vp.clamp_center(1000, 800, 400, 300, 1.0);
        assert_eq!((vp.center_x, vp.center_y), (800.0, 650.0));
        vp.pan_by(5000.0, 5000.0);
        vp.clamp_center(1000, 800, 400, 300, 1.0);
        assert_eq!((vp.center_x, vp.center_y), (200.0, 150.0));
    }

    /// Regression for the 1 px seam bug plus fit / 1:1 / rotate / fractional pan:
    /// every framebuffer pixel whose centre maps inside the image must be covered by
    /// exactly one tile destination rect (no seam, no hole, no overlap), and letterbox
    /// pixels must stay uncovered.
    #[test]
    fn no_seams_or_holes_for_fit_actual_size_rotation_and_fractional_pan() {
        let (img_w, img_h, tile, scale) = (1024_u32, 1024_u32, 512_u32, 2.0_f32);
        let (fb_w, fb_h) = (640_u32, 480_u32);

        struct Scenario {
            name: &'static str,
            zoom: f32,
            center: (f32, f32),
        }
        let scenarios = [
            Scenario {
                name: "300% fractional pan",
                zoom: 3.0,
                center: (512.13, 512.07),
            },
            Scenario {
                name: "300% other fractional pan",
                zoom: 3.0,
                center: (480.3, 540.7),
            },
            Scenario {
                name: "1:1 actual size",
                zoom: 1.0,
                center: (512.0, 512.0),
            },
            Scenario {
                name: "1:1 fractional pan",
                zoom: 1.0,
                center: (511.37, 300.61),
            },
        ];

        for rot in all_rotations() {
            for sc in &scenarios {
                let mut vp = Viewport::new(img_w, img_h);
                vp.zoom = sc.zoom;
                vp.center_x = sc.center.0;
                vp.center_y = sc.center.1;
                vp.rotation = rot;

                let mut coverage = vec![0_u8; (fb_w * fb_h) as usize];
                let range = vp
                    .visible_tile_range(tile, img_w, img_h, fb_w, fb_h, scale)
                    .expect("image intersects the framebuffer");
                for ty in range.1..=range.3 {
                    for tx in range.0..=range.2 {
                        let x0 = tx * tile;
                        let y0 = ty * tile;
                        let tw = (img_w - x0).min(tile);
                        let th = (img_h - y0).min(tile);
                        let Some(rect) =
                            vp.tile_dest_rect(ImageRect::new(x0, y0, tw, th), (fb_w, fb_h), scale)
                        else {
                            continue;
                        };
                        for y in rect.y0..rect.y1 {
                            for x in rect.x0..rect.x1 {
                                coverage[(y * fb_w + x) as usize] += 1;
                            }
                        }
                    }
                }

                for y in 0..fb_h {
                    for x in 0..fb_w {
                        let (ix, iy) =
                            vp.fb_to_image(x as f32 + 0.5, y as f32 + 0.5, fb_w, fb_h, scale);
                        let inside =
                            ix >= 0.0 && ix < img_w as f32 && iy >= 0.0 && iy < img_h as f32;
                        let got = coverage[(y * fb_w + x) as usize];
                        if inside {
                            assert_eq!(
                                got, 1,
                                "{} rot {rot:?}: pixel ({x}, {y}) covered {got} times (seam/hole/overlap)",
                                sc.name
                            );
                        } else {
                            assert_eq!(
                                got, 0,
                                "{} rot {rot:?}: letterbox pixel ({x}, {y}) covered {got} times",
                                sc.name
                            );
                        }
                    }
                }
            }
        }
    }

    /// Fit to a framebuffer smaller than the image: no seams, letterbox stays empty.
    #[test]
    fn fit_scenario_has_no_seams_or_holes() {
        let (img_w, img_h, tile, scale) = (1024_u32, 1024_u32, 512_u32, 2.0_f32);
        let (fb_w, fb_h) = (900_u32, 900_u32);
        for rot in all_rotations() {
            let mut vp = Viewport::new(img_w, img_h);
            vp.rotation = rot;
            vp.fit(img_w, img_h, fb_w, fb_h, scale);

            let mut coverage = vec![0_u8; (fb_w * fb_h) as usize];
            let range = vp
                .visible_tile_range(tile, img_w, img_h, fb_w, fb_h, scale)
                .expect("fitted image is visible");
            for ty in range.1..=range.3 {
                for tx in range.0..=range.2 {
                    let x0 = tx * tile;
                    let y0 = ty * tile;
                    let tw = (img_w - x0).min(tile);
                    let th = (img_h - y0).min(tile);
                    let Some(rect) =
                        vp.tile_dest_rect(ImageRect::new(x0, y0, tw, th), (fb_w, fb_h), scale)
                    else {
                        continue;
                    };
                    for y in rect.y0..rect.y1 {
                        for x in rect.x0..rect.x1 {
                            coverage[(y * fb_w + x) as usize] += 1;
                        }
                    }
                }
            }
            for y in 0..fb_h {
                for x in 0..fb_w {
                    let (ix, iy) =
                        vp.fb_to_image(x as f32 + 0.5, y as f32 + 0.5, fb_w, fb_h, scale);
                    let inside = ix >= 0.0 && ix < img_w as f32 && iy >= 0.0 && iy < img_h as f32;
                    let got = coverage[(y * fb_w + x) as usize];
                    assert_eq!(
                        got,
                        if inside { 1 } else { 0 },
                        "fit rot {rot:?} pixel ({x}, {y})"
                    );
                }
            }
        }
    }

    fn assert_all_corners_inside_image(
        vp: &Viewport,
        iw: u32,
        ih: u32,
        fb: (u32, u32),
        scale: f32,
    ) {
        for (fx, fy) in [
            (0.0, 0.0),
            (fb.0 as f32, 0.0),
            (0.0, fb.1 as f32),
            (fb.0 as f32, fb.1 as f32),
        ] {
            let (ix, iy) = vp.fb_to_image(fx, fy, fb.0, fb.1, scale);
            assert!(
                ix >= -0.01 && ix <= iw as f32 + 0.01 && iy >= -0.01 && iy <= ih as f32 + 0.01,
                "viewport corner ({fx},{fy}) maps to image ({ix},{iy}) outside {iw}x{ih}: {vp:?}"
            );
        }
    }

    #[test]
    fn pan_clamp_keeps_image_edges_at_viewport_edges_when_larger_and_centres_when_smaller() {
        let fb = (800_u32, 600_u32);
        let (iw, ih) = (2000_u32, 1500_u32);
        for scale in [1.0_f32, 2.0] {
            // At zoom 2 visible image size is (400/scale, 300/scale), smaller than the image.
            let mut vp = Viewport::new(iw, ih);
            vp.zoom = 2.0;
            for (push_x, push_y) in [(1e7, 1e7), (-1e7, -1e7), (1e7, -1e7), (-1e7, 1e7)] {
                vp.center_x = push_x;
                vp.center_y = push_y;
                vp.clamp_center(iw, ih, fb.0, fb.1, scale);
                assert_all_corners_inside_image(&vp, iw, ih, fb, scale);
            }
            // Exact boundary: left edge aligns with viewport left when centred at half_w.
            vp.center_x = -1.0;
            vp.center_y = -1.0;
            vp.clamp_center(iw, ih, fb.0, fb.1, scale);
            let half_w = fb.0 as f32 / (2.0 * vp.zoom * scale);
            assert!((vp.center_x - half_w).abs() < 1e-4);

            // Fit mode (whole image visible or touching edges) and smaller-than-viewport
            // both settle to a centred or fully-bounded view after extreme panning.
            vp.fit(iw, ih, fb.0, fb.1, scale);
            let fitted = vp;
            vp.pan_by(50_000.0, -50_000.0);
            vp.clamp_center(iw, ih, fb.0, fb.1, scale);
            assert_all_corners_inside_image(&vp, iw, ih, fb, scale);
            assert!((vp.center_x - fitted.center_x).abs() < 0.5);

            let mut small = Viewport::new(400, 300);
            small.zoom = 1.0;
            small.center_x = 9_999.0;
            small.center_y = -9_999.0;
            small.clamp_center(400, 300, fb.0, fb.1, scale);
            assert_eq!((small.center_x, small.center_y), (200.0, 150.0));
        }
    }

    #[test]
    fn pan_clamp_works_at_90_and_270_degree_rotation_with_hidpi_scale() {
        let (iw, ih) = (2000_u32, 1000_u32);
        let fb = (900_u32, 600_u32);
        let scale = 2.0_f32;
        for rotation in [Rotation::Cw90, Rotation::Cw270] {
            for zoom in [1.0_f32, 2.5, 5.0] {
                let mut vp = Viewport::new(iw, ih);
                vp.rotation = rotation;
                vp.zoom = zoom;
                for (cx, cy) in [(1e7, 1e7), (-1e7, -1e7), (0.0, 0.0), (500.0, 250.0)] {
                    vp.center_x = cx;
                    vp.center_y = cy;
                    vp.clamp_center(iw, ih, fb.0, fb.1, scale);
                    assert_all_corners_inside_image(&vp, iw, ih, fb, scale);
                }
            }
            // Partial-axis fit: along image X the visible span is 300 px (image width 400
            // still overflows -> clamped to 250), while along image Y 450 > 300 centres Y.
            let mut partial = Viewport::new(400, 300);
            partial.rotation = rotation;
            partial.zoom = 1.0;
            partial.pan_by(100_000.0, -100_000.0);
            partial.clamp_center(400, 300, fb.0, fb.1, scale);
            assert!(
                (150.0 - 1e-4..=250.0 + 1e-4).contains(&partial.center_x),
                "{}",
                partial.center_x
            );
            assert!((partial.center_y - 150.0).abs() < 1e-4);

            // Genuinely smaller than the viewport on both axes: centred cleanly.
            let mut small = Viewport::new(200, 150);
            small.rotation = rotation;
            small.zoom = 1.0;
            small.pan_by(100_000.0, -100_000.0);
            small.clamp_center(200, 150, fb.0, fb.1, scale);
            assert_eq!((small.center_x, small.center_y), (100.0, 75.0));
        }
    }
}
