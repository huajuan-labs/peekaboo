//! Layered neighbour-image prefetch policy and dedicated quota bucket (M1-34).
//!
//! Tier L0 reads neighbour metadata from the index at zero decode cost. Tier L1 decodes a
//! reduced preview (longest edge <= [`PREFETCH_PREVIEW_MAX_EDGE`]) for up to two neighbours
//! in the direction of travel into a dedicated [`PrefetchBucket`]; Tier L2 warms the ingest
//! disk cache for the immediate +/-1 neighbours without holding extra decoded images in
//! memory. The bucket has its own profile cap and never touches [`crate::QuotaManager`], so
//! it cannot evict tile-cache, framebuffer, thumbnail or decode-buffer reservations and can
//! be reclaimed in one step by the viewer.
//!
//! This module is pure policy and accounting: no threads, no windowing, no decoding.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{Index, L1Entry, Profile, ThumbnailImage};

/// Longest edge of an L1 reduced preview.
pub const PREFETCH_PREVIEW_MAX_EDGE: u32 = 1024;
/// Dwell time before L1 previews are requested.
pub const L1_DWELL: Duration = Duration::from_millis(150);
/// Dwell time before L2 ingest-cache warming is requested.
pub const L2_DWELL: Duration = Duration::from_millis(400);
/// Maximum neighbours decoded in the direction of travel by L1.
pub const L1_MAX_NEIGHBOURS: usize = 2;

/// Direction of travel through an ordered folder strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TravelDirection {
    Forward,
    Backward,
}

impl TravelDirection {
    pub fn step(self) -> isize {
        match self {
            TravelDirection::Forward => 1,
            TravelDirection::Backward => -1,
        }
    }

    pub fn from_delta(delta: isize) -> Option<Self> {
        match delta.signum() {
            1 => Some(TravelDirection::Forward),
            -1 => Some(TravelDirection::Backward),
            _ => None,
        }
    }
}

/// Prefetch tier names for diagnostics and docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefetchTier {
    L0,
    L1,
    L2,
}

/// Policy for one profile plus the one-click low-data switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefetchPolicy {
    pub enabled: bool,
    pub bucket_mb: u32,
    pub l1_dwell: Duration,
    pub l2_dwell: Duration,
}

impl PrefetchPolicy {
    /// Dedicated prefetch bucket caps: lean 4 MB / default 12 MB / roomy 24 MB.
    pub fn for_profile(profile: Profile) -> Self {
        let bucket_mb = match profile {
            Profile::Lean => 4,
            Profile::Default => 12,
            Profile::Roomy => 24,
        };
        Self {
            enabled: true,
            bucket_mb,
            l1_dwell: L1_DWELL,
            l2_dwell: L2_DWELL,
        }
    }

    /// One-click low-data preset: disables all prefetch tiers and frees the bucket.
    pub fn low_data() -> Self {
        Self {
            enabled: false,
            bucket_mb: 0,
            l1_dwell: L1_DWELL,
            l2_dwell: L2_DWELL,
        }
    }

    pub fn bucket_bytes(&self) -> usize {
        self.bucket_mb as usize * 1024 * 1024
    }
}

/// L0: neighbour metadata from the index, with no pixel decode.
pub fn l0_metadata<'a>(index: &'a Index, path: &Path) -> Option<&'a L1Entry> {
    index.get(path).and_then(|record| record.l1.as_ref())
}

/// Pure prefetch plan for a dwell period.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrefetchPlan {
    pub epoch: u64,
    /// Reduced previews to decode into the dedicated bucket (<= 2, travel direction).
    pub l1: Vec<PathBuf>,
    /// Immediate +/-1 neighbours whose ingest disk cache should be warmed.
    pub l2: Vec<PathBuf>,
}

impl PrefetchPlan {
    pub fn is_empty(&self) -> bool {
        self.l1.is_empty() && self.l2.is_empty()
    }
}

/// Builds a pure prefetch plan from an ordered neighbour list, current path, travel
/// direction and dwell duration. `resident` reports paths already decoded in the bucket
/// (or the currently open image), so completed work is never repeated.
pub fn plan_prefetch(
    ordered: &[PathBuf],
    current: Option<&Path>,
    direction: Option<TravelDirection>,
    dwell: Duration,
    policy: &PrefetchPolicy,
    resident: &impl Fn(&Path) -> bool,
    epoch: u64,
) -> PrefetchPlan {
    let mut plan = PrefetchPlan {
        epoch,
        ..PrefetchPlan::default()
    };
    if !policy.enabled || ordered.is_empty() {
        return plan;
    }
    let current_index = current.and_then(|path| ordered.iter().position(|item| item == path));
    if dwell >= policy.l1_dwell
        && let (Some(center), Some(direction)) = (current_index, direction)
    {
        let step = direction.step();
        let mut offset: isize = 1;
        while plan.l1.len() < L1_MAX_NEIGHBOURS {
            let Some(index) = center.checked_add_signed(offset * step) else {
                break;
            };
            let Some(path) = ordered.get(index) else {
                break;
            };
            if !resident(path) {
                plan.l1.push(path.clone());
            }
            offset += 1;
        }
    }
    if dwell >= policy.l2_dwell
        && let Some(center) = current_index
    {
        for index in [center.checked_sub(1), center.checked_add(1)]
            .into_iter()
            .flatten()
        {
            let Some(path) = ordered.get(index) else {
                continue;
            };
            if !resident(path) && !plan.l1.contains(path) {
                plan.l2.push(path.clone());
            }
        }
    }
    plan
}

