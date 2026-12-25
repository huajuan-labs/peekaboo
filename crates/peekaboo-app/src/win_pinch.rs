//! Windows Precision Touchpad pinch-zoom backend.
//!
//! GPUI 0.2.2's Windows backend translates `WM_MOUSEWHEEL` into a
//! `ScrollWheelEvent` with `ScrollDelta::Lines` scaled by the user's
//! `wheel_scroll_lines` setting. A Precision Touchpad pinch arrives as
//! `WM_MOUSEWHEEL` with `MK_CONTROL` and a *fractional* wheel delta; rounding
//! that into line steps makes the pinch chunky and insensitive compared to the
//! macOS `NSEvent.magnification` path.
//!
//! This backend subclasses the GPUI window's `WNDPROC` and intercepts exactly
//! that `MK_CONTROL` wheel stream: it reads the raw high-word delta, converts
//! it to a magnification delta on the same scale as macOS, records it in the
//! shared [`crate::pinch`] queue, and posts a private `WM_APP` message so the
//! shell redraws once per frame. Every other message is forwarded to GPUI's
//! original procedure untouched (`GWLP_USERDATA` is never touched).
//!
//! Uses only `user32.dll` entry points already linked into every Windows GUI
//! process — no new crate dependency and no background threads.

#![cfg(target_os = "windows")]

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};

use gpui::{AsyncApp, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::pinch::record_magnification;

/// `WM_MOUSEWHEEL` (winuser.h).
const WM_MOUSEWHEEL: u32 = 0x020A;
/// `WM_NCDESTROY` (winuser.h).
const WM_NCDESTROY: u32 = 0x0082;
/// `MK_CONTROL` (winuser.h): the low word of `wParam` for a Ctrl-modified wheel.
const MK_CONTROL: usize = 0x0008;
/// `WHEEL_DELTA` (winuser.h): one full wheel notch.
const WHEEL_DELTA: f32 = 120.0;
/// `GWLP_WNDPROC` (winuser.h).
const GWLP_WNDPROC: i32 = -4;
/// `WM_APP` base for app-private messages (winuser.h).
const WM_APP: u32 = 0x8000;
/// Private message posted by the subclass to coalesce redraws.
const WM_PINCH_REFRESH: u32 = WM_APP + 0x50;

type Hwnd = *mut core::ffi::c_void;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowLongPtrW(hwnd: Hwnd, nindex: i32, dwnewlong: isize) -> isize;
    fn CallWindowProcW(prev: WndProc, hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
    #[cfg(test)]
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Hwnd,
        instance: Hwnd,
        param: *mut core::ffi::c_void,
    ) -> Hwnd;
    #[cfg(test)]
    fn DestroyWindow(hwnd: Hwnd) -> i32;
}

/// Original GPUI window procedure, restored on teardown.
static PREV_PROC: AtomicIsize = AtomicIsize::new(0);
/// Window we subclassed (0 when inactive).
static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
/// Set while a redraw request is already queued, to coalesce pinch bursts.
static REFRESH_SCHEDULED: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// `AsyncApp` is `!Send`; the subclass runs on the UI thread that created
    /// the window, so a thread-local handle is sufficient.
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
}

/// Converts a raw `WM_MOUSEWHEEL` high-word delta into a magnification delta on
/// the same scale as macOS `NSEvent.magnification` (see
/// [`crate::state::zoom_factor_from_magnification`]). A Precision Touchpad
/// pinch emits fractional wheel deltas, so a full notch maps to `1.0` and
/// small steps stay smooth.
pub(crate) fn magnification_from_wheel_delta(raw_delta: i16) -> f32 {
    raw_delta as f32 / WHEEL_DELTA
}

