//! Global browsing model (BRW-01): index-backed filtering, view grouping and
//! two-dimensional virtualised wall geometry.
//!
//! Everything here is pure data and deterministic logic: no UI, no decode and no
//! filesystem walk beyond the explicit [`crate::Index`] passed in. L0/L1 metadata
//! from the index is enough to render labels, groups and search results before any
//! thumbnail is decoded; the wall asks only for the cell window plus overscan.

use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::index::{Index, IndexRecord};
use crate::sort::{self, SortEntry, SortMode, SortOutcome};

/// Default cell width in logical pixels for the virtualised thumbnail wall.
pub const DEFAULT_CELL_W: f32 = 152.0;
/// Default cell height in logical pixels (thumbnail + caption).
pub const DEFAULT_CELL_H: f32 = 182.0;
/// Rows decoded outside the visible window on both sides.
pub const DEFAULT_OVERSCAN_ROWS: usize = 2;

/// Ways of slicing the same flat, sorted set of images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrowseView {
    #[default]
    Folder,
    Timeline,
    Format,
    Resolution,
    Camera,
    Tags,
}

impl BrowseView {
    pub const ALL: [Self; 6] = [
        Self::Folder,
        Self::Timeline,
        Self::Format,
        Self::Resolution,
        Self::Camera,
        Self::Tags,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "folder" => Some(Self::Folder),
            "timeline" => Some(Self::Timeline),
            "format" => Some(Self::Format),
            "resolution" => Some(Self::Resolution),
            "camera" => Some(Self::Camera),
            "tags" => Some(Self::Tags),
            _ => None,
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::Timeline => "timeline",
            Self::Format => "format",
            Self::Resolution => "resolution",
            Self::Camera => "camera",
            Self::Tags => "tags",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "目录",
            Self::Timeline => "时间",
            Self::Format => "格式",
            Self::Resolution => "分辨率",
            Self::Camera => "相机",
            Self::Tags => "标签",
        }
    }
}

/// Index-backed filter applied before sorting and grouping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowseFilter {
    /// Case-insensitive substring match over filename, folder, format, camera and tags.
    pub query: String,
    /// Restrict to paths under this directory.
    pub folder: Option<PathBuf>,
    /// Uppercase format token, e.g. `JPEG` or `PNG`.
    pub format: Option<String>,
    /// Camera make/model substring (case-insensitive).
    pub camera: Option<String>,
    /// Tag substring (case-insensitive).
    pub tag: Option<String>,
    /// Inclusive minimum pixel count.
    pub min_pixels: Option<u64>,
    /// Inclusive maximum pixel count.
    pub max_pixels: Option<u64>,
    /// Inclusive lower bound in Unix nanoseconds (captured time, falling back to mtime).
    pub date_from: Option<u64>,
    /// Inclusive upper bound in Unix nanoseconds.
    pub date_to: Option<u64>,
}

impl BrowseFilter {
    pub fn is_empty(&self) -> bool {
        self.query.is_empty()
            && self.folder.is_none()
            && self.format.is_none()
            && self.camera.is_none()
            && self.tag.is_none()
            && self.min_pixels.is_none()
            && self.max_pixels.is_none()
            && self.date_from.is_none()
            && self.date_to.is_none()
    }

