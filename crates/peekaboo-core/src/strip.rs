//! Virtualised thumbnail strip model: a sorted folder index plus a byte-capped LRU cache.
//!
//! Scanning reads directory entries only — no image decode, no header inspection — so a
//! 100k-image folder stays a compact name list. Thumbnails are decoded on demand through
//! [`crate::thumbnail_rgba`] (scaled JPEG decode) and kept in a cache bounded by the
//! profile's `thumbnail_cache_mb` cap. The visible window is computed from the scroll
//! offset, so the caller only ever asks for the few thumbnails on screen.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::thumb::ThumbnailImage;

/// Extensions listed in the thumbnail strip. JPEG/PNG decode in-process; the remaining
/// families are decoded by the platform OS codec (macOS ImageIO) when the shell asks for
/// their thumbnails, and fail with a clear unsupported-format error elsewhere.
const SUPPORTED_EXTENSIONS: [&str; 23] = [
    "jpg", "jpeg", "png", "heic", "heif", "avif", "webp", "jxl", "cr2", "cr3", "nef", "arw", "dng",
    "raf", "rw2", "orf", "gif", "tiff", "tif", "bmp", "ico", "psd", "svg",
];

/// True when `name` has a supported image extension (case-insensitive).
///
/// In-progress batch staging files (`.peekaboo-tmp-*`) are never treated as images, so
/// scan, index, strip and list ignore them even when hidden names are included.
pub fn is_supported_image_name(name: &str) -> bool {
    if crate::batch::is_staging_name(name) {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|ok| ext.eq_ignore_ascii_case(ok))
        })
}

/// Cache statistics for the thumbnail strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThumbnailCacheStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub quota_bytes: usize,
    pub evictions: usize,
    pub stores: u64,
}

struct CacheEntry {
    image: ThumbnailImage,
    key: u64,
    last_used: u64,
}

/// Byte-capped LRU cache of decoded thumbnails keyed by strip index.
///
/// Each [`ThumbnailCache::store`] returns a monotonically increasing entry key so the
/// shell can cache a GPU texture per entry and drop it once the entry is evicted.
pub struct ThumbnailCache {
    entries: HashMap<usize, CacheEntry>,
    quota_bytes: usize,
    used_bytes: usize,
    clock: u64,
    next_key: u64,
    evictions: usize,
    stores: u64,
    reservation: Option<crate::quota::Reservation>,
}

impl ThumbnailCache {
    fn new(quota_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            quota_bytes,
            used_bytes: 0,
            clock: 0,
            next_key: 0,
            evictions: 0,
            stores: 0,
            reservation: None,
        }
    }

    /// Builds a thumbnail cache whose byte quota is also held as a `Category::ThumbnailCache`
    /// reservation in `qm` until the cache is dropped. Local LRU eviction keeps resident
    /// thumbnails within `min(quota_bytes, qm thumbnail-cache cap)`.
    ///
    /// # Errors
    /// [`crate::quota::QuotaError`] when the reservation exceeds a cap or the profile total.
    pub fn new_with_quota(
        quota_bytes: usize,
        qm: &crate::quota::QuotaManager,
    ) -> Result<Self, crate::quota::QuotaError> {
        let effective = quota_bytes.min(qm.cap_bytes(crate::quota::Category::ThumbnailCache));
        let reservation = qm.reserve(crate::quota::Category::ThumbnailCache, effective)?;
        let mut cache = Self::new(effective);
        cache.reservation = Some(reservation);
        Ok(cache)
    }

    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn evictions(&self) -> usize {
        self.evictions
    }

    pub fn stats(&self) -> ThumbnailCacheStats {
        ThumbnailCacheStats {
            entries: self.entries.len(),
            used_bytes: self.used_bytes,
            quota_bytes: self.quota_bytes,
            evictions: self.evictions,
            stores: self.stores,
        }
    }

    /// Returns the cached thumbnail for `index` and marks it most recently used.
    pub fn get(&mut self, index: usize) -> Option<(u64, &ThumbnailImage)> {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let entry = self.entries.get_mut(&index)?;
        entry.last_used = clock;
        let key = entry.key;
        Some((key, &entry.image))
    }

    pub fn contains(&self, index: usize) -> bool {
        self.entries.contains_key(&index)
    }

    /// Entry key of the cached thumbnail at `index`, without touching LRU order.
    pub fn entry_key(&self, index: usize) -> Option<u64> {
        self.entries.get(&index).map(|entry| entry.key)
    }

    /// Keys of every entry currently resident in the cache.
    pub fn live_keys(&self) -> Vec<u64> {
        self.entries.values().map(|entry| entry.key).collect()
    }

    /// Inserts or replaces the thumbnail for `index`, evicting least-recently-used entries
    /// until it fits. Returns the new entry key, or `None` when the image alone exceeds the
    /// quota (the cache is left unchanged).
    pub fn store(&mut self, index: usize, image: ThumbnailImage) -> Option<u64> {
        let bytes = image.bytes();
        if bytes > self.quota_bytes {
            return None;
        }
        if let Some(old) = self.entries.remove(&index) {
            self.used_bytes -= old.image.bytes();
        }
        while self.used_bytes + bytes > self.quota_bytes {
            let lru = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| *index)?;
            if let Some(evicted) = self.entries.remove(&lru) {
                self.used_bytes -= evicted.image.bytes();
                self.evictions += 1;
            }
        }
        self.next_key += 1;
        self.clock = self.clock.wrapping_add(1);
        let key = self.next_key;
        self.used_bytes += bytes;
        self.stores += 1;
        self.entries.insert(
            index,
            CacheEntry {
                image,
                key,
                last_used: self.clock,
            },
        );
        Some(key)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }
}

