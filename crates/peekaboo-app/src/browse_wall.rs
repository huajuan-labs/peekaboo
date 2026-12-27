//! 2D virtualised thumbnail wall state (BRW-01).
//!
//! The wall never holds decoded pixels or GPU textures: it owns the L0/L1 item set,
//! the current view/filter/sort, a 2D scroll offset, and a small press/hold state
//! machine. The shell decodes only the indices returned by [`BrowseWall::visible_range`]
//! plus overscan, so a 100k-image library costs a bounded number of thumbnails.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use peekaboo_core::{
    BrowseContext, BrowseFilter, BrowseItem, BrowseModel, BrowseView, DEFAULT_CELL_H,
    DEFAULT_CELL_W, DEFAULT_OVERSCAN_ROWS, Index, SortMode,
};

/// Cell pitch in logical pixels (thumbnail + label + gap).
pub const WALL_CELL_W: f32 = DEFAULT_CELL_W;
pub const WALL_CELL_H: f32 = DEFAULT_CELL_H;
/// Rows decoded outside the visible window on both sides.
pub const WALL_OVERSCAN_ROWS: usize = DEFAULT_OVERSCAN_ROWS;
/// Pixel size of a wall cell thumbnail.
pub const WALL_THUMB_PX: u32 = 160;
/// Pixel size of a hold-to-preview enlarged thumbnail.
pub const WALL_PREVIEW_PX: u32 = 480;
/// Hold longer than this to show the enlarged preview instead of opening on release.
pub const HOLD_PREVIEW_DELAY: Duration = Duration::from_millis(320);
/// Release after this duration opens the full-size image.
pub const HOLD_OPEN_MAX: Duration = Duration::from_millis(280);
/// Maximum bytes of decoded wall thumbnails resident in GPU memory.
pub const WALL_THUMB_BUDGET: usize = 12 * 1024 * 1024;

/// Outcome of releasing a pressed wall cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WallRelease {
    /// Short click: open the full-size image.
    Open(PathBuf),
    /// Long hold: preview was already shown, release dismisses it.
    DismissPreview,
    /// Press was cancelled or no cell was pressed.
    None,
}

/// What happens when the user presses a cell.
#[derive(Debug, Clone)]
struct PressedCell {
    path: PathBuf,
    at: Instant,
    preview_shown: bool,
}

/// Pure, headless state of the browsing wall.
#[derive(Debug, Clone)]
pub struct BrowseWall {
    /// Unfiltered, sorted source items (L0/L1 metadata attached before any decode).
    source: Vec<BrowseItem>,
    pub model: BrowseModel,
    pub columns: usize,
    pub scroll_px: f32,
    pub view: BrowseView,
    pub sort: SortMode,
    pub query: String,
    /// Additional structured filters combined with `query`.
    pub base_filter: BrowseFilter,
    pressed: Option<PressedCell>,
    /// Whether an enlarged hold-to-preview is currently showing.
    pub preview_path: Option<PathBuf>,
    /// True while the persistent index has been merged into `source`.
    pub index_enriched: bool,
}

impl BrowseWall {
    /// Creates a wall from pre-built items (L0/L1 metadata already attached).
    pub fn from_items(
        source: Vec<BrowseItem>,
        view: BrowseView,
        sort: SortMode,
        base_filter: BrowseFilter,
        query: String,
        anchor: Option<PathBuf>,
    ) -> Self {
        let filter = filter_with_query(&base_filter, &query);
        let model = BrowseModel::from_items(source.clone(), view, sort, filter, anchor);
        Self {
            source,
            model,
            columns: 1,
            scroll_px: 0.0,
            view,
            sort,
            query,
            base_filter,
            pressed: None,
            preview_path: None,
            index_enriched: false,
        }
    }

    pub fn set_columns(&mut self, columns: usize) {
        self.columns = columns.max(1);
        self.clamp_scroll(0.0);
    }

    /// Switches the 6-way grouping in O(n) without re-sorting or re-filtering.
    pub fn set_view(&mut self, view: BrowseView, viewport_h: f32) {
        self.view = view;
        self.model.set_view_only(view);
        self.scroll_px = self.model.scroll_for_index(
            self.model.selected.unwrap_or(0),
            self.columns,
            WALL_CELL_H,
            viewport_h,
        );
    }

    /// Applies an incremental search query against the index metadata.
    /// Empty query restores the full source set immediately.
    pub fn set_query(&mut self, query: String, viewport_h: f32) {
        if self.query == query {
            return;
        }
        self.query = query;
        let filter = filter_with_query(&self.base_filter, &self.query);
        let from = self.source.clone();
        let anchor = self
            .model
            .anchor
            .clone()
            .or_else(|| self.model.selected_item().map(|item| item.path.clone()));
        self.model = BrowseModel::from_items(from, self.view, self.sort, filter, anchor);
        self.scroll_px = self.model.scroll_for_index(
            self.model.selected.unwrap_or(0),
            self.columns,
            WALL_CELL_H,
            viewport_h,
        );
        self.pressed = None;
        self.preview_path = None;
    }