    pub fn matches(&self, item: &BrowseItem) -> bool {
        if let Some(folder) = &self.folder
            && !item.path.starts_with(folder)
        {
            return false;
        }
        if let Some(format) = &self.format
            && !item.format.eq_ignore_ascii_case(format)
        {
            return false;
        }
        if let Some(camera) = &self.camera
            && !item
                .camera
                .as_deref()
                .is_some_and(|value| contains_fold(value, camera))
        {
            return false;
        }
        if let Some(tag) = &self.tag
            && !item
                .tags
                .iter()
                .any(|value| value.eq_ignore_ascii_case(tag))
        {
            return false;
        }
        if let Some(min) = self.min_pixels
            && item.pixels() < min
        {
            return false;
        }
        if let Some(max) = self.max_pixels
            && item.pixels() > max
        {
            return false;
        }
        let date = item.date_ns();
        if let Some(from) = self.date_from
            && date < from
        {
            return false;
        }
        if let Some(to) = self.date_to
            && date > to
        {
            return false;
        }
        if !self.query.is_empty() {
            let hay = [
                item.name(),
                &item.folder.to_string_lossy(),
                item.format.as_str(),
                item.camera.as_deref().unwrap_or(""),
            ];
            let in_fields = hay.iter().any(|value| contains_fold(value, &self.query));
            if !in_fields && !item.tags.iter().any(|tag| contains_fold(tag, &self.query)) {
                return false;
            }
        }
        true
    }
}

/// Zero-allocation case-insensitive substring for ASCII needles (the common case);
/// falls back to Unicode lowercasing for non-ASCII queries.
fn contains_fold(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let n = needle.as_bytes();
    if needle.is_ascii() {
        return hay
            .as_bytes()
            .windows(n.len())
            .any(|window| window.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(&needle.to_lowercase())
}

/// One image in the browsing wall. Built from L0/L1 index metadata: no pixels decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseItem {
    pub path: PathBuf,
    /// Parent directory (used for folder grouping and folder tags).
    pub folder: PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
    /// EXIF capture time in Unix nanoseconds when L1 provided it.
    pub captured_ns: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Uppercase format token (`JPEG`, `PNG`, `HEIC`, ...), from L1 when present.
    pub format: String,
    /// `make model` from EXIF L1, when present.
    pub camera: Option<String>,
    /// Folder-derived tags (relative directory components) plus format/camera hints.
    pub tags: Vec<String>,
}

impl BrowseItem {
    /// Builds an item from a persistent index record (L0 fingerprint + optional L1 header).
    pub fn from_index_record(record: &IndexRecord) -> Self {
        let folder = record
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let mut tags = folder_tags(&folder);
        let (format, width, height, camera, captured_ns) = match &record.l1 {
            Some(l1) => {
                let format = if l1.format.is_empty() {
                    extension_format(&record.path)
                } else {
                    l1.format.to_ascii_uppercase()
                };
                let camera = l1.exif.as_ref().and_then(|exif| {
                    match (exif.make.as_deref(), exif.model.as_deref()) {
                        (Some(make), Some(model)) if !model.is_empty() => {
                            if make.is_empty() || model.starts_with(make) {
                                Some(model.to_string())
                            } else {
                                Some(format!("{make} {model}"))
                            }
                        }
                        (Some(make), None) if !make.is_empty() => Some(make.to_string()),
                        (_, Some(model)) if !model.is_empty() => Some(model.to_string()),
                        _ => None,
                    }
                });
                let captured_ns = l1
                    .exif
                    .as_ref()
                    .and_then(|exif| exif.capture_time.as_deref())
                    .and_then(crate::exif::parse_exif_datetime);
                if let Some(camera) = &camera {
                    tags.push(camera.clone());
                }
                tags.push(format.clone());
                (format, l1.width, l1.height, camera, captured_ns)
            }
            None => {
                let format = extension_format(&record.path);
                tags.push(format.clone());
                (format, None, None, None, None)
            }
        };
        tags.sort();
        tags.dedup();
        Self {
            path: record.path.clone(),
            folder,
            size: record.size,
            mtime_ns: record.mtime_ns,
            captured_ns,
            width,
            height,
            format,
            camera,
            tags,
        }
    }

    /// Builds an L0-only item from a path (no header read, no decode).
    pub fn from_path(path: PathBuf) -> Self {
        let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let format = extension_format(&path);
        let mut tags = folder_tags(&folder);
        tags.push(format.clone());
        tags.sort();
        tags.dedup();
        Self {
            path,
            folder,
            size: 0,
            mtime_ns: 0,
            captured_ns: None,
            width: None,
            height: None,
            format,
            camera: None,
            tags,
        }
    }

    pub fn name(&self) -> &str {
        self.path
            .file_name()
            .map(|name| name.to_str().unwrap_or(""))
            .unwrap_or("")
    }

    pub fn pixels(&self) -> u64 {
        match (self.width, self.height) {
            (Some(w), Some(h)) => u64::from(w).saturating_mul(u64::from(h)),
            _ => 0,
        }
    }

    /// Sortable caption: filename, size/resolution or format.
    pub fn caption(&self) -> String {
        match (self.width, self.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => self.format.clone(),
        }
    }

    /// Effective date for timeline grouping and date-range filters.
    pub fn date_ns(&self) -> u64 {
        self.captured_ns.unwrap_or(self.mtime_ns)
    }

    /// Human-readable resolution bucket.
    pub fn resolution_bucket(&self) -> &'static str {
        match self.pixels() {
            0 => "未知分辨率",
            1..=2_000_000 => "≤ 2 MP",
            2_000_001..=8_000_000 => "2–8 MP",
            8_000_001..=20_000_000 => "8–20 MP",
            20_000_001..=50_000_000 => "20–50 MP",
            _ => "> 50 MP",
        }
    }

    /// Group key for `view`, used for stable group ordering.
    pub fn group_key(&self, view: BrowseView) -> String {
        match view {
            BrowseView::Folder => self.folder.to_string_lossy().into_owned(),
            BrowseView::Timeline => year_month_from_ns(self.date_ns()),
            BrowseView::Format => self.format.clone(),
            BrowseView::Resolution => self.resolution_bucket().to_string(),
            BrowseView::Camera => self
                .camera
                .clone()
                .unwrap_or_else(|| "未知相机".to_string()),
            BrowseView::Tags => self
                .tags
                .first()
                .cloned()
                .unwrap_or_else(|| "未标记".to_string()),
        }
    }

    /// Group header text shown above the first item of a group.
    pub fn group_label(&self, view: BrowseView) -> String {
        self.group_key(view)
    }
}