fn parent_of(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// How a strip gathers images from a root directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StripScan {
    /// Direct children only (default).
    #[default]
    Folder,
    /// Recurse into subdirectories, skipping hidden directories and symlinks.
    Recursive,
}

/// Summary of one directory enumeration, collected without decoding any image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StripScanStats {
    /// Number of supported images listed.
    pub images: usize,
    /// Distinct directories that contributed at least one image.
    pub folders: usize,
    /// Direct child directories not traversed (non-recursive scan only).
    pub subfolders: usize,
    /// Regular files skipped because their extension is unsupported.
    pub skipped_unsupported: usize,
    /// Subdirectories or directory entries that could not be read.
    pub unreadable_dirs: usize,
}

/// A contiguous run of images sharing the same parent directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGroup {
    /// Folder path relative to the strip root (`""` for the root itself).
    pub folder: String,
    /// Index range into [`ThumbnailStrip::names`].
    pub range: Range<usize>,
}

/// Sorted folder index plus the thumbnail cache for one viewer window.
pub struct ThumbnailStrip {
    dir: PathBuf,
    names: Vec<String>,
    thumb_px: u32,
    selected: Option<usize>,
    cache: ThumbnailCache,
    stats: StripScanStats,
}

impl ThumbnailStrip {
    /// Lists the supported images in `dir` (sorted, entries only — no decode) and creates a
    /// thumbnail cache capped at `quota_bytes`. Thumbnails are decoded at `thumb_px` on the
    /// longest edge.
    pub fn open(dir: &Path, thumb_px: u32, quota_bytes: usize) -> Result<Self, Box<dyn Error>> {
        Self::open_with(dir, StripScan::Folder, thumb_px, quota_bytes)
    }

