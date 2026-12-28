//! Bounded thumbnail decode queue and single-copy BGRA texture cache (M1-29).
//!
//! The strip asks for thumbnails only in its visible window. Requests are enqueued once
//! per stable [`ThumbKey`] (source path + decode pixel size) and started through a
//! bounded in-flight slot count, so a slow folder scroll never spawns an unbounded burst
//! of detached decode tasks. Pending and failed state is keyed by that same stable key
//! and cleared when the pixel size or folder changes; failures remain an explicit state
//! that the strip renders as a retryable placeholder.
//!
//! Decoded RGBA pixels are converted to BGRA in place once when inserted here. The
//! resulting `RenderImage` owns the only pixel buffer kept for that thumbnail — there is
//! no second RGBA copy in a separate strip cache, and no clone on the render path.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::RenderImage;
use image::{Frame, ImageBuffer, Rgba};
use peekaboo_core::ThumbnailImage;

/// Maximum number of thumbnail decodes running concurrently.
pub const MAX_INFLIGHT_THUMB_DECODES: usize = 8;

/// Stable identity of a strip thumbnail across sorting and grouping changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub thumb_px: u32,
}

impl ThumbKey {
    pub fn new(path: impl Into<PathBuf>, thumb_px: u32) -> Self {
        Self {
            path: path.into(),
            thumb_px,
        }
    }
}

/// Observable pipeline counters for unit tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThumbPipelineStats {
    pub queued: usize,
    pub inflight: usize,
    pub failed: usize,
    pub cached: usize,
    pub cached_bytes: usize,
    pub quota_bytes: usize,
    pub thumb_px: u32,
}

/// Outcome of inserting a decoded thumbnail into the texture cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Stored,
    /// The thumbnail alone exceeds the byte quota (no retry loop for this entry).
    TooLarge,
    /// Decode finished after a pixel-size change; the result was discarded.
    StaleSize,
}

/// Bounded decode queue plus LRU BGRA texture storage for the thumbnail strip.
pub struct ThumbPipeline {
    thumb_px: u32,
    quota_bytes: usize,
    max_inflight: usize,
    queue: VecDeque<ThumbKey>,
    inflight: HashSet<ThumbKey>,
    failed: HashSet<ThumbKey>,
    textures: HashMap<ThumbKey, Arc<RenderImage>>,
    order: VecDeque<ThumbKey>,
    bytes: usize,
    /// Images removed from storage, waiting for the shell to release their GPUI atlas entries.
    evicted: Vec<Arc<RenderImage>>,
}

impl ThumbPipeline {
    pub fn new(thumb_px: u32, quota_bytes: usize, max_inflight: usize) -> Self {
        Self {
            thumb_px: thumb_px.max(1),
            quota_bytes,
            max_inflight: max_inflight.max(1),
            queue: VecDeque::new(),
            inflight: HashSet::new(),
            failed: HashSet::new(),
            textures: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            evicted: Vec::new(),
        }
    }

    /// Updates quota and decode size. A pixel-size change clears all queued, in-flight,
    /// failed and cached entries so they are re-decoded at the new size.
    pub fn set_limits(&mut self, thumb_px: u32, quota_bytes: usize) -> bool {
        let thumb_px = thumb_px.max(1);
        let size_changed = thumb_px != self.thumb_px;
        self.quota_bytes = quota_bytes;
        if size_changed {
            self.reset_all();
            self.thumb_px = thumb_px;
        } else {
            self.evict_to_quota();
        }
        size_changed
    }

    /// Drops all state for a folder change, cancelling pending and failed markers.
    pub fn reset_folder(&mut self) {
        self.reset_all();
    }

    fn reset_all(&mut self) {
        self.queue.clear();
        self.inflight.clear();
        self.failed.clear();
        self.evicted
            .extend(self.textures.drain().map(|(_, image)| image));
        self.order.clear();
        self.bytes = 0;
    }

