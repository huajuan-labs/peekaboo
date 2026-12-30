//! macOS ImageIO bridge for formats the in-process Rust core does not decode.
//!
//! Uses the system ImageIO / CoreGraphics frameworks already present on macOS — no new
//! crate dependency, no network, no background indexing. HEIC/HEIF, AVIF, JPEG XL, WebP,
//! camera RAW, GIF, TIFF, BMP, ICO, PSD and SVG go through the OS codec when available.
//!
//! Decoding is bounded: the OS codec only ever produces a proxy whose RGBA frame fits the
//! profile's decode budget (`DecodeLimits::max_alloc_bytes`). The proxy is encoded to PNG
//! and fed into the normal ingest pipeline; source files are never modified.

#![cfg(target_os = "macos")]

use std::ffi::{c_char, c_void};
use std::path::Path;
use std::ptr;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use peekaboo_core::{DecodeLimits, ThumbnailImage};

type CFStringRef = *const c_void;
type CFURLRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFNumberRef = *const c_void;

type CGImageSourceRef = *const c_void;
type CGImageRef = *const c_void;
type CGColorSpaceRef = *const c_void;
type CGContextRef = *const c_void;

/// Opaque mirror of CoreFoundation callback structs; only their addresses are passed back.
#[repr(C)]
struct CFDictionaryKeyCallBacks {
    _private: [u8; 0],
}

#[repr(C)]
struct CFDictionaryValueCallBacks {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: i32 = 3;
const K_CF_URL_POSIX_PATH_STYLE: i32 = 0;
/// kCGImageAlphaPremultipliedLast (1) | kCGBitmapByteOrder32Big (4 << 12): RGBA bytes.
const RGBA_BITMAP_INFO: u32 = 1 | (4 << 12);
/// Hard ceiling on the longest proxy edge, independent of the profile budget.
const MAX_PROXY_EDGE: u32 = 8192;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
    static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
    static kCFBooleanTrue: *const c_void;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFURLCreateWithFileSystemPath(
        alloc: *const c_void,
        file_path: CFStringRef,
        path_style: i32,
        is_directory: bool,
    ) -> CFURLRef;
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberCreate(alloc: *const c_void, the_type: i32, value_ptr: *const c_void)
    -> CFNumberRef;
    fn CFNumberGetValue(number: CFNumberRef, the_type: i32, value_ptr: *mut c_void) -> bool;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImageSourceCreateThumbnailFromImageAlways: CFStringRef;
    static kCGImageSourceCreateThumbnailWithTransform: CFStringRef;
    static kCGImageSourceThumbnailMaxPixelSize: CFStringRef;
    fn CGImageSourceCreateWithURL(url: CFURLRef, options: CFDictionaryRef) -> CGImageSourceRef;
    fn CGImageSourceGetCount(source: CGImageSourceRef) -> usize;
    fn CGImageSourceCopyPropertiesAtIndex(
        source: CGImageSourceRef,
        index: usize,
        options: CFDictionaryRef,
    ) -> CFDictionaryRef;
    fn CGImageSourceCreateThumbnailAtIndex(
        source: CGImageSourceRef,
        index: usize,
        options: CFDictionaryRef,
    ) -> CGImageRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        color_space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    fn CGContextDrawImage(context: CGContextRef, rect: CGRect, image: CGImageRef);
    fn CGBitmapContextGetData(context: CGContextRef) -> *mut c_void;
    fn CGContextRelease(context: CGContextRef);
    fn CGColorSpaceRelease(space: CGColorSpaceRef);
    fn CGImageRelease(image: CGImageRef);
}

struct CfGuard(*const c_void);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

struct CgImageGuard(CGImageRef);
impl Drop for CgImageGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CGImageRelease(self.0) };
        }
    }
}

struct CgContextGuard(CGContextRef);
impl Drop for CgContextGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CGContextRelease(self.0) };
        }
    }
}

struct CgColorSpaceGuard(CGColorSpaceRef);
impl Drop for CgColorSpaceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CGColorSpaceRelease(self.0) };
        }
    }
}

