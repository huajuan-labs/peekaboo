//! Memory quota manager: enforces the lean / default / roomy profile caps.
//!
//! Every large allocation (framebuffer, tile cache, decode buffers, thumbnail cache, ...)
//! is reserved against a [`Category`] cap and the profile total. A reservation is an RAII
//! guard: dropping it releases the bytes. Exceeding a cap returns [`QuotaError`] so the
//! caller can evict (LRU) or refuse — the manager never lets usage exceed a cap and never
//! swaps.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;

use crate::{Budget, Profile};

const MB: usize = 1024 * 1024;

/// Categories of large allocations accounted by the quota manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    UiShell,
    Framebuffer,
    TileCache,
    DecodeBuffers,
    ThumbnailCache,
    Misc,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::UiShell,
        Category::Framebuffer,
        Category::TileCache,
        Category::DecodeBuffers,
        Category::ThumbnailCache,
        Category::Misc,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Category::UiShell => "ui_shell",
            Category::Framebuffer => "framebuffer",
            Category::TileCache => "tile_cache",
            Category::DecodeBuffers => "decode_buffers",
            Category::ThumbnailCache => "thumbnail_cache",
            Category::Misc => "misc",
        }
    }

    fn index(self) -> usize {
        match self {
            Category::UiShell => 0,
            Category::Framebuffer => 1,
            Category::TileCache => 2,
            Category::DecodeBuffers => 3,
            Category::ThumbnailCache => 4,
            Category::Misc => 5,
        }
    }

    fn cap_mb(self, budget: &Budget) -> u32 {
        match self {
            Category::UiShell => budget.ui_shell_mb,
            Category::Framebuffer => budget.framebuffer_mb,
            Category::TileCache => budget.tile_cache_mb,
            Category::DecodeBuffers => budget.decode_buffers_mb,
            Category::ThumbnailCache => budget.thumbnail_cache_mb,
            Category::Misc => budget.misc_mb,
        }
    }
}

/// Why a reservation was refused. Usage is unchanged when this is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuotaError {
    /// The category cap would be exceeded.
    CategoryCap {
        category: Category,
        requested: usize,
        used: usize,
        cap: usize,
    },
    /// The profile total would be exceeded.
    ProfileTotal {
        requested: usize,
        used: usize,
        cap: usize,
    },
}

impl fmt::Display for QuotaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuotaError::CategoryCap {
                category,
                requested,
                used,
                cap,
            } => write!(
                f,
                "{} cap exceeded: {used} used + {requested} requested > {cap} bytes",
                category.name()
            ),
            QuotaError::ProfileTotal {
                requested,
                used,
                cap,
            } => write!(
                f,
                "profile total exceeded: {used} used + {requested} requested > {cap} bytes"
            ),
        }
    }
}

impl std::error::Error for QuotaError {}

#[derive(Debug)]
struct Ledger {
    profile: Profile,
    budget: Budget,
    used: [usize; 6],
}

impl Ledger {
    fn cap_bytes(&self, category: Category) -> usize {
        category.cap_mb(&self.budget) as usize * MB
    }

    fn total_cap_bytes(&self) -> usize {
        self.budget.total_mb as usize * MB
    }

    fn used_total(&self) -> usize {
        self.used.iter().sum()
    }

    fn check(&self, category: Category, bytes: usize) -> Result<(), QuotaError> {
        let cap = self.cap_bytes(category);
        let used = self.used[category.index()];
        if used.saturating_add(bytes) > cap {
            return Err(QuotaError::CategoryCap {
                category,
                requested: bytes,
                used,
                cap,
            });
        }
        let total_used = self.used_total();
        let total_cap = self.total_cap_bytes();
        if total_used.saturating_add(bytes) > total_cap {
            return Err(QuotaError::ProfileTotal {
                requested: bytes,
                used: total_used,
                cap: total_cap,
            });
        }
        Ok(())
    }
}

/// Memory quota manager for one profile. Cheap to clone; clones share the same ledger.
#[derive(Debug)]
pub struct QuotaManager {
    inner: Arc<Mutex<Ledger>>,
}

