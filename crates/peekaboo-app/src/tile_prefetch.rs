//! Bounded scheduler for off-UI-thread neighbour-ring tile prefetch (M1-30).
//!
//! The core `StreamRenderer` produces a pure [`prefetch_plan`](peekaboo_core::PreparedImage::prefetch_plan)
//! and accepts decoded tiles through `backfill_prefetched_tile`; it never spawns threads
//! itself. This module tracks the bounded in-flight set on the shell side so decodes
//! happen on GPUI's background executor and never block `render_dirty`.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use peekaboo_core::{RawTileDecoder, TileData, TileDecoder, TileGrid};

/// Decodes one prepared tile on the calling (background) thread.
pub fn decode_prefetch_tile(dir: &Path, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
    RawTileDecoder::new(dir).decode_tile(grid, tx, ty)
}

/// Maximum simultaneous background tile decodes.
pub const MAX_TILE_PREFETCH_INFLIGHT: usize = 4;

/// Pure prefetch request produced by `ShellState` and consumed by `ShellView`.
pub struct TilePrefetchRequest {
    pub epoch: u64,
    pub plan: Vec<(u32, u32)>,
    pub dir: PathBuf,
    pub grid: TileGrid,
}

#[derive(Debug, Default)]
pub struct TilePrefetch {
    inflight: HashSet<(u32, u32)>,
}

impl TilePrefetch {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn inflight(&self) -> usize {
        self.inflight.len()
    }

    /// Drops all in-flight accounting after an image change or epoch bump.
    pub fn reset(&mut self) {
        self.inflight.clear();
    }

    /// Picks up to `MAX_TILE_PREFETCH_INFLIGHT` not-yet-in-flight tiles from `plan`.
    pub fn take_batch(&mut self, plan: &[(u32, u32)]) -> Vec<(u32, u32)> {
        let mut batch = Vec::new();
        for &key in plan {
            if self.inflight.len() >= MAX_TILE_PREFETCH_INFLIGHT {
                break;
            }
            if self.inflight.insert(key) {
                batch.push(key);
            }
        }
        batch
    }

    /// Marks a decode finished (success or error) so the slot can be reused.
    pub fn finish(&mut self, key: (u32, u32)) {
        self.inflight.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_batch_is_bounded_and_deduplicates_inflight_keys() {
        let mut scheduler = TilePrefetch::new();
        let plan: Vec<(u32, u32)> = (0..10).map(|i| (i, 0)).collect();
        let first = scheduler.take_batch(&plan);
        assert_eq!(first.len(), MAX_TILE_PREFETCH_INFLIGHT);
        assert_eq!(scheduler.inflight(), MAX_TILE_PREFETCH_INFLIGHT);
        assert!(scheduler.take_batch(&plan).is_empty(), "no slot available");

        scheduler.finish(first[0]);
        assert_eq!(scheduler.inflight(), MAX_TILE_PREFETCH_INFLIGHT - 1);
        let next = scheduler.take_batch(&plan);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0], first[0], "first queued tile is retried first");
        assert_eq!(scheduler.inflight(), MAX_TILE_PREFETCH_INFLIGHT);

        scheduler.reset();
        assert_eq!(scheduler.inflight(), 0);
    }
}
