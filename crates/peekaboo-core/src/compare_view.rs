//! A/B comparison view geometry and compositing (VIEW-03).
//!
//! Pure, allocation-free helpers shared by the GUI compare view and its tests:
//! split-slider and side-by-side layout, synchronized viewport derivation for a
//! second image, and an in-place difference highlight over the composited
//! framebuffer. Nothing here decodes, caches or allocates a full source frame.

use serde::{Deserialize, Serialize};

use crate::region::Region;
use crate::viewport::{PixelRect, Viewport};

/// Keyboard step for the split slider (5 % of the canvas width).
pub const SPLIT_KEY_STEP: f32 = 0.05;
/// Default split position (half of the canvas).
pub const SPLIT_DEFAULT: f32 = 0.5;

/// Layout of the A/B comparison view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CompareMode {
    /// One canvas with a vertical divider: A on the left, B on the right.
    #[default]
    Split,
    /// Two panes side by side, each showing its image centred in its half.
    SideBySide,
}

impl CompareMode {
    pub const fn token(self) -> &'static str {
        match self {
            Self::Split => "split",
            Self::SideBySide => "side-by-side",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Split => "分割",
            Self::SideBySide => "并排",
        }
    }

    /// Parses the CLI spelling (`split`, `side-by-side` and harmless aliases).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "split" | "slider" => Some(Self::Split),
            "side-by-side" | "side_by_side" | "sidebyside" | "sbs" => Some(Self::SideBySide),
            _ => None,
        }
    }

    /// Switches between split slider and side-by-side.
    pub const fn cycle(self) -> Self {
        match self {
            Self::Split => Self::SideBySide,
            Self::SideBySide => Self::Split,
        }
    }
}

/// Clamps a split fraction to `0.0..=1.0`; non-finite values fall back to the default.
pub fn clamp_split(split: f32) -> f32 {
    if split.is_finite() {
        split.clamp(0.0, 1.0)
    } else {
        SPLIT_DEFAULT
    }
}

/// Moves the split slider by `delta` (keyboard step or drag), staying in `0.0..=1.0`.
pub fn nudge_split(split: f32, delta: f32) -> f32 {
    let base = clamp_split(split);
    if delta.is_finite() {
        clamp_split(base + delta)
    } else {
        base
    }
}

/// Split fraction for a pointer at `x` logical pixels inside a canvas `canvas_w` wide.
pub fn split_fraction_from_x(x: f32, canvas_w: f32) -> f32 {
    if !x.is_finite() || !canvas_w.is_finite() || canvas_w <= 0.0 {
        return SPLIT_DEFAULT;
    }
    clamp_split(x / canvas_w)
}

/// Divider column in framebuffer pixels: A occupies `[0, x)`, B occupies `[x, fb_w)`.
///
/// `split = 0.0` yields `0` (all B) and `split = 1.0` yields `fb_w` (all A); both
/// zero-size sides are valid and never produce an out-of-range rectangle.
pub fn split_x(fb_w: u32, split: f32) -> u32 {
    let x = (clamp_split(split) * fb_w as f32).round();
    x.clamp(0.0, fb_w as f32) as u32
}

/// Pane rectangles in framebuffer pixels for a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePanes {
    pub a: PixelRect,
    pub b: PixelRect,
}

/// Panes for `mode` in a `fb_w × fb_h` framebuffer.
///
/// In split mode both panes cover the whole framebuffer (the slider clips at
/// composition time). In side-by-side mode the panes are two halves separated by
/// `gap` framebuffer pixels; a canvas too narrow for the gap yields zero-width
/// panes instead of panicking.
pub fn compare_panes(
    mode: CompareMode,
    fb_w: u32,
    fb_h: u32,
    _split: f32,
    gap: u32,
) -> ComparePanes {
    match mode {
        CompareMode::Split => {
            let full = PixelRect {
                x0: 0,
                y0: 0,
                x1: fb_w,
                y1: fb_h,
            };
            ComparePanes { a: full, b: full }
        }
        CompareMode::SideBySide => {
            let usable = fb_w.saturating_sub(gap);
            let left_w = usable / 2;
            let right_w = usable - left_w;
            let right_x0 = left_w + gap.min(fb_w.saturating_sub(left_w));
            let right_x1 = right_x0.saturating_add(right_w).min(fb_w);
            ComparePanes {
                a: PixelRect {
                    x0: 0,
                    y0: 0,
                    x1: left_w,
                    y1: fb_h,
                },
                b: PixelRect {
                    x0: right_x0,
                    y0: 0,
                    x1: right_x1,
                    y1: fb_h,
                },
            }
        }
    }
}