fn lock_ledger(inner: &Arc<Mutex<Ledger>>) -> MutexGuard<'_, Ledger> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl QuotaManager {
    pub fn new(profile: Profile) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Ledger {
                profile,
                budget: Budget::for_profile(profile),
                used: [0; 6],
            })),
        }
    }

    pub fn profile(&self) -> Profile {
        lock_ledger(&self.inner).profile
    }

    pub fn budget(&self) -> Budget {
        lock_ledger(&self.inner).budget.clone()
    }

    /// Category cap in bytes.
    pub fn cap_bytes(&self, category: Category) -> usize {
        lock_ledger(&self.inner).cap_bytes(category)
    }

    /// Profile total cap in bytes.
    pub fn total_cap_bytes(&self) -> usize {
        lock_ledger(&self.inner).total_cap_bytes()
    }

    pub fn used_bytes(&self, category: Category) -> usize {
        lock_ledger(&self.inner).used[category.index()]
    }

    pub fn used_total_bytes(&self) -> usize {
        lock_ledger(&self.inner).used_total()
    }

    pub fn remaining_bytes(&self, category: Category) -> usize {
        self.cap_bytes(category)
            .saturating_sub(self.used_bytes(category))
    }

    /// Checks whether `bytes` could be reserved in `category` right now, without reserving.
    pub fn check(&self, category: Category, bytes: usize) -> Result<(), QuotaError> {
        lock_ledger(&self.inner).check(category, bytes)
    }

    /// Quota to hand to a tile cache: the profile's `tile_cache` cap in bytes.
    pub fn tile_cache_quota(&self) -> usize {
        self.cap_bytes(Category::TileCache)
    }

    /// Reserves `bytes` in `category`. On success the returned guard owns the accounting;
    /// dropping it releases the bytes.
    ///
    /// # Errors
    /// [`QuotaError`] when the category cap or the profile total would be exceeded.
    pub fn reserve(&self, category: Category, bytes: usize) -> Result<Reservation, QuotaError> {
        let mut ledger = lock_ledger(&self.inner);
        ledger.check(category, bytes)?;
        ledger.used[category.index()] += bytes;
        drop(ledger);
        Ok(Reservation {
            inner: Arc::clone(&self.inner),
            category,
            bytes,
        })
    }
}

