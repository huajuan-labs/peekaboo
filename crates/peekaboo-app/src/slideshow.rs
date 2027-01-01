//! Full-screen slideshow playback state machine (BRW-04).
//!
//! Pure state with no GPUI or platform dependency so transitions, interval timing,
//! loop/random ordering, blur pause and decode-error pause are unit tested without a
//! window. The shell drives timer ticks and calls the bounded ingest/tile open path
//! for the index returned by [`Slideshow::tick`] / [`Slideshow::step`]; no image pixel
//! data is stored here.

use std::time::{Duration, Instant};

pub const MIN_INTERVAL_SECS: u32 = 2;
pub const MAX_INTERVAL_SECS: u32 = 30;
pub const DEFAULT_INTERVAL_SECS: u32 = 5;

pub fn clamped_interval(secs: u32) -> u32 {
    secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    Manual,
    Blur,
    DecodeError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlideshowOptions {
    pub interval_secs: u32,
    pub loop_enabled: bool,
    pub random_order: bool,
}

impl Default for SlideshowOptions {
    fn default() -> Self {
        Self {
            interval_secs: DEFAULT_INTERVAL_SECS,
            loop_enabled: true,
            random_order: false,
        }
    }
}

impl SlideshowOptions {
    pub fn normalized(mut self) -> Self {
        self.interval_secs = clamped_interval(self.interval_secs);
        self
    }
}

/// What a timer tick asks the shell to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickOutcome {
    None,
    Open(usize),
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slideshow {
    pub options: SlideshowOptions,
    playback: PlaybackState,
    pause_reason: Option<PauseReason>,
    /// Playback order of thumbnail-strip indices for the current pass.
    order: Vec<usize>,
    cursor: usize,
    /// Monotonic deadline for the next automatic advance while playing.
    deadline: Option<Instant>,
    /// Bumped on every state transition so stale timer callbacks are ignored.
    epoch: u64,
    /// Feedback shown when playback pauses on blur or a decode error.
    pub message: Option<String>,
}

impl Default for Slideshow {
    fn default() -> Self {
        Self::new(SlideshowOptions::default())
    }
}

impl Slideshow {
    pub fn new(options: SlideshowOptions) -> Self {
        Self {
            options: options.normalized(),
            playback: PlaybackState::Idle,
            pause_reason: None,
            order: Vec::new(),
            cursor: 0,
            deadline: None,
            epoch: 0,
            message: None,
        }
    }

    pub fn playback(&self) -> PlaybackState {
        self.playback
    }

    pub fn pause_reason(&self) -> Option<PauseReason> {
        self.pause_reason
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn is_active(&self) -> bool {
        self.playback != PlaybackState::Idle
    }

    pub fn is_playing(&self) -> bool {
        self.playback == PlaybackState::Playing
    }

    pub fn current_index(&self) -> Option<usize> {
        if self.is_active() {
            self.order.get(self.cursor).copied()
        } else {
            None
        }
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs(u64::from(self.options.interval_secs))
    }

    /// Starts playback from `current_index` in a strip of `len` images. Returns the
    /// index to display immediately (the starting image, or `None` for an empty strip).
    pub fn start(
        &mut self,
        len: usize,
        current_index: Option<usize>,
        options: SlideshowOptions,
        seed: u64,
        now: Instant,
    ) -> Option<usize> {
        self.epoch = self.epoch.wrapping_add(1);
        self.options = options.normalized();
        self.order = build_order(len, self.options.random_order, seed);
        self.pause_reason = None;
        self.message = None;
        self.cursor = current_index
            .and_then(|index| self.order.iter().position(|&item| item == index))
            .unwrap_or(0);
        if len == 0 {
            self.playback = PlaybackState::Idle;
            self.deadline = None;
            return None;
        }
        self.playback = PlaybackState::Playing;
        self.deadline = Some(now + self.interval());
        self.order.get(self.cursor).copied()
    }

    pub fn stop(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.playback = PlaybackState::Idle;
        self.pause_reason = None;
        self.order.clear();
        self.cursor = 0;
        self.deadline = None;
        self.message = None;
    }

    /// Space: pause while playing, resume while paused.
    pub fn toggle_pause(&mut self, now: Instant) {
        match self.playback {
            PlaybackState::Playing => self.pause(PauseReason::Manual, now),
            PlaybackState::Paused => self.resume(now),
            PlaybackState::Idle => {}
        }
    }

    pub fn pause(&mut self, reason: PauseReason, _now: Instant) {
        if !self.is_active() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.playback = PlaybackState::Paused;
        self.pause_reason = Some(reason);
        self.deadline = None;
        self.message = match reason {
            PauseReason::Manual => None,
            PauseReason::Blur => {
                Some(crate::i18n::tr("幻灯片已暂停：窗口失去焦点，返回后按空格继续").to_string())
            }
            PauseReason::DecodeError => Some(
                crate::i18n::tr("幻灯片已暂停：当前图片解码失败，修复或跳过后再按空格继续")
                    .to_string(),
            ),
        };
    }

    pub fn resume(&mut self, now: Instant) {
        if self.playback != PlaybackState::Paused || self.order.is_empty() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.playback = PlaybackState::Playing;
        self.pause_reason = None;
        self.message = None;
        self.deadline = Some(now + self.interval());
    }

    /// Time remaining until the next automatic advance, or `None` when not playing.
    pub fn wait_until(&self, now: Instant) -> Option<Duration> {
        if self.playback != PlaybackState::Playing {
            return None;
        }
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// Advances when the interval elapsed. Returns `TickOutcome::Finished` when a
    /// non-looping pass reaches the end (and leaves playback idle).
    pub fn tick(&mut self, now: Instant) -> TickOutcome {
        if self.playback != PlaybackState::Playing
            || self.order.is_empty()
            || self
                .wait_until(now)
                .is_some_and(|wait| wait > Duration::ZERO)
        {
            return TickOutcome::None;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.cursor + 1 < self.order.len() {
            self.cursor += 1;
            self.deadline = Some(now + self.interval());
            return TickOutcome::Open(self.order[self.cursor]);
        }
        if self.options.loop_enabled {
            self.cursor = 0;
            self.deadline = Some(now + self.interval());
            return TickOutcome::Open(self.order[0]);
        }
        self.stop();
        TickOutcome::Finished
    }

    /// Arrow-key manual step. Wraps when looping, otherwise clamps at the ends.
    /// Resets the interval deadline so the next automatic advance is not immediate.
    pub fn step(&mut self, delta: isize, now: Instant) -> Option<usize> {
        if !self.is_active() || self.order.is_empty() {
            return None;
        }
        let len = self.order.len() as isize;
        let target = if self.options.loop_enabled {
            (self.cursor as isize + delta).rem_euclid(len) as usize
        } else {
            (self.cursor as isize + delta).clamp(0, len - 1) as usize
        };
        self.epoch = self.epoch.wrapping_add(1);
        self.cursor = target;
        if self.playback == PlaybackState::Playing {
            self.deadline = Some(now + self.interval());
        }
        self.order.get(self.cursor).copied()
    }

    /// Updates options live, clamping the interval to 2–30 s. Changing random order
    /// rebuilds the pass order while keeping the currently displayed image first.
    pub fn set_options(&mut self, options: SlideshowOptions, now: Instant, seed: u64) {
        let next = options.normalized();
        let current = self.current_index();
        let rebuild = self.is_active() && next.random_order != self.options.random_order;
        self.options = next;
        self.epoch = self.epoch.wrapping_add(1);
        if rebuild {
            self.order = build_order(self.order.len(), self.options.random_order, seed);
            self.cursor = current
                .and_then(|index| self.order.iter().position(|&item| item == index))
                .unwrap_or(0);
        }
        if self.playback == PlaybackState::Playing {
            self.deadline = Some(now + self.interval());
        }
    }

    /// Pauses with visible feedback after a failed decode of the current slide.
    pub fn on_decode_error(&mut self, now: Instant) {
        self.pause(PauseReason::DecodeError, now);
    }
}

/// Deterministic permutation of `0..len` (Fisher–Yates with a small splitmix64
/// generator). Used for random order so playback visits every image once per pass
/// without an extra dependency.
pub fn build_order(len: usize, random: bool, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    if !random || len < 2 {
        return order;
    }
    let mut state = seed;
    for i in (1..len).rev() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let rand = z ^ (z >> 31);
        let j = (rand as usize) % (i + 1);
        order.swap(i, j);
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Instant {
        Instant::now()
    }

    #[test]
    fn interval_is_clamped_to_2_30_seconds() {
        assert_eq!(clamped_interval(0), 2);
        assert_eq!(clamped_interval(1), 2);
        assert_eq!(clamped_interval(5), 5);
        assert_eq!(clamped_interval(30), 30);
        assert_eq!(clamped_interval(999), 30);
    }

    #[test]
    fn start_ticks_through_order_and_stops_without_loop() {
        let now = t();
        let opts = SlideshowOptions {
            interval_secs: 2,
            loop_enabled: false,
            random_order: false,
        };
        let mut ss = Slideshow::new(opts);
        assert_eq!(ss.start(3, Some(1), opts, 7, now), Some(1));
        assert_eq!(ss.tick(now), TickOutcome::None);
        assert_eq!(ss.tick(now + Duration::from_secs(2)), TickOutcome::Open(2));
        assert_eq!(ss.tick(now + Duration::from_secs(4)), TickOutcome::Finished);
        assert_eq!(ss.playback(), PlaybackState::Idle);
        assert_eq!(ss.tick(now + Duration::from_secs(100)), TickOutcome::None);
    }

    #[test]
    fn loop_wraps_and_random_order_visits_each_image_once() {
        let now = t();
        let opts = SlideshowOptions {
            interval_secs: 3,
            loop_enabled: true,
            random_order: true,
        };
        let mut ss = Slideshow::new(opts);
        let order = build_order(5, true, 42);
        assert_eq!(order.len(), 5);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3, 4]);
        assert_eq!(build_order(5, true, 42), order);
        assert_eq!(ss.start(5, Some(order[2]), opts, 42, now), Some(order[2]));
        let mut seen = vec![order[2]];
        for step in 1_usize..=5 {
            assert_eq!(
                ss.tick(now + Duration::from_secs(3 * step as u64)),
                TickOutcome::Open(order[(2 + step) % 5])
            );
            seen.push(ss.current_index().unwrap());
        }
        assert_eq!(seen.len(), 6);
        assert_eq!(seen[0], seen[5]);
    }

    #[test]
    fn space_pause_and_resume_reset_the_deadline() {
        let now = t();
        let mut ss = Slideshow::default();
        assert_eq!(
            ss.start(3, Some(0), SlideshowOptions::default(), 1, now),
            Some(0)
        );
        let epoch = ss.epoch();
        ss.toggle_pause(now + Duration::from_secs(1));
        assert_eq!(ss.playback(), PlaybackState::Paused);
        assert_eq!(ss.pause_reason(), Some(PauseReason::Manual));
        assert!(ss.wait_until(now + Duration::from_secs(100)).is_none());
        assert_eq!(ss.tick(now + Duration::from_secs(100)), TickOutcome::None);
        ss.toggle_pause(now + Duration::from_secs(10));
        assert_eq!(ss.playback(), PlaybackState::Playing);
        assert_ne!(ss.epoch(), epoch);
        assert_eq!(
            ss.wait_until(now + Duration::from_secs(10)),
            Some(ss.interval())
        );
    }

    #[test]
    fn blur_and_decode_error_pause_with_feedback() {
        let now = t();
        let mut ss = Slideshow::default();
        assert_eq!(
            ss.start(3, Some(0), SlideshowOptions::default(), 1, now),
            Some(0)
        );
        ss.pause(PauseReason::Blur, now + Duration::from_secs(1));
        assert_eq!(ss.pause_reason(), Some(PauseReason::Blur));
        assert!(
            ss.message
                .as_deref()
                .is_some_and(|m| crate::i18n::contains_any(m, "失去焦点", "lost focus"))
        );
        ss.resume(now + Duration::from_secs(2));
        assert!(ss.message.is_none());
        ss.on_decode_error(now + Duration::from_secs(3));
        assert_eq!(ss.pause_reason(), Some(PauseReason::DecodeError));
        assert!(
            ss.message
                .as_deref()
                .is_some_and(|m| crate::i18n::contains_any(m, "解码失败", "failed to decode"))
        );
        assert_eq!(ss.tick(now + Duration::from_secs(100)), TickOutcome::None);
    }

    #[test]
    fn arrows_step_and_stop_clears_state() {
        let now = t();
        let opts = SlideshowOptions {
            loop_enabled: false,
            ..Default::default()
        };
        let mut ss = Slideshow::new(opts);
        assert_eq!(ss.start(3, Some(1), opts, 1, now), Some(1));
        assert_eq!(ss.step(1, now), Some(2));
        assert_eq!(ss.step(1, now), Some(2));
        assert_eq!(ss.step(-2, now), Some(0));
        ss.stop();
        assert!(!ss.is_active());
        assert_eq!(ss.current_index(), None);
        assert_eq!(ss.step(1, now), None);
    }

    #[test]
    fn empty_strip_never_starts() {
        let mut ss = Slideshow::default();
        assert_eq!(ss.start(0, None, SlideshowOptions::default(), 1, t()), None);
        assert!(!ss.is_active());
    }

    #[test]
    fn options_update_clamps_interval_and_reseeds_order() {
        let now = t();
        let mut ss = Slideshow::default();
        assert_eq!(
            ss.start(4, Some(2), SlideshowOptions::default(), 1, now),
            Some(2)
        );
        ss.set_options(
            SlideshowOptions {
                interval_secs: 999,
                loop_enabled: true,
                random_order: true,
            },
            now + Duration::from_secs(1),
            99,
        );
        assert_eq!(ss.options.interval_secs, 30);
        assert_eq!(ss.current_index(), Some(2));
        let mut sorted = build_order(4, true, 99);
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3]);
    }
}