/// Decoded proxy frame: bounded RGBA pixels encoded as PNG for the ingest pipeline.
pub struct ProxyPng {
    pub png: Vec<u8>,
}

/// True when the file extension belongs to a format handled by the OS codec route.
pub fn is_os_codec_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "heic"
                    | "heif"
                    | "avif"
                    | "webp"
                    | "jxl"
                    | "cr2"
                    | "cr3"
                    | "nef"
                    | "arw"
                    | "dng"
                    | "raf"
                    | "rw2"
                    | "orf"
                    | "gif"
                    | "tiff"
                    | "tif"
                    | "bmp"
                    | "ico"
                    | "psd"
            )
        })
}

/// Number of frames ImageIO reports for `path` (`None` when the file cannot be opened).
/// Animated GIF/WebP/APNG report their frame count; static images report 1.
pub fn frame_count(path: &Path) -> Option<usize> {
    let source = open_source(path).ok()?;
    Some(unsafe { CGImageSourceGetCount(source.0) }.max(1))
}

fn cf_string(value: &str) -> Option<CfGuard> {
    let cstring = std::ffi::CString::new(value).ok()?;
    let s = unsafe {
        CFStringCreateWithCString(ptr::null(), cstring.as_ptr(), K_CF_STRING_ENCODING_UTF8)
    };
    (!s.is_null()).then_some(CfGuard(s))
}

fn cf_number_i32(value: i32) -> Option<CfGuard> {
    let n = unsafe {
        CFNumberCreate(
            ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            &value as *const i32 as *const c_void,
        )
    };
    (!n.is_null()).then_some(CfGuard(n))
}

fn cf_dict_int(dict: CFDictionaryRef, key: &str) -> Option<i32> {
    let key = cf_string(key)?;
    let value = unsafe { CFDictionaryGetValue(dict, key.0) };
    if value.is_null() {
        return None;
    }
    let mut out: i32 = 0;
    unsafe {
        CFNumberGetValue(
            value,
            K_CF_NUMBER_SINT32_TYPE,
            &mut out as *mut i32 as *mut c_void,
        )
    }
    .then_some(out)
}

fn open_source(path: &Path) -> Result<CfGuard, String> {
    let path_str = path
        .to_str()
        .ok_or_else(|| "ImageIO: path is not valid UTF-8".to_string())?;
    let cf_path = cf_string(path_str).ok_or("ImageIO: could not create CFString")?;
    let url = unsafe {
        CFURLCreateWithFileSystemPath(ptr::null(), cf_path.0, K_CF_URL_POSIX_PATH_STYLE, false)
    };
    if url.is_null() {
        return Err("ImageIO: could not create CFURL".into());
    }
    let _url_guard = CfGuard(url);
    let source = unsafe { CGImageSourceCreateWithURL(url, ptr::null()) };
    if source.is_null() {
        return Err("ImageIO: no decoder available for this file".into());
    }
    Ok(CfGuard(source))
}

fn source_dimensions_at(source: CGImageSourceRef, index: usize) -> Option<(u32, u32)> {
    let props = unsafe { CGImageSourceCopyPropertiesAtIndex(source, index, ptr::null()) };
    if props.is_null() {
        return None;
    }
    let _props_guard = CfGuard(props);
    let width = cf_dict_int(props, "PixelWidth")?;
    let height = cf_dict_int(props, "PixelHeight")?;
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// Creates a downscaled (and EXIF-oriented) CGImage for `index` whose longest
/// edge is at most `max_edge`.
fn make_thumbnail_at(
    source: CGImageSourceRef,
    index: usize,
    max_edge: u32,
) -> Result<CgImageGuard, String> {
    let max_edge_value =
        cf_number_i32(i32::try_from(max_edge).unwrap_or(i32::MAX)).ok_or("ImageIO: max edge")?;
    let keys = [
        unsafe { kCGImageSourceCreateThumbnailFromImageAlways },
        unsafe { kCGImageSourceCreateThumbnailWithTransform },
        unsafe { kCGImageSourceThumbnailMaxPixelSize },
    ];
    let values = [
        unsafe { kCFBooleanTrue },
        unsafe { kCFBooleanTrue },
        max_edge_value.0,
    ];
    let options = unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const CFDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const CFDictionaryValueCallBacks as *const c_void,
        )
    };
    if options.is_null() {
        return Err("ImageIO: could not create thumbnail options".into());
    }
    let _options_guard = CfGuard(options);
    let image = unsafe { CGImageSourceCreateThumbnailAtIndex(source, index, options) };
    if image.is_null() {
        return Err("ImageIO: failed to decode image frame".into());
    }
    Ok(CgImageGuard(image))
}

