//! Native trackpad pinch-zoom bridge shared by the macOS and Windows shells.
//!
//! GPUI 0.2.2 translates wheel and keyboard events on both platforms, but it
//! never translates a native trackpad pinch:
//! - macOS delivers `NSEventTypeMagnify`, which GPUI drops.
//! - Windows delivers Precision Touchpad pinches as `WM_MOUSEWHEEL` with
//!   `MK_CONTROL` and a small fractional delta; GPUI rounds that into chunky
//!   line steps (`wheel_scroll_lines`) so the pinch feels coarse and
//!   insensitive.
//!
//! Each platform backend records raw magnification deltas into the shared
//! queue below and schedules a coalesced redraw on the UI thread. The shell
//! drains the queue once per frame and applies the same anchored exponential
//! zoom ([`crate::state::zoom_factor_from_magnification`]) on every platform.
//!
//! On Linux the shell falls back to the existing Ctrl+wheel path; see
//! `docs/CLI.md`.

#![cfg(any(target_os = "macos", target_os = "windows"))]

use std::sync::{Mutex, MutexGuard};

use gpui::{AsyncApp, Window};

#[cfg(target_os = "macos")]
#[path = "mac_magnify.rs"]
mod backend;

#[cfg(target_os = "windows")]
#[path = "win_pinch.rs"]
mod backend;

/// Shared queue of native magnification deltas (one per pinch event).
static PENDING: Mutex<Vec<f32>> = Mutex::new(Vec::new());

fn lock_pending() -> MutexGuard<'static, Vec<f32>> {
    PENDING.lock().unwrap_or_else(|err| err.into_inner())
}

/// Records one native magnification delta. Non-finite and zero deltas are
/// ignored so a driver spike can never corrupt the viewport.
pub(crate) fn record_magnification(magnification: f32) {
    if !magnification.is_finite() || magnification == 0.0 {
        return;
    }
    lock_pending().push(magnification);
}

/// Drains the deltas recorded since the last render.
pub fn take_pending() -> Vec<f32> {
    std::mem::take(&mut *lock_pending())
}

/// Installs the native pinch bridge for the main window. Returns `true` when
/// the platform hook is active. Safe to call once, on the UI thread.
pub fn install(app: AsyncApp, window: &Window) -> bool {
    backend::install(app, window)
}

/// Removes the native pinch bridge on quit and clears queued deltas.
pub fn uninstall() {
    backend::uninstall();
    lock_pending().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_queue_drains_and_ignores_non_finite_values() {
        let _ = take_pending();
        record_magnification(0.02);
        record_magnification(-0.03);
        record_magnification(0.0);
        record_magnification(f32::NAN);
        record_magnification(f32::INFINITY);
        assert_eq!(take_pending(), vec![0.02, -0.03]);
        assert!(take_pending().is_empty());
    }
}
