//! Shell-side state machine for layered neighbour-image prefetch (M1-34).
//!
//! Pure state and bounded bucket scheduling; decoding and ingest-cache warming run on
//! GPUI's background executor in `shell.rs`. Navigation bumps an epoch (discarding stale
//! results), clears in-flight requests and resets the dwell clock so continuous navigation
//! cancels in-flight prefetch and pauses the pass.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use peekaboo_core::{
    Index, PrefetchBucket, PrefetchPlan, PrefetchPolicy, Profile, ThumbnailImage, TravelDirection,
    l0_metadata, plan_prefetch,
};

/// Observable counters for diagnostics and unit tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NeighbourPrefetchStats {
    pub l0_hits: u64,
    pub l1_hits: u64,
    pub l1_decoded: u64,
    pub l2_warmed: u64,
    pub cancelled: u64,
    pub reclaimed_bytes: usize,
}

pub struct NeighbourPrefetch {
    profile: Profile,
    policy: PrefetchPolicy,
    bucket: PrefetchBucket,
    epoch: u64,
    direction: Option<TravelDirection>,
    dwell_start: Instant,
    inflight: HashSet<PathBuf>,
    warmed: HashSet<PathBuf>,
    stats: NeighbourPrefetchStats,
}

impl NeighbourPrefetch {
    pub fn new(profile: Profile, low_data: bool) -> Self {
        let policy = if low_data {
            PrefetchPolicy::low_data()
        } else {
            PrefetchPolicy::for_profile(profile)
        };
        Self {
            profile,
            policy,
            bucket: PrefetchBucket::new(policy.bucket_bytes()),
            epoch: 0,
            direction: None,
            dwell_start: Instant::now(),
            inflight: HashSet::new(),
            warmed: HashSet::new(),
            stats: NeighbourPrefetchStats::default(),
        }
    }

    pub fn policy(&self) -> PrefetchPolicy {
        self.policy
    }

    pub fn direction(&self) -> Option<TravelDirection> {
        self.direction
    }

