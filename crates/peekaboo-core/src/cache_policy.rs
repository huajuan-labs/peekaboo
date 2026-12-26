//! Cache budgets, LRU/TTL eviction and stats/purge across index, thumbnails and tiles (IDX-03).
//!
//! Everything lives under the platform cache directory (`default_cache_root`) and is
//! rebuildable: deleting the whole directory is always safe and never touches source files.
//!
//! Layout:
//!
//! - `index.jsonl` — persistent offline index ([`crate::index`]), cap 64 MiB by default.
//! - `thumbs/*.jpg` — on-disk thumbnails, always JPEG (never PNG), cap 256 MiB by default.
//! - `<key>/` prepared tile entries and `.codec/*` transcoded proxies — cap 512 MiB by
//!   default, additionally expired by TTL and LRU.
//!
//! Eviction is per category, oldest `last_used` (LRU) first; tiles additionally expire
//! entries older than [`CacheBudgets::tile_ttl_secs`]. Enforced after every write so the
//! cache directory never grows past the configured caps.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ingest::{default_cache_root, directory_bytes, entry_last_used};
use crate::thumb::ThumbnailImage;

/// Default cap for the persistent index (`index.jsonl`).
pub const DEFAULT_INDEX_CAP_BYTES: u64 = 64 * 1024 * 1024;
/// Default cap for on-disk JPEG thumbnails (`thumbs/`).
pub const DEFAULT_THUMBS_CAP_BYTES: u64 = 256 * 1024 * 1024;
/// Default cap for prepared tile entries and transcoded codec proxies.
pub const DEFAULT_TILES_CAP_BYTES: u64 = 512 * 1024 * 1024;
/// Default tile entry lifetime (7 days).
pub const DEFAULT_TILE_TTL_SECS: u64 = 7 * 24 * 3600;

/// Directory name for on-disk JPEG thumbnails.
pub const THUMBS_DIR: &str = "thumbs";

/// Schema version of the `cache stats` / `cache purge` JSON output.
pub const CACHE_BUDGET_SCHEMA: u32 = 1;

fn is_false(value: &bool) -> bool {
    !*value
}

fn parse_mib(value: Option<String>) -> Option<u64> {
    let mb = value?.parse::<u64>().ok()?;
    Some(mb.saturating_mul(1024 * 1024))
}

/// Configurable caps and lifetime for each cache category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheBudgets {
    pub index_bytes: u64,
    pub thumbs_bytes: u64,
    pub tiles_bytes: u64,
    pub tile_ttl_secs: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub clear_tiles_on_exit: bool,
}

impl Default for CacheBudgets {
    fn default() -> Self {
        Self {
            index_bytes: DEFAULT_INDEX_CAP_BYTES,
            thumbs_bytes: DEFAULT_THUMBS_CAP_BYTES,
            tiles_bytes: DEFAULT_TILES_CAP_BYTES,
            tile_ttl_secs: DEFAULT_TILE_TTL_SECS,
            clear_tiles_on_exit: false,
        }
    }
}

impl CacheBudgets {
    /// Sum of the three category caps.
    pub fn total_bytes(self) -> u64 {
        self.index_bytes
            .saturating_add(self.thumbs_bytes)
            .saturating_add(self.tiles_bytes)
    }

    /// Builds budgets from defaults, overridden by optional environment variables:
    /// `PEEKABOO_INDEX_CACHE_MIB`, `PEEKABOO_THUMBS_CACHE_MIB`, `PEEKABOO_TILES_CACHE_MIB`,
    /// `PEEKABOO_TILE_TTL_SECS`, `PEEKABOO_CLEAR_TILES_ON_EXIT`.
    pub fn from_env() -> Self {
        Self::from_pairs(|key| std::env::var(key).ok())
    }

    /// Pure form of [`Self::from_env`] for deterministic tests.
    pub fn from_pairs(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut budgets = Self::default();
        if let Some(mb) = parse_mib(lookup("PEEKABOO_INDEX_CACHE_MIB")) {
            budgets.index_bytes = mb;
        }
        if let Some(mb) = parse_mib(lookup("PEEKABOO_THUMBS_CACHE_MIB")) {
            budgets.thumbs_bytes = mb;
        }
        if let Some(mb) = parse_mib(lookup("PEEKABOO_TILES_CACHE_MIB")) {
            budgets.tiles_bytes = mb;
        }
        if let Some(ttl) =
            lookup("PEEKABOO_TILE_TTL_SECS").and_then(|value| value.parse::<u64>().ok())
        {
            budgets.tile_ttl_secs = ttl;
        }
        if let Some(clear) =
            lookup("PEEKABOO_CLEAR_TILES_ON_EXIT").and_then(|value| value.parse::<bool>().ok())
        {
            budgets.clear_tiles_on_exit = clear;
        }
        budgets
    }