/// Outcome of inserting a decoded preview into the bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketInsert {
    Stored,
    /// Even an empty bucket cannot hold this preview; no other entries were evicted.
    TooLarge,
}

/// Dedicated, bounded LRU of decoded L1 previews.
///
/// It is intentionally independent of `QuotaManager`: every byte spent here comes from
/// `PrefetchPolicy::bucket_bytes`, and `reclaim_all` drops the entire bucket in one step.
#[derive(Debug, Default)]
pub struct PrefetchBucket {
    cap_bytes: usize,
    used_bytes: usize,
    entries: HashMap<PathBuf, (ThumbnailImage, u64)>,
    order: BTreeMap<u64, PathBuf>,
    tick: u64,
}

impl PrefetchBucket {
    pub fn new(cap_bytes: usize) -> Self {
        Self {
            cap_bytes,
            ..Self::default()
        }
    }

    pub fn cap_bytes(&self) -> usize {
        self.cap_bytes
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

    /// True when `path` has a resident preview, without touching its LRU position.
    pub fn contains(&self, path: &Path) -> bool {
        self.entries.contains_key(path)
    }

    /// Returns a resident preview and refreshes its LRU position.
    pub fn get(&mut self, path: &Path) -> Option<&ThumbnailImage> {
        let &tick = &self.entries.get(path)?.1;
        self.order.remove(&tick);
        self.tick += 1;
        self.order.insert(self.tick, path.to_path_buf());
        self.entries.get(path).map(|(image, _)| image)
    }

    /// Inserts a preview, evicting only least-recently-used entries from this bucket until
    /// it fits. Returns [`BucketInsert::TooLarge`] without touching existing entries when
    /// the preview alone exceeds the cap.
    pub fn insert(&mut self, path: PathBuf, image: ThumbnailImage) -> BucketInsert {
        let bytes = image.bytes();
        if bytes > self.cap_bytes {
            return BucketInsert::TooLarge;
        }
        if let Some((old_image, old_tick)) = self.entries.remove(&path) {
            self.order.remove(&old_tick);
            self.used_bytes = self.used_bytes.saturating_sub(old_image.bytes());
        }
        while self.used_bytes + bytes > self.cap_bytes {
            let Some((_old_tick, old_path)) = self.order.pop_first() else {
                break;
            };
            if let Some((removed, _)) = self.entries.remove(&old_path) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.bytes());
            }
        }
        self.tick += 1;
        let tick = self.tick;
        self.used_bytes += bytes;
        self.order.insert(tick, path.clone());
        self.entries.insert(path, (image, tick));
        debug_assert!(self.used_bytes <= self.cap_bytes);
        BucketInsert::Stored
    }

    /// Drops every resident preview in one step and returns the reclaimed byte count.
    pub fn reclaim_all(&mut self) -> usize {
        let reclaimed = self.used_bytes;
        self.entries.clear();
        self.order.clear();
        self.used_bytes = 0;
        reclaimed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::{Category, QuotaManager};

    fn preview(fill: u8) -> ThumbnailImage {
        ThumbnailImage {
            width: 2,
            height: 2,
            rgba: vec![fill; 16],
        }
    }

    #[test]
    fn policy_caps_match_profiles_and_low_data_disables_prefetch() {
        assert_eq!(PrefetchPolicy::for_profile(Profile::Lean).bucket_mb, 4);
        assert_eq!(PrefetchPolicy::for_profile(Profile::Default).bucket_mb, 12);
        assert_eq!(PrefetchPolicy::for_profile(Profile::Roomy).bucket_mb, 24);
        let low = PrefetchPolicy::low_data();
        assert!(!low.enabled);
        assert_eq!(low.bucket_bytes(), 0);
        assert_eq!(L1_DWELL, Duration::from_millis(150));
        assert_eq!(L2_DWELL, Duration::from_millis(400));
        assert_eq!(PREFETCH_PREVIEW_MAX_EDGE, 1024);
    }

    #[test]
    fn plan_respects_dwell_direction_limit_and_resident_entries() {
        let paths: Vec<PathBuf> = (0..6).map(|i| PathBuf::from(format!("{i}.png"))).collect();
        let policy = PrefetchPolicy::for_profile(Profile::Lean);
        let resident = |path: &Path| path == Path::new("3.png");

        // Before 150 ms nothing runs.
        assert!(
            plan_prefetch(
                &paths,
                Some(&paths[2]),
                Some(TravelDirection::Forward),
                Duration::from_millis(149),
                &policy,
                &resident,
                7,
            )
            .is_empty()
        );

        // 150 ms: up to two forward neighbours, skipping resident entries.
        let l1 = plan_prefetch(
            &paths,
            Some(&paths[2]),
            Some(TravelDirection::Forward),
            L1_DWELL,
            &policy,
            &resident,
            7,
        );
        assert_eq!(l1.epoch, 7);
        assert_eq!(l1.l1, vec![paths[4].clone(), paths[5].clone()]);
        assert!(l1.l2.is_empty());

        let back = plan_prefetch(
            &paths,
            Some(&paths[2]),
            Some(TravelDirection::Backward),
            L1_DWELL,
            &policy,
            &resident,
            8,
        );
        assert_eq!(back.l1, vec![paths[1].clone(), paths[0].clone()]);

        // 400 ms: immediate +/-1 neighbours for L2 ingest warming.
        let l2 = plan_prefetch(
            &paths,
            Some(&paths[2]),
            Some(TravelDirection::Forward),
            L2_DWELL,
            &policy,
            &resident,
            9,
        );
        assert_eq!(l2.l1, vec![paths[4].clone(), paths[5].clone()]);
        assert_eq!(l2.l2, vec![paths[1].clone()]);

        // Low-data disables both tiers.
        assert!(
            plan_prefetch(
                &paths,
                Some(&paths[2]),
                Some(TravelDirection::Forward),
                L2_DWELL,
                &PrefetchPolicy::low_data(),
                &resident,
                10,
            )
            .is_empty()
        );
    }

    #[test]
    fn bucket_is_isolated_from_quota_manager_and_reclaimable_in_one_step() {
        let qm = QuotaManager::new(Profile::Lean);
        let fb = qm.reserve(Category::Framebuffer, 8 * 1024 * 1024).unwrap();
        let tiles = qm.reserve(Category::TileCache, 32 * 1024 * 1024).unwrap();
        let thumbs = qm
            .reserve(Category::ThumbnailCache, 8 * 1024 * 1024)
            .unwrap();
        let before = qm.used_total_bytes();

        let mut bucket = PrefetchBucket::new(64);
        for (name, fill) in [
            ("a.png", 1),
            ("b.png", 2),
            ("c.png", 3),
            ("d.png", 4),
            ("e.png", 5),
        ] {
            assert!(bucket.insert(PathBuf::from(name), preview(fill)) == BucketInsert::Stored);
        }
        assert_eq!(bucket.len(), 4, "16 B previews fit 4 per 64 B bucket");
        assert_eq!(bucket.used_bytes(), 64);
        assert!(bucket.get(Path::new("a.png")).is_none(), "LRU evicted a");
        assert_eq!(bucket.get(Path::new("b.png")).unwrap().rgba[0], 2);

        assert!(
            bucket.insert(
                PathBuf::from("big.png"),
                ThumbnailImage {
                    width: 8,
                    height: 8,
                    rgba: vec![0; 256],
                }
            ) == BucketInsert::TooLarge
        );
        assert_eq!(bucket.used_bytes(), 64, "oversized insert evicts nothing");

        assert_eq!(bucket.reclaim_all(), 64);
        assert!(bucket.is_empty());
        assert_eq!(bucket.used_bytes(), 0);
        assert_eq!(
            qm.used_total_bytes(),
            before,
            "bucket never touches reservations"
        );
        drop((fb, tiles, thumbs));
        assert_eq!(qm.used_total_bytes(), 0);
    }

    #[test]
    fn l0_metadata_reads_index_without_decoding() {
        let mut index = Index::new(std::env::temp_dir().join("peekaboo-prefetch-l0.jsonl"));
        let path = PathBuf::from("a.png");
        index.replace_records([crate::IndexRecord {
            path: path.clone(),
            size: 10,
            mtime_ns: 20,
            l1: Some(crate::L1Entry {
                width: Some(640),
                height: Some(480),
                format: "Png".into(),
                color_type: None,
                exif: None,
                optional: false,
                error: None,
                info_v1: None,
            }),
            tombstone: false,
            phash: None,
        }]);
        assert_eq!(l0_metadata(&index, &path).unwrap().width, Some(640));
        assert!(l0_metadata(&index, Path::new("missing.png")).is_none());
    }
}