/// Framebuffer-pixel gap between the side-by-side panes for a device scale factor.
pub fn side_by_side_gap(scale_factor: f32) -> u32 {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    (scale * 2.0).round().max(1.0) as u32
}

/// Viewport that draws `image_w × image_h` inside `pane` of a `fb_w × fb_h`
/// framebuffer, sharing `canonical`'s zoom and rotation (synchronized zoom, pan
/// and rotation between both sides).
///
/// The canonical centre is first clamped to the image bounds for the pane's own
/// size, then shifted so it lands at the pane centre. For a full-framebuffer
/// pane (split mode) this is simply the canonical viewport with its centre
/// clamped for the second image's dimensions; for a half-width pane it is the
/// same view in pane-local coordinates expressed in the full framebuffer.
pub fn pane_viewport(
    canonical: &Viewport,
    image_w: u32,
    image_h: u32,
    fb_w: u32,
    fb_h: u32,
    scale_factor: f32,
    pane: PixelRect,
) -> Viewport {
    let pane_w = pane.width().max(1);
    let pane_h = pane.height().max(1);
    let mut clamped = *canonical;
    clamped.clamp_center(image_w, image_h, pane_w, pane_h, scale_factor);

    let ppi = canonical.pixels_per_image(scale_factor);
    let pane_cx = (pane.x0 + pane.x1) as f32 * 0.5;
    let pane_cy = (pane.y0 + pane.y1) as f32 * 0.5;
    let dx = pane_cx - fb_w as f32 * 0.5;
    let dy = pane_cy - fb_h as f32 * 0.5;
    let (ux, uy) = canonical.rotation.unrotate_offset(dx, dy);
    Viewport {
        zoom: canonical.zoom,
        center_x: clamped.center_x - ux / ppi,
        center_y: clamped.center_y - uy / ppi,
        rotation: canonical.rotation,
    }
}

/// A/B comparison state shared by the GUI shell and its headless tests.
///
/// Holds the layout switches (mode, split, diff highlight) plus the composited
/// result: `compose_in_place` writes the visible comparison into the primary
/// framebuffer so the canvas keeps a single texture and pointer/zoom math stays
/// unchanged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompareConfig {
    pub mode: CompareMode,
    pub split: f32,
    pub diff: bool,
}

impl Default for CompareConfig {
    fn default() -> Self {
        Self {
            mode: CompareMode::Split,
            split: SPLIT_DEFAULT,
            diff: false,
        }
    }
}

impl CompareConfig {
    pub fn set_mode(&mut self, mode: CompareMode) {
        self.mode = mode;
    }

    pub fn cycle_mode(&mut self) -> CompareMode {
        self.mode = self.mode.cycle();
        self.mode
    }

    pub fn set_split(&mut self, split: f32) {
        self.split = clamp_split(split);
    }

    pub fn nudge_split(&mut self, delta: f32) -> f32 {
        self.split = nudge_split(self.split, delta);
        self.split
    }

    pub fn toggle_diff(&mut self) -> bool {
        self.diff = !self.diff;
        self.diff
    }
}

/// Highlight strength applied to differing pixels by [`compose_in_place`].
pub const DIFF_HIGHLIGHT_STRENGTH: f32 = 0.72;

/// Blends `accent` over `px` (RGB only, alpha preserved) with integer math.
fn blend_accent(px: &mut [u8], accent: [u8; 3], weight: u32) {
    let inverse = 256 - weight;
    for channel in 0..3 {
        let value = u32::from(px[channel]);
        let mixed = (value * inverse + u32::from(accent[channel]) * weight + 128) >> 8;
        px[channel] = mixed.min(255) as u8;
    }
}

