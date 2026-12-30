//! Print preview state machine (PRINT-03).
//!
//! Holds the image list, layout settings and computed pages for the preview
//! overlay. Pure state: no GPUI, no I/O, so page navigation, layout changes
//! and the image cap are unit tested without a window.

use std::path::PathBuf;

use crate::print_layout::{self, LayoutSettings, PageLayout};
use crate::print_pdf::Paper;

/// Preview state for the multi-image print layout overlay.
#[derive(Debug, Clone)]
pub struct PrintPreview {
    paths: Vec<PathBuf>,
    settings: LayoutSettings,
    paper: Paper,
    pages: Vec<PageLayout>,
    page: usize,
    total_images: usize,
}

impl PrintPreview {
    /// Build a preview over `paths` (capped at [`print_layout::MAX_LAYOUT_IMAGES`]).
    /// Returns `None` when there is nothing to lay out.
    pub fn new(paths: Vec<PathBuf>, settings: LayoutSettings, paper: Paper) -> Option<Self> {
        if paths.is_empty() {
            return None;
        }
        let total_images = paths.len();
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .take(print_layout::MAX_LAYOUT_IMAGES)
            .collect();
        let pages = print_layout::layout_pages(paths.len(), &settings, paper);
        if pages.is_empty() {
            return None;
        }
        Some(Self {
            paths,
            settings,
            paper,
            pages,
            page: 0,
            total_images,
        })
    }

    pub fn settings(&self) -> LayoutSettings {
        self.settings
    }

