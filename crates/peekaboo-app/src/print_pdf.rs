//! Print-ready PDF writer for hosts without a native print panel (PRINT-02).
//!
//! Produces a small, standards-compliant PDF 1.4 with one page per copy, an
//! embedded FlateDecode RGB image XObject, explicit paper size / orientation,
//! and content-stream geometry for fit-to-printable-area or 1:1 native pixels.
//! No third-party print stack, no external tool and no modification of the
//! source image: the caller decodes a read-only path and passes RGB8 samples.
//!
//! The single-image writer below is exercised by the Windows/Linux print flows
//! and tests; the multi-image layout writer (PRINT-03, `print_layout.rs`) reuses
//! `Paper`, `Orientation` and `MAX_PDF_BYTES` on every platform.

#![cfg_attr(
    not(any(target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]

use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;

/// Maximum source pixels accepted for a print job (bounded decode).
pub const MAX_PRINT_PIXELS: u64 = 50_000_000;
/// Maximum generated PDF size (64 MiB).
pub const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    A4,
    Letter,
}

impl Paper {
    pub fn from_env() -> Self {
        match std::env::var("PEEKABOO_PRINT_PAPER")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "letter" => Paper::Letter,
            _ => Paper::A4,
        }
    }

    pub fn points(self) -> (f64, f64) {
        match self {
            Paper::A4 => (595.28, 841.89),
            Paper::Letter => (612.0, 792.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Portrait,
    Landscape,
}

impl Orientation {
    /// Mirrors the macOS `NSPrintInfo` default: landscape for wide images.
    pub fn for_dimensions(width: u32, height: u32) -> Self {
        if width >= height {
            Orientation::Landscape
        } else {
            Orientation::Portrait
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PrintOptions {
    pub paper: Paper,
    pub orientation: Orientation,
    /// Number of pages (1..=99); repeated pages model printer copies.
    pub copies: u16,
    /// `true` scales proportionally to fit the printable area; `false` prints 1:1.
    pub fit: bool,
    /// Printable margin in PDF points.
    pub margin_pt: f64,
}

impl PrintOptions {
    pub fn from_env(width: u32, height: u32, fit: bool) -> Self {
        let copies = std::env::var("PEEKABOO_PRINT_COPIES")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .map(|n| n.clamp(1, 99))
            .unwrap_or(1);
        PrintOptions {
            paper: Paper::from_env(),
            orientation: Orientation::for_dimensions(width, height),
            copies,
            fit,
            margin_pt: 36.0,
        }
    }

    /// Media box dimensions in PDF points after orientation.
    pub fn page_size(&self) -> (f64, f64) {
        let (w, h) = self.paper.points();
        match self.orientation {
            Orientation::Portrait => (w, h),
            Orientation::Landscape => (h, w),
        }
    }
}

#[derive(Debug, Clone)]
struct Layout {
    page_w: f64,
    page_h: f64,
    display_w: f64,
    display_h: f64,
    tx: f64,
    ty: f64,
    margin: f64,
}

fn layout(options: &PrintOptions, image_w: u32, image_h: u32) -> Layout {
    let (page_w, page_h) = options.page_size();
    let margin = options.margin_pt.min(page_w / 4.0).min(page_h / 4.0);
    let printable_w = page_w - 2.0 * margin;
    let printable_h = page_h - 2.0 * margin;
    let scale = if options.fit {
        (printable_w / f64::from(image_w.max(1))).min(printable_h / f64::from(image_h.max(1)))
    } else {
        1.0
    };
    let display_w = f64::from(image_w) * scale;
    let display_h = f64::from(image_h) * scale;
    let tx = margin + (printable_w - display_w) / 2.0;
    let ty = margin + (printable_h - display_h) / 2.0;
    Layout {
        page_w,
        page_h,
        display_w,
        display_h,
        tx,
        ty,
        margin,
    }
}

/// Encode a straight RGB8 buffer into a print-ready PDF 1.4 document.
pub fn build_pdf(
    rgb: &[u8],
    width: u32,
    height: u32,
    options: &PrintOptions,
) -> Result<Vec<u8>, String> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0 || height == 0 || pixels > MAX_PRINT_PIXELS {
        return Err(crate::fmt!(
            "打印图像尺寸超出 {MAX_PRINT_PIXELS} 像素上限",
            MAX_PRINT_PIXELS = MAX_PRINT_PIXELS
        ));
    }
    let expected = (pixels as usize) * 3;
    if rgb.len() != expected {
        return Err(crate::i18n::tr("打印图像 RGB 像素不足").to_string());
    }
    let copies = options.copies.clamp(1, 99);
    let layout = layout(options, width, height);
    let printable_w = layout.page_w - 2.0 * layout.margin;
    let printable_h = layout.page_h - 2.0 * layout.margin;

    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
    compressed
        .write_all(rgb)
        .map_err(|err| crate::fmt!("无法压缩打印图像：{err}", err = err))?;
    let image_stream = compressed
        .finish()
        .map_err(|err| crate::fmt!("无法完成打印图像压缩：{err}", err = err))?;

    // Object numbering: 1 catalog, 2 pages, 3..(3+copies) page objects,
    // then image XObject and content stream shared by every page.
    let image_obj = 3u32 + u32::from(copies);
    let content_obj = image_obj + 1;
    let total_objects = content_obj;
    let content = format!(
        "q {:.3} {:.3} {:.3} {:.3} re W n q {:.4} 0 0 {:.4} {:.4} {:.4} cm /Im0 Do Q Q\n",
        layout.margin,
        layout.margin,
        printable_w,
        printable_h,
        layout.display_w,
        layout.display_h,
        layout.tx,
        layout.ty
    );

    let mut out = Vec::with_capacity(image_stream.len() + 2048);
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(total_objects as usize);

    fn write_obj(offsets: &mut Vec<usize>, out: &mut Vec<u8>, number: u32, body: &[u8]) {
        offsets.push(out.len());
        out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }

    write_obj(
        &mut offsets,
        &mut out,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    let kids: String = (3..image_obj)
        .map(|n| format!("{n} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    write_obj(
        &mut offsets,
        &mut out,
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {copies} >>").as_bytes(),
    );
    for page in 3..image_obj {
        let body = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /XObject << /Im0 {image_obj} 0 R >> >> /Contents {content_obj} 0 R >>",
            layout.page_w, layout.page_h
        );
        write_obj(&mut offsets, &mut out, page, body.as_bytes());
    }
    offsets.push(out.len());
    out.extend_from_slice(format!("{image_obj} 0 obj\n").as_bytes());
    out.extend_from_slice(
        format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            image_stream.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&image_stream);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    write_obj(
        &mut offsets,
        &mut out,
        content_obj,
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        )
        .as_bytes(),
    );

    if out.len() > MAX_PDF_BYTES {
        return Err(crate::i18n::tr("打印 PDF 超过 64 MiB 上限").to_string());
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", total_objects + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            total_objects + 1
        )
        .as_bytes(),
    );
    Ok(out)
}

/// Load a read-only image path as bounded RGB8 samples for PDF printing.
pub fn load_rgb_for_print(path: &std::path::Path) -> Result<(Vec<u8>, u32, u32), String> {
    let reader = image::ImageReader::open(path)
        .map_err(|err| crate::fmt!("无法读取打印图像：{err}", err = err))?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|err| crate::fmt!("无法读取打印图像尺寸：{err}", err = err))?;
    if u64::from(width) * u64::from(height) > MAX_PRINT_PIXELS {
        return Err(crate::fmt!(
            "打印图像超出 {MAX_PRINT_PIXELS} 像素上限",
            MAX_PRINT_PIXELS = MAX_PRINT_PIXELS
        ));
    }
    let decoded =
        image::open(path).map_err(|err| crate::fmt!("无法解码打印图像：{err}", err = err))?;
    let rgb = decoded.to_rgb8();
    Ok((rgb.into_raw(), width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    fn sample() -> (Vec<u8>, u32, u32) {
        let rgb = vec![
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 10, 20, 30, 40, 50, 60, 70, 80, 90,
            100, 110, 120,
        ];
        (rgb, 4, 2)
    }

    fn inflate_stream(pdf: &[u8]) -> Vec<u8> {
        let marker = b"/Filter /FlateDecode /Length ";
        let start = pdf.windows(marker.len()).position(|w| w == marker).unwrap();
        let after = &pdf[start + marker.len()..];
        let len_end = after.iter().position(|b| b.is_ascii_whitespace()).unwrap();
        let len: usize = std::str::from_utf8(&after[..len_end])
            .unwrap()
            .parse()
            .unwrap();
        let stream_marker = b"stream\n";
        let rel = after
            .windows(stream_marker.len())
            .position(|w| w == stream_marker)
            .unwrap();
        let stream_start = start + marker.len() + rel + stream_marker.len();
        let stream = &pdf[stream_start..stream_start + len];
        let mut out = Vec::new();
        ZlibDecoder::new(stream).read_to_end(&mut out).unwrap();
        out
    }

    fn xref_is_consistent(pdf: &[u8]) {
        let tail_marker = b"startxref\n";
        let tail_start = pdf
            .windows(tail_marker.len())
            .rposition(|w| w == tail_marker)
            .unwrap()
            + tail_marker.len();
        let startxref: usize = std::str::from_utf8(&pdf[tail_start..])
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(&pdf[startxref..startxref + 4], b"xref");
        let table = std::str::from_utf8(&pdf[startxref..]).unwrap();
        let count: usize = table
            .split("xref\n0 ")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        // Skip "xref", the subsection header, and the free object 0 entry.
        let entries: Vec<&str> = table.lines().skip(3).take(count - 1).collect();
        assert_eq!(entries.len(), count - 1);
        for (idx, entry) in entries.iter().enumerate() {
            let offset: usize = entry[..10].parse().unwrap();
            assert!(
                pdf[offset..].starts_with(format!("{} 0 obj", idx + 1).as_bytes()),
                "xref entry {} does not point to its object",
                idx + 1
            );
        }
        assert!(pdf.ends_with(b"%%EOF\n"));
    }

    #[test]
    fn pdf_round_trips_rgb_pixels_copies_and_xref() {
        let (rgb, width, height) = sample();
        let options = PrintOptions {
            paper: Paper::A4,
            orientation: Orientation::Landscape,
            copies: 2,
            fit: true,
            margin_pt: 36.0,
        };
        let pdf = build_pdf(&rgb, width, height, &options).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(
            pdf.windows(b"/Count 2 >>".len())
                .any(|w| w == b"/Count 2 >>")
        );
        assert!(String::from_utf8_lossy(&pdf).contains("/MediaBox [0 0 841.89 595.28]"));
        assert_eq!(inflate_stream(&pdf), rgb);
        xref_is_consistent(&pdf);
    }

    #[test]
    fn fit_scales_to_printable_area_while_actual_size_uses_one_to_one() {
        let width = 1200;
        let height = 800;
        let rgb = vec![128u8; (width * height * 3) as usize];
        let base = PrintOptions {
            paper: Paper::Letter,
            orientation: Orientation::Landscape,
            copies: 1,
            fit: true,
            margin_pt: 36.0,
        };
        // The PDF embeds a binary FlateDecode image stream; inspect its ASCII
        // dictionary/content lines lossily rather than requiring whole-file UTF-8.
        let fit_pdf =
            String::from_utf8_lossy(&build_pdf(&rgb, width, height, &base).unwrap()).into_owned();
        let actual_pdf = String::from_utf8_lossy(
            &build_pdf(&rgb, width, height, &PrintOptions { fit: false, ..base }).unwrap(),
        )
        .into_owned();
        let cm_line = |pdf: &str| -> String {
            pdf.lines()
                .find(|l| l.contains(" cm /Im0 Do"))
                .unwrap()
                .to_string()
        };
        assert!(fit_pdf.contains("/MediaBox [0 0 792.00 612.00]"));
        // 1200x800 scaled by 0.6 into a 720x540 printable area = 720x480.
        assert!(
            cm_line(&fit_pdf).contains("720.0000 0 0 480.0000"),
            "{}",
            cm_line(&fit_pdf)
        );
        assert!(
            cm_line(&actual_pdf).contains("1200.0000 0 0 800.0000"),
            "{}",
            cm_line(&actual_pdf)
        );
    }

    #[test]
    fn rejects_malformed_or_oversized_raster_before_building_pdf() {
        let (rgb, width, height) = sample();
        assert!(
            build_pdf(
                &rgb[..10],
                width,
                height,
                &PrintOptions::from_env(width, height, true)
            )
            .is_err()
        );
        assert!(build_pdf(&rgb, 0, height, &PrintOptions::from_env(0, height, true)).is_err());
    }
}
