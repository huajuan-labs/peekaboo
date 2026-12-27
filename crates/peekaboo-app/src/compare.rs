//! A/B comparison state for the GUI shell (VIEW-03).
//!
//! The second image of a comparison is rendered from its own prepared tiles
//! into its own canvas-sized framebuffer, sharing the primary viewport's zoom
//! and rotation. [`peekaboo_core::compare_view::compose_in_place`] then writes
//! the visible comparison (split slider or side-by-side) into the primary
//! framebuffer, so the canvas keeps a single texture and no full source frame
//! is ever allocated.

use std::path::{Path, PathBuf};

use peekaboo_core::compare_view::{
    CompareConfig, CompareMode, compare_panes, pane_viewport, side_by_side_gap,
};
use peekaboo_core::{
    CompareResult, Framebuffer, ImageInfo, PixelRect, PreparedImage, Region, Viewport,
};

/// Accent colour blended over differing pixels when the diff highlight is on.
pub const DIFF_HIGHLIGHT_ACCENT: [u8; 3] = [255, 56, 168];

/// The second image of an A/B comparison, rendered from its own tiles.
pub struct CompareImage {
    path: PathBuf,
    info: ImageInfo,
    prepared: Option<PreparedImage>,
    framebuffer: Framebuffer,
    viewport: Viewport,
}

impl CompareImage {
    pub fn new(path: PathBuf, info: ImageInfo) -> Self {
        let viewport = Viewport::new(info.width, info.height);
        Self {
            path,
            info,
            prepared: None,
            framebuffer: Framebuffer::new(0, 0),
            viewport,
        }
    }

    /// Installs (or upgrades) the prepared tiles for this image. The framebuffer
    /// and viewport are kept so a preview → tiles upgrade does not flicker.
    pub fn install_prepared(&mut self, prepared: PreparedImage, info: ImageInfo) {
        self.info = info;
        self.prepared = Some(prepared);
        self.framebuffer.mark_all_dirty();
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn info(&self) -> &ImageInfo {
        &self.info
    }

    pub fn has_prepared(&self) -> bool {
        self.prepared.is_some()
    }

    /// Viewport used for the last render (synchronized with the primary view).
    #[cfg(test)]
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    pub fn framebuffer(&self) -> &Framebuffer {
        &self.framebuffer
    }

    pub fn mark_all_dirty(&mut self) {
        self.framebuffer.mark_all_dirty();
    }

    pub fn clear_dirty(&mut self) {
        self.framebuffer.clear_dirty();
    }

    /// Renders B into its framebuffer using a viewport synchronized with the
    /// primary view (same zoom and rotation; centre clamped to B's bounds and
    /// placed at B's pane centre). Returns the rectangle that changed.
    pub fn render(
        &mut self,
        canonical: &Viewport,
        config: &CompareConfig,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> Option<PixelRect> {
        if self.framebuffer.width() != fb_w || self.framebuffer.height() != fb_h {
            self.framebuffer.resize(fb_w, fb_h);
            self.framebuffer.mark_all_dirty();
        }
        let gap = side_by_side_gap(scale_factor);
        let panes = compare_panes(config.mode, fb_w, fb_h, config.split, gap);
        let viewport = pane_viewport(
            canonical,
            self.info.width,
            self.info.height,
            fb_w,
            fb_h,
            scale_factor,
            panes.b,
        );
        if viewport != self.viewport {
            self.viewport = viewport;
            self.framebuffer.mark_all_dirty();
        }
        let prepared = self.prepared.as_mut()?;
        let _ = prepared.render_dirty(&mut self.framebuffer, &self.viewport, scale_factor);
        self.framebuffer.take_dirty_rect()
    }
}

/// Compact result of the core comparison of the two source files, shown in the
/// compare badge and available as JSON through `peekaboo compare` (VIEW-03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareSummary {
    pub identical: bool,
    pub same_dimensions: bool,
    pub changed_pixels: Option<u64>,
    pub changed_bbox: Option<Region>,
}

impl CompareSummary {
    pub fn from_result(result: &CompareResult) -> Self {
        let (changed_pixels, changed_bbox) = match &result.pixels {
            Some(pixels) => (Some(pixels.changed_pixels), pixels.changed_bbox),
            None => (None, None),
        };
        Self {
            identical: result.identical,
            same_dimensions: result.same_dimensions,
            changed_pixels,
            changed_bbox,
        }
    }

    /// Badge text for the compare overlay (Chinese UI).
    pub fn label(&self) -> String {
        if !self.same_dimensions {
            return "尺寸不同 · 无像素差异统计".to_string();
        }
        match (self.changed_pixels, self.changed_bbox) {
            (Some(0), _) => "两图一致".to_string(),
            (Some(count), Some(bbox)) => format!(
                "差异 {count} 像素 · 边界框 ({}, {}, {}, {})",
                bbox.x, bbox.y, bbox.w, bbox.h
            ),
            (Some(count), None) => format!("差异 {count} 像素"),
            (None, _) => "无像素差异统计".to_string(),
        }
    }
}

/// Parsed `--compare` launch options for the GUI.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareLaunch {
    pub path: Option<PathBuf>,
    pub mode: CompareMode,
    pub split: f32,
    pub diff: bool,
}

impl Default for CompareLaunch {
    fn default() -> Self {
        Self {
            path: None,
            mode: CompareMode::Split,
            split: peekaboo_core::compare_view::SPLIT_DEFAULT,
            diff: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peekaboo_core::compare_view::CompareMode as Mode;

    #[test]
    fn summary_labels_cover_identical_different_sizes_and_bbox() {
        let result = |identical, same_dimensions, pixels| CompareResult {
            a: ImageInfo {
                path: "a.png".into(),
                format: "PNG".into(),
                width: 10,
                height: 10,
                color_type: "RGBA8".into(),
                bytes: 1,
            },
            b: ImageInfo {
                path: "b.png".into(),
                format: "PNG".into(),
                width: 10,
                height: 10,
                color_type: "RGBA8".into(),
                bytes: 1,
            },
            region: Some(Region {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
            }),
            same_format: true,
            same_dimensions,
            same_color_type: true,
            same_bytes: true,
            metadata_equal: same_dimensions,
            pixels,
            identical,
        };
        let identical = CompareSummary::from_result(&result(
            true,
            true,
            Some(peekaboo_core::PixelDiff {
                total_pixels: 100,
                changed_pixels: 0,
                changed_ratio: 0.0,
                max_channel_delta: 0,
                mean_abs_delta: 0.0,
                changed_bbox: None,
            }),
        ));
        assert_eq!(identical.label(), "两图一致");

        let different = CompareSummary::from_result(&result(
            false,
            true,
            Some(peekaboo_core::PixelDiff {
                total_pixels: 100,
                changed_pixels: 7,
                changed_ratio: 0.07,
                max_channel_delta: 90,
                mean_abs_delta: 1.0,
                changed_bbox: Some(Region {
                    x: 2,
                    y: 3,
                    w: 4,
                    h: 5,
                }),
            }),
        ));
        assert_eq!(different.label(), "差异 7 像素 · 边界框 (2, 3, 4, 5)");

        let sizes = CompareSummary::from_result(&result(false, false, None));
        assert_eq!(sizes.label(), "尺寸不同 · 无像素差异统计");
        assert_eq!(sizes.changed_pixels, None);
    }

    #[test]
    fn launch_defaults_are_split_and_half() {
        let launch = CompareLaunch::default();
        assert_eq!(launch.mode, Mode::Split);
        assert_eq!(launch.split, 0.5);
        assert!(!launch.diff);
        assert!(launch.path.is_none());
    }
}