fn image_dimensions(image: CGImageRef) -> Result<(u32, u32), String> {
    let width = unsafe { CGImageGetWidth(image) };
    let height = unsafe { CGImageGetHeight(image) };
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(w), Ok(h)) if w > 0 && h > 0 => Ok((w, h)),
        _ => Err("ImageIO: invalid image dimensions".into()),
    }
}

fn check_frame(width: u32, height: u32, limits: &DecodeLimits) -> Result<u64, String> {
    if width > limits.max_width || height > limits.max_height {
        return Err(format!(
            "ImageIO: dimensions {width}x{height} exceed limit {}x{}",
            limits.max_width, limits.max_height
        ));
    }
    let bytes = u64::from(width) * u64::from(height) * 4;
    if bytes > limits.max_alloc_bytes {
        return Err(format!(
            "ImageIO: {bytes} bytes exceed decode buffer cap {} bytes",
            limits.max_alloc_bytes
        ));
    }
    Ok(bytes)
}

/// Draws `image` into a fresh RGBA8 bitmap context and returns tightly packed, straight
/// (non-premultiplied) RGBA pixels.
fn draw_rgba(image: CGImageRef, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let bytes = u64::from(width) * u64::from(height) * 4;
    let color_space = unsafe { CGColorSpaceCreateDeviceRGB() };
    if color_space.is_null() {
        return Err("ImageIO: could not create RGB color space".into());
    }
    let _cs_guard = CgColorSpaceGuard(color_space);
    let context = unsafe {
        CGBitmapContextCreate(
            ptr::null_mut(),
            width as usize,
            height as usize,
            8,
            (width as usize) * 4,
            color_space,
            RGBA_BITMAP_INFO,
        )
    };
    if context.is_null() {
        return Err("ImageIO: could not create RGBA bitmap context".into());
    }
    let _ctx_guard = CgContextGuard(context);
    unsafe {
        CGContextDrawImage(
            context,
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: f64::from(width),
                    height: f64::from(height),
                },
            },
            image,
        );
    }
    let data = unsafe { CGBitmapContextGetData(context) };
    if data.is_null() {
        return Err("ImageIO: bitmap context has no pixel data".into());
    }
    let mut rgba =
        unsafe { std::slice::from_raw_parts(data as *const u8, bytes as usize).to_vec() };
    // CoreGraphics gives premultiplied alpha; undo premultiplication for core RGBA.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a > 0 && a < 255 {
            let factor = 255.0 / f32::from(a);
            for channel in &mut pixel[..3] {
                *channel = (f32::from(*channel) * factor).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(rgba)
}

/// Longest edge of the proxy so the decoded RGBA frame fits `limits.max_alloc_bytes`.
fn proxy_max_edge(width: u32, height: u32, limits: &DecodeLimits) -> u32 {
    let pixels = u64::from(width) * u64::from(height);
    let max_pixels = (limits.max_alloc_bytes / 4).max(1);
    let max_edge = u64::from(width.max(height));
    let edge = if pixels <= max_pixels {
        max_edge
    } else {
        let scale = (max_pixels as f64 / pixels as f64).sqrt();
        ((max_edge as f64) * scale).floor().max(1.0) as u64
    };
    edge.min(u64::from(MAX_PROXY_EDGE)) as u32
}

