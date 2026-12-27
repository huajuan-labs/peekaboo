//! Per-window/display destination profile probe (M3-09).
//!
//! Uses the platform colour-management API already present on the host — no new crate
//! dependency, no network, no background service. When the profile cannot be resolved or
//! is not one of the known matrix + TRC profiles, the caller falls back to sRGB, where
//! the display pass is a no-op unless the source embeds an ICC profile.

use peekaboo_core::DisplayProfile;

/// Reads the destination display profile through the host platform API.
#[cfg(target_os = "macos")]
pub fn probe_display_profile() -> DisplayProfile {
    use std::ffi::{c_char, c_void};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyColorSpace(display: u32) -> *const c_void;
        fn CGColorSpaceCopyName(space: *const c_void) -> *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFStringGetLength(s: *const c_void) -> isize;
        fn CFStringGetCString(
            s: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
    }

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    unsafe {
        let space = CGDisplayCopyColorSpace(CGMainDisplayID());
        if space.is_null() {
            return DisplayProfile::Srgb;
        }
        let name_ref = CGColorSpaceCopyName(space);
        CFRelease(space);
        if name_ref.is_null() {
            return DisplayProfile::Srgb;
        }
        let len = CFStringGetLength(name_ref);
        let mut buf = vec![0_u8; (len.saturating_mul(4) + 1).clamp(1, 256) as usize];
        let ok = CFStringGetCString(
            name_ref,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        );
        CFRelease(name_ref);
        if ok == 0 {
            return DisplayProfile::Srgb;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..end]);
        DisplayProfile::from_name(&name)
    }
}

/// Reads the destination display profile through Windows ICM (`GetICMProfileW`).
#[cfg(target_os = "windows")]
pub fn probe_display_profile() -> DisplayProfile {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetICMProfileW(hdc: *mut c_void, size: *mut u32, name: *mut u16) -> i32;
    }

    unsafe {
        let hdc = GetDC(ptr::null_mut());
        if hdc.is_null() {
            return DisplayProfile::Srgb;
        }
        let mut size = 260_u32;
        let mut path = vec![0_u16; size as usize];
        let ok = GetICMProfileW(hdc, &mut size, path.as_mut_ptr());
        ReleaseDC(ptr::null_mut(), hdc);
        if ok == 0 {
            return DisplayProfile::Srgb;
        }
        let len = (size as usize).min(path.len());
        let name = OsString::from_wide(&path[..len])
            .to_string_lossy()
            .into_owned();
        // The ICC profile path/name is matched by known profile names; an unrecognised
        // or unreadable profile falls back to sRGB.
        let from_path = DisplayProfile::from_name(&name);
        if from_path != DisplayProfile::Srgb {
            return from_path;
        }
        let bytes = std::fs::read(&name).unwrap_or_default();
        if bytes.len() > peekaboo_core::MAX_ICC_BYTES {
            return DisplayProfile::Srgb;
        }
        peekaboo_core::parse_icc(&bytes)
            .and_then(|info| info.name)
            .map(|icc_name| DisplayProfile::from_name(&icc_name))
            .unwrap_or(DisplayProfile::Srgb)
    }
}

/// Linux and other hosts have no per-window ICC probe in this build; sRGB is the
/// documented no-op destination.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn probe_display_profile() -> DisplayProfile {
    DisplayProfile::Srgb
}
