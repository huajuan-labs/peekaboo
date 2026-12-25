//! Bounded path-list caches for scan-scope switching (UX-07).
//!
//! Only sorted path names and enumeration statistics are cached (never decoded
//! pixels or thumbnails). Both caches are strictly bounded by entry count and
//! byte budget, and all callers stay on the local filesystem with no daemon or
//! watcher.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peekaboo_core::{StripScanStats, ThumbnailStrip};

use crate::state::ScanScope;

/// Maximum number of `(folder, scope)` scans kept in memory.
pub const MAX_SCOPE_ENTRIES: usize = 4;
/// Maximum total path-string bytes held by [`ScanCache`].
pub const MAX_SCOPE_BYTES: usize = 2 * 1024 * 1024;
/// How long a Spotlight result is reused before re-running `/usr/bin/mdfind`.
pub const LIBRARY_TTL: Duration = Duration::from_secs(60);
/// Maximum path-string bytes held by [`SpotlightCache`].
pub const MAX_LIBRARY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScanKey {
    pub folder: PathBuf,
    pub scope: u8,
}

impl ScanKey {
    pub fn new(folder: &Path, scope: ScanScope) -> Self {
        Self {
            folder: folder.to_path_buf(),
            scope: match scope {
                ScanScope::Folder => 0,
                ScanScope::Recursive => 1,
                ScanScope::Library => 2,
            },
        }
    }
}

/// Cached sorted path names plus the enumeration stats that produced them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedScan {
    pub names: Vec<String>,
    pub stats: StripScanStats,
}

impl CachedScan {
    pub fn from_strip(strip: &ThumbnailStrip) -> Self {
        Self {
            names: strip.names().to_vec(),
            stats: strip.stats(),
        }
    }

    fn bytes(&self) -> usize {
        self.names
            .iter()
            .map(|name| name.len() + std::mem::size_of::<String>())
            .sum()
    }
}

#[derive(Clone)]
struct ScopeEntry {
    key: ScanKey,
    scan: Arc<CachedScan>,
    bytes: usize,
}

/// LRU cache of enumerated path lists keyed by `(folder, scope)`.
#[derive(Default)]
pub struct ScanCache {
    /// Least-recently-used at the front, most-recently-used at the back.
    entries: VecDeque<ScopeEntry>,
    bytes: usize,
}

impl ScanCache {
    pub fn get(&mut self, key: &ScanKey) -> Option<Arc<CachedScan>> {
        let pos = self.entries.iter().position(|entry| &entry.key == key)?;
        let entry = self.entries.remove(pos)?;
        let scan = Arc::clone(&entry.scan);
        self.entries.push_back(entry);
        Some(scan)
    }