/// Decodes one bounded animation frame through ImageIO, oriented and encoded as
/// RGBA8 PNG. Animated GIF/WebP/APNG sources use this one frame at a time so no
/// full animation is ever held resident.
pub fn decode_proxy_png_at(
    path: &Path,
    index: usize,
    limits: &DecodeLimits,
) -> Result<ProxyPng, String> {
    let source = open_source(path)?;
    let count = unsafe { CGImageSourceGetCount(source.0) }.max(1);
    if index >= count {
        return Err(format!(
            "ImageIO: frame {index} out of range (total {count})"
        ));
    }
    let (src_w, src_h) =
        source_dimensions_at(source.0, index).ok_or("ImageIO: could not read image dimensions")?;
    if src_w > limits.max_width || src_h > limits.max_height {
        return Err(format!(
            "ImageIO: dimensions {src_w}x{src_h} exceed limit {}x{}",
            limits.max_width, limits.max_height
        ));
    }
    let max_edge = proxy_max_edge(src_w, src_h, limits);
    let image = make_thumbnail_at(source.0, index, max_edge)?;
    let (width, height) = image_dimensions(image.0)?;
    let bytes = check_frame(width, height, limits)?;
    let rgba = draw_rgba(image.0, width, height)?;
    debug_assert_eq!(rgba.len() as u64, bytes);
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
        .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|err| format!("ImageIO: PNG encoding failed: {err}"))?;
    Ok(ProxyPng { png })
}

