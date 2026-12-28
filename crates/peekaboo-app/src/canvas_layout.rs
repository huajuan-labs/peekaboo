//! Canvas framebuffer geometry derived from the laid-out canvas element (M1-28).
//!
//! GPUI lays out the element tree with Taffy and hands each element its actual
//! `Bounds<Pixels>` during prepaint. The framebuffer size must come from those
//! bounds rather than from recomputing `window_size - theme constants`, which
//! silently desynchronises as soon as a padding, gap or border token changes.

use gpui::{Bounds, Pixels};

/// Geometry of the laid-out canvas element, in logical pixels plus scale factor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasLayout {
    pub origin_x: f32,
    pub origin_y: f32,
    pub width_px: f32,
    pub height_px: f32,
    pub scale: f32,
}

impl CanvasLayout {
    /// Converts laid-out bounds (logical pixels) and the window scale factor
    /// into the framebuffer geometry used by the streaming core.
    pub fn from_bounds(bounds: Bounds<Pixels>, scale: f32) -> Self {
        Self {
            origin_x: f32::from(bounds.origin.x),
            origin_y: f32::from(bounds.origin.y),
            width_px: f32::from(bounds.size.width).max(0.0),
            height_px: f32::from(bounds.size.height).max(0.0),
            scale: scale.max(0.01),
        }
    }

    /// Physical framebuffer dimensions matching `ShellState::set_canvas`.
    pub fn framebuffer_size(&self) -> (u32, u32) {
        let w = (self.width_px * self.scale).round().max(1.0) as u32;
        let h = (self.height_px * self.scale).round().max(1.0) as u32;
        (w, h)
    }

    /// Logical size available to the browse wall below its header.
    pub fn wall_viewport_height(&self, header_h: f32) -> f32 {
        (self.height_px - header_h).max(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(Pixels::from(x), Pixels::from(y)),
            size: size(Pixels::from(w), Pixels::from(h)),
        }
    }

    #[test]
    fn framebuffer_size_tracks_the_laid_out_bounds_at_1x_and_2x() {
        let layout = CanvasLayout::from_bounds(bounds(240.0, 44.0, 1180.0, 720.0), 1.0);
        assert_eq!((layout.origin_x, layout.origin_y), (240.0, 44.0));
        assert_eq!(layout.framebuffer_size(), (1180, 720));

        let hidpi = CanvasLayout::from_bounds(bounds(240.0, 44.0, 1180.0, 720.0), 2.0);
        assert_eq!(hidpi.framebuffer_size(), (2360, 1440));
    }

    #[test]
    fn padding_and_gap_changes_do_not_desynchronise_canvas_size() {
        // Two layout configurations with different titlebar/panel padding and
        // gaps produce different canvas bounds. Deriving from the bounds keeps
        // the framebuffer in sync with whatever Taffy actually assigned.
        let compact = bounds(0.0, 40.0, 1200.0, 760.0);
        let spacious = bounds(280.0, 56.0, 864.0, 604.0);
        let compact_layout = CanvasLayout::from_bounds(compact, 2.0);
        let spacious_layout = CanvasLayout::from_bounds(spacious, 2.0);
        assert_eq!(compact_layout.framebuffer_size(), (2400, 1520));
        assert_eq!(spacious_layout.framebuffer_size(), (1728, 1208));
        assert_ne!(
            compact_layout.framebuffer_size(),
            spacious_layout.framebuffer_size()
        );
        assert_eq!(spacious_layout.origin_x, 280.0);
        assert_eq!(spacious_layout.origin_y, 56.0);
    }

    #[test]
    fn degenerate_bounds_are_clamped_to_a_one_pixel_framebuffer() {
        let layout = CanvasLayout::from_bounds(bounds(0.0, 0.0, -10.0, 0.0), 2.0);
        assert_eq!(layout.framebuffer_size(), (1, 1));
    }
}