    pub fn insert(&mut self, key: ScanKey, scan: CachedScan) {
        let bytes = scan.bytes();
        if bytes > MAX_SCOPE_BYTES {
            self.entries.clear();
            self.bytes = 0;
            return;
        }
        self.entries.retain(|entry| entry.key != key);
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_SCOPE_ENTRIES || self.bytes + bytes > MAX_SCOPE_BYTES)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(evicted.bytes);
            }
        }
        self.bytes += bytes;
        self.entries.push_back(ScopeEntry {
            key,
            scan: Arc::new(scan),
            bytes,
        });
    }

    /// Rejects stale async results through the shell's `strip_epoch`.
    pub fn insert_if_fresh(
        &mut self,
        key: ScanKey,
        scan: CachedScan,
        epoch: u64,
        current_epoch: u64,
    ) {
        if epoch == current_epoch {
            self.insert(key, scan);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Bounded-TTL cache for Spotlight (`ScanScope::Library`) results.
#[derive(Default)]
pub struct SpotlightCache {
    scan: Option<Arc<CachedScan>>,
    stored_at: Option<Instant>,
    bytes: usize,
}

impl SpotlightCache {
    pub fn get(&self, now: Instant) -> Option<Arc<CachedScan>> {
        let stored_at = self.stored_at?;
        if now.duration_since(stored_at) >= LIBRARY_TTL {
            return None;
        }
        self.scan.as_ref().map(Arc::clone)
    }

    pub fn insert(&mut self, scan: CachedScan, now: Instant) {
        let bytes = scan.bytes();
        if bytes > MAX_LIBRARY_BYTES {
            self.invalidate();
            return;
        }
        self.scan = Some(Arc::new(scan));
        self.stored_at = Some(now);
        self.bytes = bytes;
    }

    /// Explicit refresh action for newly added images.
    pub fn invalidate(&mut self) {
        self.scan = None;
        self.stored_at = None;
        self.bytes = 0;
    }

    pub fn is_valid(&self, now: Instant) -> bool {
        self.get(now).is_some()
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(folder: &str, scope: ScanScope) -> ScanKey {
        ScanKey::new(Path::new(folder), scope)
    }

    fn scan(n: usize) -> CachedScan {
        CachedScan {
            names: (0..n).map(|i| format!("/pics/{i}.jpg")).collect(),
            stats: StripScanStats {
                images: n,
                folders: 1,
                ..StripScanStats::default()
            },
        }
    }

    #[test]
    fn lru_hit_and_eviction() {
        let mut cache = ScanCache::default();
        for i in 0..MAX_SCOPE_ENTRIES {
            cache.insert(key(&format!("/root{i}"), ScanScope::Folder), scan(i + 1));
        }
        assert_eq!(cache.len(), MAX_SCOPE_ENTRIES);
        assert_eq!(
            cache
                .get(&key("/root0", ScanScope::Folder))
                .unwrap()
                .stats
                .images,
            1
        );
        // Touching /root0 makes /root1 the oldest entry.
        cache.insert(key("/root4", ScanScope::Recursive), scan(3));
        assert_eq!(cache.len(), MAX_SCOPE_ENTRIES);
        assert!(cache.get(&key("/root1", ScanScope::Folder)).is_none());
        assert_eq!(
            cache
                .get(&key("/root0", ScanScope::Folder))
                .unwrap()
                .stats
                .images,
            1
        );
        assert_eq!(
            cache
                .get(&key("/root4", ScanScope::Recursive))
                .unwrap()
                .stats
                .images,
            3
        );
    }

    #[test]
    fn scope_and_folder_are_distinct_keys() {
        let mut cache = ScanCache::default();
        cache.insert(key("/root", ScanScope::Folder), scan(1));
        cache.insert(key("/root", ScanScope::Recursive), scan(5));
        assert_eq!(
            cache
                .get(&key("/root", ScanScope::Folder))
                .unwrap()
                .stats
                .images,
            1
        );
        assert_eq!(
            cache
                .get(&key("/root", ScanScope::Recursive))
                .unwrap()
                .stats
                .images,
            5
        );
        assert!(cache.get(&key("/other", ScanScope::Folder)).is_none());
    }

    #[test]
    fn byte_cap_and_stale_epoch_are_respected() {
        let mut cache = ScanCache::default();
        let huge = scan(MAX_SCOPE_BYTES / 24 + 1);
        cache.insert(key("/root", ScanScope::Folder), huge);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes(), 0);

        cache.insert_if_fresh(key("/root", ScanScope::Folder), scan(2), 1, 2);
        assert_eq!(cache.len(), 0, "stale epoch must not pollute the cache");
        cache.insert_if_fresh(key("/root", ScanScope::Folder), scan(2), 3, 3);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn library_ttl_and_explicit_refresh() {
        let mut cache = SpotlightCache::default();
        let now = Instant::now();
        assert!(cache.get(now).is_none());
        cache.insert(scan(10), now);
        assert_eq!(cache.get(now + LIBRARY_TTL / 2).unwrap().stats.images, 10);
        assert!(
            cache
                .get(now + LIBRARY_TTL + Duration::from_secs(1))
                .is_none()
        );
        cache.insert(scan(12), now + LIBRARY_TTL + Duration::from_secs(1));
        assert!(cache.is_valid(now + LIBRARY_TTL + Duration::from_secs(2)));
        cache.invalidate();
        assert!(!cache.is_valid(now + LIBRARY_TTL + Duration::from_secs(2)));
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn library_over_budget_is_rejected() {
        let mut cache = SpotlightCache::default();
        let now = Instant::now();
        cache.insert(scan(4), now);
        cache.insert(scan(MAX_LIBRARY_BYTES / 24 + 1), now);
        assert!(!cache.is_valid(now));
        assert_eq!(cache.bytes(), 0);
    }
}