    /// Lists supported images in `dir` using `scan`, sorted by `(parent, file name)` so
    /// images from the same folder are contiguous. Scanning reads directory entries only —
    /// no image decode and no header inspection.
    pub fn open_with(
        dir: &Path,
        scan: StripScan,
        thumb_px: u32,
        quota_bytes: usize,
    ) -> Result<Self, Box<dyn Error>> {
        let mut names = Vec::new();
        let mut stats = StripScanStats::default();
        let mut image_folders: HashSet<String> = HashSet::new();
        let mut dirs = vec![(dir.to_path_buf(), true)];
        while let Some((current, is_root)) = dirs.pop() {
            let entries = match std::fs::read_dir(&current) {
                Ok(entries) => entries,
                Err(_) if !is_root => {
                    stats.unreadable_dirs += 1;
                    continue;
                }
                Err(err) => return Err(Box::new(err)),
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        stats.unreadable_dirs += 1;
                        continue;
                    }
                };
                let path = entry.path();
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    stats.skipped_unsupported += 1;
                    continue;
                };
                if name.starts_with('.') || path.is_symlink() {
                    continue;
                }
                if path.is_dir() {
                    if scan == StripScan::Recursive {
                        dirs.push((path, false));
                    } else {
                        stats.subfolders += 1;
                    }
                    continue;
                }
                if path.is_file() {
                    if is_supported_image_name(name) {
                        let relative = path.strip_prefix(dir).unwrap_or(&path);
                        let relative = relative.to_string_lossy().replace('\\', "/");
                        image_folders.insert(parent_of(&relative).to_string());
                        names.push(relative);
                    } else {
                        stats.skipped_unsupported += 1;
                    }
                }
            }
        }
        stats.images = names.len();
        stats.folders = image_folders.len();
        names.sort_by(|a, b| crate::sort::natural_relative_compare(a, b));
        let mut strip = Self::from_names(dir, names, thumb_px, quota_bytes);
        strip.stats = stats;
        Ok(strip)
    }

    /// Builds a strip from an explicit list of absolute paths (e.g. from Spotlight).
    /// Paths are sorted by `(parent, file name)` and stored as absolute names so
    /// [`Self::path`] resolves them regardless of `root`.
    pub fn from_paths(root: &Path, paths: Vec<PathBuf>, thumb_px: u32, quota_bytes: usize) -> Self {
        let mut names: Vec<String> = paths
            .into_iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect();
        names.sort_by(|a, b| crate::sort::natural_relative_compare(a, b));
        let mut strip = Self::from_names(root, names, thumb_px, quota_bytes);
        strip.stats = StripScanStats {
            images: strip.names.len(),
            folders: strip
                .names
                .iter()
                .map(|name| parent_of(name).to_string())
                .collect::<HashSet<_>>()
                .len(),
            ..StripScanStats::default()
        };
        strip
    }

    /// Contiguous groups of images by their parent directory, in display order.
    pub fn folder_groups(&self) -> Vec<FolderGroup> {
        let mut groups: Vec<FolderGroup> = Vec::new();
        for (index, name) in self.names.iter().enumerate() {
            let folder = parent_of(name);
            match groups.last_mut() {
                Some(group) if group.folder == folder => group.range.end = index + 1,
                _ => groups.push(FolderGroup {
                    folder: folder.to_string(),
                    range: index..index + 1,
                }),
            }
        }
        groups
    }

    /// Builds a strip over an explicit name list (already in display order).
    pub fn from_names(dir: &Path, names: Vec<String>, thumb_px: u32, quota_bytes: usize) -> Self {
        Self {
            dir: dir.to_path_buf(),
            names,
            thumb_px: thumb_px.max(1),
            selected: None,
            cache: ThumbnailCache::new(quota_bytes),
            stats: StripScanStats::default(),
        }
    }

    /// Enumeration summary from the scan that produced this strip.
    pub fn stats(&self) -> StripScanStats {
        self.stats
    }

    /// Restores an enumeration summary for a strip rebuilt from cached names.
    pub fn set_stats(&mut self, stats: StripScanStats) {
        self.stats = stats;
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn name(&self, index: usize) -> Option<&str> {
        self.names.get(index).map(String::as_str)
    }

    pub fn path(&self, index: usize) -> Option<PathBuf> {
        self.name(index).map(|name| self.dir.join(name))
    }

    /// Reorders the strip using [`crate::SortMode`] (BRW-03), keeping the current
    /// selection on the same image. Metadata reads are header-only and bounded.
    pub fn sort_by_mode(&mut self, mode: crate::SortMode) -> crate::SortOutcome {
        let selected_name = self.selected.and_then(|i| self.names.get(i).cloned());
        if mode == crate::SortMode::Natural {
            self.names
                .sort_by(|a, b| crate::sort::natural_relative_compare(a, b));
        } else {
            let mut keys: Vec<crate::SortEntry> = Vec::with_capacity(self.names.len());
            for (index, name) in self.names.iter().enumerate() {
                let path = self.path(index).unwrap_or_else(|| PathBuf::from(name));
                let meta = std::fs::metadata(&path).ok();
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                let mtime_ns = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let captured_ns = if mode == crate::SortMode::Captured {
                    crate::exif::read_exif(&path)
                        .ok()
                        .flatten()
                        .and_then(|exif| exif.captured_ns())
                } else {
                    None
                };
                let (width, height) = if mode == crate::SortMode::Pixels {
                    crate::inspect(&path)
                        .map(|info| (info.width, info.height))
                        .unwrap_or((0, 0))
                } else {
                    (0, 0)
                };
                keys.push(crate::SortEntry {
                    path: path.clone(),
                    size,
                    mtime_ns,
                    captured_ns,
                    width,
                    height,
                });
            }
            let by_path: HashMap<PathBuf, String> = self
                .names
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    (
                        self.path(index).unwrap_or_else(|| PathBuf::from(name)),
                        name.clone(),
                    )
                })
                .collect();
            let outcome = crate::sort::sort_entries(&mut keys, mode);
            self.names = keys
                .into_iter()
                .filter_map(|entry| by_path.get(&entry.path).cloned())
                .collect();
            // Cache entries are keyed by strip index, so invalidate on reorder.
            self.cache.clear();
            self.selected = selected_name
                .as_deref()
                .and_then(|name| self.names.iter().position(|entry| entry == name));
            return outcome;
        }
        self.cache.clear();
        self.selected = selected_name
            .as_deref()
            .and_then(|name| self.names.iter().position(|entry| entry == name));
        crate::SortOutcome {
            sort: mode,
            order_id: crate::NATURAL_ORDER_ID,
            sort_fallback: None,
        }
    }

    /// Decode target in physical pixels for the current window scale factor.
    pub fn thumb_px(&self) -> u32 {
        self.thumb_px
    }

    /// Changes the decode target (for example when the window moves to another display).
    /// Existing cache entries were decoded for the old size and are dropped; returns `true`
    /// when the target changed.
    pub fn set_thumb_px(&mut self, thumb_px: u32) -> bool {
        let thumb_px = thumb_px.max(1);
        if thumb_px == self.thumb_px {
            return false;
        }
        self.thumb_px = thumb_px;
        self.cache.clear();
        true
    }

    pub fn quota_bytes(&self) -> usize {
        self.cache.quota_bytes()
    }

    pub fn cache(&self) -> &ThumbnailCache {
        &self.cache
    }

    pub fn cache_stats(&self) -> ThumbnailCacheStats {
        self.cache.stats()
    }

    /// Returns the cached thumbnail for `index`, touching its LRU position.
    pub fn cached(&mut self, index: usize) -> Option<(u64, &ThumbnailImage)> {
        self.cache.get(index)
    }

    /// Stores a decoded thumbnail under `index`; returns its entry key when it fits the cap.
    pub fn store_thumbnail(&mut self, index: usize, image: ThumbnailImage) -> Option<u64> {
        self.cache.store(index, image)
    }

    pub fn entry_key(&self, index: usize) -> Option<u64> {
        self.cache.entry_key(index)
    }

    pub fn live_keys(&self) -> Vec<u64> {
        self.cache.live_keys()
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Selects `index`; returns `true` when the selection changed.
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.names.len() || self.selected == Some(index) {
            return false;
        }
        self.selected = Some(index);
        true
    }

    pub fn clear_selection(&mut self) -> bool {
        self.selected.take().is_some()
    }

    /// Selects the entry with `path`'s file name; returns `true` when the selection changed.
    pub fn select_path(&mut self, path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        match self.names.iter().position(|candidate| candidate == name) {
            Some(index) => self.select(index),
            None => false,
        }
    }

    /// Moves the selection by `delta` entries, clamping at both ends. With no selection the
    /// first entry is selected (the last one for a negative step).
    pub fn step_selection(&mut self, delta: isize) -> bool {
        if self.names.is_empty() {
            return false;
        }
        let Some(current) = self.selected else {
            let first = if delta < 0 { self.names.len() - 1 } else { 0 };
            return self.select(first);
        };
        let next = (current as isize + delta).clamp(0, self.names.len() as isize - 1) as usize;
        self.select(next)
    }

    /// Visible index range for a horizontal scroll offset, plus `overscan` items on both
    /// sides so the next scroll step has thumbnails ready.
    pub fn visible_range(
        &self,
        scroll_px: f32,
        viewport_px: f32,
        item_extent_px: f32,
        overscan: usize,
    ) -> Range<usize> {
        let len = self.names.len();
        if len == 0 || viewport_px <= 0.0 || item_extent_px <= 0.0 {
            return 0..0;
        }
        let scroll = scroll_px.max(0.0);
        let start = (scroll / item_extent_px).floor() as usize;
        let end = ((scroll + viewport_px) / item_extent_px).ceil() as usize;
        let start = start.min(len).saturating_sub(overscan);
        let end = end.saturating_add(overscan).min(len);
        start..end.max(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-strip-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn image_of(bytes: usize) -> ThumbnailImage {
        ThumbnailImage {
            width: (bytes / 4) as u32,
            height: 1,
            rgba: vec![7; bytes],
        }
    }

    #[test]
    fn strip_lists_os_codec_extensions_and_rejects_unknown_names() {
        assert!(is_supported_image_name("IMG_0001.HEIC"));
        assert!(is_supported_image_name("photo.avif"));
        assert!(is_supported_image_name("anim.webp"));
        assert!(is_supported_image_name("shot.dng"));
        assert!(is_supported_image_name("raw.ORF"));
        assert!(is_supported_image_name("anim.GIF"));
        assert!(is_supported_image_name("scan.tiff"));
        assert!(is_supported_image_name("icon.ico"));
        assert!(is_supported_image_name("design.psd"));
        assert!(is_supported_image_name("vector.svg"));
        assert!(!is_supported_image_name("notes.txt"));
        assert!(!is_supported_image_name("no-extension"));
    }

    #[test]
    fn batch_staging_files_are_never_listed_as_images() {
        assert!(is_supported_image_name("photo.png"));
        assert!(!is_supported_image_name(
            ".peekaboo-tmp-00000000-0000-4000-8000-000000000001.png"
        ));
        assert!(!is_supported_image_name(
            ".peekaboo-tmp-00000000-0000-4000-8000-000000000001.jpg"
        ));
    }

    #[test]
    fn open_lists_supported_images_sorted_and_skips_other_entries() {
        let dir = temp_dir("open");
        std::fs::write(dir.join("b.jpg"), b"x").unwrap();
        std::fs::write(dir.join("A.PNG"), b"x").unwrap();
        std::fs::write(dir.join("c.jpeg"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::create_dir(dir.join("nested.jpg")).unwrap();
        std::fs::write(dir.join("nested.jpg").join("inside.jpg"), b"x").unwrap();

        let strip = ThumbnailStrip::open(&dir, 144, 1024).unwrap();
        assert_eq!(strip.names(), &["A.PNG", "b.jpg", "c.jpeg"]);
        assert_eq!(strip.len(), 3);
        assert_eq!(strip.thumb_px(), 144);
        assert_eq!(strip.quota_bytes(), 1024);
        assert_eq!(strip.path(1), Some(dir.join("b.jpg")));
        assert!(strip.cache().is_empty());
        assert_eq!(
            strip.stats(),
            StripScanStats {
                images: 3,
                folders: 1,
                subfolders: 1,
                skipped_unsupported: 1,
                unreadable_dirs: 0,
            }
        );

        assert!(ThumbnailStrip::open(&dir.join("missing"), 144, 1024).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recursive_scan_collects_subdirectories_and_groups_by_parent() {
        let dir = temp_dir("recursive");
        std::fs::write(dir.join("root.jpg"), b"x").unwrap();
        std::fs::create_dir(dir.join("a")).unwrap();
        std::fs::write(dir.join("a").join("1.png"), b"x").unwrap();
        std::fs::create_dir(dir.join("a").join("deep")).unwrap();
        std::fs::write(dir.join("a").join("deep").join("2.jpg"), b"x").unwrap();
        std::fs::create_dir(dir.join(".hidden")).unwrap();
        std::fs::write(dir.join(".hidden").join("skip.jpg"), b"x").unwrap();

        let strip = ThumbnailStrip::open_with(&dir, StripScan::Recursive, 144, 1024).unwrap();
        assert_eq!(strip.names(), &["root.jpg", "a/1.png", "a/deep/2.jpg"]);
        assert_eq!(
            strip.path(2),
            Some(dir.join("a").join("deep").join("2.jpg"))
        );
        assert_eq!(
            strip.stats(),
            StripScanStats {
                images: 3,
                folders: 3,
                subfolders: 0,
                skipped_unsupported: 0,
                unreadable_dirs: 0,
            }
        );
        let groups = strip.folder_groups();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].folder, "");
        assert_eq!(groups[0].range, 0..1);
        assert_eq!(groups[1].folder, "a");
        assert_eq!(groups[1].range, 1..2);
        assert_eq!(groups[2].folder, "a/deep");
        assert_eq!(groups[2].range, 2..3);

        let flat = ThumbnailStrip::open_with(&dir, StripScan::Folder, 144, 1024).unwrap();
        assert_eq!(flat.names(), &["root.jpg"]);
        assert_eq!(flat.stats().subfolders, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scan_stats_explain_unscanned_subfolders_and_skipped_files() {
        let dir = temp_dir("stats");
        std::fs::write(dir.join("root.png"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join(".DS_Store"), b"x").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("photo.jpg"), b"x").unwrap();
        std::fs::write(dir.join("sub").join("readme.md"), b"x").unwrap();

        let flat = ThumbnailStrip::open_with(&dir, StripScan::Folder, 144, 1024).unwrap();
        assert_eq!(flat.stats().images, 1);
        assert_eq!(flat.stats().folders, 1);
        assert_eq!(flat.stats().subfolders, 1);
        assert_eq!(flat.stats().skipped_unsupported, 1);
        assert_eq!(flat.stats().unreadable_dirs, 0);

        let full = ThumbnailStrip::open_with(&dir, StripScan::Recursive, 144, 1024).unwrap();
        assert_eq!(full.stats().images, 2);
        assert_eq!(full.stats().folders, 2);
        assert_eq!(full.stats().subfolders, 0);
        assert_eq!(full.stats().skipped_unsupported, 2);
        assert_eq!(full.stats().unreadable_dirs, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn from_paths_sorts_absolute_paths_and_groups() {
        let strip = ThumbnailStrip::from_paths(
            Path::new("/"),
            vec![
                PathBuf::from("/pics/b/2.jpg"),
                PathBuf::from("/pics/a/1.png"),
                PathBuf::from("/pics/a/0.jpg"),
            ],
            144,
            1024,
        );
        assert_eq!(
            strip.names(),
            &["/pics/a/0.jpg", "/pics/a/1.png", "/pics/b/2.jpg"]
        );
        assert_eq!(strip.path(0), Some(PathBuf::from("/pics/a/0.jpg")));
        let groups = strip.folder_groups();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].folder, "/pics/a");
        assert_eq!(groups[0].range, 0..2);
        assert_eq!(groups[1].folder, "/pics/b");
        assert_eq!(groups[1].range, 2..3);
    }

    #[test]
    fn visible_range_covers_the_viewport_plus_overscan_and_clamps() {
        let names: Vec<String> = (0..100).map(|i| format!("{i:03}.jpg")).collect();
        let strip = ThumbnailStrip::from_names(Path::new("/tmp"), names, 144, 1024);
        let extent = 82.0;
        assert_eq!(strip.visible_range(0.0, 800.0, extent, 2), 0..12);
        assert_eq!(strip.visible_range(820.0, 800.0, extent, 2), 8..22);
        assert_eq!(strip.visible_range(10_000.0, 800.0, extent, 2), 98..100);
        assert_eq!(strip.visible_range(-50.0, 800.0, extent, 0), 0..10);
        assert_eq!(strip.visible_range(0.0, 0.0, extent, 2), 0..0);

        let empty = ThumbnailStrip::from_names(Path::new("/tmp"), Vec::new(), 144, 1024);
        assert_eq!(empty.visible_range(0.0, 800.0, extent, 2), 0..0);
    }

    #[test]
    fn cache_evicts_lru_within_quota_and_rejects_oversized_images() {
        let names: Vec<String> = (0..10).map(|i| format!("{i}.jpg")).collect();
        let mut strip = ThumbnailStrip::from_names(Path::new("/tmp"), names, 144, 100);

        let key0 = strip.store_thumbnail(0, image_of(40)).unwrap();
        let key1 = strip.store_thumbnail(1, image_of(40)).unwrap();
        assert_eq!(strip.cache_stats().used_bytes, 80);
        assert_eq!(strip.cache_stats().entries, 2);
        assert_eq!(strip.entry_key(1), Some(key1));

        // Touch 0 so 1 becomes the least recently used entry.
        assert_eq!(strip.cached(0).map(|(key, _)| key), Some(key0));
        let key2 = strip.store_thumbnail(2, image_of(40)).unwrap();
        assert_eq!(strip.cache_stats().used_bytes, 80);
        assert_eq!(strip.cache_stats().evictions, 1);
        assert_eq!(strip.entry_key(0), Some(key0));
        assert_eq!(strip.entry_key(1), None, "LRU entry was evicted");
        assert_eq!(strip.entry_key(2), Some(key2));
        let mut live = strip.live_keys();
        live.sort_unstable();
        assert_eq!(live, vec![key0, key2]);

        // An image larger than the whole quota is refused and leaves the cache untouched.
        assert_eq!(strip.store_thumbnail(3, image_of(101)), None);
        assert_eq!(strip.cache_stats().used_bytes, 80);
        assert_eq!(strip.entry_key(3), None);

        // Replacing an index updates usage and issues a new entry key.
        let key0_new = strip.store_thumbnail(0, image_of(20)).unwrap();
        assert_ne!(key0_new, key0);
        assert_eq!(strip.cache_stats().used_bytes, 60);
        assert_eq!(strip.entry_key(0), Some(key0_new));
        assert!(!strip.live_keys().contains(&key0));

        // Changing the decode target clears stale-size entries.
        assert!(strip.set_thumb_px(288));
        assert_eq!(strip.thumb_px(), 288);
        assert!(strip.cache().is_empty());
        assert_eq!(strip.cache_stats().used_bytes, 0);
        assert!(!strip.set_thumb_px(288));
    }

    #[test]
    fn selection_steps_clamp_and_matches_paths() {
        let dir = Path::new("/photos");
        let names = vec![
            "a.jpg".to_string(),
            "b.png".to_string(),
            "c.jpg".to_string(),
        ];
        let mut strip = ThumbnailStrip::from_names(dir, names, 144, 1024);
        assert_eq!(strip.selected(), None);
        assert!(strip.step_selection(-1));
        assert_eq!(strip.selected(), Some(2));
        assert!(!strip.step_selection(1));
        assert!(strip.select_path(&dir.join("b.png")));
        assert_eq!(strip.selected(), Some(1));
        assert!(!strip.select_path(&dir.join("missing.jpg")));
        assert!(!strip.select(99));
        assert!(strip.step_selection(-1));
        assert_eq!(strip.selected(), Some(0));
        assert!(strip.clear_selection());
        assert_eq!(strip.selected(), None);

        let mut empty = ThumbnailStrip::from_names(dir, Vec::new(), 144, 1024);
        assert!(!empty.step_selection(1));
        assert_eq!(empty.selected(), None);
    }

    /// Acceptance: scrolling 100k entries keeps only a bounded visible window and never
    /// exceeds the thumbnail cache quota.
    #[test]
    fn hundred_thousand_names_scroll_within_the_cache_quota() {
        let names: Vec<String> = (0..100_000).map(|i| format!("{i:06}.jpg")).collect();
        let quota = 12 * 1024 * 1024;
        let mut strip = ThumbnailStrip::from_names(Path::new("/photos"), names, 144, quota);
        let extent = 82.0_f32;
        let viewport = 1440.0_f32;
        let total = strip.len() as f32 * extent;
        let frames = 400;
        let mut decodes = 0_u64;

        for frame in 0..frames {
            let scroll = (total - viewport) * frame as f32 / (frames - 1) as f32;
            let range = strip.visible_range(scroll, viewport, extent, 2);
            assert!(range.len() <= 24, "visible window grew to {}", range.len());
            for index in range {
                if strip.entry_key(index).is_none() {
                    let key = strip
                        .store_thumbnail(index, image_of(144 * 144 * 4))
                        .expect("144 px thumbnail fits the 12 MiB quota");
                    assert!(key > 0);
                    decodes += 1;
                }
            }
            let stats = strip.cache_stats();
            assert!(stats.used_bytes <= quota);
            assert!(stats.entries <= quota / (144 * 144 * 4));
        }
        let stats = strip.cache_stats();
        assert!(stats.evictions > 0, "scrolling must exercise eviction");
        assert!(decodes > 0);
        assert_eq!(stats.quota_bytes, quota);
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;
    use crate::SortMode;

    #[test]
    fn strip_sorts_naturally_and_keeps_selection_on_the_same_image() {
        let dir = std::env::temp_dir().join(format!("peekaboo-strip-sort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["img10.png", "img2.png", "img1.png"] {
            std::fs::write(dir.join(name), b"fake").unwrap();
        }
        let mut strip = ThumbnailStrip::open(&dir, 64, 1024 * 1024).unwrap();
        assert_eq!(
            strip.names(),
            &["img1.png", "img2.png", "img10.png"],
            "strip defaults to natural order"
        );
        strip.select(2);
        let selected = strip.path(2).unwrap();
        let outcome = strip.sort_by_mode(SortMode::NameBytes);
        assert_eq!(outcome.order_id, "peekaboo-sort-v1");
        assert_eq!(
            strip.names(),
            &["img1.png", "img10.png", "img2.png"],
            "raw byte order puts img10 before img2"
        );
        assert_eq!(strip.path(strip.selected().unwrap()), Some(selected));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