/// Result of one in-place comparison composition pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ComposeStats {
    /// Canvas pixels where the A and B renderings differed (each pair counted once).
    pub differing_pixels: u64,
    /// Framebuffer rectangle actually recomposed (clamped to the framebuffer).
    pub recomposed: Option<PixelRect>,
}

/// Expands `dirty` so that, when a side-by-side diff highlight is active, the
/// counterpart pixels in the other pane are recomposed in the same pass.
fn expand_side_by_side_dirty(
    dirty: PixelRect,
    panes: ComparePanes,
    highlight: bool,
    fb_w: u32,
    fb_h: u32,
) -> PixelRect {
    let mut out = dirty;
    if !highlight {
        return out;
    }
    let a_w = panes.a.width();
    let b_w = panes.b.width();
    if a_w == 0 || b_w == 0 {
        return out;
    }
    let map_a_to_b = |x: u32| panes.b.x0 + (x - panes.a.x0);
    let map_b_to_a = |x: u32| panes.a.x0 + (x - panes.b.x0);
    // Dirty columns intersecting pane A -> include the matching pane B columns.
    let a_hit = dirty.intersect(panes.a);
    if let Some(hit) = a_hit {
        let bx0 = map_a_to_b(hit.x0);
        let bx1 = map_a_to_b(hit.x1 - 1) + 1;
        out = out.union(PixelRect {
            x0: bx0,
            y0: hit.y0,
            x1: bx1,
            y1: hit.y1,
        });
    }
    // Dirty columns intersecting pane B -> include the matching pane A columns.
    let b_hit = dirty.intersect(panes.b);
    if let Some(hit) = b_hit {
        let ax0 = map_b_to_a(hit.x0);
        let ax1 = map_b_to_a(hit.x1 - 1) + 1;
        out = out.union(PixelRect {
            x0: ax0,
            y0: hit.y0,
            x1: ax1,
            y1: hit.y1,
        });
    }
    out.clamp(fb_w, fb_h).unwrap_or(out)
}