impl Clone for QuotaManager {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// RAII accounting guard returned by [`QuotaManager::reserve`].
#[derive(Debug)]
pub struct Reservation {
    inner: Arc<Mutex<Ledger>>,
    category: Category,
    bytes: usize,
}

impl Reservation {
    pub fn category(&self) -> Category {
        self.category
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Grows or shrinks the reservation (e.g. framebuffer resize). On error the reservation
    /// keeps its previous size and usage is unchanged.
    ///
    /// # Errors
    /// [`QuotaError`] when the new size would exceed a cap.
    pub fn resize(&mut self, new_bytes: usize) -> Result<(), QuotaError> {
        let mut ledger = lock_ledger(&self.inner);
        let idx = self.category.index();
        let previous_used = ledger.used[idx];
        ledger.used[idx] = previous_used - self.bytes;
        match ledger.check(self.category, new_bytes) {
            Ok(()) => {
                ledger.used[idx] += new_bytes;
                self.bytes = new_bytes;
                Ok(())
            }
            Err(err) => {
                ledger.used[idx] = previous_used;
                Err(err)
            }
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut ledger = lock_ledger(&self.inner);
        let idx = self.category.index();
        ledger.used[idx] = ledger.used[idx].saturating_sub(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{RegionDecoder, TileCache, TileGrid};

    #[test]
    fn profiles_have_consistent_caps() {
        for (profile, total) in [
            (Profile::Lean, 96),
            (Profile::Default, 140),
            (Profile::Roomy, 256),
        ] {
            let b = Budget::for_profile(profile);
            assert_eq!(b.profile, profile.name());
            assert_eq!(b.total_mb, total);
            assert_eq!(
                b.ui_shell_mb
                    + b.framebuffer_mb
                    + b.tile_cache_mb
                    + b.decode_buffers_mb
                    + b.thumbnail_cache_mb
                    + b.misc_mb,
                b.total_mb,
                "components of {:?} must sum to total_mb",
                profile
            );
            assert!(
                b.note.contains("Enforced"),
                "budget note must say it is enforced"
            );
        }
        assert!(
            Budget::for_profile(Profile::Lean).total_mb
                < Budget::for_profile(Profile::Default).total_mb
        );
        assert!(
            Budget::for_profile(Profile::Default).total_mb
                < Budget::for_profile(Profile::Roomy).total_mb
        );
        assert_eq!(Profile::parse("lean"), Some(Profile::Lean));
        assert_eq!(Profile::parse("default"), Some(Profile::Default));
        assert_eq!(Profile::parse("roomy"), Some(Profile::Roomy));
        assert_eq!(Profile::parse("huge"), None);
    }

    #[test]
    fn manager_reports_the_profile_caps_in_bytes() {
        let qm = QuotaManager::new(Profile::Default);
        assert_eq!(qm.profile(), Profile::Default);
        assert_eq!(qm.cap_bytes(Category::Framebuffer), 12 * MB);
        assert_eq!(qm.cap_bytes(Category::TileCache), 48 * MB);
        assert_eq!(qm.total_cap_bytes(), 140 * MB);
        for c in Category::ALL {
            assert_eq!(qm.cap_bytes(c), c.cap_mb(&qm.budget()) as usize * MB);
            assert_eq!(qm.used_bytes(c), 0);
            assert_eq!(qm.remaining_bytes(c), qm.cap_bytes(c));
        }
    }

    #[test]
    fn reserve_accounts_per_category_and_releases_on_drop() {
        let qm = QuotaManager::new(Profile::Default);
        let fb = qm.reserve(Category::Framebuffer, 10 * MB).unwrap();
        assert_eq!(fb.category(), Category::Framebuffer);
        assert_eq!(fb.bytes(), 10 * MB);
        assert_eq!(qm.used_bytes(Category::Framebuffer), 10 * MB);
        assert_eq!(qm.used_total_bytes(), 10 * MB);
        assert_eq!(qm.remaining_bytes(Category::Framebuffer), 2 * MB);

        let cache = qm.reserve(Category::TileCache, 48 * MB).unwrap();
        assert_eq!(qm.used_bytes(Category::TileCache), 48 * MB);
        assert_eq!(qm.used_total_bytes(), 58 * MB);

        // One byte over the tile-cache cap is refused and leaves usage unchanged.
        let err = qm.reserve(Category::TileCache, 1).unwrap_err();
        assert!(matches!(
            err,
            QuotaError::CategoryCap {
                category: Category::TileCache,
                requested: 1,
                ..
            }
        ));
        assert_eq!(qm.used_bytes(Category::TileCache), 48 * MB);

        drop(fb);
        assert_eq!(qm.used_bytes(Category::Framebuffer), 0);
        assert_eq!(qm.used_total_bytes(), 48 * MB);
        drop(cache);
        assert_eq!(qm.used_total_bytes(), 0);
    }

    #[test]
    fn reservation_resize_enforces_caps_and_keeps_state_on_failure() {
        let qm = QuotaManager::new(Profile::Lean); // framebuffer cap 8 MB
        let mut fb = qm.reserve(Category::Framebuffer, 6 * MB).unwrap();
        fb.resize(8 * MB).unwrap();
        assert_eq!(fb.bytes(), 8 * MB);
        assert_eq!(qm.used_bytes(Category::Framebuffer), 8 * MB);

        let err = fb.resize(9 * MB).unwrap_err();
        assert!(matches!(err, QuotaError::CategoryCap { .. }));
        assert_eq!(fb.bytes(), 8 * MB, "failed resize keeps the old size");
        assert_eq!(qm.used_bytes(Category::Framebuffer), 8 * MB);

        fb.resize(2 * MB).unwrap();
        assert_eq!(qm.used_bytes(Category::Framebuffer), 2 * MB);
        drop(fb);
        assert_eq!(qm.used_total_bytes(), 0);
    }

    #[test]
    fn clones_share_one_ledger() {
        let qm = QuotaManager::new(Profile::Default);
        let clone = qm.clone();
        let r = clone.reserve(Category::DecodeBuffers, 4 * MB).unwrap();
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), 4 * MB);
        assert_eq!(qm.used_total_bytes(), 4 * MB);
        drop(r);
        assert_eq!(qm.used_bytes(Category::DecodeBuffers), 0);
    }

    #[test]
    fn tile_cache_quota_comes_from_the_profile() {
        let grid = TileGrid::new(1024, 1024, 512);
        let decoder = RegionDecoder::new(1024, 1024, vec![0; 1024 * 1024 * 4]).unwrap();
        for (profile, mb) in [
            (Profile::Lean, 32),
            (Profile::Default, 48),
            (Profile::Roomy, 96),
        ] {
            let qm = QuotaManager::new(profile);
            let quota = qm.tile_cache_quota();
            assert_eq!(quota, mb * MB);
            // The cache built from the profile quota never exceeds it.
            let cache = TileCache::new(grid, decoder.clone(), quota);
            assert_eq!(cache.quota_bytes(), quota);
            let res = qm.reserve(Category::TileCache, quota).unwrap();
            assert_eq!(qm.used_bytes(Category::TileCache), quota);
            assert_eq!(qm.remaining_bytes(Category::TileCache), 0);
            drop(res);
        }
    }

    #[test]
    fn all_categories_together_never_exceed_the_profile_total() {
        let qm = QuotaManager::new(Profile::Default);
        let mut guards = Vec::new();
        for c in Category::ALL {
            guards.push(qm.reserve(c, qm.cap_bytes(c)).unwrap());
        }
        assert_eq!(qm.used_total_bytes(), qm.total_cap_bytes());
        for c in Category::ALL {
            assert_eq!(qm.remaining_bytes(c), 0);
            assert!(qm.check(c, 1).is_err());
        }
        drop(guards);
        assert_eq!(qm.used_total_bytes(), 0);
    }
}
