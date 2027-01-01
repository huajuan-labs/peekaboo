//! macOS system print panel bridge (PRINT-01).
//!
//! Uses AppKit's `NSPrintOperation` through the Objective-C runtime already
//! present on macOS — no new crate dependency, no network, no modifications to
//! the source image. The system panel owns paper size, orientation and copies;
//! `NSPrintInfo` only supplies a sensible default pagination and orientation.

#![cfg(target_os = "macos")]

use std::ffi::{CString, c_void};
use std::path::Path;
use std::sync::OnceLock;

use crate::objc::{objc_getClass, objc_msgSend, sel_registerName};
pub use crate::print_source::PrintRequest;

unsafe extern "C" {
    fn dlopen(path: *const std::ffi::c_char, mode: i32) -> *mut c_void;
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
struct NSRect {
    origin: CGPoint,
    size: CGSize,
}

unsafe fn class(name: &[u8]) -> *mut c_void {
    unsafe { objc_getClass(name.as_ptr().cast()) }
}

unsafe fn sel(name: &[u8]) -> *const c_void {
    unsafe { sel_registerName(name.as_ptr().cast()) }
}

/// Send a message taking no arguments and returning an object pointer.
unsafe fn msg0(receiver: *const c_void, selector: *const c_void) -> *mut c_void {
    let call: unsafe extern "C" fn(*const c_void, *const c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
    unsafe { call(receiver, selector) }
}

/// Send a message taking one scalar or pointer argument and returning an object pointer.
unsafe fn msg1<A>(receiver: *const c_void, selector: *const c_void, arg: A) -> *mut c_void {
    let call: unsafe extern "C" fn(*const c_void, *const c_void, A) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
    unsafe { call(receiver, selector, arg) }
}

/// Send a message taking three scalar/pointer arguments and returning an object pointer.
unsafe fn msg3<A, B, C>(
    receiver: *const c_void,
    selector: *const c_void,
    first: A,
    second: B,
    third: C,
) -> *mut c_void {
    let call: unsafe extern "C" fn(*const c_void, *const c_void, A, B, C) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
    unsafe { call(receiver, selector, first, second, third) }
}

/// Send a message taking two pointer arguments and returning an object pointer.
unsafe fn msg2<A, B>(
    receiver: *const c_void,
    selector: *const c_void,
    first: A,
    second: B,
) -> *mut c_void {
    let call: unsafe extern "C" fn(*const c_void, *const c_void, A, B) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
    unsafe { call(receiver, selector, first, second) }
}

/// Send a message taking an `NSRect` by value (used by `initWithFrame:`).
unsafe fn msg_rect(receiver: *const c_void, selector: *const c_void, rect: NSRect) -> *mut c_void {
    let call: unsafe extern "C" fn(*const c_void, *const c_void, NSRect) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
    unsafe { call(receiver, selector, rect) }
}

fn nsstring(text: &str) -> Result<*const c_void, String> {
    let bytes =
        CString::new(text).map_err(|_| crate::i18n::tr("打印标题包含非法字符").to_string())?;
    let value = unsafe {
        msg1(
            class(b"NSString\0").cast_const(),
            sel(b"stringWithUTF8String:\0"),
            bytes.as_ptr(),
        )
    };
    if value.is_null() {
        Err(crate::i18n::tr("无法创建打印标题").to_string())
    } else {
        Ok(value.cast_const())
    }
}

/// Opens the macOS print panel and blocks until the user prints or cancels.
/// Returns `Ok(true)` when a print job was submitted, `Ok(false)` on cancel.
pub fn run_print_panel(req: &PrintRequest<'_>) -> Result<bool, String> {
    let path = req
        .path
        .to_str()
        .ok_or_else(|| crate::i18n::tr("打印路径不是合法的 UTF-8").to_string())?;
    unsafe {
        let pool = msg0(
            msg0(class(b"NSAutoreleasePool\0").cast_const(), sel(b"alloc\0")).cast_const(),
            sel(b"init\0"),
        );
        let result = run_print_inner(req, path);
        msg0(pool.cast_const(), sel(b"release\0"));
        result
    }
}

fn run_print_inner(req: &PrintRequest<'_>, path: &str) -> Result<bool, String> {
    let operation = prepare_print_operation(req, path)?;
    let submitted = !unsafe { msg0(operation.cast_const(), sel(b"runOperation\0")) }.is_null();
    Ok(submitted)
}

/// Build the `NSPrintOperation` (autoreleased; caller must hold an autorelease
/// pool). Separated from `runOperation` so the panel setup can be smoke-tested
/// without blocking on user interaction.
fn prepare_print_operation(req: &PrintRequest<'_>, path: &str) -> Result<*mut c_void, String> {
    let path_ns = nsstring(path)?;
    let image = unsafe {
        msg1(
            msg0(class(b"NSImage\0").cast_const(), sel(b"alloc\0")).cast_const(),
            sel(b"initByReferencingFile:\0"),
            path_ns,
        )
    };
    if image.is_null() {
        return Err(crate::i18n::tr("无法读取打印图像").to_string());
    }
    unsafe { msg0(image.cast_const(), sel(b"autorelease\0")) };

    // NSImageScaleProportionallyUpOrDown = 2, NSImageScaleNone = 0.
    let scaling: usize = if req.fit { 2 } else { 0 };
    let frame = NSRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: req.width.max(1) as f64,
            height: req.height.max(1) as f64,
        },
    };
    let view = unsafe {
        msg_rect(
            msg0(class(b"NSImageView\0").cast_const(), sel(b"alloc\0")).cast_const(),
            sel(b"initWithFrame:\0"),
            frame,
        )
    };
    if view.is_null() {
        return Err(crate::i18n::tr("无法创建打印视图").to_string());
    }
    unsafe {
        msg0(view.cast_const(), sel(b"autorelease\0"));
        msg1(view.cast_const(), sel(b"setImage:\0"), image.cast_const());
        msg1(view.cast_const(), sel(b"setImageScaling:\0"), scaling);
        msg1(view.cast_const(), sel(b"setImageAlignment:\0"), 0usize); // NSImageAlignCenter
    }

    let info = unsafe {
        let shared = msg0(
            class(b"NSPrintInfo\0").cast_const(),
            sel(b"sharedPrintInfo\0"),
        );
        msg0(shared.cast_const(), sel(b"copy\0"))
    };
    if info.is_null() {
        return Err(crate::i18n::tr("无法获取打印设置").to_string());
    }
    unsafe { msg0(info.cast_const(), sel(b"autorelease\0")) };
    // NSPrintFitPagination = 1, NSPrintClipPagination = 0.
    let pagination: usize = if req.fit { 1 } else { 0 };
    // NSPrintPortrait = 0, NSPrintLandscape = 1.
    let orientation: usize = if req.width >= req.height { 1 } else { 0 };
    unsafe {
        msg1(
            info.cast_const(),
            sel(b"setHorizontalPagination:\0"),
            pagination,
        );
        msg1(
            info.cast_const(),
            sel(b"setVerticalPagination:\0"),
            pagination,
        );
        msg1(info.cast_const(), sel(b"setOrientation:\0"), orientation);
    }

    let operation = unsafe {
        msg2(
            class(b"NSPrintOperation\0").cast_const(),
            sel(b"printOperationWithView:printInfo:\0"),
            view.cast_const(),
            info.cast_const(),
        )
    };
    if operation.is_null() {
        return Err(crate::i18n::tr("无法创建打印任务").to_string());
    }
    unsafe {
        msg1(
            operation.cast_const(),
            sel(b"setShowsPrintPanel:\0"),
            1usize,
        );
        msg1(
            operation.cast_const(),
            sel(b"setJobTitle:\0"),
            nsstring(req.title)?,
        );
    }
    Ok(operation)
}