    pub fn paper(&self) -> Paper {
        self.paper
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Images included in the layout.
    pub fn included_images(&self) -> usize {
        self.paths.len()
    }

    /// Images left out because the list exceeded [`print_layout::MAX_LAYOUT_IMAGES`].
    pub fn skipped_images(&self) -> usize {
        self.total_images.saturating_sub(self.paths.len())
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Zero-based index of the visible page.
    pub fn page_index(&self) -> usize {
        self.page
    }

    /// Page currently shown in the preview.
    pub fn current_page(&self) -> &PageLayout {
        &self.pages[self.page.min(self.pages.len().saturating_sub(1))]
    }

    /// Replace the layout settings, recompute pages and clamp the page index.
    pub fn set_settings(&mut self, settings: LayoutSettings) {
        self.settings = settings;
        self.pages = print_layout::layout_pages(self.paths.len(), &settings, self.paper);
        if self.pages.is_empty() {
            self.page = 0;
        } else {
            self.page = self.page.min(self.pages.len() - 1);
        }
    }

    /// Advance one page; returns `false` on the last page.
    pub fn next_page(&mut self) -> bool {
        if self.page + 1 < self.pages.len() {
            self.page += 1;
            true
        } else {
            false
        }
    }

    /// Go back one page; returns `false` on the first page.
    pub fn prev_page(&mut self) -> bool {
        if self.page > 0 {
            self.page -= 1;
            true
        } else {
            false
        }
    }

    /// Caption shown under a slot when captions are enabled.
    pub fn caption(&self, image_index: usize) -> Option<String> {
        if !self.settings.captions {
            return None;
        }
        self.paths
            .get(image_index)
            .map(|path| print_layout::caption_for_path(path))
    }

    /// Source path of an included image.
    pub fn path(&self, image_index: usize) -> Option<&PathBuf> {
        self.paths.get(image_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print_layout::{LayoutPreset, MAX_LAYOUT_IMAGES};

    fn visible(preview: &PrintPreview) -> Vec<usize> {
        preview
            .current_page()
            .slots
            .iter()
            .map(|slot| slot.image_index)
            .collect()
    }

    fn paths(count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|i| PathBuf::from(format!("/photos/img{i}.jpg")))
            .collect()
    }

    #[test]
    fn empty_list_has_no_preview_and_default_layout_paginates() {
        assert!(PrintPreview::new(Vec::new(), LayoutSettings::default(), Paper::A4).is_none());
        let preview = PrintPreview::new(paths(10), LayoutSettings::default(), Paper::A4).unwrap();
        assert_eq!(preview.included_images(), 10);
        assert_eq!(preview.skipped_images(), 0);
        assert_eq!(preview.page_count(), 3);
        assert_eq!(preview.page_index(), 0);
        assert_eq!(visible(&preview), vec![0, 1, 2, 3]);
        assert_eq!(preview.current_page().slots.len(), 4);
        assert_eq!(preview.settings().preset, LayoutPreset::FourUp);
    }

    #[test]
    fn page_navigation_stays_in_range_and_visible_indices_follow_page() {
        let mut preview =
            PrintPreview::new(paths(10), LayoutSettings::default(), Paper::A4).unwrap();
        assert!(!preview.prev_page());
        assert_eq!(preview.page_index(), 0);
        assert!(preview.next_page());
        assert_eq!(preview.page_index(), 1);
        assert_eq!(visible(&preview), vec![4, 5, 6, 7]);
        assert!(preview.next_page());
        assert_eq!(visible(&preview), vec![8, 9]);
        assert!(!preview.next_page());
        assert_eq!(preview.page_index(), 2);
        assert!(preview.prev_page());
        assert_eq!(preview.page_index(), 1);
    }

    #[test]
    fn changing_layout_recomputes_pages_and_clamps_current_page() {
        let mut preview =
            PrintPreview::new(paths(10), LayoutSettings::default(), Paper::A4).unwrap();
        preview.next_page();
        preview.next_page();
        assert_eq!(preview.page_index(), 2);

        // Contact sheet fits all 10 images on two pages; page 2 clamps to page 1.
        preview.set_settings(LayoutSettings {
            preset: LayoutPreset::ContactSheet,
            ..preview.settings()
        });
        assert_eq!(preview.page_count(), 2);
        assert_eq!(preview.page_index(), 1);
        assert_eq!(visible(&preview), vec![9]);

        // One-up gives one page per image and keeps the clamped page index.
        preview.set_settings(LayoutSettings {
            preset: LayoutPreset::OneUp,
            ..preview.settings()
        });
        assert_eq!(preview.page_count(), 10);
        assert_eq!(preview.page_index(), 1);
        assert_eq!(visible(&preview), vec![1]);

        // Two-up on landscape A4 is 5 pages for 10 images.
        preview.set_settings(LayoutSettings {
            preset: LayoutPreset::TwoUp,
            ..preview.settings()
        });
        assert_eq!(preview.page_count(), 5);
        assert_eq!(preview.settings().preset, LayoutPreset::TwoUp);
    }

    #[test]
    fn margins_and_captions_are_reflected_in_page_geometry() {
        let mut preview =
            PrintPreview::new(paths(4), LayoutSettings::default(), Paper::A4).unwrap();
        assert!(preview.current_page().slots[0].caption.is_none());
        assert!(preview.caption(0).is_none());
        preview.set_settings(LayoutSettings {
            captions: true,
            ..preview.settings()
        });
        assert!(preview.current_page().slots[0].caption.is_some());
        assert_eq!(preview.caption(0).as_deref(), Some("img0.jpg"));
        assert_eq!(preview.caption(99), None);
        preview.set_settings(LayoutSettings {
            margins: false,
            ..preview.settings()
        });
        assert_eq!(preview.current_page().slots[0].image.x, 0.0);
        assert!(!preview.settings().margins);
    }

    #[test]
    fn images_beyond_the_cap_are_skipped_and_reported() {
        let preview = PrintPreview::new(
            paths(MAX_LAYOUT_IMAGES + 21),
            LayoutSettings::default(),
            Paper::A4,
        )
        .unwrap();
        assert_eq!(preview.included_images(), MAX_LAYOUT_IMAGES);
        assert_eq!(preview.skipped_images(), 21);
        assert_eq!(preview.page_count(), MAX_LAYOUT_IMAGES.div_ceil(4));
        assert_eq!(
            preview.path(0).map(|p| p.to_string_lossy().into_owned()),
            Some("/photos/img0.jpg".to_string())
        );
        assert!(preview.path(MAX_LAYOUT_IMAGES).is_none());
    }
}