/// Composes the visible comparison in place over A's rendered framebuffer.
///
/// - `dest` holds A's rendered canvas and receives the composed result.
/// - `src_b` holds B's rendered canvas (same framebuffer size).
/// - `dirty` is the rectangle that changed since the previous pass; only pixels
///   inside it (expanded to highlight counterparts in side-by-side mode) are
///   read or written. No buffer is allocated and the full source images are
///   never touched — both inputs are canvas-sized renderings produced from tiles.
///
/// In split mode columns left of the divider keep A and columns at/right of it
/// take B; the divider position `0.0`/`1.0` yields a zero-width A/B side. In
/// side-by-side mode pane A keeps A, pane B takes B and the gap between the
/// panes is filled with `background`.
///
/// When `highlight` is `Some((accent, strength))`, every visible pixel whose
/// corresponding A/B pixel pair differs is tinted with `accent`.
#[allow(clippy::too_many_arguments)]
pub fn compose_in_place(
    dest: &mut [u8],
    src_b: &[u8],
    fb_w: u32,
    fb_h: u32,
    mode: CompareMode,
    split: f32,
    gap: u32,
    background: [u8; 3],
    highlight: Option<([u8; 3], f32)>,
    dirty: PixelRect,
) -> ComposeStats {
    let (w, h) = (fb_w as usize, fb_h as usize);
    if w == 0 || h == 0 || dest.len() < w * h * 4 || src_b.len() < w * h * 4 {
        return ComposeStats::default();
    }
    let Some(dirty) = dirty.clamp(fb_w, fb_h) else {
        return ComposeStats::default();
    };
    let weight = highlight
        .map(|(_, strength)| (clamp_split(strength).clamp(0.0, 1.0) * 256.0).round() as u32)
        .unwrap_or(0);
    let accent = highlight.map(|(accent, _)| accent);
    let stride = w * 4;
    let mut differing_pixels = 0_u64;

    match mode {
        CompareMode::Split => {
            let sx = split_x(fb_w, split);
            for y in dirty.y0..dirty.y1 {
                let row = y as usize * stride;
                for x in dirty.x0..dirty.x1 {
                    let idx = row + x as usize * 4;
                    let differs = dest[idx..idx + 4] != src_b[idx..idx + 4];
                    if differs {
                        differing_pixels += 1;
                    }
                    let show_b = x >= sx;
                    if show_b {
                        dest[idx..idx + 4].copy_from_slice(&src_b[idx..idx + 4]);
                        if differs && let Some(accent) = accent {
                            blend_accent(&mut dest[idx..idx + 4], accent, weight);
                        }
                    } else if differs && let Some(accent) = accent {
                        blend_accent(&mut dest[idx..idx + 4], accent, weight);
                    }
                }
            }
        }
        CompareMode::SideBySide => {
            let panes = compare_panes(mode, fb_w, fb_h, split, gap);
            let a_rect = panes.a;
            let b_rect = panes.b;
            let a_w = a_rect.width();
            let b_w = b_rect.width();
            let highlight_active = accent.is_some();
            let dirty = expand_side_by_side_dirty(dirty, panes, highlight_active, fb_w, fb_h);
            for y in dirty.y0..dirty.y1 {
                let row = y as usize * stride;
                for x in dirty.x0..dirty.x1 {
                    let idx = row + x as usize * 4;
                    let in_a = a_w > 0 && x >= a_rect.x0 && x < a_rect.x1;
                    let in_b = b_w > 0 && x >= b_rect.x0 && x < b_rect.x1;
                    if in_a {
                        // A pixel: compare with its counterpart in pane B.
                        let local = x - a_rect.x0;
                        let mut differs = false;
                        if b_w > 0 && local < b_w {
                            let b_idx = row + (b_rect.x0 + local) as usize * 4;
                            differs = dest[idx..idx + 4] != src_b[b_idx..b_idx + 4];
                        }
                        if differs {
                            differing_pixels += 1;
                            if let Some(accent) = accent {
                                blend_accent(&mut dest[idx..idx + 4], accent, weight);
                            }
                        }
                    } else if in_b {
                        // B pixel: take B and compare with its counterpart in pane A.
                        let local = x - b_rect.x0;
                        let mut differs = false;
                        if a_w > 0 && local < a_w {
                            let a_idx = row + (a_rect.x0 + local) as usize * 4;
                            differs = dest[a_idx..a_idx + 4] != src_b[idx..idx + 4];
                        }
                        dest[idx..idx + 4].copy_from_slice(&src_b[idx..idx + 4]);
                        if differs && let Some(accent) = accent {
                            blend_accent(&mut dest[idx..idx + 4], accent, weight);
                        }
                    } else {
                        // Gap between the panes or outside them: canvas background.
                        dest[idx] = background[0];
                        dest[idx + 1] = background[1];
                        dest[idx + 2] = background[2];
                        dest[idx + 3] = 255;
                    }
                }
            }
        }
    }

    ComposeStats {
        differing_pixels,
        recomposed: Some(dirty),
    }
}

