//! Frame coalescing and upload instrumentation for the GPUI canvas (M1-22).
//!
//! GPUI 0.2.2's `RenderImage` is immutable: every upload allocates a fresh
//! framebuffer-sized BGRA `Vec` and assigns a new `ImageId`, which replaces the
//! sprite-atlas texture. There is no public partial-texture-update API, so rapid
//! pan / zoom frames are coalesced instead: at most one render + upload per
//! [`UPLOAD_INTERVAL`]. The core renderer keeps its `last_frame` at the last
//! painted viewport, so a deferred frame paints the union of every skipped
//! viewport delta in a single dirty render.
//!
//! Full-frame repaints (open, resize, edits) and the first frame after an idle
//! period are never delayed, so single interactions keep zero added latency.
//!
//! This module is GPUI-free so the policy and rolling-second byte counters are
//! unit-testable on every target.

use std::collections::VecDeque;
use std::time::Duration;

/// Minimum spacing between full-canvas GPUI uploads during continuous panning (~30 Hz).
pub const UPLOAD_INTERVAL: Duration = Duration::from_millis(33);
/// Rolling window used for "bytes per second" counters.
pub const STATS_WINDOW: Duration = Duration::from_secs(1);
/// A frame interval above twice a 60 Hz refresh (33 ms) is a hitch (BENCH-04).
/// Reported for regression visibility; only p95 is gated by ADR 0001.
pub const HITCH_INTERVAL_MS: f64 = 33.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecision {
    /// Render the dirty frame now and upload it.
    RenderNow,
    /// Skip this frame; schedule a flush after `wait`.
    Defer { wait: Duration },
}

#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    at_micros: u128,
    work: Duration,
    render: Duration,
    upload: Duration,
    interval: Duration,
    alloc_bytes: u64,
    uploaded_bytes: u64,
    dirty_bytes: u64,
    deferred: bool,
}

/// Rolling one-second upload statistics plus cumulative pan-bench totals.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameStats {
    pub frames: u64,
    pub uploads: u64,
    pub deferred_frames: u64,
    pub alloc_bytes_per_sec: u64,
    pub uploaded_bytes_per_sec: u64,
    pub dirty_bytes_per_sec: u64,
    pub frame_p95_ms: f64,
    pub render_p95_ms: f64,
    pub upload_p95_ms: f64,
    pub interval_p95_ms: f64,
    pub frame_p99_ms: f64,
    pub render_p99_ms: f64,
    pub upload_p99_ms: f64,
    pub interval_p99_ms: f64,
    pub hitch_count: u64,
    pub total_frames: u64,
    pub total_uploads: u64,
    pub total_deferred_frames: u64,
    pub total_alloc_bytes: u64,
    pub total_uploaded_bytes: u64,
    pub total_dirty_bytes: u64,
}

/// Decides when a dirty frame may render/upload and keeps byte counters.
#[derive(Debug, Default)]
pub struct FrameCoalescer {
    last_upload_micros: Option<u128>,
    last_frame_micros: Option<u128>,
    samples: VecDeque<Sample>,
    total_frames: u64,
    total_uploads: u64,
    total_deferred: u64,
    total_alloc_bytes: u64,
    total_uploaded_bytes: u64,
    total_dirty_bytes: u64,
}

impl FrameCoalescer {
    /// Returns whether a dirty frame should be rendered now or coalesced.
    ///
    /// `force` is set for full-frame repaints and canvas resizes, which must not
    /// be delayed. The first frame after an idle period also renders immediately.
    pub fn plan(&self, force: bool, now_micros: u128) -> FrameDecision {
        let Some(last) = self.last_upload_micros else {
            return FrameDecision::RenderNow;
        };
        if force {
            return FrameDecision::RenderNow;
        }
        let elapsed = now_micros.saturating_sub(last);
        let interval = UPLOAD_INTERVAL.as_micros();
        if elapsed >= interval {
            FrameDecision::RenderNow
        } else {
            FrameDecision::Defer {
                wait: Duration::from_micros((interval - elapsed) as u64),
            }
        }
    }