/// Installs the subclass on the GPUI window's HWND. Returns `true` on success.
pub(super) fn install(app: AsyncApp, window: &Window) -> bool {
    // `Window` has an inherent `window_handle()` returning GPUI's
    // `AnyWindowHandle`; call the trait method to reach the raw HWND.
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return false;
    };
    let hwnd = win32.hwnd.get() as Hwnd;
    if hwnd.is_null() {
        return false;
    }
    APP.with(|slot| *slot.borrow_mut() = Some(app));
    if TARGET_HWND.load(Ordering::Relaxed) == hwnd as isize {
        return true;
    }
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            subclass_proc as *const () as usize as isize,
        );
        if prev == 0 {
            APP.with(|slot| *slot.borrow_mut() = None);
            return false;
        }
        PREV_PROC.store(prev, Ordering::Relaxed);
        TARGET_HWND.store(hwnd as isize, Ordering::Relaxed);
    }
    true
}

/// Restores the original window procedure on quit.
pub(super) fn uninstall() {
    let hwnd = TARGET_HWND.swap(0, Ordering::Relaxed) as Hwnd;
    let prev = PREV_PROC.swap(0, Ordering::Relaxed);
    if !hwnd.is_null() && prev != 0 {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev);
        }
    }
    REFRESH_SCHEDULED.store(0, Ordering::Relaxed);
    APP.with(|slot| *slot.borrow_mut() = None);
}

unsafe extern "system" fn subclass_proc(
    hwnd: Hwnd,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    unsafe {
        if msg == WM_MOUSEWHEEL && (wparam & 0xFFFF) & MK_CONTROL != 0 {
            let raw_delta = ((wparam >> 16) & 0xFFFF) as i16;
            let magnification = magnification_from_wheel_delta(raw_delta);
            if magnification != 0.0 {
                record_magnification(magnification);
                schedule_refresh(hwnd);
            }
            // Consume: GPUI must not also apply its chunky Ctrl+wheel zoom.
            return 0;
        }
        if msg == WM_PINCH_REFRESH {
            REFRESH_SCHEDULED.store(0, Ordering::Relaxed);
            APP.with(|slot| {
                if let Some(app) = slot.borrow().clone() {
                    let _ = app.refresh();
                }
            });
            return 0;
        }
        if msg == WM_NCDESTROY {
            // The window is going away; forget our hook without restoring.
            TARGET_HWND.store(0, Ordering::Relaxed);
            PREV_PROC.store(0, Ordering::Relaxed);
            REFRESH_SCHEDULED.store(0, Ordering::Relaxed);
        }
        let prev = PREV_PROC.load(Ordering::Relaxed);
        if prev == 0 {
            return 0;
        }
        let prev: WndProc = std::mem::transmute(prev);
        CallWindowProcW(prev, hwnd, msg, wparam, lparam)
    }
}

/// Posts a private redraw message unless one is already pending.
fn schedule_refresh(hwnd: Hwnd) {
    if REFRESH_SCHEDULED.swap(1, Ordering::Relaxed) != 0 {
        return;
    }
    let posted = unsafe { PostMessageW(hwnd, WM_PINCH_REFRESH, 0, 0) };
    if posted == 0 {
        REFRESH_SCHEDULED.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_delta_maps_to_magnification_scale() {
        assert_eq!(magnification_from_wheel_delta(0), 0.0);
        assert_eq!(magnification_from_wheel_delta(120), 1.0);
        assert_eq!(magnification_from_wheel_delta(-120), -1.0);
        assert!((magnification_from_wheel_delta(12) - 0.1).abs() < 1e-6);
        // A precision touchpad pinch sends small fractional deltas; they must
        // stay well below the per-event clamp so the zoom feels smooth.
        assert!(magnification_from_wheel_delta(5).abs() < 0.1);
    }

    #[test]
    fn subclass_install_and_uninstall_round_trips() {
        // Uses the process's own hidden window so the test needs no GPUI event
        // loop; verifies SetWindowLongPtrW succeeds and restores cleanly.
        unsafe {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = "peekaboo-pinch-test\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert!(!hwnd.is_null());
            let prev = SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                subclass_proc as *const () as usize as isize,
            );
            assert_ne!(prev, 0);
            let restored = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev);
            assert_eq!(restored, subclass_proc as *const () as usize as isize);
            DestroyWindow(hwnd);
        }
    }
}
