//! Minimal shared Objective-C runtime declarations for macOS-only backends.
//!
//! Declared once per crate: multiple `#[link_name = "objc_msgSend"]`
//! declarations with different signatures trigger `clashing_extern_declarations`.
//! Callers transmute [`objc_msgSend`] to the exact ABI of the method they invoke.

#![cfg(target_os = "macos")]

use std::ffi::{c_char, c_void};

#[link(name = "objc")]
unsafe extern "C" {
    pub fn objc_getClass(name: *const c_char) -> *mut c_void;
    pub fn sel_registerName(name: *const c_char) -> *const c_void;
    /// Untyped entry point; every caller casts it to the target method's ABI.
    pub fn objc_msgSend();
}