fn extension_format(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => "JPEG".to_string(),
            "tif" | "tiff" => "TIFF".to_string(),
            other => other.to_ascii_uppercase(),
        })
        .unwrap_or_else(|| "未知".to_string())
}

/// Folder names are the lightest honest tag source before EXIF keywords / virtual
/// collections (IDX-04) exist: no extra database, no writes to user files.
fn folder_tags(folder: &Path) -> Vec<String> {
    folder
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => {
                let value = name.to_string_lossy().into_owned();
                (!value.starts_with('.')).then_some(value)
            }
            _ => None,
        })
        .collect()
}

/// Howard Hinnant's civil-from-days algorithm (proleptic Gregorian), matching `exif.rs`.
fn year_month_from_ns(ns: u64) -> String {
    const SECS_PER_DAY: u64 = 86_400;
    let days = (ns / 1_000_000_000 / SECS_PER_DAY) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{:02}", m)
}

/// Contiguous run of items sharing one group key, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseGroup {
    pub key: String,
    pub label: String,
    pub range: Range<usize>,
}

/// Browsing context preserved when leaving a full-size view and returning.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowseContext {
    pub view: BrowseView,
    pub filter: BrowseFilter,
    pub anchor: Option<PathBuf>,
    pub scroll_px: f32,
}

/// Filtered, sorted, grouped flat list backing the 2D virtualised wall.
#[derive(Debug, Clone)]
pub struct BrowseModel {
    pub items: Vec<BrowseItem>,
    pub groups: Vec<BrowseGroup>,
    pub view: BrowseView,
    pub filter: BrowseFilter,
    pub sort: SortMode,
    pub sort_outcome: SortOutcome,
    pub selected: Option<usize>,
    /// Vertical scroll offset in logical pixels.
    pub scroll_px: f32,
    /// Image the user came from; used to restore selection after a filter/view change.
    pub anchor: Option<PathBuf>,
}