/// Bounding box of differing canvas pixels as a source-space [`Region`] is
/// reported by [`crate::compare_images_region_with_profile`] (`changed_bbox`).
/// This helper maps a source-space bbox to a display rectangle for overlays.
pub fn bbox_to_region(bbox: (u32, u32, u32, u32)) -> Option<Region> {
    let (x, y, w, h) = bbox;
    (w > 0 && h > 0).then_some(Region { x, y, w, h })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::Rotation;

    fn rect(x0: u32, y0: u32, x1: u32, y1: u32) -> PixelRect {
        PixelRect { x0, y0, x1, y1 }
    }

    fn solid_canvas(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        color
            .iter()
            .copied()
            .cycle()
            .take(w as usize * h as usize * 4)
            .collect()
    }

    #[test]
    fn split_clamps_and_zero_size_sides_are_valid() {
        assert_eq!(clamp_split(f32::NAN), SPLIT_DEFAULT);
        assert_eq!(clamp_split(-2.0), 0.0);
        assert_eq!(clamp_split(3.0), 1.0);
        assert_eq!(split_x(1000, 0.0), 0);
        assert_eq!(split_x(1000, 1.0), 1000);
        assert_eq!(split_x(1000, 0.5), 500);
        assert_eq!(split_x(0, 0.5), 0);
        // Keyboard step moves by 5 % and clamps at both ends.
        assert!((nudge_split(0.5, SPLIT_KEY_STEP) - 0.55).abs() < 1e-6);
        assert_eq!(nudge_split(1.0, SPLIT_KEY_STEP), 1.0);
        assert_eq!(nudge_split(0.0, -SPLIT_KEY_STEP), 0.0);
        assert_eq!(split_fraction_from_x(250.0, 1000.0), 0.25);
        assert_eq!(split_fraction_from_x(-50.0, 1000.0), 0.0);
        assert_eq!(split_fraction_from_x(1200.0, 1000.0), 1.0);
        assert_eq!(split_fraction_from_x(10.0, 0.0), SPLIT_DEFAULT);
    }

    #[test]
    fn panes_cover_split_and_side_by_side_layouts_including_tiny_canvases() {
        let split = compare_panes(CompareMode::Split, 800, 600, 0.5, 4);
        assert_eq!(split.a, rect(0, 0, 800, 600));
        assert_eq!(split.b, rect(0, 0, 800, 600));

        let sbs = compare_panes(CompareMode::SideBySide, 800, 600, 0.5, 4);
        assert_eq!(sbs.a, rect(0, 0, 398, 600));
        assert_eq!(sbs.b, rect(402, 0, 800, 600));
        // Odd usable width gives the extra pixel to the right pane.
        let odd = compare_panes(CompareMode::SideBySide, 801, 600, 0.5, 4);
        assert_eq!(odd.a, rect(0, 0, 398, 600));
        assert_eq!(odd.b, rect(402, 0, 801, 600));
        // Zero-width canvas and canvas narrower than the gap produce empty panes.
        let zero = compare_panes(CompareMode::SideBySide, 0, 600, 0.5, 4);
        assert!(zero.a.is_empty() && zero.b.is_empty());
        let tiny = compare_panes(CompareMode::SideBySide, 3, 10, 0.5, 4);
        assert!(tiny.a.is_empty());
        assert!(tiny.b.is_empty());
        // Split mode with zero-size sides keeps full-size panes; split_x decides.
        assert_eq!(split_x(0, 0.0), 0);
    }

    #[test]
    fn pane_viewport_synchronizes_zoom_and_rotation_and_centres_in_pane() {
        let mut canonical = Viewport::new(1000, 500);
        canonical.zoom = 2.0;
        canonical.rotation = Rotation::Cw90;
        canonical.center_x = 300.0;
        canonical.center_y = 200.0;
        let fb = (800u32, 600u32);
        let panes = compare_panes(CompareMode::SideBySide, 800, 600, 0.5, 4);

        let a = pane_viewport(&canonical, 1000, 500, fb.0, fb.1, 1.0, panes.a);
        let b = pane_viewport(&canonical, 400, 300, fb.0, fb.1, 1.0, panes.b);
        assert_eq!(a.zoom, canonical.zoom);
        assert_eq!(b.zoom, canonical.zoom);
        assert_eq!(a.rotation, canonical.rotation);
        assert_eq!(b.rotation, canonical.rotation);

        // Canonical centre lands at each pane's centre.
        let (ax, ay) = a.image_to_fb(300.0, 200.0, fb.0, fb.1, 1.0);
        assert!((ax - 199.0).abs() < 0.01, "a centre x {ax}");
        assert!((ay - 300.0).abs() < 0.01, "a centre y {ay}");
        // B's centre is clamped to its smaller image bounds, then shifted to pane B.
        // B's canonical centre (300, 200) clamps to (250, 200) on its 400x300 image
        // and that clamped point lands at pane B's centre.
        let (bx, by) = b.image_to_fb(250.0, 200.0, fb.0, fb.1, 1.0);
        assert!((bx - 601.0).abs() < 0.01, "b centre x {bx}");
        assert!((by - 300.0).abs() < 0.01, "b centre y {by}");
        // In split mode the pane is the whole framebuffer: centre stays at fb centre.
        let split_panes = compare_panes(CompareMode::Split, 800, 600, 0.5, 4);
        let s = pane_viewport(&canonical, 1000, 500, fb.0, fb.1, 1.0, split_panes.a);
        let (sx, sy) = s.image_to_fb(s.center_x, s.center_y, fb.0, fb.1, 1.0);
        assert!((sx - 400.0).abs() < 0.01 && (sy - 300.0).abs() < 0.01);
        // Same zoom and rotation across different image sizes.
        assert_eq!(s.zoom, b.zoom);
        assert_eq!(s.rotation, b.rotation);
    }

    #[test]
    fn compose_split_composites_and_handles_zero_size_sides() {
        let (w, h) = (10u32, 4u32);
        let a_color = [10, 20, 30, 255];
        let b_color = [200, 100, 50, 255];
        let mut dest = solid_canvas(w, h, a_color);
        let src_b = solid_canvas(w, h, b_color);
        let full = rect(0, 0, w, h);
        let bg = [5, 5, 6];

        // Split at 0.5: left half A, right half B, every pixel differs.
        let stats = compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::Split,
            0.5,
            0,
            bg,
            None,
            full,
        );
        assert_eq!(stats.differing_pixels, 40);
        for y in 0..h {
            for x in 0..w {
                let idx = (y as usize * w as usize + x as usize) * 4;
                let expected = if x < 5 { a_color } else { b_color };
                assert_eq!(&dest[idx..idx + 4], &expected, "({x},{y})");
            }
        }

        // Split at 0.0: zero-width A side, everything is B.
        let mut dest = solid_canvas(w, h, a_color);
        compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::Split,
            0.0,
            0,
            bg,
            None,
            full,
        );
        assert!(dest.as_chunks::<4>().0.iter().all(|px| *px == b_color));

        // Split at 1.0: zero-width B side, everything stays A.
        let mut dest = solid_canvas(w, h, a_color);
        compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::Split,
            1.0,
            0,
            bg,
            None,
            full,
        );
        assert!(dest.as_chunks::<4>().0.iter().all(|px| *px == a_color));

        // Identical images: no differing pixels and no pixel changes with highlight on.
        let mut dest = solid_canvas(w, h, a_color);
        let before = dest.clone();
        let stats = compose_in_place(
            &mut dest,
            &before,
            w,
            h,
            CompareMode::Split,
            0.5,
            0,
            bg,
            Some(([255, 0, 255], DIFF_HIGHLIGHT_STRENGTH)),
            full,
        );
        assert_eq!(stats.differing_pixels, 0);
        assert_eq!(dest, before);
    }

    #[test]
    fn compose_side_by_side_fills_gap_and_highlights_differing_pairs() {
        let (w, h) = (12u32, 3u32);
        let a_color = [10, 20, 30, 255];
        let b_color = [200, 100, 50, 255];
        let mut dest = solid_canvas(w, h, a_color);
        let src_b = solid_canvas(w, h, b_color);
        let bg = [5, 5, 6];
        let full = rect(0, 0, w, h);
        let panes = compare_panes(CompareMode::SideBySide, w, h, 0.5, 2);
        assert_eq!(panes.a, rect(0, 0, 5, 3));
        assert_eq!(panes.b, rect(7, 0, 12, 3));

        let stats = compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::SideBySide,
            0.5,
            2,
            bg,
            None,
            full,
        );
        // 5x3 A pixels + 5x3 B pixels differ pairwise; the 2x3 gap is background.
        assert_eq!(stats.differing_pixels, 15);
        for y in 0..h {
            for x in 0..w {
                let idx = (y as usize * w as usize + x as usize) * 4;
                let expected = if x < 5 {
                    a_color
                } else if x >= 7 {
                    b_color
                } else {
                    [bg[0], bg[1], bg[2], 255]
                };
                assert_eq!(&dest[idx..idx + 4], &expected, "({x},{y})");
            }
        }

        // With highlight on, both panes' differing pixels are tinted, gap untouched.
        let mut dest = solid_canvas(w, h, a_color);
        let accent = [255, 0, 255];
        compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::SideBySide,
            0.5,
            2,
            bg,
            Some((accent, DIFF_HIGHLIGHT_STRENGTH)),
            full,
        );
        let pixel = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
            let idx = (y as usize * w as usize + x as usize) * 4;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };
        let a_tinted = pixel(&dest, 0, 0);
        let b_tinted = pixel(&dest, 7, 0);
        assert_ne!(&a_tinted[..3], &a_color[..3]);
        assert_ne!(&b_tinted[..3], &b_color[..3]);
        assert_eq!(a_tinted[3], 255);
        assert_eq!(b_tinted[3], 255);
        assert_eq!(pixel(&dest, 5, 0), [bg[0], bg[1], bg[2], 255]);
        // Highlight red channel rises towards the accent; blue drops for A.
        assert!(a_tinted[0] > a_color[0] && b_tinted[0] > b_color[0]);

        // Identical panes: highlight leaves every pixel unchanged.
        let mut dest = solid_canvas(w, h, a_color);
        let mut src_b = solid_canvas(w, h, b_color);
        // Make the B canvas carry the same colours as A in both panes.
        for y in 0..h {
            for x in 0..w {
                let idx = (y as usize * w as usize + x as usize) * 4;
                src_b[idx..idx + 4].copy_from_slice(&a_color);
            }
        }
        let stats = compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::SideBySide,
            0.5,
            2,
            bg,
            Some((accent, DIFF_HIGHLIGHT_STRENGTH)),
            full,
        );
        assert_eq!(stats.differing_pixels, 0);
        for y in 0..h {
            for x in 0..w {
                let idx = (y as usize * w as usize + x as usize) * 4;
                let expected = if (5..7).contains(&x) {
                    [bg[0], bg[1], bg[2], 255]
                } else {
                    a_color
                };
                assert_eq!(&dest[idx..idx + 4], &expected, "({x},{y})");
            }
        }
    }

    #[test]
    fn compose_only_touches_the_dirty_rectangle() {
        let (w, h) = (8u32, 4u32);
        let a_color = [1, 2, 3, 255];
        let b_color = [250, 240, 230, 255];
        let mut dest = solid_canvas(w, h, a_color);
        let src_b = solid_canvas(w, h, b_color);
        let dirty = rect(4, 1, 8, 3);
        let stats = compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::Split,
            0.0,
            0,
            [5, 5, 6],
            None,
            dirty,
        );
        assert_eq!(stats.recomposed, Some(dirty));
        assert_eq!(stats.differing_pixels, 4 * 2);
        for y in 0..h {
            for x in 0..w {
                let idx = (y as usize * w as usize + x as usize) * 4;
                let inside = x >= 4 && (1..3).contains(&y);
                let expected = if inside { b_color } else { a_color };
                assert_eq!(&dest[idx..idx + 4], &expected, "({x},{y})");
            }
        }
        // Empty and out-of-bounds dirty rectangles are no-ops.
        let before = dest.clone();
        let empty = compose_in_place(
            &mut dest,
            &src_b,
            w,
            h,
            CompareMode::Split,
            0.0,
            0,
            [5, 5, 6],
            None,
            rect(8, 0, 8, 4),
        );
        assert_eq!(empty.recomposed, None);
        assert_eq!(dest, before);
        // Mismatched buffer lengths are rejected without panicking.
        let mut short = vec![0u8; 4];
        let stats = compose_in_place(
            &mut short,
            &src_b,
            w,
            h,
            CompareMode::Split,
            0.5,
            0,
            [5, 5, 6],
            None,
            rect(0, 0, w, h),
        );
        assert_eq!(stats.recomposed, None);
    }

    #[test]
    fn bbox_helper_and_config_switches() {
        assert_eq!(
            bbox_to_region((2, 3, 4, 5)),
            Some(Region {
                x: 2,
                y: 3,
                w: 4,
                h: 5
            })
        );
        assert_eq!(bbox_to_region((0, 0, 0, 5)), None);
        let mut config = CompareConfig::default();
        assert_eq!(config.mode, CompareMode::Split);
        assert_eq!(config.split, 0.5);
        assert!(!config.diff);
        assert_eq!(config.cycle_mode(), CompareMode::SideBySide);
        assert_eq!(
            CompareMode::parse("side-by-side"),
            Some(CompareMode::SideBySide)
        );
        assert_eq!(CompareMode::parse("split"), Some(CompareMode::Split));
        assert_eq!(CompareMode::parse("nope"), None);
        assert!(config.toggle_diff());
        assert_eq!(config.nudge_split(0.05), 0.55);
        assert_eq!(config.nudge_split(10.0), 1.0);
        assert_eq!(side_by_side_gap(2.0), 4);
        assert_eq!(side_by_side_gap(0.0), 2);
    }
}