    /// Cap for one category.
    pub fn cap_for(self, kind: CacheKind) -> u64 {
        match kind {
            CacheKind::Index => self.index_bytes,
            CacheKind::Thumbs => self.thumbs_bytes,
            CacheKind::Tiles => self.tiles_bytes,
            CacheKind::All => self.total_bytes(),
        }
    }
}

/// Which cache category an operation addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheKind {
    Index,
    Thumbs,
    Tiles,
    All,
}

impl CacheKind {
    /// Parses the CLI `--what` value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "index" => Some(Self::Index),
            "thumbs" | "thumbnails" => Some(Self::Thumbs),
            "tiles" | "tile" => Some(Self::Tiles),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    /// Stable lowercase label used in JSON output.
    pub fn label(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Thumbs => "thumbs",
            Self::Tiles => "tiles",
            Self::All => "all",
        }
    }
}

impl fmt::Display for CacheKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Usage of one cache category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CategoryStats {
    pub bytes: u64,
    pub entries: usize,
    pub cap_bytes: u64,
}

/// Usage of all three cache categories.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CacheStats {
    pub cache_root: String,
    pub index: CategoryStats,
    pub thumbs: CategoryStats,
    pub tiles: CategoryStats,
    pub total_bytes: u64,
    pub clear_tiles_on_exit: bool,
}

impl CacheStats {
    /// Total bytes across all categories.
    pub fn sum_bytes(&self) -> u64 {
        self.index
            .bytes
            .saturating_add(self.thumbs.bytes)
            .saturating_add(self.tiles.bytes)
    }
}

/// Result of a purge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachePurge {
    pub what: CacheKind,
    pub removed: usize,
    pub freed_bytes: u64,
    pub cache_root: String,
}

/// Result of an eviction pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CacheEvictionReport {
    /// Entries removed because they exceeded the tile TTL.
    pub expired: usize,
    /// Entries removed by LRU to stay under a cap.
    pub evicted: usize,
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Index,
    Thumbs,
    Tiles,
}

#[derive(Debug, Clone)]
struct CacheItem {
    path: PathBuf,
    bytes: u64,
    last_used: SystemTime,
    category: Category,
}

/// Collects cache items grouped by category. Hidden `.tmp-*` staging files are counted
/// toward their category so an interrupted write cannot hide disk usage from the cap.
fn collect_items(root: &Path) -> io::Result<Vec<CacheItem>> {
    let mut items = Vec::new();
    if !root.exists() {
        return Ok(items);
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if crate::batch::is_staging_name(&name) {
            // Batch staging files are transient and ignored by cache accounting.
            continue;
        }
        if name == "index.jsonl"
            || name.starts_with("index.jsonl.tmp")
            || name.starts_with(".index.jsonl.tmp")
        {
            if meta.is_file() {
                items.push(CacheItem {
                    path,
                    bytes: meta.len(),
                    last_used: meta.modified().unwrap_or(UNIX_EPOCH),
                    category: Category::Index,
                });
            }
            continue;
        }
        if name == THUMBS_DIR && meta.is_dir() {
            for thumb in fs::read_dir(&path)? {
                let thumb = thumb?;
                if thumb
                    .file_name()
                    .to_str()
                    .is_some_and(crate::batch::is_staging_name)
                {
                    continue;
                }
                let tpath = thumb.path();
                if let Ok(tmeta) = fs::metadata(&tpath)
                    && tmeta.is_file()
                {
                    items.push(CacheItem {
                        path: tpath,
                        bytes: tmeta.len(),
                        last_used: tmeta.modified().unwrap_or(UNIX_EPOCH),
                        category: Category::Thumbs,
                    });
                }
            }
            continue;
        }
        if name == ".codec" && meta.is_dir() {
            for proxy in fs::read_dir(&path)? {
                let proxy = proxy?;
                if proxy
                    .file_name()
                    .to_str()
                    .is_some_and(crate::batch::is_staging_name)
                {
                    continue;
                }
                let ppath = proxy.path();
                if let Ok(pmeta) = fs::metadata(&ppath)
                    && pmeta.is_file()
                {
                    items.push(CacheItem {
                        path: ppath,
                        bytes: pmeta.len(),
                        last_used: pmeta.modified().unwrap_or(UNIX_EPOCH),
                        category: Category::Tiles,
                    });
                }
            }
            continue;
        }
        let (bytes, last_used) = if meta.is_dir() {
            (directory_bytes(&path), entry_last_used(&path))
        } else {
            (meta.len(), meta.modified().unwrap_or(UNIX_EPOCH))
        };
        items.push(CacheItem {
            path,
            bytes,
            last_used,
            category: Category::Tiles,
        });
    }
    Ok(items)
}

