//! Pure viewport math: logical zoom (screen px per image px), image-space center, DPI scale.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Zoom in logical screen pixels per image pixel (3.0 = 300%).
    pub zoom: f32,
    /// Image-space x coordinate at the center of the canvas.
    pub center_x: f32,
    /// Image-space y coordinate at the center of the canvas.
    pub center_y: f32,
}

impl Viewport {
    pub fn new(image_w: u32, image_h: u32) -> Self {
        Self {
            zoom: 1.0,
            center_x: image_w as f32 * 0.5,
            center_y: image_h as f32 * 0.5,
        }
    }

    /// Visible image-space rectangle `(left, top, right, bottom)` for a physical framebuffer.
    pub fn visible_rect(&self, fb_w: u32, fb_h: u32, scale_factor: f32) -> (f32, f32, f32, f32) {
        let px_per_img = self.pixels_per_image(scale_factor);
        let half_w = fb_w as f32 * 0.5 / px_per_img;
        let half_h = fb_h as f32 * 0.5 / px_per_img;
        (
            self.center_x - half_w,
            self.center_y - half_h,
            self.center_x + half_w,
            self.center_y + half_h,
        )
    }

    pub fn pixels_per_image(&self, scale_factor: f32) -> f32 {
        (self.zoom * scale_factor).max(0.0001)
    }

    /// Pan by a logical-screen pointer delta `(dx, dy)` (dragging right moves the image right).
    pub fn pan_by(&mut self, dx_logical: f32, dy_logical: f32) {
        self.center_x -= dx_logical / self.zoom.max(0.01);
        self.center_y -= dy_logical / self.zoom.max(0.01);
    }

    pub fn zoom_at(&mut self, factor: f32, min_zoom: f32, max_zoom: f32) {
        self.zoom = (self.zoom * factor).clamp(min_zoom, max_zoom);
    }

    pub fn fit_zoom(&self, image_w: u32, image_h: u32, fb_w: u32, fb_h: u32, scale: f32) -> f32 {
        let sx = fb_w as f32 / scale / image_w as f32;
        let sy = fb_h as f32 / scale / image_h as f32;
        sx.min(sy).clamp(0.02, 4.0)
    }

    pub fn clamp_center(&mut self, image_w: u32, image_h: u32) {
        self.center_x = self.center_x.clamp(0.0, image_w as f32);
        self.center_y = self.center_y.clamp(0.0, image_h as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_rect_scales_with_zoom_and_dpi() {
        let vp = Viewport {
            zoom: 3.0,
            center_x: 100.0,
            center_y: 200.0,
        };
        let (l, t, r, b) = vp.visible_rect(1200, 600, 1.0);
        assert!((l - -100.0).abs() < 1e-3 && (r - 300.0).abs() < 1e-3);
        assert!((t - 100.0).abs() < 1e-3 && (b - 300.0).abs() < 1e-3);
        let (l2, _, r2, _) = vp.visible_rect(1200, 600, 2.0);
        assert!((l2 - 0.0).abs() < 1e-3 && (r2 - 200.0).abs() < 1e-3);
    }

    #[test]
    fn pan_and_zoom_stay_consistent() {
        let mut vp = Viewport::new(1000, 1000);
        vp.pan_by(300.0, 0.0);
        assert!((vp.center_x - 200.0).abs() < 1e-3);
        vp.zoom_at(3.0, 0.1, 10.0);
        assert!((vp.zoom - 3.0).abs() < 1e-4);
        vp.pan_by(30.0, 0.0);
        assert!((vp.center_x - 190.0).abs() < 1e-3);
    }
}

#[cfg(test)]
mod fit_zoom_tests {
    use super::*;

    /// Regression for the fit-zoom bug: fit was initialized from a frame-1 zero-size rect,
    /// which clamps to the 0.02 minimum and sticks there. Fit must come from the laid-out
    /// rect; a zero-size rect still clamps (so callers must wait until layout is ready).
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
            z > 0.02,
            "fit zoom must not be stuck at the 0.02 clamp (frame-1 zero-size rect bug)"
        );
        assert_eq!(vp.fit_zoom(8688, 5792, 0, 0, 2.0), 0.02);
    }

    #[test]
    fn fit_zoom_fits_both_axes_and_keeps_aspect() {
        let vp = Viewport::new(8688, 5792);
        // Wide framebuffer: limited by height. Tall framebuffer: limited by width.
        let wide = vp.fit_zoom(8688, 5792, 4000, 1000, 1.0);
        assert!((wide - 1000.0 / 5792.0).abs() < 1e-5);
        let tall = vp.fit_zoom(8688, 5792, 1000, 4000, 1.0);
        assert!((tall - 1000.0 / 8688.0).abs() < 1e-5);
    }
}