impl BrowseModel {
    /// Builds a model from a caller-supplied item list (L0/L1 metadata already attached).
    pub fn from_items(
        items: Vec<BrowseItem>,
        view: BrowseView,
        sort: SortMode,
        filter: BrowseFilter,
        anchor: Option<PathBuf>,
    ) -> Self {
        let mut pairs: Vec<(BrowseItem, SortEntry, String)> = items
            .into_iter()
            .filter(|item| filter.matches(item))
            .map(|item| {
                let key = SortEntry {
                    path: item.path.clone(),
                    size: item.size,
                    mtime_ns: item.mtime_ns,
                    captured_ns: item.captured_ns,
                    width: item.width.unwrap_or(0),
                    height: item.height.unwrap_or(0),
                };
                let normalized = item.path.to_string_lossy().replace('\\', "/");
                (item, key, normalized)
            })
            .collect();
        let sort_fallback =
            sort == SortMode::Captured && pairs.iter().any(|(_, key, _)| key.captured_ns.is_none());
        // Sort key strings are computed once, so the hot comparator is allocation-free
        // even for a 100k-image index (`natural_relative_compare` matches `ThumbnailStrip`).
        pairs.sort_by(|(_, a, sa), (_, b, sb)| {
            let tie = if sort == SortMode::NameBytes {
                sa.as_bytes().cmp(sb.as_bytes())
            } else {
                sort::natural_relative_compare(sa, sb)
            };
            let primary = match sort {
                SortMode::Natural | SortMode::NameBytes => std::cmp::Ordering::Equal,
                SortMode::Mtime => a.mtime_ns.cmp(&b.mtime_ns),
                SortMode::Captured => a
                    .captured_ns
                    .unwrap_or(a.mtime_ns)
                    .cmp(&b.captured_ns.unwrap_or(b.mtime_ns)),
                SortMode::Size => a.size.cmp(&b.size),
                SortMode::Pixels => (a.width as u64)
                    .saturating_mul(a.height as u64)
                    .cmp(&(b.width as u64).saturating_mul(b.height as u64)),
            };
            primary.then(tie)
        });
        let sort_outcome = SortOutcome {
            sort,
            order_id: if sort == SortMode::Natural {
                sort::NATURAL_ORDER_ID
            } else {
                "peekaboo-sort-v1"
            },
            sort_fallback: sort_fallback.then_some("mtime"),
        };
        let filtered: Vec<BrowseItem> = pairs.into_iter().map(|(item, _, _)| item).collect();
        let mut model = Self {
            items: filtered,
            groups: Vec::new(),
            view,
            filter,
            sort,
            sort_outcome,
            selected: None,
            scroll_px: 0.0,
            anchor,
        };
        model.rebuild_groups();
        if let Some(path) = model.anchor.clone() {
            if !model.select_path(&path) {
                model.selected = (!model.items.is_empty()).then_some(0);
            }
        } else {
            model.selected = (!model.items.is_empty()).then_some(0);
        }
        model
    }

    /// Builds a model from the live records of a persistent index (filtered by `root`).
    pub fn from_index(
        index: &Index,
        root: Option<&Path>,
        view: BrowseView,
        sort: SortMode,
        filter: BrowseFilter,
        anchor: Option<PathBuf>,
    ) -> Self {
        let items = index
            .live()
            .filter(|record| root.is_none_or(|root| record.path.starts_with(root)))
            .map(BrowseItem::from_index_record)
            .collect();
        Self::from_items(items, view, sort, filter, anchor)
    }