    /// Records a rendered + uploaded frame. `alloc_bytes` is the full BGRA buffer
    /// handed to GPUI; `dirty_bytes` is the portion rewritten from the core framebuffer.
    pub fn record_upload(
        &mut self,
        now_micros: u128,
        work: Duration,
        render: Duration,
        upload: Duration,
        alloc_bytes: u64,
        dirty_bytes: u64,
    ) {
        let interval = self
            .last_frame_micros
            .map(|last| Duration::from_micros(now_micros.saturating_sub(last) as u64))
            .unwrap_or_default();
        self.last_upload_micros = Some(now_micros);
        self.last_frame_micros = Some(now_micros);
        self.total_frames += 1;
        self.total_uploads += 1;
        self.total_alloc_bytes += alloc_bytes;
        self.total_uploaded_bytes += alloc_bytes;
        self.total_dirty_bytes += dirty_bytes;
        self.push(Sample {
            at_micros: now_micros,
            work,
            render,
            upload,
            interval,
            alloc_bytes,
            uploaded_bytes: alloc_bytes,
            dirty_bytes,
            deferred: false,
        });
    }

    /// Records a frame skipped by coalescing (no GPUI allocation or upload).
    pub fn record_deferred(&mut self, now_micros: u128) {
        let interval = self
            .last_frame_micros
            .map(|last| Duration::from_micros(now_micros.saturating_sub(last) as u64))
            .unwrap_or_default();
        self.last_frame_micros = Some(now_micros);
        self.total_frames += 1;
        self.total_deferred += 1;
        self.push(Sample {
            at_micros: now_micros,
            interval,
            deferred: true,
            ..Sample::default()
        });
    }

    /// Rolling one-second throughput plus cumulative totals.
    pub fn stats(&self, now_micros: u128) -> FrameStats {
        let window_start = now_micros.saturating_sub(STATS_WINDOW.as_micros());
        let mut frames = 0;
        let mut uploads = 0;
        let mut deferred = 0;
        let mut alloc_bytes = 0;
        let mut uploaded_bytes = 0;
        let mut dirty_bytes = 0;
        let mut work = Vec::new();
        let mut render = Vec::new();
        let mut upload = Vec::new();
        let mut interval = Vec::new();
        for sample in &self.samples {
            if sample.at_micros < window_start {
                continue;
            }
            frames += 1;
            if sample.deferred {
                deferred += 1;
            } else {
                uploads += 1;
                alloc_bytes += sample.alloc_bytes;
                uploaded_bytes += sample.uploaded_bytes;
                dirty_bytes += sample.dirty_bytes;
                work.push(sample.work.as_secs_f64() * 1000.0);
                render.push(sample.render.as_secs_f64() * 1000.0);
                upload.push(sample.upload.as_secs_f64() * 1000.0);
            }
            interval.push(sample.interval.as_secs_f64() * 1000.0);
        }
        // Divide by the elapsed second (or the shorter span since the first sample)
        // so short runs are not understated.
        let span_micros = match self.samples.front() {
            Some(first)
                if now_micros.saturating_sub(first.at_micros) < STATS_WINDOW.as_micros() =>
            {
                now_micros.saturating_sub(first.at_micros).max(1)
            }
            _ => STATS_WINDOW.as_micros(),
        };
        let per_sec = |bytes: u64| ((bytes as u128).saturating_mul(1_000_000) / span_micros) as u64;
        FrameStats {
            frames,
            uploads,
            deferred_frames: deferred,
            alloc_bytes_per_sec: per_sec(alloc_bytes),
            uploaded_bytes_per_sec: per_sec(uploaded_bytes),
            dirty_bytes_per_sec: per_sec(dirty_bytes),
            frame_p95_ms: percentile(&mut work, 95),
            render_p95_ms: percentile(&mut render, 95),
            upload_p95_ms: percentile(&mut upload, 95),
            interval_p95_ms: percentile(&mut interval, 95),
            frame_p99_ms: percentile(&mut work, 99),
            render_p99_ms: percentile(&mut render, 99),
            upload_p99_ms: percentile(&mut upload, 99),
            interval_p99_ms: percentile(&mut interval, 99),
            hitch_count: interval
                .iter()
                .filter(|ms| **ms > HITCH_INTERVAL_MS)
                .count() as u64,
            total_frames: self.total_frames,
            total_uploads: self.total_uploads,
            total_deferred_frames: self.total_deferred,
            total_alloc_bytes: self.total_alloc_bytes,
            total_uploaded_bytes: self.total_uploaded_bytes,
            total_dirty_bytes: self.total_dirty_bytes,
        }
    }