fn remove_item(item: &CacheItem, report: &mut CacheEvictionReport) -> io::Result<()> {
    let result = if item.path.is_dir() {
        fs::remove_dir_all(&item.path)
    } else {
        fs::remove_file(&item.path)
    };
    match result {
        Ok(()) => {
            report.freed_bytes = report.freed_bytes.saturating_add(item.bytes);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn category_stats(items: &[CacheItem], category: Category, cap: u64) -> CategoryStats {
    let mut stats = CategoryStats {
        cap_bytes: cap,
        ..CategoryStats::default()
    };
    for item in items {
        if item.category == category {
            stats.bytes = stats.bytes.saturating_add(item.bytes);
            stats.entries += 1;
        }
    }
    stats
}

/// Reports cache usage for all three categories.
pub fn cache_stats(root: &Path, budgets: &CacheBudgets) -> io::Result<CacheStats> {
    let items = collect_items(root)?;
    let index = category_stats(&items, Category::Index, budgets.index_bytes);
    let thumbs = category_stats(&items, Category::Thumbs, budgets.thumbs_bytes);
    let tiles = category_stats(&items, Category::Tiles, budgets.tiles_bytes);
    Ok(CacheStats {
        cache_root: root.display().to_string(),
        index,
        thumbs,
        tiles,
        total_bytes: index
            .bytes
            .saturating_add(thumbs.bytes)
            .saturating_add(tiles.bytes),
        clear_tiles_on_exit: budgets.clear_tiles_on_exit,
    })
}

/// Deletes one category (or all) and returns the number of removed items and freed bytes.
pub fn purge_cache(root: &Path, what: CacheKind) -> io::Result<CachePurge> {
    let items = collect_items(root)?;
    let mut report = CachePurge {
        what,
        removed: 0,
        freed_bytes: 0,
        cache_root: root.display().to_string(),
    };
    for item in items {
        let matches = match what {
            CacheKind::All => true,
            CacheKind::Index => item.category == Category::Index,
            CacheKind::Thumbs => item.category == Category::Thumbs,
            CacheKind::Tiles => item.category == Category::Tiles,
        };
        if !matches {
            continue;
        }
        let mut eviction = CacheEvictionReport::default();
        remove_item(&item, &mut eviction)?;
        report.removed += 1;
        report.freed_bytes = report.freed_bytes.saturating_add(eviction.freed_bytes);
    }
    Ok(report)
}

/// Enforces every category cap plus the tile TTL. Tiles are expired by TTL first, then
/// each category is trimmed by LRU until it fits its cap.
pub fn enforce_budgets(
    root: &Path,
    budgets: &CacheBudgets,
    now: SystemTime,
) -> io::Result<CacheEvictionReport> {
    let items = collect_items(root)?;
    let mut report = CacheEvictionReport::default();
    let ttl = Duration::from_secs(budgets.tile_ttl_secs);
    let mut remaining: Vec<CacheItem> = Vec::with_capacity(items.len());

    for item in items {
        let expired = item.category == Category::Tiles
            && budgets.tile_ttl_secs > 0
            && now
                .duration_since(item.last_used)
                .map(|age| age > ttl)
                .unwrap_or(false);
        if expired {
            remove_item(&item, &mut report)?;
            report.expired += 1;
        } else {
            remaining.push(item);
        }
    }

    for (category, cap) in [
        (Category::Index, budgets.index_bytes),
        (Category::Thumbs, budgets.thumbs_bytes),
        (Category::Tiles, budgets.tiles_bytes),
    ] {
        let mut group: Vec<CacheItem> = remaining
            .iter()
            .filter(|item| item.category == category)
            .cloned()
            .collect();
        let total: u64 = group.iter().map(|item| item.bytes).sum();
        if total <= cap {
            continue;
        }
        // Oldest first (LRU); ties break by path for deterministic eviction.
        group.sort_by(|a, b| {
            a.last_used
                .cmp(&b.last_used)
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut freed = 0u64;
        let mut evicted = 0usize;
        for item in &group {
            if total.saturating_sub(freed) <= cap {
                break;
            }
            remove_item(item, &mut report)?;
            freed = freed.saturating_add(item.bytes);
            evicted += 1;
        }
        report.evicted = report.evicted.saturating_add(evicted);
        let removed_paths: Vec<&PathBuf> = group.iter().take(evicted).map(|i| &i.path).collect();
        remaining.retain(|item| !removed_paths.contains(&&item.path));
    }
    Ok(report)
}

/// Enforces the tile cap and TTL after a tile write, protecting `keep_key` (the entry
/// just published). Uses `max_bytes` so callers can override the tile budget.
pub fn enforce_tiles_budget(
    root: &Path,
    max_bytes: u64,
    tile_ttl_secs: u64,
    now: SystemTime,
    keep_key: Option<&str>,
) -> io::Result<CacheEvictionReport> {
    let items = collect_items(root)?;
    let mut report = CacheEvictionReport::default();
    let ttl = Duration::from_secs(tile_ttl_secs);
    let mut tiles: Vec<CacheItem> = Vec::new();

    for item in items {
        if item.category != Category::Tiles {
            continue;
        }
        let protected = keep_key
            .map(|key| key == item.path.file_name().and_then(|n| n.to_str()).unwrap_or(""))
            .unwrap_or(false);
        let expired = !protected
            && tile_ttl_secs > 0
            && now
                .duration_since(item.last_used)
                .map(|age| age > ttl)
                .unwrap_or(false);
        if expired {
            remove_item(&item, &mut report)?;
            report.expired += 1;
        } else {
            tiles.push(item);
        }
    }
    let total: u64 = tiles.iter().map(|item| item.bytes).sum();
    if total > max_bytes {
        tiles.sort_by(|a, b| {
            a.last_used
                .cmp(&b.last_used)
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut freed = 0u64;
        for item in &tiles {
            if total.saturating_sub(freed) <= max_bytes {
                break;
            }
            let protected = keep_key
                .map(|key| key == item.path.file_name().and_then(|n| n.to_str()).unwrap_or(""))
                .unwrap_or(false);
            if protected {
                continue;
            }
            remove_item(item, &mut report)?;
            freed = freed.saturating_add(item.bytes);
            report.evicted += 1;
        }
    }
    Ok(report)
}

/// Safe filename for a thumbnail key: alphanumeric, `-` and `_` only.
pub fn safe_thumb_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len().min(64));
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if out.len() >= 64 {
            break;
        }
    }
    if out.is_empty() {
        out.push_str("thumb");
    }
    out
}

/// Path of the on-disk JPEG thumbnail for `key`.
pub fn disk_thumbnail_path(root: &Path, key: &str) -> PathBuf {
    root.join(THUMBS_DIR)
        .join(format!("{}.jpg", safe_thumb_key(key)))
}

/// Writes a bounded JPEG thumbnail (never PNG), then enforces the thumbnail cap.
pub fn write_disk_thumbnail(
    root: &Path,
    key: &str,
    image: &ThumbnailImage,
    budgets: &CacheBudgets,
) -> io::Result<PathBuf> {
    let dir = root.join(THUMBS_DIR);
    fs::create_dir_all(&dir)?;
    let path = disk_thumbnail_path(root, key);
    let rgba = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "thumbnail pixel size mismatch")
        })?;
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
    let mut cursor = io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, 82)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ColorType::Rgb8.into(),
        )
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
    // Atomic temp + rename so an interrupted write never leaves a truncated JPEG.
    let temp = dir.join(format!(".tmp-{}.jpg", safe_thumb_key(key)));
    fs::write(&temp, cursor.into_inner())?;
    fs::rename(&temp, &path)?;
    let _ = enforce_budgets(root, budgets, SystemTime::now())?;
    Ok(path)
}