    /// Takes removed images so the shell can release their GPUI atlas entries.
    pub fn take_evicted(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.evicted)
    }

    /// Returns the cached texture for `key` without touching LRU order (render path).
    pub fn peek(&self, key: &ThumbKey) -> Option<Arc<RenderImage>> {
        self.textures.get(key).cloned()
    }

    /// Returns the cached texture for `key`, touching its LRU position.
    pub fn cached(&mut self, key: &ThumbKey) -> Option<Arc<RenderImage>> {
        let image = self.textures.get(key).cloned()?;
        self.touch(key);
        Some(image)
    }

    /// Converts a decoded RGBA thumbnail to BGRA once and stores the single texture copy.
    pub fn insert_decoded(&mut self, key: ThumbKey, image: ThumbnailImage) -> InsertOutcome {
        if key.thumb_px != self.thumb_px {
            return InsertOutcome::StaleSize;
        }
        let bytes = image.bytes();
        if bytes > self.quota_bytes {
            return InsertOutcome::TooLarge;
        }
        let Some(render) = render_image_from_rgba(image.width, image.height, image.rgba) else {
            return InsertOutcome::TooLarge;
        };
        if let Some(previous) = self.textures.remove(&key) {
            self.order.retain(|k| k != &key);
            self.bytes = self.bytes.saturating_sub(bytes_of(&previous));
            self.evicted.push(previous);
        }
        let incoming = bytes_of(&render);
        self.evict_until(incoming);
        self.bytes += incoming;
        self.order.push_back(key.clone());
        self.textures.insert(key, render);
        InsertOutcome::Stored
    }

    /// Enqueues a visible thumbnail request. Returns `true` only when a new decode is queued.
    pub fn enqueue(&mut self, key: ThumbKey) -> bool {
        if key.thumb_px != self.thumb_px
            || self.failed.contains(&key)
            || self.inflight.contains(&key)
            || self.textures.contains_key(&key)
            || self.queue.contains(&key)
        {
            return false;
        }
        self.queue.push_back(key);
        true
    }

    /// Pops the next request whose in-flight slot is available.
    pub fn pop_ready(&mut self) -> Option<ThumbKey> {
        while self.inflight.len() < self.max_inflight {
            let key = self.queue.pop_front()?;
            if key.thumb_px != self.thumb_px
                || self.failed.contains(&key)
                || self.inflight.contains(&key)
                || self.textures.contains_key(&key)
            {
                continue;
            }
            self.inflight.insert(key.clone());
            return Some(key);
        }
        None
    }

    /// Records decode completion. `succeeded == false` marks an explicit retryable failure.
    pub fn finish(&mut self, key: &ThumbKey, succeeded: bool) {
        self.inflight.remove(key);
        if succeeded {
            self.failed.remove(key);
        } else if key.thumb_px == self.thumb_px {
            self.failed.insert(key.clone());
        }
    }

    pub fn retry_failed(&mut self) {
        self.failed.clear();
    }

    pub fn is_failed(&self, key: &ThumbKey) -> bool {
        self.failed.contains(key)
    }

    pub fn failed_len(&self) -> usize {
        self.failed.len()
    }

    #[cfg(test)]
    pub fn stats(&self) -> ThumbPipelineStats {
        ThumbPipelineStats {
            queued: self.queue.len(),
            inflight: self.inflight.len(),
            failed: self.failed.len(),
            cached: self.textures.len(),
            cached_bytes: self.bytes,
            quota_bytes: self.quota_bytes,
            thumb_px: self.thumb_px,
        }
    }

    fn touch(&mut self, key: &ThumbKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key)
            && let Some(entry) = self.order.remove(pos)
        {
            self.order.push_back(entry);
        }
    }

    fn evict_to_quota(&mut self) {
        self.evict_until(0);
    }

    fn evict_until(&mut self, incoming: usize) {
        while self.bytes.saturating_add(incoming) > self.quota_bytes {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.textures.remove(&old) {
                self.bytes = self.bytes.saturating_sub(bytes_of(&removed));
                self.evicted.push(removed);
            }
        }
    }
}