    fn clamp_scroll(&mut self, viewport_h: f32) {
        let max_scroll = (self
            .model
            .content_height(self.columns, WALL_CELL_H, viewport_h)
            - viewport_h)
            .max(0.0);
        self.scroll_px = self.scroll_px.clamp(0.0, max_scroll);
    }

    /// Navigation step in the flat sorted order, crossing every folder/group boundary.
    /// Returns the newly selected path and the scroll offset that reveals it.
    pub fn step(&mut self, delta: isize, viewport_h: f32) -> Option<PathBuf> {
        let item = self.model.step(delta)?;
        let path = item.path.clone();
        self.scroll_px = self.model.scroll_for_index(
            self.model.selected.unwrap_or(0),
            self.columns,
            WALL_CELL_H,
            viewport_h,
        );
        Some(path)
    }

    /// Indices whose cells overlap the visible viewport plus overscan.
    /// This is the only set of thumbnails the shell may decode.
    pub fn visible_range(&self, viewport_h: f32) -> Range<usize> {
        self.model.visible_range(
            self.scroll_px,
            viewport_h,
            WALL_CELL_H,
            self.columns,
            WALL_OVERSCAN_ROWS,
        )
    }

    /// Cell top-left position in wall content coordinates.
    pub fn cell_position(&self, index: usize) -> (f32, f32) {
        self.model
            .cell_position(index, self.columns, WALL_CELL_W, WALL_CELL_H)
    }

    /// Total scrollable height of the virtualised grid.
    pub fn content_height(&self, viewport_h: f32) -> f32 {
        self.model
            .content_height(self.columns, WALL_CELL_H, viewport_h)
    }

    /// Saves the browsing context before entering a full-size view.
    pub fn context(&self) -> BrowseContext {
        let mut ctx = self.model.context();
        ctx.scroll_px = self.scroll_px;
        ctx
    }

    /// Restores view, filter, anchor and scroll position when returning from full-size.
    pub fn restore(&mut self, ctx: &BrowseContext, viewport_h: f32) {
        let from = std::mem::take(&mut self.model.items);
        self.model = BrowseModel::from_items(
            from,
            ctx.view,
            self.sort,
            ctx.filter.clone(),
            ctx.anchor.clone(),
        );
        self.view = ctx.view;
        self.query = ctx.filter.query.clone();
        self.base_filter = BrowseFilter {
            query: String::new(),
            ..ctx.filter.clone()
        };
        self.scroll_px = ctx.scroll_px;
        self.clamp_scroll(viewport_h);
    }

    /// Arms a press on a cell. Returns `true` when a new press started.
    pub fn press(&mut self, index: usize, now: Instant) -> bool {
        let Some(item) = self.model.items.get(index) else {
            return false;
        };
        self.pressed = Some(PressedCell {
            path: item.path.clone(),
            at: now,
            preview_shown: false,
        });
        self.preview_path = None;
        true
    }

    /// Promotes a long press to the enlarged preview state.
    /// Returns the path to decode for preview, once.
    pub fn tick(&mut self, now: Instant) -> Option<PathBuf> {
        let pressed = self.pressed.as_mut()?;
        if pressed.preview_shown || now.duration_since(pressed.at) < HOLD_PREVIEW_DELAY {
            return None;
        }
        pressed.preview_shown = true;
        self.preview_path = Some(pressed.path.clone());
        Some(pressed.path.clone())
    }

    /// Ends a press. Short presses open the image; long presses dismiss the preview.
    pub fn release(&mut self, now: Instant) -> WallRelease {
        let Some(pressed) = self.pressed.take() else {
            return WallRelease::None;
        };
        let held = now.duration_since(pressed.at);
        self.preview_path = None;
        if pressed.preview_shown || held >= HOLD_PREVIEW_DELAY {
            WallRelease::DismissPreview
        } else if held <= HOLD_OPEN_MAX {
            WallRelease::Open(pressed.path)
        } else {
            WallRelease::None
        }
    }

    pub fn cancel_press(&mut self) {
        self.pressed = None;
        self.preview_path = None;
    }

    /// Returns the currently selected path, if any.
    pub fn selected_path(&self) -> Option<&Path> {
        self.model.selected_item().map(|item| item.path.as_path())
    }
}

/// Enriches a list of paths with L0/L1 metadata from the persistent index.
/// Runs on a background thread; performs no image decode.
pub fn enrich_paths(paths: &[PathBuf], index: Option<&Index>) -> (Vec<BrowseItem>, bool) {
    let indexed: HashMap<PathBuf, BrowseItem> = index
        .map(|idx| {
            idx.live()
                .map(|record| (record.path.clone(), BrowseItem::from_index_record(record)))
                .collect()
        })
        .unwrap_or_default();
    let enriched = !indexed.is_empty();
    let items = paths
        .iter()
        .map(|path| {
            indexed
                .get(path)
                .cloned()
                .unwrap_or_else(|| BrowseItem::from_path(path.clone()))
        })
        .collect();
    (items, enriched)
}