/// Decodes a bounded thumbnail (longest edge ≤ `size`) through ImageIO for the strip.
pub fn thumbnail_rgba(
    path: &Path,
    size: u32,
    limits: &DecodeLimits,
) -> Result<ThumbnailImage, String> {
    let source = open_source(path)?;
    let image = make_thumbnail_at(source.0, 0, size.max(1))?;
    let (width, height) = image_dimensions(image.0)?;
    check_frame(width, height, limits)?;
    let rgba = draw_rgba(image.0, width, height)?;
    Ok(ThumbnailImage {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_codec_extensions_are_recognised_case_insensitively() {
        assert!(is_os_codec_path(Path::new("/tmp/a.heic")));
        assert!(is_os_codec_path(Path::new("/tmp/a.HEIF")));
        assert!(is_os_codec_path(Path::new("/tmp/a.avif")));
        assert!(is_os_codec_path(Path::new("/tmp/a.webp")));
        assert!(is_os_codec_path(Path::new("/tmp/a.CR3")));
        assert!(is_os_codec_path(Path::new("/tmp/a.gif")));
        assert!(is_os_codec_path(Path::new("/tmp/a.TIFF")));
        assert!(is_os_codec_path(Path::new("/tmp/a.tif")));
        assert!(is_os_codec_path(Path::new("/tmp/a.bmp")));
        assert!(is_os_codec_path(Path::new("/tmp/a.ico")));
        assert!(is_os_codec_path(Path::new("/tmp/a.psd")));
        assert!(
            !is_os_codec_path(Path::new("/tmp/a.svg")),
            "SVG uses the codec-pack host route"
        );
        assert!(!is_os_codec_path(Path::new("/tmp/a.png")));
        assert!(!is_os_codec_path(Path::new("/tmp/a.jpg")));
    }

    #[test]
    fn proxy_budget_keeps_rgba_within_decode_cap() {
        let limits = DecodeLimits::for_profile(peekaboo_core::Profile::Default);
        let edge = proxy_max_edge(4032, 3024, &limits);
        assert!(
            edge < 4032,
            "12 MP HEIC must be downscaled for the default cap"
        );
        let (w, h) = (edge, edge * 3024 / 4032);
        assert!(u64::from(w) * u64::from(h) * 4 <= limits.max_alloc_bytes);
    }

    /// Round-trips a real HEIC/AVIF/WebP through the OS codec when `sips` can encode one.
    #[test]
    fn imageio_decodes_heic_proxy_and_thumbnail() {
        let dir = std::env::temp_dir().join(format!("peekaboo-imageio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png_path = dir.join("src.png");
        let mut rgba = Vec::with_capacity(64 * 48 * 4);
        for y in 0..48u8 {
            for x in 0..64u8 {
                rgba.extend_from_slice(&[x.saturating_mul(4), y.saturating_mul(5), 200, 255]);
            }
        }
        image::save_buffer(&png_path, &rgba, 64, 48, image::ColorType::Rgba8).unwrap();
        let heic_path = dir.join("src.heic");
        let converted = std::process::Command::new("sips")
            .args(["-s", "format", "heic"])
            .arg(&png_path)
            .arg("--out")
            .arg(&heic_path)
            .output();
        let Ok(output) = converted else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !output.status.success() || !heic_path.exists() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let limits = DecodeLimits::for_profile(peekaboo_core::Profile::Default);
        let proxy = decode_proxy_png_at(&heic_path, 0, &limits).expect("HEIC proxy decode");
        let decoded = image::load_from_memory(&proxy.png).expect("proxy PNG decodes");
        assert_eq!((decoded.width(), decoded.height()), (64, 48));
        let thumb = thumbnail_rgba(&heic_path, 32, &limits).expect("HEIC thumbnail");
        assert!(thumb.width <= 32 && thumb.height <= 32);
        assert_eq!(thumb.rgba.len(), (thumb.width * thumb.height * 4) as usize);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// GIF, TIFF and BMP proxies plus thumbnails and frame counts via the OS codec.
    #[test]
    fn imageio_decodes_gif_tiff_and_bmp_proxies() {
        let dir = std::env::temp_dir().join(format!("peekaboo-imageio-fmt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png_path = dir.join("src.png");
        image::save_buffer(
            &png_path,
            &vec![180_u8; 64 * 48 * 4],
            64,
            48,
            image::ColorType::Rgba8,
        )
        .unwrap();
        let limits = DecodeLimits::for_profile(peekaboo_core::Profile::Default);
        assert_eq!(frame_count(&png_path), Some(1));
        for format in ["gif", "tiff", "bmp"] {
            let out = dir.join(format!("src.{format}"));
            let converted = std::process::Command::new("sips")
                .args(["-s", "format", format])
                .arg(&png_path)
                .arg("--out")
                .arg(&out)
                .output();
            if !converted.is_ok_and(|o| o.status.success()) || !out.exists() {
                continue;
            }
            let proxy = decode_proxy_png_at(&out, 0, &limits)
                .unwrap_or_else(|err| panic!("{format} proxy failed: {err}"));
            let decoded = image::load_from_memory(&proxy.png).expect("proxy PNG decodes");
            assert_eq!((decoded.width(), decoded.height()), (64, 48), "{format}");
            let thumb = thumbnail_rgba(&out, 24, &limits)
                .unwrap_or_else(|err| panic!("{format} thumb failed: {err}"));
            assert!(thumb.width <= 24 && thumb.height <= 24, "{format}");
            assert_eq!(frame_count(&out), Some(1), "{format}");
        }
        // A minimal 2-frame GIF89a header reports two frames without decoding pixels.
        let gif = dir.join("two-frames.gif");
        let mut bytes = b"GIF89a\x40\x00\x30\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        bytes.push(0x21);
        bytes.extend_from_slice(&[0xf9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00]);
        bytes.push(0x2c);
        bytes.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0]);
        bytes.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00]);
        bytes.push(0x21);
        bytes.extend_from_slice(&[0xf9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00]);
        bytes.push(0x2c);
        bytes.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0]);
        bytes.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00, 0x3b]);
        std::fs::write(&gif, bytes).unwrap();
        assert_eq!(frame_count(&gif), Some(2));
        let first = decode_proxy_png_at(&gif, 0, &limits).expect("first GIF frame");
        let second = decode_proxy_png_at(&gif, 1, &limits).expect("second GIF frame");
        assert!(!first.png.is_empty() && !second.png.is_empty());
        assert!(decode_proxy_png_at(&gif, 2, &limits).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