    fn rebuild_groups(&mut self) {
        let mut groups: Vec<BrowseGroup> = Vec::new();
        for (index, item) in self.items.iter().enumerate() {
            let key = item.group_key(self.view);
            match groups.last_mut() {
                Some(group) if group.key == key => group.range.end = index + 1,
                _ => groups.push(BrowseGroup {
                    key: key.clone(),
                    label: item.group_label(self.view),
                    range: index..index + 1,
                }),
            }
        }
        self.groups = groups;
    }

    /// Re-groups the already sorted/filtered items for another view in O(n).
    /// Selection and anchor stay on the same image; scroll offset is clamped.
    pub fn set_view_only(&mut self, view: BrowseView) {
        self.view = view;
        self.rebuild_groups();
    }

    /// Re-applies a view/filter to the same source items while keeping the anchor.
    pub fn set_view_and_filter(&mut self, view: BrowseView, filter: BrowseFilter) {
        let source = std::mem::take(&mut self.items);
        let anchor = self
            .anchor
            .clone()
            .or_else(|| self.selected_item().map(|i| i.path.clone()));
        let rebuilt = Self::from_items(source, view, self.sort, filter, anchor);
        *self = rebuilt;
    }

    pub fn selected_item(&self) -> Option<&BrowseItem> {
        self.selected.and_then(|index| self.items.get(index))
    }

    pub fn select_path(&mut self, path: &Path) -> bool {
        if let Some(index) = self.items.iter().position(|item| item.path == path) {
            self.selected = Some(index);
            self.anchor = Some(path.to_path_buf());
            true
        } else {
            false
        }
    }

    /// Steps selection across the flat sorted list — including folder/group boundaries.
    pub fn step(&mut self, delta: isize) -> Option<&BrowseItem> {
        if self.items.is_empty() {
            self.selected = None;
            return None;
        }
        let current = self.selected.map_or(0, |index| index as isize);
        let next = (current + delta).clamp(0, self.items.len() as isize - 1) as usize;
        self.selected = Some(next);
        self.anchor = Some(self.items[next].path.clone());
        self.items.get(next)
    }

    /// Returns the group whose range contains `index`.
    pub fn group_at(&self, index: usize) -> Option<&BrowseGroup> {
        self.groups
            .iter()
            .find(|group| group.range.contains(&index))
    }

    /// Row count of the 2D wall.
    pub fn total_rows(&self, columns: usize) -> usize {
        let columns = columns.max(1);
        self.items.len().div_ceil(columns)
    }

    /// Content height needed for all rows, at least one viewport tall.
    pub fn content_height(&self, columns: usize, cell_h: f32, viewport_h: f32) -> f32 {
        (self.total_rows(columns) as f32 * cell_h).max(viewport_h.max(0.0))
    }

    /// Cell top-left position in wall content coordinates.
    pub fn cell_position(
        &self,
        index: usize,
        columns: usize,
        cell_w: f32,
        cell_h: f32,
    ) -> (f32, f32) {
        let columns = columns.max(1);
        let row = index / columns;
        let col = index % columns;
        (col as f32 * cell_w, row as f32 * cell_h)
    }

    /// Indices whose cells overlap the visible window plus `overscan_rows` on both sides.
    /// This is the only set of thumbnails the GUI is allowed to decode.
    pub fn visible_range(
        &self,
        scroll_px: f32,
        viewport_h: f32,
        cell_h: f32,
        columns: usize,
        overscan_rows: usize,
    ) -> Range<usize> {
        let columns = columns.max(1);
        let len = self.items.len();
        if len == 0 || viewport_h <= 0.0 || cell_h <= 0.0 {
            return 0..0;
        }
        let scroll = scroll_px.max(0.0);
        let first_row = (scroll / cell_h).floor() as usize;
        let last_row = ((scroll + viewport_h) / cell_h).ceil() as usize;
        let start = first_row
            .saturating_sub(overscan_rows)
            .saturating_mul(columns);
        let end = last_row
            .saturating_add(overscan_rows)
            .saturating_mul(columns)
            .min(len);
        start.min(len)..end.max(start.min(len))
    }