/// Converts core RGBA thumbnail pixels to BGRA once and wraps them in a GPUI `RenderImage`.
pub fn render_image_from_rgba(
    width: u32,
    height: u32,
    mut pixels: Vec<u8>,
) -> Option<Arc<RenderImage>> {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

fn bytes_of(render: &RenderImage) -> usize {
    render.as_bytes(0).map_or(0, |bytes| bytes.len())
}

#[cfg(test)]
fn test_image(width: u32, height: u32, fill: u8) -> ThumbnailImage {
    ThumbnailImage {
        width,
        height,
        rgba: vec![fill; width as usize * height as usize * 4],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_queue_limits_inflight_decodes_and_tracks_completion() {
        let mut pipeline = ThumbPipeline::new(144, 1024 * 1024, 2);
        for index in 0..10 {
            assert!(pipeline.enqueue(ThumbKey::new(format!("{index}.png"), 144)));
        }
        assert_eq!(pipeline.pop_ready().unwrap().path, PathBuf::from("0.png"));
        assert_eq!(pipeline.pop_ready().unwrap().path, PathBuf::from("1.png"));
        assert!(
            pipeline.pop_ready().is_none(),
            "in-flight cap must be honoured"
        );
        assert_eq!(pipeline.stats().inflight, 2);
        assert_eq!(pipeline.stats().queued, 8);

        pipeline.finish(&ThumbKey::new("0.png", 144), true);
        assert_eq!(pipeline.pop_ready().unwrap().path, PathBuf::from("2.png"));
        pipeline.finish(&ThumbKey::new("1.png", 144), false);
        assert!(pipeline.is_failed(&ThumbKey::new("1.png", 144)));
        // Failed entries are not re-queued automatically.
        assert!(!pipeline.enqueue(ThumbKey::new("1.png", 144)));
        pipeline.retry_failed();
        assert!(pipeline.enqueue(ThumbKey::new("1.png", 144)));
    }

    #[test]
    fn scale_change_and_folder_reset_clear_pending_and_failed_state() {
        let mut pipeline = ThumbPipeline::new(144, 1024 * 1024, 2);
        let old = ThumbKey::new("a.png", 144);
        assert!(pipeline.enqueue(old.clone()));
        assert!(pipeline.pop_ready().is_some());
        pipeline.finish(&old, false);
        assert_eq!(
            pipeline.insert_decoded(old.clone(), test_image(2, 2, 1)),
            InsertOutcome::Stored
        );
        assert_eq!(pipeline.stats().failed, 1);
        assert_eq!(pipeline.stats().cached, 1);

        assert!(pipeline.set_limits(288, 1024 * 1024));
        let stats = pipeline.stats();
        assert_eq!(
            (stats.queued, stats.inflight, stats.failed, stats.cached),
            (0, 0, 0, 0)
        );
        assert_eq!(stats.thumb_px, 288);
        let next = ThumbKey::new("a.png", 288);
        assert!(pipeline.enqueue(next.clone()));
        assert_eq!(
            pipeline.insert_decoded(next, test_image(2, 2, 2)),
            InsertOutcome::Stored
        );

        pipeline.reset_folder();
        assert_eq!(pipeline.stats().cached, 0);
        assert_eq!(pipeline.stats().queued, 0);
    }

    #[test]
    fn scale_change_retries_previously_failed_entry() {
        let mut pipeline = ThumbPipeline::new(144, 1024 * 1024, 2);
        let key = ThumbKey::new("bad.png", 144);
        assert!(pipeline.enqueue(key.clone()));
        assert!(pipeline.pop_ready().is_some());
        pipeline.finish(&key, false);
        assert!(pipeline.is_failed(&key));

        assert!(pipeline.set_limits(288, 1024 * 1024));
        let retry = ThumbKey::new("bad.png", 288);
        assert!(!pipeline.is_failed(&retry));
        assert!(pipeline.enqueue(retry.clone()));
        assert_eq!(pipeline.pop_ready(), Some(retry.clone()));
        assert_eq!(
            pipeline.insert_decoded(retry.clone(), test_image(2, 2, 9)),
            InsertOutcome::Stored
        );
        pipeline.finish(&retry, true);
        assert_eq!(pipeline.failed_len(), 0);
    }

    #[test]
    fn texture_cache_holds_single_bgra_copy_and_evicts_by_quota() {
        let mut pipeline = ThumbPipeline::new(144, 18, 2);
        let key = ThumbKey::new("a.png", 144);
        assert_eq!(
            pipeline.insert_decoded(key.clone(), test_image(2, 2, 7)),
            InsertOutcome::Stored
        );
        assert_eq!(pipeline.stats().cached_bytes, 16);
        let render = pipeline.cached(&key).unwrap();
        // Core RGBA (R=7, G=7, B=7, A=7) converted once to BGRA.
        assert_eq!(
            render.as_bytes(0).unwrap(),
            &[7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7]
        );
        // A distinct RGBA pattern verifies the R/B swap happened exactly once.
        let mut patterned = test_image(1, 1, 0);
        patterned.rgba = vec![10, 20, 30, 255];
        let other = ThumbKey::new("b.png", 144);
        assert_eq!(
            pipeline.insert_decoded(other.clone(), patterned),
            InsertOutcome::Stored
        );
        let swapped = pipeline.cached(&other).unwrap();
        assert_eq!(swapped.as_bytes(0).unwrap(), &[30, 20, 10, 255]);
        assert_eq!(
            pipeline.stats().cached,
            1,
            "old texture evicted within 18 B quota"
        );
    }

    #[test]
    fn oversized_thumbnail_is_rejected_without_evicting_existing_textures() {
        let mut pipeline = ThumbPipeline::new(144, 12, 2);
        let small = ThumbKey::new("small.png", 144);
        assert_eq!(
            pipeline.insert_decoded(small.clone(), test_image(1, 1, 3)),
            InsertOutcome::Stored
        );
        let big = ThumbKey::new("big.png", 144);
        assert_eq!(
            pipeline.insert_decoded(big.clone(), test_image(2, 2, 4)),
            InsertOutcome::TooLarge
        );
        assert!(pipeline.cached(&small).is_some());
        assert_eq!(pipeline.cached(&big), None);
    }
}