/// Resolves the platform cache root (respecting `PEEKABOO_CACHE_DIR`).
pub fn cache_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    default_cache_root()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn test_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-cp-{tag}-{}-{stamp}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path, bytes: usize, age: Duration) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, vec![7u8; bytes]).unwrap();
        let when = SystemTime::now() - age;
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(when).unwrap();
    }

    fn with_age(path: &Path, age: Duration) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    #[test]
    fn defaults_match_documented_caps_and_parse() {
        let b = CacheBudgets::default();
        assert_eq!(b.index_bytes, 64 * 1024 * 1024);
        assert_eq!(b.thumbs_bytes, 256 * 1024 * 1024);
        assert_eq!(b.tiles_bytes, 512 * 1024 * 1024);
        assert_eq!(b.total_bytes(), 832 * 1024 * 1024);
        assert!(!b.clear_tiles_on_exit);
        assert_eq!(CacheKind::parse("thumbs"), Some(CacheKind::Thumbs));
        assert_eq!(CacheKind::parse("tiles"), Some(CacheKind::Tiles));
        assert_eq!(CacheKind::parse("index"), Some(CacheKind::Index));
        assert_eq!(CacheKind::parse("all"), Some(CacheKind::All));
        assert_eq!(CacheKind::parse("whatever"), None);
    }

    #[test]
    fn budgets_can_be_configured_from_env_pairs() {
        let b = CacheBudgets::from_pairs(|key| match key {
            "PEEKABOO_INDEX_CACHE_MIB" => Some("8".into()),
            "PEEKABOO_THUMBS_CACHE_MIB" => Some("16".into()),
            "PEEKABOO_TILES_CACHE_MIB" => Some("32".into()),
            "PEEKABOO_TILE_TTL_SECS" => Some("120".into()),
            "PEEKABOO_CLEAR_TILES_ON_EXIT" => Some("true".into()),
            _ => None,
        });
        assert_eq!(b.index_bytes, 8 * 1024 * 1024);
        assert_eq!(b.thumbs_bytes, 16 * 1024 * 1024);
        assert_eq!(b.tiles_bytes, 32 * 1024 * 1024);
        assert_eq!(b.tile_ttl_secs, 120);
        assert!(b.clear_tiles_on_exit);
        let ignored = CacheBudgets::from_pairs(|key| match key {
            "PEEKABOO_TILES_CACHE_MIB" => Some("garbage".into()),
            _ => None,
        });
        assert_eq!(ignored.tiles_bytes, DEFAULT_TILES_CAP_BYTES);
    }

    #[test]
    fn stats_categorise_index_thumbs_and_tiles() {
        let dir = test_dir("stats");
        touch(&dir.join("index.jsonl"), 30, Duration::from_secs(1));
        touch(
            &dir.join("thumbs").join("a.jpg"),
            100,
            Duration::from_secs(1),
        );
        touch(
            &dir.join("tile1").join("tile_0_0.rgba"),
            200,
            Duration::from_secs(1),
        );
        touch(
            &dir.join(".codec").join("abc.png"),
            50,
            Duration::from_secs(1),
        );
        let stats = cache_stats(&dir, &CacheBudgets::default()).unwrap();
        assert_eq!(stats.index.bytes, 30);
        assert_eq!(stats.index.entries, 1);
        assert_eq!(stats.thumbs.bytes, 100);
        assert_eq!(stats.thumbs.entries, 1);
        assert_eq!(stats.tiles.bytes, 250);
        assert_eq!(stats.tiles.entries, 2);
        assert_eq!(stats.sum_bytes(), 380);
        assert_eq!(stats.total_bytes, 380);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn synthetic_overflow_of_each_cache_stays_within_its_cap() {
        let dir = test_dir("cap");
        let budgets = CacheBudgets {
            index_bytes: 40,
            thumbs_bytes: 60,
            tiles_bytes: 100,
            tile_ttl_secs: 0,
            clear_tiles_on_exit: false,
        };
        touch(&dir.join("index.jsonl"), 90, Duration::from_secs(0));
        for i in 0..4 {
            touch(
                &dir.join("thumbs").join(format!("t{i}.jpg")),
                30,
                Duration::from_secs(4 - i),
            );
            touch(
                &dir.join(format!("entry{i}")).join("tile_0_0.rgba"),
                45,
                Duration::from_secs(4 - i),
            );
        }
        let report = enforce_budgets(&dir, &budgets, SystemTime::now()).unwrap();
        assert_eq!(report.evicted, 5);
        let stats = cache_stats(&dir, &budgets).unwrap();
        assert!(stats.index.bytes <= budgets.index_bytes);
        assert!(stats.thumbs.bytes <= budgets.thumbs_bytes);
        assert!(stats.tiles.bytes <= budgets.tiles_bytes);
        assert!(stats.total_bytes <= budgets.total_bytes());
        assert_eq!(
            stats.index.entries, 0,
            "a single over-cap index cannot be partially kept"
        );
        assert_eq!(stats.thumbs.entries, 2);
        assert_eq!(stats.tiles.entries, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tiles_expire_by_ttl_and_keep_key_survives() {
        let dir = test_dir("ttl");
        let old = dir.join("old_entry");
        let fresh = dir.join("fresh_entry");
        touch(&old.join("tile_0_0.rgba"), 20, Duration::from_secs(900));
        touch(&fresh.join("tile_0_0.rgba"), 20, Duration::from_secs(1));
        let report =
            enforce_tiles_budget(&dir, 1000, 60, SystemTime::now(), Some("fresh_entry")).unwrap();
        assert_eq!(report.expired, 1);
        assert!(!old.exists());
        assert!(fresh.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_targets_only_requested_category() {
        let dir = test_dir("purge");
        touch(&dir.join("index.jsonl"), 30, Duration::from_secs(1));
        touch(
            &dir.join("thumbs").join("a.jpg"),
            100,
            Duration::from_secs(1),
        );
        touch(
            &dir.join("entry1").join("tile_0_0.rgba"),
            200,
            Duration::from_secs(1),
        );
        let report = purge_cache(&dir, CacheKind::Thumbs).unwrap();
        assert_eq!(report.removed, 1);
        assert_eq!(report.freed_bytes, 100);
        assert!(dir.join("index.jsonl").exists());
        assert!(dir.join("entry1").exists());
        let report = purge_cache(&dir, CacheKind::All).unwrap();
        assert_eq!(report.removed, 2);
        assert_eq!(report.freed_bytes, 230);
        let stats = cache_stats(&dir, &CacheBudgets::default()).unwrap();
        assert_eq!(stats.total_bytes, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_thumbnails_are_jpeg_and_obey_cap() {
        let dir = test_dir("jpg");
        let budgets = CacheBudgets {
            thumbs_bytes: 4000,
            ..CacheBudgets::default()
        };
        let image = ThumbnailImage {
            width: 16,
            height: 16,
            rgba: vec![120u8; 16 * 16 * 4],
        };
        let path = write_disk_thumbnail(&dir, "../escape", &image, &budgets).unwrap();
        assert!(path.extension().is_some_and(|ext| ext == "jpg"));
        assert!(path.starts_with(dir.join(THUMBS_DIR)));
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xd8], "on-disk thumbnail must be JPEG");
        assert!(!bytes.windows(4).any(|w| w == b"\x89PNG"));
        for _ in 0..30 {
            let _ = write_disk_thumbnail(&dir, "escape", &image, &budgets).unwrap();
        }
        let stats = cache_stats(&dir, &budgets).unwrap();
        assert!(stats.thumbs.bytes <= budgets.thumbs_bytes);
        assert!(stats.thumbs.entries <= 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mtime_aging_is_observed_by_lru_order() {
        let dir = test_dir("lru");
        let old = dir.join(THUMBS_DIR).join("old.jpg");
        let new = dir.join(THUMBS_DIR).join("new.jpg");
        touch(&old, 50, Duration::from_secs(100));
        touch(&new, 50, Duration::from_secs(1));
        with_age(&new, Duration::from_secs(1));
        let budgets = CacheBudgets {
            thumbs_bytes: 60,
            ..CacheBudgets::default()
        };
        let _ = enforce_budgets(&dir, &budgets, SystemTime::now()).unwrap();
        assert!(!old.exists());
        assert!(new.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_stats_ignore_batch_staging_files() {
        let dir = test_dir("staging-ignore");
        let staged = dir.join(".peekaboo-tmp-00000000-0000-4000-8000-000000000001.jpg");
        fs::write(&staged, vec![1u8; 32]).unwrap();
        let budgets = CacheBudgets::default();
        let stats = cache_stats(&dir, &budgets).unwrap();
        assert_eq!(
            stats.total_bytes, 0,
            "batch staging files are ignored by cache accounting"
        );
        assert_eq!(stats.tiles.entries, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