    /// Scroll offset that brings `index` fully into the viewport.
    pub fn scroll_for_index(
        &self,
        index: usize,
        columns: usize,
        cell_h: f32,
        viewport_h: f32,
    ) -> f32 {
        let columns = columns.max(1);
        let row = index / columns;
        let top = row as f32 * cell_h;
        let bottom = top + cell_h;
        let max_scroll = (self.total_rows(columns) as f32 * cell_h - viewport_h).max(0.0);
        if top < self.scroll_px {
            top
        } else if bottom > self.scroll_px + viewport_h {
            bottom - viewport_h
        } else {
            self.scroll_px
        }
        .clamp(0.0, max_scroll)
    }

    pub fn context(&self) -> BrowseContext {
        BrowseContext {
            view: self.view,
            filter: self.filter.clone(),
            anchor: self
                .anchor
                .clone()
                .or_else(|| self.selected_item().map(|item| item.path.clone())),
            scroll_px: self.scroll_px,
        }
    }

    /// Restores a saved context onto the same source items.
    pub fn restore(&mut self, ctx: &BrowseContext) {
        let source = std::mem::take(&mut self.items);
        let rebuilt = Self::from_items(
            source,
            ctx.view,
            self.sort,
            ctx.filter.clone(),
            ctx.anchor.clone(),
        );
        *self = rebuilt;
        self.scroll_px = ctx.scroll_px.max(0.0);
    }

    /// Distinct group labels for the current view (used by filter menus).
    pub fn group_labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = self.groups.iter().map(|g| g.label.clone()).collect();
        labels.sort();
        labels.dedup();
        labels
    }
}