fn filter_with_query(base: &BrowseFilter, query: &str) -> BrowseFilter {
    let mut filter = base.clone();
    filter.query = query.trim().to_string();
    filter
}

#[cfg(test)]
mod tests {
    use super::*;
    use peekaboo_core::BrowseGroup;

    fn sample() -> Vec<BrowseItem> {
        vec![
            BrowseItem::from_path(PathBuf::from("/lib/A/IMG_1.jpg")),
            BrowseItem::from_path(PathBuf::from("/lib/A/IMG_2.jpg")),
            BrowseItem::from_path(PathBuf::from("/lib/B/IMG_3.jpg")),
            BrowseItem::from_path(PathBuf::from("/lib/B/IMG_4.jpg")),
            BrowseItem::from_path(PathBuf::from("/lib/B/photo.png")),
        ]
    }

    fn wall() -> BrowseWall {
        let mut w = BrowseWall::from_items(
            sample(),
            BrowseView::Folder,
            SortMode::Natural,
            BrowseFilter::default(),
            String::new(),
            None,
        );
        w.set_columns(2);
        w
    }

    #[test]
    fn visible_range_is_bounded_by_rows_plus_overscan() {
        let w = wall();
        let range = w.visible_range(400.0);
        assert_eq!(range.start, 0);
        assert_eq!(range.end, 5);
        assert_eq!(w.cell_position(3), (WALL_CELL_W, WALL_CELL_H));
        assert!(w.content_height(400.0) >= 400.0);

        let many: Vec<BrowseItem> = (0..1000)
            .map(|i| BrowseItem::from_path(PathBuf::from(format!("/lib/img_{i:04}.jpg"))))
            .collect();
        let mut big = BrowseWall::from_items(
            many,
            BrowseView::Folder,
            SortMode::Natural,
            BrowseFilter::default(),
            String::new(),
            None,
        );
        big.set_columns(8);
        big.scroll_px = 11.0 * WALL_CELL_H;
        let range = big.visible_range(600.0);
        assert!(range.end - range.start <= (4 + 2 * WALL_OVERSCAN_ROWS) * 8);
        assert_eq!(range.start, (11 - WALL_OVERSCAN_ROWS) * 8);
    }

    #[test]
    fn navigation_crosses_folder_boundaries() {
        let mut w = wall();
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(w.step(1, 600.0).unwrap());
        }
        assert_eq!(seen.len(), 4);
        assert!(seen.iter().any(|p| p.to_string_lossy().contains("/lib/B/")));
        assert_eq!(w.step(1, 600.0), Some(PathBuf::from("/lib/B/photo.png")));
        // Step back crosses the same boundary in reverse.
        assert_eq!(w.step(-1, 600.0), Some(PathBuf::from("/lib/B/IMG_4.jpg")));
    }

    #[test]
    fn view_switch_and_search_keep_anchor_and_restore_context() {
        let mut w = wall();
        w.step(3, 600.0);
        let before = w.context();
        w.set_view(BrowseView::Format, 600.0);
        assert_eq!(w.view, BrowseView::Format);
        assert_eq!(w.model.groups.len(), 2);
        assert!(
            w.model
                .groups
                .iter()
                .any(|g: &BrowseGroup| g.label == "PNG")
        );
        w.restore(&before, 600.0);
        assert_eq!(w.view, BrowseView::Folder);
        assert_eq!(w.scroll_px, before.scroll_px);
        assert_eq!(w.selected_path(), before.anchor.as_deref());

        w.set_query("PNG".into(), 600.0);
        assert_eq!(w.model.items.len(), 1);
        assert_eq!(w.model.items[0].name(), "photo.png");
        w.set_query(String::new(), 600.0);
        assert_eq!(w.model.items.len(), 5);
    }

    #[test]
    fn hold_to_preview_distinguishes_click_from_hold() {
        let mut w = wall();
        let t0 = Instant::now();
        assert!(w.press(0, t0));
        assert_eq!(w.tick(t0 + Duration::from_millis(100)), None);
        assert_eq!(
            w.release(t0 + Duration::from_millis(120)),
            WallRelease::Open(PathBuf::from("/lib/A/IMG_1.jpg"))
        );

        assert!(w.press(1, t0));
        assert_eq!(
            w.tick(t0 + HOLD_PREVIEW_DELAY),
            Some(PathBuf::from("/lib/A/IMG_2.jpg"))
        );
        assert_eq!(
            w.preview_path.as_deref(),
            Some(Path::new("/lib/A/IMG_2.jpg"))
        );
        assert_eq!(
            w.release(t0 + HOLD_PREVIEW_DELAY + Duration::from_millis(50)),
            WallRelease::DismissPreview
        );
        assert_eq!(w.preview_path, None);
    }
}
