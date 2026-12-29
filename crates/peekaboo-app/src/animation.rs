//! Bounded animated-image playback state and frame cache (FMT-04).
//!
//! The viewer defaults to the first frame with no autoplay. Decoded frames come
//! from the platform codec one at a time through `DecodeLimits`, and at most
//! `MAX_CACHED_FRAMES` bounded proxy PNGs stay resident/cached on disk.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

/// Maximum number of decoded animation frame proxies kept on disk per image.
pub const MAX_CACHED_FRAMES: usize = 8;
/// Playback interval in milliseconds (10 fps default, no autoplay).
pub const PLAYBACK_INTERVAL_MS: u64 = 100;

/// Pure playback state machine for one animated source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationState {
    total: usize,
    index: usize,
    playing: bool,
}

impl AnimationState {
    /// Starts on frame 0, paused. `total <= 1` is treated as a static image.
    pub fn new(total: usize) -> Self {
        Self {
            total,
            index: 0,
            playing: false,
        }
    }

    pub fn total(self) -> usize {
        self.total
    }

    pub fn index(self) -> usize {
        self.index
    }

    pub fn playing(self) -> bool {
        self.playing
    }

    pub fn is_animated(self) -> bool {
        self.total > 1
    }

    /// 1-based frame number for display (`0` for static images).
    pub fn frame_number(self) -> usize {
        if self.is_animated() {
            self.index() + 1
        } else {
            0
        }
    }

    pub fn set_playing(&mut self, playing: bool) {
        self.playing = playing && self.is_animated();
    }

    pub fn toggle_playing(&mut self) -> bool {
        self.set_playing(!self.playing);
        self.playing
    }

    /// Sets the current frame, clamped to `0..total.saturating_sub(1)` and
    /// pausing playback. Returns `true` when the frame actually changed.
    pub fn set_index(&mut self, index: usize) -> bool {
        if !self.is_animated() {
            self.index = 0;
            return false;
        }
        let clamped = index.min(self.total - 1);
        let changed = clamped != self.index;
        self.index = clamped;
        self.playing = false;
        changed
    }

    /// Steps by `delta` with wrap-around, pausing playback. Returns the new frame.
    pub fn step(&mut self, delta: isize) -> Option<usize> {
        if !self.is_animated() {
            return None;
        }
        let total = self.total as isize;
        let current = self.index as isize;
        let stepped = ((current + delta) % total + total) % total;
        self.set_index(stepped as usize);
        Some(self.index)
    }

    /// Advances one frame during playback, wrapping around. Returns `None` for
    /// static or paused sources.
    pub fn advance_playback(&mut self) -> Option<usize> {
        if !self.is_animated() || !self.playing {
            return None;
        }
        self.index = (self.index + 1) % self.total;
        Some(self.index)
    }
}

/// LRU cache of bounded decoded frame proxy PNGs. Evicted paths are returned to
/// the caller so the temporary files can be removed.
#[derive(Debug, Default)]
pub struct FrameCache {
    entries: HashMap<usize, PathBuf>,
    order: VecDeque<usize>,
    #[cfg(target_os = "macos")]
    cap: usize,
}