    #[cfg(test)]
    pub fn bucket_bytes(&self) -> usize {
        self.bucket.used_bytes()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[cfg(test)]
    pub fn stats(&self) -> NeighbourPrefetchStats {
        self.stats
    }

    /// Applies the one-click low-data preset: disables all tiers and reclaims the whole
    /// prefetch bucket in one step without touching other reservations.
    pub fn set_low_data(&mut self, low_data: bool) -> usize {
        let next = if low_data {
            PrefetchPolicy::low_data()
        } else {
            PrefetchPolicy::for_profile(self.profile)
        };
        if next == self.policy {
            return 0;
        }
        let reclaimed = self.reclaim_all();
        self.policy = next;
        self.bucket = PrefetchBucket::new(next.bucket_bytes());
        reclaimed
    }

    /// Called on every navigation step: cancels in-flight prefetches, pauses the pass by
    /// resetting the dwell clock, and returns the new epoch.
    pub fn note_navigation(&mut self, direction: Option<TravelDirection>) -> u64 {
        self.stats.cancelled += self.inflight.len() as u64;
        self.inflight.clear();
        self.direction = direction;
        self.dwell_start = Instant::now();
        self.epoch = self.epoch.wrapping_add(1);
        self.epoch
    }

    /// Produces a plan for `now` using the current dwell time and travel direction.
    pub fn plan(&self, ordered: &[PathBuf], current: Option<&Path>, now: Instant) -> PrefetchPlan {
        let dwell = now.saturating_duration_since(self.dwell_start);
        let resident = |path: &Path| {
            current == Some(path)
                || self.bucket.contains(path)
                || self.inflight.contains(path)
                || self.warmed.contains(path)
        };
        plan_prefetch(
            ordered,
            current,
            self.direction,
            dwell,
            &self.policy,
            &resident,
            self.epoch,
        )
    }

    /// Reserves an in-flight slot for one path; returns `false` when already in flight.
    pub fn mark_inflight(&mut self, path: &Path) -> bool {
        self.inflight.insert(path.to_path_buf())
    }

    /// Releases an in-flight slot only when `epoch` is still current.
    pub fn finish_inflight(&mut self, epoch: u64, path: &Path) {
        if epoch == self.epoch {
            self.inflight.remove(path);
        }
    }

    /// Stores a preview decoded on a background executor; stale epochs are discarded.
    pub fn insert_preview(&mut self, epoch: u64, path: PathBuf, image: ThumbnailImage) -> bool {
        if epoch != self.epoch || !self.policy.enabled {
            return false;
        }
        self.inflight.remove(&path);
        let stored = self.bucket.insert(path, image) == peekaboo_core::BucketInsert::Stored;
        if stored {
            self.stats.l1_decoded += 1;
        }
        stored
    }

    /// Returns a resident L1 preview and refreshes its LRU position.
    pub fn preview(&mut self, path: &Path) -> Option<&ThumbnailImage> {
        let hit = self.bucket.get(path);
        if hit.is_some() {
            self.stats.l1_hits += 1;
        }
        hit
    }

    /// L0 metadata probe for the neighbours of `current` in the travel direction; zero
    /// decode cost. With no direction yet, probes the immediate +/-1 neighbours.
    pub fn l0_probe_neighbours(
        &mut self,
        index: &Index,
        ordered: &[PathBuf],
        current: Option<&Path>,
        direction: Option<TravelDirection>,
    ) -> usize {
        let Some(center) = current.and_then(|path| ordered.iter().position(|item| item == path))
        else {
            return 0;
        };
        let offsets: Vec<isize> = match direction {
            Some(dir) => (1..=peekaboo_core::L1_MAX_NEIGHBOURS as isize)
                .map(|step| step * dir.step())
                .collect(),
            None => vec![-1, 1],
        };
        let mut hits = 0;
        for offset in offsets {
            let Some(candidate) = center
                .checked_add_signed(offset)
                .and_then(|i| ordered.get(i))
            else {
                continue;
            };
            if l0_metadata(index, candidate).is_some() {
                self.stats.l0_hits += 1;
                hits += 1;
            }
        }
        hits
    }

    /// Records a completed L2 disk-cache warm; repeated renders never re-warm it.
    pub fn record_l2_warm(&mut self, epoch: u64, path: &Path) {
        if epoch == self.epoch {
            self.warmed.insert(path.to_path_buf());
            self.stats.l2_warmed += 1;
        }
    }

    /// Drops every cached preview in one step.
    pub fn reclaim_all(&mut self) -> usize {
        let reclaimed = self.bucket.reclaim_all();
        self.stats.reclaimed_bytes += reclaimed;
        self.inflight.clear();
        self.epoch = self.epoch.wrapping_add(1);
        reclaimed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peekaboo_core::L1_DWELL;
    use std::time::Duration;

    fn preview(fill: u8) -> ThumbnailImage {
        ThumbnailImage {
            width: 2,
            height: 2,
            rgba: vec![fill; 16],
        }
    }

    #[test]
    fn navigation_cancels_inflight_and_epoch_discards_stale_results() {
        let mut prefetch = NeighbourPrefetch::new(Profile::Lean, false);
        let paths: Vec<PathBuf> = (0..5).map(|i| PathBuf::from(format!("{i}.png"))).collect();
        assert!(prefetch.mark_inflight(&paths[1]));
        assert!(!prefetch.mark_inflight(&paths[1]));
        let old_epoch = prefetch.epoch();
        assert_eq!(
            prefetch.note_navigation(Some(TravelDirection::Forward)),
            old_epoch + 1
        );
        assert_eq!(prefetch.stats().cancelled, 1);
        assert!(
            !prefetch.insert_preview(old_epoch, paths[1].clone(), preview(1)),
            "stale decode must be discarded"
        );
        assert!(prefetch.mark_inflight(&paths[1]), "slot was cancelled");

        // Continuous navigation resets the dwell clock, so no plan is issued.
        let epoch = prefetch.note_navigation(Some(TravelDirection::Forward));
        let now = Instant::now();
        assert!(
            prefetch
                .plan(&paths, Some(&paths[0]), now + L1_DWELL / 2)
                .is_empty()
        );
        assert_eq!(
            prefetch
                .plan(
                    &paths,
                    Some(&paths[0]),
                    now + L1_DWELL + Duration::from_secs(1)
                )
                .l1,
            vec![paths[1].clone(), paths[2].clone()]
        );
        assert!(
            !prefetch.insert_preview(epoch - 1, paths[1].clone(), preview(2)),
            "older epoch rejected"
        );
        assert!(prefetch.insert_preview(epoch, paths[1].clone(), preview(2)));
        assert_eq!(prefetch.preview(&paths[1]).unwrap().rgba[0], 2);
        assert_eq!(prefetch.stats().l1_decoded, 1);
        assert_eq!(prefetch.stats().l1_hits, 1);
    }

    #[test]
    fn low_data_preset_disables_prefetch_and_reclaims_entire_bucket() {
        let mut prefetch = NeighbourPrefetch::new(Profile::Default, false);
        let paths: Vec<PathBuf> = (0..4).map(|i| PathBuf::from(format!("{i}.png"))).collect();
        let epoch = prefetch.note_navigation(Some(TravelDirection::Forward));
        for (i, path) in paths.iter().enumerate() {
            assert!(prefetch.insert_preview(epoch, path.clone(), preview(i as u8 + 1)));
        }
        assert_eq!(prefetch.bucket_bytes(), 4 * 16);
        assert!(prefetch.set_low_data(true) > 0);
        assert_eq!(prefetch.bucket_bytes(), 0);
        assert!(!prefetch.policy().enabled);
        let now = Instant::now();
        assert!(
            prefetch
                .plan(&paths, Some(&paths[0]), now + Duration::from_secs(2))
                .is_empty()
        );
        assert!(prefetch.preview(&paths[0]).is_none());
        assert!(prefetch.set_low_data(false) == 0);
        assert_eq!(prefetch.policy().bucket_mb, 12);
    }

    #[test]
    fn l2_warm_is_recorded_once_and_l0_probes_only_neighbours() {
        let mut prefetch = NeighbourPrefetch::new(Profile::Lean, false);
        let paths: Vec<PathBuf> = (0..6).map(|i| PathBuf::from(format!("{i}.png"))).collect();
        let epoch = prefetch.note_navigation(Some(TravelDirection::Forward));
        let now = Instant::now();
        let dwell = Duration::from_millis(450);
        let first = prefetch.plan(&paths, Some(&paths[2]), now + dwell);
        assert_eq!(first.l1, vec![paths[3].clone(), paths[4].clone()]);
        assert_eq!(first.l2, vec![paths[1].clone()]);
        prefetch.record_l2_warm(epoch, &paths[1]);
        let second = prefetch.plan(&paths, Some(&paths[2]), now + dwell);
        assert!(!second.l2.contains(&paths[1]), "warmed path stays resident");
        assert_eq!(prefetch.stats().l2_warmed, 1);

        let mut index = Index::new(std::env::temp_dir().join("peekaboo-prefetch-l0-app.jsonl"));
        index.replace_records([test_record(&paths[3])]);
        assert_eq!(
            prefetch.l0_probe_neighbours(
                &index,
                &paths,
                Some(&paths[2]),
                Some(TravelDirection::Forward)
            ),
            1
        );
        assert_eq!(prefetch.stats().l0_hits, 1);
    }

    fn test_record(path: &Path) -> peekaboo_core::IndexRecord {
        peekaboo_core::IndexRecord {
            path: path.to_path_buf(),
            size: 10,
            mtime_ns: 20,
            l1: Some(peekaboo_core::L1Entry {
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
        }
    }
}
