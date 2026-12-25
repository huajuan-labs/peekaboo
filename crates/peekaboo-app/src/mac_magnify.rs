//! macOS trackpad pinch (magnify) bridge.
//!
//! GPUI 0.2.2's macOS backend translates `NSScrollWheel` but never
//! `NSEventTypeMagnify`, so a real two-finger pinch never reached the shell.
//! This module installs a local `NSEvent` monitor for `NSEventMaskMagnify`,
//! records each `magnification` delta in a shared queue, and schedules a
//! coalesced GPUI redraw on the main thread so the shell can apply anchored
//! zoom. It uses only system Objective-C / libSystem functions already present
//! on macOS — no new crate dependency, no network, no files, no background
//! polling.

#![cfg(target_os = "macos")]

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard};

use gpui::AsyncApp;

/// `NSEventTypeMagnify = 30`, `NSEventMaskMagnify = 1 << 30` (AppKit `NSEvent.h`).
const NSEVENT_MASK_MAGNIFY: u64 = 1 << 30;
/// `BLOCK_IS_GLOBAL` (`Block_private.h`).
const BLOCK_IS_GLOBAL: c_int = 1 << 28;

type Id = *mut c_void;
type Sel = *const c_void;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_getClass(name: *const c_char) -> Id;
    static _NSConcreteGlobalBlock: c_void;
}

#[link(name = "System")]
unsafe extern "C" {
    /// `dispatch_get_main_queue()` is an inline macro returning the address of
    /// `_dispatch_main_q` (libdispatch), so reference the global directly.
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *mut c_void,
        context: *mut c_void,
        work: Option<unsafe extern "C" fn(*mut c_void)>,
    );
}

#[repr(C)]
struct BlockDescriptor {
    reserved: u64,
    size: u64,
}

/// ABI of a global Objective-C block with no captures (32 bytes on arm64).
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: c_int,
    reserved: c_int,
    invoke: unsafe extern "C" fn(*const Block, Id) -> Id,
    descriptor: *const BlockDescriptor,
}

// A global Objective-C block is immutable constant data; AppKit only reads it.
unsafe impl Sync for Block {}

static DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<Block>() as u64,
};

static MAGNIFY_BLOCK: Block = Block {
    isa: std::ptr::addr_of!(_NSConcreteGlobalBlock).cast(),
    flags: BLOCK_IS_GLOBAL,
    reserved: 0,
    invoke: handle_magnify,
    descriptor: &DESCRIPTOR,
};

static MONITOR: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static REFRESH_SCHEDULED: AtomicBool = AtomicBool::new(false);
/// AppKit may invoke the local monitor off the main thread; keep deltas shared.
static PENDING: Mutex<Vec<f32>> = Mutex::new(Vec::new());

thread_local! {
    /// `AsyncApp` is !Send, so it stays on the main thread where `install` runs.
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
}

fn lock_pending() -> MutexGuard<'static, Vec<f32>> {
    PENDING.lock().unwrap_or_else(|err| err.into_inner())
}

/// Installs the local magnify event monitor. Called once on the main thread
/// inside `app.run` with `cx.to_async()`. Returns `true` on success.
pub fn install(app: AsyncApp) -> bool {
    APP.with(|slot| *slot.borrow_mut() = Some(app));
    install_monitor()
}

/// Registers the global Objective-C block with AppKit (idempotent).
fn install_monitor() -> bool {
    if !MONITOR.load(Ordering::Relaxed).is_null() {
        return true;
    }
    unsafe {
        let ns_event = objc_getClass(c"NSEvent".as_ptr());
        let add_monitor =
            sel_registerName(c"addLocalMonitorForEventsMatchingMask:handler:".as_ptr());
        let call: unsafe extern "C" fn(Id, Sel, u64, *const Block) -> Id =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let monitor = call(ns_event, add_monitor, NSEVENT_MASK_MAGNIFY, &MAGNIFY_BLOCK);
        if monitor.is_null() {
            return false;
        }
        MONITOR.store(monitor, Ordering::Relaxed);
        true
    }
}

/// Removes the monitor on app quit.
pub fn uninstall() {
    unsafe {
        let monitor = MONITOR.swap(ptr::null_mut(), Ordering::Relaxed);
        if !monitor.is_null() {
            let ns_event = objc_getClass(c"NSEvent".as_ptr());
            let remove = sel_registerName(c"removeMonitor:".as_ptr());
            let call: unsafe extern "C" fn(Id, Sel, Id) =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            call(ns_event, remove, monitor);
        }
    }
    REFRESH_SCHEDULED.store(false, Ordering::Relaxed);
    lock_pending().clear();
    APP.with(|slot| *slot.borrow_mut() = None);
}

/// Drains magnification deltas recorded since the last render.
pub fn take_pending() -> Vec<f32> {
    std::mem::take(&mut *lock_pending())
}

/// Queues one magnification delta and schedules a coalesced redraw.
fn record_magnification(magnification: f64) {
    if !magnification.is_finite() || magnification == 0.0 {
        return;
    }
    lock_pending().push(magnification as f32);
    // Schedule on the main dispatch queue so the !Send AsyncApp is only ever
    // touched on the main thread, outside GPUI's synchronous event dispatch.
    if REFRESH_SCHEDULED.swap(true, Ordering::Relaxed) {
        return;
    }
    unsafe {
        dispatch_async_f(
            ptr::addr_of!(_dispatch_main_q).cast_mut().cast(),
            ptr::null_mut(),
            Some(refresh_on_main),
        );
    }
}

unsafe extern "C" fn refresh_on_main(_context: *mut c_void) {
    let app = APP.with(|slot| slot.borrow().clone());
    match app {
        Some(app) => {
            let executor = app.foreground_executor().clone();
            executor
                .spawn(async move {
                    REFRESH_SCHEDULED.store(false, Ordering::Relaxed);
                    let _ = app.refresh();
                })
                .detach();
        }
        None => REFRESH_SCHEDULED.store(false, Ordering::Relaxed),
    }
}

unsafe extern "C" fn handle_magnify(_block: *const Block, event: Id) -> Id {
    unsafe {
        if event.is_null() {
            return ptr::null_mut();
        }
        let sel_magnification = sel_registerName(c"magnification".as_ptr());
        let get_magnification: unsafe extern "C" fn(Id, Sel) -> f64 =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        record_magnification(get_magnification(event, sel_magnification));
        // Consume the event: GPUI 0.2.2 has no NSEventTypeMagnify translation.
        ptr::null_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_block_monitor_installs_and_uninstalls() {
        assert!(install_monitor());
        assert!(!MONITOR.load(Ordering::Relaxed).is_null());
        uninstall();
        assert!(MONITOR.load(Ordering::Relaxed).is_null());
    }

    #[test]
    fn magnification_queue_drains_and_ignores_non_finite_values() {
        let _ = take_pending();
        record_magnification(0.02);
        record_magnification(-0.03);
        record_magnification(0.0);
        record_magnification(f64::NAN);
        record_magnification(f64::INFINITY);
        assert_eq!(take_pending(), vec![0.02, -0.03]);
        assert!(take_pending().is_empty());
    }
}