impl FrameCache {
    pub fn new(cap: usize) -> Self {
        #[cfg(not(target_os = "macos"))]
        let _ = cap;
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            #[cfg(target_os = "macos")]
            cap: cap.max(1),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn get(&mut self, index: usize) -> Option<PathBuf> {
        let path = self.entries.get(&index)?.clone();
        if let Some(pos) = self.order.iter().position(|entry| *entry == index)
            && let Some(entry) = self.order.remove(pos)
        {
            self.order.push_back(entry);
        }
        Some(path)
    }

    /// Inserts `index -> path` and returns paths evicted to stay within `cap`.
    #[cfg(target_os = "macos")]
    pub fn insert(&mut self, index: usize, path: PathBuf) -> Vec<PathBuf> {
        if let Some(old) = self.entries.insert(index, path) {
            if old.exists() {
                let _ = std::fs::remove_file(&old);
            }
            self.order.retain(|entry| *entry != index);
        }
        self.order.push_back(index);
        let mut evicted = Vec::new();
        while self.order.len() > self.cap
            && let Some(oldest) = self.order.pop_front()
            && let Some(path) = self.entries.remove(&oldest)
        {
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            evicted.push(path);
        }
        evicted
    }

    /// Clears all tracked proxies, deleting their files and returning their paths.
    pub fn clear(&mut self) -> Vec<PathBuf> {
        self.order.clear();
        let paths: Vec<PathBuf> = self.entries.drain().map(|(_, path)| path).collect();
        for path in &paths {
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a deterministic N-frame GIF89a fixture with 1×1 LZW pixels.
    #[cfg(target_os = "macos")]
    fn multi_frame_gif(frames: usize) -> Vec<u8> {
        let mut bytes = b"GIF89a\x40\x00\x30\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        for _ in 0..frames {
            bytes.push(0x21);
            bytes.extend_from_slice(&[0xf9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00]);
            bytes.push(0x2c);
            bytes.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0]);
            bytes.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00]);
        }
        bytes.push(0x3b);
        bytes
    }

    #[test]
    fn animated_state_starts_on_first_frame_paused_and_steps_with_bounds() {
        let mut state = AnimationState::new(3);
        assert_eq!(
            (state.index(), state.frame_number(), state.playing()),
            (0, 1, false)
        );
        assert_eq!(state.step(1), Some(1));
        assert_eq!(state.step(1), Some(2));
        assert_eq!(state.step(1), Some(0));
        assert_eq!(state.step(-1), Some(2));
        assert_eq!(state.step(-10), Some(1));
        assert!(state.set_index(99));
        assert_eq!(state.index(), 2);
        assert!(!state.set_index(2));
        state.set_playing(true);
        assert_eq!(state.advance_playback(), Some(0));
        assert_eq!(state.advance_playback(), Some(1));
        assert!(state.set_index(0));
        assert_eq!(state.index(), 0);
        assert!(!state.playing());
    }

    #[test]
    fn static_image_has_no_frames_or_playback() {
        let mut state = AnimationState::new(1);
        assert!(!state.is_animated());
        assert_eq!(state.frame_number(), 0);
        assert_eq!(state.step(1), None);
        assert!(!state.toggle_playing());
        assert_eq!(state.advance_playback(), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn frame_cache_evicts_oldest_proxies_and_never_grows_past_cap() {
        let dir = std::env::temp_dir().join(format!("peekaboo-anim-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = FrameCache::new(3);
        for index in 0..5 {
            let path = dir.join(format!("frame-{index}.png"));
            std::fs::write(&path, b"png").unwrap();
            let evicted = cache.insert(index, path);
            for old in evicted {
                assert!(!old.exists());
            }
        }
        assert_eq!(cache.get(0), None);
        assert_eq!(cache.get(4), Some(dir.join("frame-4.png")));
        // Touch frame 2 so it becomes most-recently-used.
        assert_eq!(cache.get(2), Some(dir.join("frame-2.png")));
        let path = dir.join("frame-5.png");
        std::fs::write(&path, b"png").unwrap();
        cache.insert(5, path);
        assert_eq!(cache.get(3), None);
        assert_eq!(cache.get(2), Some(dir.join("frame-2.png")));
        let remaining = cache.clear();
        assert_eq!(remaining.len(), 3);
        assert!(cache.get(2).is_none());
        for path in remaining {
            assert!(!path.exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn multi_frame_gif_fixture_reports_exact_frame_count_without_modifying_source() {
        let dir = std::env::temp_dir().join(format!("peekaboo-anim-gif-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("three-frames.gif");
        let bytes = multi_frame_gif(3);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(crate::macos_imageio::frame_count(&path), Some(3));
        let mut state = AnimationState::new(crate::macos_imageio::frame_count(&path).unwrap());
        assert_eq!(state.step(1), Some(1));
        assert_eq!(state.step(2), Some(0));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