/// Loads PDFKit once so the `PDFDocument` class is registered with the
/// Objective-C runtime. Returns `false` when the framework is unavailable.
fn load_pdfkit() -> bool {
    static LOADED: OnceLock<bool> = OnceLock::new();
    *LOADED.get_or_init(|| {
        let Ok(path) = CString::new("/System/Library/Frameworks/PDFKit.framework/PDFKit") else {
            return false;
        };
        // RTLD_NOW = 2: resolve every symbol before returning.
        let handle = unsafe { dlopen(path.as_ptr(), 2) };
        !handle.is_null() && unsafe { !class(b"PDFDocument\0").is_null() }
    })
}

/// Opens the macOS print panel for a rendered multi-page layout PDF (PRINT-03)
/// through PDFKit's `PDFDocument printOperationForPrintInfo:scalingMode:autoRotate:`
/// and blocks until the user prints or cancels. Returns `Ok(true)` when a job
/// was submitted, `Ok(false)` on cancel and `Err` when PDFKit is unavailable
/// (the caller then exports the PDF beside the original file).
pub fn run_pdf_print_panel(pdf_path: &Path) -> Result<bool, String> {
    unsafe {
        let pool = msg0(
            msg0(class(b"NSAutoreleasePool\0").cast_const(), sel(b"alloc\0")).cast_const(),
            sel(b"init\0"),
        );
        let result = (|| {
            let operation = prepare_pdf_print_operation(pdf_path)?;
            let printed = !msg0(operation.cast_const(), sel(b"runOperation\0")).is_null();
            Ok(printed)
        })();
        msg0(pool.cast_const(), sel(b"release\0"));
        result
    }
}