    fn push(&mut self, sample: Sample) {
        self.samples.push_back(sample);
        let cutoff = sample.at_micros.saturating_sub(STATS_WINDOW.as_micros());
        while self
            .samples
            .front()
            .is_some_and(|first| first.at_micros < cutoff)
        {
            self.samples.pop_front();
        }
    }
}

fn percentile(values: &mut [f64], pct: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let idx = (values.len() * pct / 100).min(values.len() - 1);
    (values[idx] * 100.0).round() / 100.0
}

/// Average bytes per second over an entire panning run (not just the rolling window).
pub fn average_per_sec(total_bytes: u64, elapsed: Duration) -> u64 {
    let micros = elapsed.as_micros().max(1);
    ((total_bytes as u128).saturating_mul(1_000_000) / micros) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Controllable monotonic clock so tests can drive time directly.
    #[derive(Debug, Clone, Copy)]
    struct CoalesceClock {
        now_micros: u128,
    }

    impl CoalesceClock {
        fn new(now_micros: u128) -> Self {
            Self { now_micros }
        }

        fn advance(&mut self, by: Duration) {
            self.now_micros += by.as_micros();
        }

        fn now_micros(&self) -> u128 {
            self.now_micros
        }
    }

    fn clock() -> CoalesceClock {
        CoalesceClock::new(1_000_000)
    }

    #[test]
    fn first_dirty_frame_is_immediate_and_subsequent_frames_coalesce() {
        let mut clock = clock();
        let mut coalescer = FrameCoalescer::default();
        assert_eq!(
            coalescer.plan(false, clock.now_micros()),
            FrameDecision::RenderNow
        );
        coalescer.record_upload(
            clock.now_micros(),
            Duration::from_millis(3),
            Duration::from_millis(2),
            Duration::from_millis(2),
            1000,
            256,
        );

        // 60 pointer frames at 8 ms intervals over 480 ms: at most one upload per 33 ms.
        let mut uploads = 1;
        for _ in 0..60 {
            clock.advance(Duration::from_millis(8));
            match coalescer.plan(false, clock.now_micros()) {
                FrameDecision::RenderNow => {
                    coalescer.record_upload(
                        clock.now_micros(),
                        Duration::from_millis(3),
                        Duration::from_millis(2),
                        Duration::from_millis(2),
                        1000,
                        256,
                    );
                    uploads += 1;
                }
                FrameDecision::Defer { wait } => {
                    assert!(!wait.is_zero());
                    assert!(wait <= UPLOAD_INTERVAL);
                    coalescer.record_deferred(clock.now_micros());
                }
            }
        }
        assert!(uploads <= 16, "expected coalescing, got {uploads} uploads");
        assert!(uploads >= 12, "expected steady uploads, got {uploads}");
        let stats = coalescer.stats(clock.now_micros());
        assert_eq!(stats.total_frames, 61);
        assert_eq!(stats.total_uploads, uploads);
        assert_eq!(stats.total_deferred_frames, 61 - uploads);
        assert_eq!(stats.total_alloc_bytes, uploads * 1000);
    }

    #[test]
    fn full_repaint_bypasses_coalescing() {
        let mut clock = clock();
        let mut coalescer = FrameCoalescer::default();
        coalescer.record_upload(
            clock.now_micros(),
            Duration::from_millis(3),
            Duration::from_millis(2),
            Duration::from_millis(2),
            100,
            100,
        );
        clock.advance(Duration::from_millis(4));
        assert_eq!(
            coalescer.plan(true, clock.now_micros()),
            FrameDecision::RenderNow
        );
        assert_eq!(
            coalescer.plan(false, clock.now_micros()),
            FrameDecision::Defer {
                wait: Duration::from_millis(29)
            }
        );
    }

    #[test]
    fn rolling_stats_expire_old_samples_and_report_p95() {
        let mut clock = clock();
        let mut coalescer = FrameCoalescer::default();
        for i in 0..10 {
            coalescer.record_upload(
                clock.now_micros(),
                Duration::from_millis(2 + i),
                Duration::from_millis(1),
                Duration::from_millis(1),
                100,
                50,
            );
            clock.advance(Duration::from_millis(100));
        }
        let stats = coalescer.stats(clock.now_micros());
        assert_eq!(stats.uploads, 10);
        assert_eq!(stats.alloc_bytes_per_sec, 1000);
        assert_eq!(stats.uploaded_bytes_per_sec, 1000);
        assert_eq!(stats.dirty_bytes_per_sec, 500);
        assert!(stats.frame_p95_ms >= 10.0, "p95 was {}", stats.frame_p95_ms);
        assert_eq!(stats.frame_p99_ms, 11.0);
        assert_eq!(stats.render_p99_ms, 1.0);
        assert_eq!(stats.upload_p99_ms, 1.0);
        assert_eq!(stats.interval_p99_ms, 100.0);
        // 100 ms spacing exceeds the 33 ms hitch threshold on 9 of 10 intervals.
        assert_eq!(stats.hitch_count, 9);
        assert_eq!(stats.upload_p95_ms, 1.0);

        // Advance past the 1-second window without new uploads: rates drop to zero.
        clock.advance(Duration::from_millis(1100));
        let quiet = coalescer.stats(clock.now_micros());
        assert_eq!(quiet.uploads, 0);
        assert_eq!(quiet.alloc_bytes_per_sec, 0);
        assert_eq!(quiet.total_uploads, 10);
    }

    #[test]
    fn hitch_count_tracks_only_intervals_above_33ms() {
        let mut clock = clock();
        let mut coalescer = FrameCoalescer::default();
        // 20 smooth frames at 16 ms, then 3 hitches at 40 ms.
        for interval in [16, 16, 16, 16, 40, 16, 16, 16, 16, 40, 16, 16, 40] {
            coalescer.record_upload(
                clock.now_micros(),
                Duration::from_millis(2),
                Duration::from_millis(1),
                Duration::from_millis(1),
                100,
                50,
            );
            clock.advance(Duration::from_millis(interval));
        }
        // One trailing frame observes the last 40 ms gap.
        coalescer.record_deferred(clock.now_micros());
        let stats = coalescer.stats(clock.now_micros());
        assert_eq!(stats.hitch_count, 3);
        assert_eq!(stats.interval_p95_ms, 40.0);
        assert_eq!(stats.interval_p99_ms, 40.0);
        assert_eq!(stats.frame_p99_ms, 2.0);
    }

    #[test]
    fn average_per_sec_matches_elapsed_time() {
        assert_eq!(
            average_per_sec(2_000_000, Duration::from_millis(250)),
            8_000_000
        );
        // Zero elapsed time is clamped to 1 µs to avoid division by zero.
        assert_eq!(average_per_sec(100, Duration::ZERO), 100 * 1_000_000);
    }
}