/// Number of columns that fit in `width` at `cell_w`, at least one.
pub fn columns_for_width(width: f32, cell_w: f32) -> usize {
    if width <= 0.0 || cell_w <= 0.0 {
        return 1;
    }
    ((width / cell_w).floor() as usize).clamp(1, 12)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::ExifSummary;

    #[allow(clippy::too_many_arguments)]
    fn record(
        path: &str,
        size: u64,
        mtime_ns: u64,
        format: &str,
        w: u32,
        h: u32,
        camera: Option<&str>,
        capture: Option<&str>,
    ) -> IndexRecord {
        IndexRecord {
            path: PathBuf::from(path),
            size,
            mtime_ns,
            l1: Some(crate::scan::L1Entry {
                format: format.to_string(),
                width: Some(w),
                height: Some(h),
                color_type: None,
                exif: Some(ExifSummary {
                    capture_time: capture.map(str::to_string),
                    make: camera.map(|c| c.split_whitespace().next().unwrap_or("").to_string()),
                    model: camera.map(str::to_string),
                    orientation: None,
                }),
                optional: false,
                error: None,
                info_v1: None,
            }),
            tombstone: false,
            phash: None,
        }
    }

    fn sample_records() -> Vec<IndexRecord> {
        vec![
            record(
                "/lib/A/img2.jpg",
                100,
                1_700_000_000_000_000_000,
                "Jpeg",
                1200,
                800,
                Some("Canon EOS R5"),
                Some("2024:05:06 07:08:09"),
            ),
            record(
                "/lib/A/img10.jpg",
                200,
                1_700_000_100_000_000_000,
                "Jpeg",
                3000,
                2000,
                Some("Canon EOS R5"),
                Some("2024:05:06 08:00:00"),
            ),
            record(
                "/lib/B/photo.png",
                300,
                1_700_000_200_000_000_000,
                "Png",
                4000,
                3000,
                Some("Sony A7"),
                Some("2025:01:02 03:04:05"),
            ),
            record(
                "/lib/B/raw.cr2",
                400,
                1_700_000_300_000_000_000,
                "CR2",
                8000,
                5333,
                Some("Canon EOS R5"),
                Some("2025:01:03 04:00:00"),
            ),
        ]
    }

    fn model(view: BrowseView, filter: BrowseFilter) -> BrowseModel {
        let items = sample_records()
            .iter()
            .map(BrowseItem::from_index_record)
            .collect();
        BrowseModel::from_items(items, view, SortMode::Natural, filter, None)
    }

    #[test]
    fn l0_l1_metadata_is_available_before_any_thumbnail_decode() {
        let item = BrowseItem::from_index_record(&sample_records()[2]);
        assert_eq!(item.name(), "photo.png");
        assert_eq!(item.format, "PNG");
        assert_eq!(item.width, Some(4000));
        assert_eq!(item.height, Some(3000));
        assert_eq!(item.camera.as_deref(), Some("Sony A7"));
        assert!(item.captured_ns.is_some());
        assert!(item.tags.contains(&"B".to_string()));
        assert!(item.tags.contains(&"PNG".to_string()));
        assert_eq!(item.caption(), "4000×3000");
    }

    #[test]
    fn filter_matches_query_format_camera_tag_pixels_and_date() {
        let all = model(BrowseView::Folder, BrowseFilter::default());
        assert_eq!(all.items.len(), 4);
        let f = BrowseFilter {
            query: "IMG".into(),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 2);
        let f = BrowseFilter {
            format: Some("PNG".into()),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 1);
        let f = BrowseFilter {
            camera: Some("sony".into()),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 1);
        let f = BrowseFilter {
            tag: Some("B".into()),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 2);
        let f = BrowseFilter {
            min_pixels: Some(10_000_000),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 2);
        let f = BrowseFilter {
            folder: Some(PathBuf::from("/lib/A")),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 2);
        let f = BrowseFilter {
            date_from: crate::exif::parse_exif_datetime("2025:01:01 00:00:00"),
            ..Default::default()
        };
        assert_eq!(model(BrowseView::Folder, f).items.len(), 2);
    }

    #[test]
    fn all_six_views_group_the_same_items() {
        for view in BrowseView::ALL {
            let m = model(view, BrowseFilter::default());
            assert_eq!(m.items.len(), 4, "view {}", view.label());
            assert!(!m.groups.is_empty(), "view {}", view.label());
            let sum: usize = m.groups.iter().map(|g| g.range.len()).sum();
            assert_eq!(sum, 4);
        }
        let timeline = model(BrowseView::Timeline, BrowseFilter::default());
        assert_eq!(timeline.groups[0].label, "2024-05");
        assert_eq!(timeline.groups[1].label, "2025-01");
        let resolution = model(BrowseView::Resolution, BrowseFilter::default());
        assert!(
            resolution
                .group_labels()
                .iter()
                .any(|label| label == "≤ 2 MP")
        );
        assert!(
            resolution
                .group_labels()
                .iter()
                .any(|label| label == "8–20 MP")
        );
        let camera = model(BrowseView::Camera, BrowseFilter::default());
        assert!(camera.group_labels().iter().any(|label| label == "Sony A7"));
    }

    #[test]
    fn step_crosses_folder_and_group_boundaries_in_sorted_order() {
        let mut m = model(BrowseView::Folder, BrowseFilter::default());
        assert_eq!(m.selected_item().unwrap().name(), "img2.jpg");
        assert_eq!(m.step(1).unwrap().name(), "img10.jpg");
        assert_eq!(m.step(1).unwrap().name(), "photo.png"); // /lib/A -> /lib/B
        assert_eq!(m.step(1).unwrap().name(), "raw.cr2");
        assert_eq!(m.step(1).unwrap().name(), "raw.cr2"); // clamps at end
        assert_eq!(m.step(-4).unwrap().name(), "img2.jpg");
        // Same traversal with mtime sort (different order, still crosses folders).
        let items = sample_records()
            .iter()
            .map(BrowseItem::from_index_record)
            .collect();
        let mut by_time = BrowseModel::from_items(
            items,
            BrowseView::Folder,
            SortMode::Mtime,
            BrowseFilter::default(),
            None,
        );
        let mut names = Vec::new();
        for _ in 0..4 {
            names.push(by_time.selected_item().unwrap().name().to_string());
            by_time.step(1);
        }
        assert_eq!(names, ["img2.jpg", "img10.jpg", "photo.png", "raw.cr2"]);
    }

    #[test]
    fn context_survives_leaving_and_returning_from_full_size_view() {
        let mut m = model(BrowseView::Folder, BrowseFilter::default());
        m.select_path(Path::new("/lib/B/photo.png"));
        m.set_view_and_filter(
            BrowseView::Timeline,
            BrowseFilter {
                format: Some("PNG".into()),
                ..Default::default()
            },
        );
        m.scroll_px = 182.0;
        let ctx = m.context();
        let fresh_items = sample_records()
            .iter()
            .map(BrowseItem::from_index_record)
            .collect();
        let mut restored = BrowseModel::from_items(
            fresh_items,
            BrowseView::Folder,
            SortMode::Natural,
            BrowseFilter::default(),
            None,
        );
        restored.restore(&ctx);
        assert_eq!(restored.view, BrowseView::Timeline);
        assert_eq!(restored.filter.format.as_deref(), Some("PNG"));
        assert_eq!(restored.scroll_px, 182.0);
        assert_eq!(restored.selected_item().unwrap().name(), "photo.png");
    }

    #[test]
    fn visible_range_decodes_only_window_plus_overscan() {
        let items: Vec<BrowseItem> = (0..100_000)
            .map(|i| BrowseItem::from_path(PathBuf::from(format!("/lib/{i:06}.jpg"))))
            .collect();
        let m = BrowseModel::from_items(
            items,
            BrowseView::Folder,
            SortMode::Natural,
            BrowseFilter::default(),
            None,
        );
        let columns = 6;
        let range = m.visible_range(
            1820.0 * 10.0,
            800.0,
            DEFAULT_CELL_H,
            columns,
            DEFAULT_OVERSCAN_ROWS,
        );
        assert!(range.start > 0 && range.end < 100_000);
        assert!((range.end - range.start) <= (5 + 2 * DEFAULT_OVERSCAN_ROWS) * columns);
        assert_eq!(
            m.cell_position(range.start, columns, DEFAULT_CELL_W, DEFAULT_CELL_H),
            (0.0, range.start as f32 / columns as f32 * DEFAULT_CELL_H)
        );
        assert!(m.content_height(columns, DEFAULT_CELL_H, 800.0) > 3_000_000.0);
    }

    #[test]
    fn sort_matches_shared_sort_entries_while_keeping_metadata() {
        let items = sample_records()
            .iter()
            .map(BrowseItem::from_index_record)
            .collect();
        let by_pixels = BrowseModel::from_items(
            items,
            BrowseView::Format,
            SortMode::Pixels,
            BrowseFilter::default(),
            None,
        );
        let paths: Vec<&Path> = by_pixels
            .items
            .iter()
            .map(|item| item.path.as_path())
            .collect();
        assert_eq!(paths[0], Path::new("/lib/A/img2.jpg"));
        assert_eq!(paths[3], Path::new("/lib/B/raw.cr2"));
        // Metadata stayed attached through the sort permutation.
        assert_eq!(by_pixels.items[3].width, Some(8000));
    }

    #[test]
    fn from_index_filters_live_records_and_tombstones() {
        let mut idx = Index::new("/tmp/peekaboo-browse-test.jsonl");
        idx.replace_records(sample_records());
        let m = BrowseModel::from_index(
            &idx,
            Some(Path::new("/lib/A")),
            BrowseView::Folder,
            SortMode::Natural,
            BrowseFilter::default(),
            None,
        );
        assert_eq!(m.items.len(), 2);
        assert!(m.items.iter().all(|item| item.path.starts_with("/lib/A")));
    }
}