/// Build the PDFKit `NSPrintOperation` (autoreleased; caller must hold an
/// autorelease pool). Separated from `runOperation` so the setup can be
/// smoke-tested without blocking on user interaction.
fn prepare_pdf_print_operation(pdf_path: &Path) -> Result<*mut c_void, String> {
    if !load_pdfkit() {
        return Err(crate::i18n::tr("PDFKit 不可用").to_string());
    }
    let path = pdf_path
        .to_str()
        .ok_or_else(|| crate::i18n::tr("打印文件路径不是合法的 UTF-8").to_string())?;
    unsafe {
        let url = msg1(
            class(b"NSURL\0").cast_const(),
            sel(b"fileURLWithPath:\0"),
            nsstring(path)?,
        );
        if url.is_null() {
            return Err(crate::i18n::tr("无法创建打印文件 URL").to_string());
        }
        let document = msg1(
            msg0(class(b"PDFDocument\0").cast_const(), sel(b"alloc\0")).cast_const(),
            sel(b"initWithURL:\0"),
            url.cast_const(),
        );
        if document.is_null() {
            return Err(crate::i18n::tr("无法读取打印布局 PDF").to_string());
        }
        msg0(document.cast_const(), sel(b"autorelease\0"));

        let info = msg0(
            msg0(
                class(b"NSPrintInfo\0").cast_const(),
                sel(b"sharedPrintInfo\0"),
            )
            .cast_const(),
            sel(b"copy\0"),
        );
        if info.is_null() {
            return Err(crate::i18n::tr("无法获取打印设置").to_string());
        }
        msg0(info.cast_const(), sel(b"autorelease\0"));

        // Selector order is printInfo, scalingMode, autoRotate (PDFDocument.h).
        // scalingMode = kPDFPrintScalingModeToFit (1) and autoRotate = NO:
        // pages are already laid out at the paper size, ToFit only shrinks into
        // the printer's printable area when it is smaller than the media box.
        let operation = msg3(
            document.cast_const(),
            sel(b"printOperationForPrintInfo:scalingMode:autoRotate:\0"),
            info.cast_const(),
            1isize,
            0u8,
        );
        if operation.is_null() {
            return Err(crate::i18n::tr("无法创建打印任务").to_string());
        }
        msg1(
            operation.cast_const(),
            sel(b"setJobTitle:\0"),
            nsstring(crate::i18n::tr("Peekaboo 布局打印"))?,
        );
        Ok(operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn print_request_carries_read_only_path_and_dimensions() {
        let req = PrintRequest {
            path: Path::new("/tmp/sample.png"),
            original_path: Path::new("/tmp/sample.png"),
            title: "sample.png",
            width: 2400,
            height: 1600,
            fit: true,
        };
        assert_eq!(req.path, Path::new("/tmp/sample.png"));
        assert_eq!((req.width, req.height), (2400, 1600));
        assert!(req.fit);
    }

    #[test]
    fn print_panel_operation_prepares_from_read_only_image() {
        let dir = std::env::temp_dir().join(format!("peekaboo-print-smoke-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("sample.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .expect("write sample png");
        let req = PrintRequest {
            path: &path,
            original_path: &path,
            title: "sample.png",
            width: 8,
            height: 8,
            fit: true,
        };
        let path_str = path.to_str().expect("utf8 path");
        let operation = unsafe {
            let pool = msg0(
                msg0(class(b"NSAutoreleasePool\0").cast_const(), sel(b"alloc\0")).cast_const(),
                sel(b"init\0"),
            );
            let operation = prepare_print_operation(&req, path_str);
            msg0(pool.cast_const(), sel(b"release\0"));
            operation
        };
        assert!(operation.is_ok(), "{:?}", operation.err());
        std::fs::remove_file(&path).expect("remove sample png");
        std::fs::remove_dir(&dir).expect("remove temp dir");
    }

    #[test]
    fn pdf_print_operation_prepares_from_layout_pdf() {
        use crate::print_layout::{
            LayoutSettings, PageRaster, RasterImage, SlotRaster, build_layout_pdf, layout_pages,
        };
        use crate::print_pdf::Paper;

        let dir =
            std::env::temp_dir().join(format!("peekaboo-print-pdf-smoke-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let settings = LayoutSettings::default();
        let page = layout_pages(1, &settings, Paper::A4)
            .into_iter()
            .next()
            .expect("one page");
        let slots = page
            .slots
            .iter()
            .map(|slot| SlotRaster {
                slot: *slot,
                caption: Some("sample.png".to_string()),
                image: Some(RasterImage {
                    rgb: vec![255, 0, 0],
                    width: 1,
                    height: 1,
                }),
                error: None,
            })
            .collect();
        let pdf = build_layout_pdf(&[PageRaster { page, slots }]).expect("layout pdf");
        let path = dir.join("layout.pdf");
        std::fs::write(&path, pdf).expect("write layout pdf");

        let operation = unsafe {
            let pool = msg0(
                msg0(class(b"NSAutoreleasePool\0").cast_const(), sel(b"alloc\0")).cast_const(),
                sel(b"init\0"),
            );
            let operation = prepare_pdf_print_operation(&path);
            msg0(pool.cast_const(), sel(b"release\0"));
            operation
        };
        assert!(operation.is_ok(), "{:?}", operation.err());
        std::fs::remove_file(&path).expect("remove layout pdf");
        std::fs::remove_dir(&dir).expect("remove temp dir");
    }
}
