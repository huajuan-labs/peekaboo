//! Startup milestone tracking for M1-23: window-created vs first-pixel-visible.
//!
//! Pure, deterministic state machine (callers pass `Instant::now()`), so unit
//! tests never sleep. The shell emits one `peekaboo-startup <json>` line on stderr
//! once the relevant milestone is reached, or after `STARTUP_FALLBACK_TIMEOUT`
//! from window creation so external benchmark scripts never hang on a failed open.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Stderr line prefix consumed by `benches/baseline.py` and `benches/gui.ps1`.
pub const STARTUP_STDERR_PREFIX: &str = "peekaboo-startup ";

/// Maximum wait after window creation before emitting a fallback startup report.
pub const STARTUP_FALLBACK_TIMEOUT: Duration = Duration::from_millis(2_500);

fn ms_between(start: Instant, end: Instant) -> f64 {
    (end.saturating_duration_since(start).as_secs_f64() * 10_000.0).round() / 10.0
}

/// Collects process-start → window-created → first-render → first-pixel timings.
#[derive(Debug)]
pub struct StartupTracker {
    process_started_at: Instant,
    window_created_at: Instant,
    window_created_ms: f64,
    expects_image: bool,
    bare_window: bool,
    first_render_ms: Option<f64>,
    first_image_pixel_ms: Option<f64>,
    prepared_ready_ms: Option<f64>,
    emitted: bool,
}

impl StartupTracker {
    /// Constructs a tracker once the native window exists (`window_created_at`).
    /// All reported `*_ms` durations share the `process_started_at` time base.
    pub fn new(
        process_started_at: Instant,
        window_created_at: Instant,
        expects_image: bool,
        bare_window: bool,
    ) -> Self {
        Self {
            process_started_at,
            window_created_at,
            window_created_ms: ms_between(process_started_at, window_created_at),
            expects_image,
            bare_window,
            first_render_ms: None,
            first_image_pixel_ms: None,
            prepared_ready_ms: None,
            emitted: false,
        }
    }

    pub fn mark_first_render(&mut self, now: Instant) {
        if self.first_render_ms.is_none() {
            self.first_render_ms = Some(ms_between(self.process_started_at, now));
        }
    }

    pub fn mark_image_pixels(&mut self, now: Instant) {
        if self.first_image_pixel_ms.is_none() {
            self.first_image_pixel_ms = Some(ms_between(self.process_started_at, now));
        }
    }

    pub fn mark_prepared_ready(&mut self, now: Instant) {
        if self.prepared_ready_ms.is_none() {
            self.prepared_ready_ms = Some(ms_between(self.process_started_at, now));
        }
    }

    fn milestone_met(&self) -> bool {
        if self.bare_window || !self.expects_image {
            self.first_render_ms.is_some()
        } else {
            self.first_image_pixel_ms.is_some()
        }
    }

    /// `first_pixel_ms` since process start: first decoded image pixel
    /// upload when an image is expected, otherwise first UI render submission.
    pub fn first_pixel_ms(&self) -> Option<f64> {
        if self.expects_image && !self.bare_window {
            self.first_image_pixel_ms
        } else {
            self.first_render_ms
        }
    }

    pub fn should_emit(&self, now: Instant) -> bool {
        if self.emitted {
            return false;
        }
        self.milestone_met()
            || now.saturating_duration_since(self.window_created_at) >= STARTUP_FALLBACK_TIMEOUT
    }

    /// Builds the one-shot report if due; returns `None` afterwards so callers
    /// can never print a duplicate line.
    pub fn take_report(&mut self, now: Instant) -> Option<Value> {
        if !self.should_emit(now) {
            return None;
        }
        let complete = self.milestone_met();
        self.emitted = true;
        Some(json!({
            "schema_version": 1,
            "kind": "startup",
            "bare_window": self.bare_window,
            "expects_image": self.expects_image,
            "window_created_ms": self.window_created_ms,
            "first_render_ms": self.first_render_ms,
            "first_pixel_ms": self.first_pixel_ms(),
            "first_image_pixel_ms": self.first_image_pixel_ms,
            "prepared_ready_ms": self.prepared_ready_ms,
            "milestone_complete": complete,
        }))
    }

    pub fn format_line(value: &Value) -> String {
        format!("{STARTUP_STDERR_PREFIX}{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms_after(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn window_created_is_relative_to_process_start() {
        let t0 = Instant::now();
        let tracker = StartupTracker::new(t0, ms_after(t0, 42), false, false);
        assert_eq!(tracker.window_created_ms, 42.0);
    }

    #[test]
    fn idle_completes_at_first_render_and_emits_once() {
        let t0 = Instant::now();
        let mut tracker = StartupTracker::new(t0, ms_after(t0, 30), false, false);
        assert!(!tracker.should_emit(ms_after(t0, 35)));
        tracker.mark_first_render(ms_after(t0, 38));
        assert!(tracker.should_emit(ms_after(t0, 38)));
        let report = tracker.take_report(ms_after(t0, 38)).unwrap();
        assert_eq!(report["first_render_ms"], json!(38.0));
        assert_eq!(report["first_pixel_ms"], json!(38.0));
        assert_eq!(report["milestone_complete"], json!(true));
        assert!(tracker.take_report(ms_after(t0, 50)).is_none());
    }

    #[test]
    fn image_startup_waits_for_image_pixels_not_just_render_or_prepared_install() {
        let t0 = Instant::now();
        let mut tracker = StartupTracker::new(t0, ms_after(t0, 40), true, false);
        tracker.mark_first_render(ms_after(t0, 48));
        assert!(!tracker.should_emit(ms_after(t0, 48)));
        // Async prepared install happened, tiles still being painted on this frame.
        tracker.mark_prepared_ready(ms_after(t0, 95));
        assert_eq!(tracker.first_pixel_ms(), None);
        assert!(!tracker.should_emit(ms_after(t0, 95)));
        tracker.mark_image_pixels(ms_after(t0, 103));
        let report = tracker.take_report(ms_after(t0, 104)).unwrap();
        assert_eq!(report["window_created_ms"], json!(40.0));
        assert_eq!(report["prepared_ready_ms"], json!(95.0));
        assert_eq!(report["first_pixel_ms"], json!(103.0));
        assert_eq!(report["milestone_complete"], json!(true));
    }

    #[test]
    fn fallback_timeout_reports_null_first_pixel_honestly_on_failed_open() {
        let t0 = Instant::now();
        let mut tracker = StartupTracker::new(t0, ms_after(t0, 20), true, false);
        tracker.mark_first_render(ms_after(t0, 25));
        assert!(!tracker.should_emit(ms_after(t0, 2519)));
        assert!(tracker.should_emit(ms_after(t0, 2520)));
        let report = tracker.take_report(ms_after(t0, 2520)).unwrap();
        assert_eq!(report["first_pixel_ms"], Value::Null);
        assert_eq!(report["milestone_complete"], json!(false));
        assert!(tracker.take_report(ms_after(t0, 3000)).is_none());
    }

    #[test]
    fn bare_window_floor_completes_at_first_render() {
        let t0 = Instant::now();
        let mut tracker = StartupTracker::new(t0, ms_after(t0, 12), false, true);
        tracker.mark_first_render(ms_after(t0, 15));
        let report = tracker.take_report(ms_after(t0, 15)).unwrap();
        assert_eq!(report["bare_window"], json!(true));
        assert_eq!(report["first_pixel_ms"], json!(15.0));
    }
}
