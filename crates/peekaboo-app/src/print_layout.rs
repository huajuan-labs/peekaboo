//! Multi-image print layouts (PRINT-03).
//!
//! Page layout math, bounded slot rendering and a multi-page PDF 1.4 writer
//! for the 1-up, 2-up, 4-up and 3×3 contact-sheet presets. Every slot is
//! rendered from a bounded thumbnail decode (`codec_bridge::thumbnail_rgba`,
//! reduced-IDCT JPEG / banded PNG, never a full-resolution decode of every
//! image at once), and the source files are only ever read. PDF pages carry
//! one FlateDecode RGB XObject per slot, optional Helvetica filename captions
//! and a light-grey placeholder when a slot fails to decode.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use peekaboo_core::DecodeLimits;

use crate::codec_bridge;
use crate::print_pdf::{MAX_PDF_BYTES, Orientation, Paper};

/// Maximum number of images a single layout job includes.
pub const MAX_LAYOUT_IMAGES: usize = 99;
/// Page margin in PDF points when margins are enabled.
pub const PAGE_MARGIN_PT: f64 = 24.0;
/// Gutter between slots in PDF points when margins are enabled.
pub const GUTTER_PT: f64 = 12.0;
/// Gutter between slots in PDF points when margins are disabled (borderless).
pub const BORDERLESS_GUTTER_PT: f64 = 6.0;
/// Height of the caption strip reserved below each image in PDF points.
pub const CAPTION_HEIGHT_PT: f64 = 12.0;
/// Caption font size in PDF points.
pub const CAPTION_FONT_PT: f64 = 7.0;
/// Target raster resolution for slot thumbnails.
pub const SLOT_DPI: f64 = 120.0;
/// Upper bound on the longest edge of a slot thumbnail in pixels.
pub const MAX_SLOT_PX: u32 = 512;
/// Lower bound on the longest edge of a slot thumbnail in pixels.
pub const MIN_SLOT_PX: u32 = 32;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Multi-up page presets offered by the layout picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LayoutPreset {
    OneUp,
    TwoUp,
    #[default]
    FourUp,
    ContactSheet,
}

impl LayoutPreset {
    /// Picker order.
    pub const ALL: [LayoutPreset; 4] = [
        LayoutPreset::OneUp,
        LayoutPreset::TwoUp,
        LayoutPreset::FourUp,
        LayoutPreset::ContactSheet,
    ];

    /// Stable on-disk token.
    pub fn token(self) -> &'static str {
        match self {
            Self::OneUp => "1-up",
            Self::TwoUp => "2-up",
            Self::FourUp => "4-up",
            Self::ContactSheet => "3x3",
        }
    }

    /// Parse a persisted token; unknown values return `None`.
    pub fn parse(token: &str) -> Option<Self> {
        let token = token.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|preset| preset.token() == token)
    }

    /// Short UI label.
    pub fn label(self) -> &'static str {
        match self {
            Self::OneUp => crate::i18n::tr("1 张 / 页"),
            Self::TwoUp => crate::i18n::tr("2 张 / 页"),
            Self::FourUp => crate::i18n::tr("4 张 / 页"),
            Self::ContactSheet => crate::i18n::tr("3×3 联系表"),
        }
    }

    /// One-line explanation shown next to the label.
    pub fn detail(self) -> &'static str {
        match self {
            Self::OneUp => crate::i18n::tr("每页一张，保持原有单图版式"),
            Self::TwoUp => crate::i18n::tr("每页两张并排，横向纸张"),
            Self::FourUp => crate::i18n::tr("每页 2×2 四张，横向纸张"),
            Self::ContactSheet => crate::i18n::tr("每页 3×3 九张缩略图，适合整卷联系表"),
        }
    }

    /// `(columns, rows)` of slots per page.
    pub fn grid(self) -> (u32, u32) {
        match self {
            Self::OneUp => (1, 1),
            Self::TwoUp => (2, 1),
            Self::FourUp => (2, 2),
            Self::ContactSheet => (3, 3),
        }
    }

    /// Slots per page.
    pub fn per_page(self) -> usize {
        let (cols, rows) = self.grid();
        (cols * rows) as usize
    }

    /// Page orientation used for this preset: 1-up stays portrait, multi-up
    /// presets print on landscape paper.
    pub fn orientation(self) -> Orientation {
        match self {
            Self::OneUp => Orientation::Portrait,
            _ => Orientation::Landscape,
        }
    }
}

/// Layout options shared by the settings dialog, the preview and the PDF writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutSettings {
    pub preset: LayoutPreset,
    /// Page margins + wider gutter; `false` prints borderless with a thin gutter.
    pub margins: bool,
    /// Reserve a caption strip below each image and print the file name.
    pub captions: bool,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            preset: LayoutPreset::default(),
            margins: true,
            captions: false,
        }
    }
}

impl LayoutSettings {
    /// Page dimensions in PDF points after orientation.
    pub fn page_size(&self, paper: Paper) -> (f64, f64) {
        let (w, h) = paper.points();
        match self.preset.orientation() {
            Orientation::Portrait => (w, h),
            Orientation::Landscape => (h, w),
        }
    }

    /// Outer page margin in PDF points.
    pub fn page_margin_pt(&self) -> f64 {
        if self.margins { PAGE_MARGIN_PT } else { 0.0 }
    }

    /// Gap between slots in PDF points.
    pub fn gutter_pt(&self) -> f64 {
        if self.margins {
            GUTTER_PT
        } else {
            BORDERLESS_GUTTER_PT
        }
    }

    /// Caption strip height in PDF points (`0` when captions are off).
    pub fn caption_height_pt(&self) -> f64 {
        if self.captions {
            CAPTION_HEIGHT_PT
        } else {
            0.0
        }
    }
}

/// Rectangle in PDF points with the origin at the bottom-left of the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl SlotRect {
    #[cfg(test)]
    fn right(&self) -> f64 {
        self.x + self.w
    }

    #[cfg(test)]
    fn top(&self) -> f64 {
        self.y + self.h
    }

    #[cfg(test)]
    fn overlaps(&self, other: &SlotRect) -> bool {
        self.x < other.right() - 0.01
            && other.x < self.right() - 0.01
            && self.y < other.top() - 0.01
            && other.y < self.top() - 0.01
    }
}

/// One slot on a page: the image box and the optional caption strip below it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotLayout {
    /// Index into the job's image list.
    pub image_index: usize,
    /// Box the image is fitted into (proportional, centred).
    pub image: SlotRect,
    /// Caption strip below the image when captions are enabled.
    pub caption: Option<SlotRect>,
}

/// Page geometry for one page of a layout job.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLayout {
    pub page_index: usize,
    pub page_w: f64,
    pub page_h: f64,
    pub slots: Vec<SlotLayout>,
}

/// Compute the page and slot geometry for `image_count` images (capped at
/// [`MAX_LAYOUT_IMAGES`]). Pure math: no decoding, no I/O.
pub fn layout_pages(
    image_count: usize,
    settings: &LayoutSettings,
    paper: Paper,
) -> Vec<PageLayout> {
    let count = image_count.min(MAX_LAYOUT_IMAGES);
    if count == 0 {
        return Vec::new();
    }
    let (page_w, page_h) = settings.page_size(paper);
    let (cols, rows) = settings.preset.grid();
    let per_page = settings.preset.per_page();
    let margin = settings.page_margin_pt();
    let gutter = settings.gutter_pt();
    let caption_h = settings.caption_height_pt();
    let printable_w = (page_w - 2.0 * margin).max(1.0);
    let printable_h = (page_h - 2.0 * margin).max(1.0);
    let cols_f = f64::from(cols);
    let rows_f = f64::from(rows);
    let cell_w = ((printable_w - gutter * (cols_f - 1.0)) / cols_f).max(1.0);
    let cell_h = ((printable_h - gutter * (rows_f - 1.0)) / rows_f).max(1.0);
    let image_h = (cell_h - caption_h).max(1.0);

    let mut pages = Vec::with_capacity(count.div_ceil(per_page));
    let mut start = 0usize;
    let mut page_index = 0usize;
    while start < count {
        let mut slots = Vec::with_capacity(per_page.min(count - start));
        for k in 0..per_page {
            let image_index = start + k;
            if image_index >= count {
                break;
            }
            let col = (k as u32 % cols) as f64;
            let row = (k as u32 / cols) as f64;
            let x = margin + col * (cell_w + gutter);
            let cell_top = page_h - margin - row * (cell_h + gutter);
            let cell_bottom = cell_top - cell_h;
            let image = SlotRect {
                x,
                y: cell_bottom + caption_h,
                w: cell_w,
                h: image_h,
            };
            let caption = settings.captions.then_some(SlotRect {
                x,
                y: cell_bottom,
                w: cell_w,
                h: caption_h,
            });
            slots.push(SlotLayout {
                image_index,
                image,
                caption,
            });
        }
        pages.push(PageLayout {
            page_index,
            page_w,
            page_h,
            slots,
        });
        start += per_page;
        page_index += 1;
    }
    pages
}

/// Fit an image of `image_w` × `image_h` pixels proportionally inside `slot`,
/// centred on both axes. Returns the draw rectangle in PDF points.
pub fn fit_in_slot(slot: &SlotRect, image_w: u32, image_h: u32) -> SlotRect {
    let iw = f64::from(image_w.max(1));
    let ih = f64::from(image_h.max(1));
    let scale = (slot.w / iw).min(slot.h / ih);
    let w = iw * scale;
    let h = ih * scale;
    SlotRect {
        x: slot.x + (slot.w - w) / 2.0,
        y: slot.y + (slot.h - h) / 2.0,
        w,
        h,
    }
}

/// Longest-edge pixel size of the bounded thumbnail decoded for a slot: the
/// slot box at [`SLOT_DPI`], clamped to [`MIN_SLOT_PX`]..=[`MAX_SLOT_PX`].
pub fn slot_thumb_px(slot: &SlotRect) -> u32 {
    let longest_pt = slot.w.max(slot.h).max(1.0);
    let px = (longest_pt / 72.0 * SLOT_DPI).ceil();
    (px as u32).clamp(MIN_SLOT_PX, MAX_SLOT_PX)
}

/// Straight RGBA8 buffer composited over white as RGB8 (transparent pixels
/// print white instead of leaking undefined colour channels).
pub fn rgba_to_rgb_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u32::from(pixel[3]);
        let inverse = 255 - alpha;
        for channel in &pixel[..3] {
            let value = (u32::from(*channel) * alpha + 255 * inverse + 127) / 255;
            rgb.push(value as u8);
        }
    }
    rgb
}

/// Decoded RGB samples for one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterImage {
    pub rgb: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Rendered slot: bounded thumbnail, caption text and optional decode error.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotRaster {
    pub slot: SlotLayout,
    pub caption: Option<String>,
    pub image: Option<RasterImage>,
    pub error: Option<String>,
}

/// Rendered page ready for the PDF writer or the preview.
#[derive(Debug, Clone, PartialEq)]
pub struct PageRaster {
    pub page: PageLayout,
    pub slots: Vec<SlotRaster>,
}

/// Render every page of a layout job from bounded thumbnail decodes. Images
/// beyond [`MAX_LAYOUT_IMAGES`] are ignored. A slot whose image cannot be
/// decoded keeps its place with `image: None` and an error message, so one
/// unreadable file never blocks the rest of the sheet.
pub fn render_layout_pages(
    paths: &[PathBuf],
    settings: &LayoutSettings,
    paper: Paper,
    limits: DecodeLimits,
) -> Vec<PageRaster> {
    let pages = layout_pages(paths.len(), settings, paper);
    pages
        .into_iter()
        .map(|page| {
            let slots = page
                .slots
                .iter()
                .map(|slot| {
                    let path = &paths[slot.image_index];
                    let caption = if settings.captions {
                        Some(
                            path.file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .filter(|name| !name.is_empty())
                                .unwrap_or_else(|| "image".to_string()),
                        )
                    } else {
                        None
                    };
                    let target = slot_thumb_px(&slot.image);
                    match codec_bridge::thumbnail_rgba(path, target, limits) {
                        Ok(thumb) if thumb.width > 0 && thumb.height > 0 => {
                            let rgb = rgba_to_rgb_on_white(&thumb.rgba);
                            SlotRaster {
                                slot: *slot,
                                caption,
                                image: Some(RasterImage {
                                    rgb,
                                    width: thumb.width,
                                    height: thumb.height,
                                }),
                                error: None,
                            }
                        }
                        Ok(_) => SlotRaster {
                            slot: *slot,
                            caption,
                            image: None,
                            error: Some("缩略图为空".to_string()),
                        },
                        Err(err) => SlotRaster {
                            slot: *slot,
                            caption,
                            image: None,
                            error: Some(err),
                        },
                    }
                })
                .collect();
            PageRaster { page, slots }
        })
        .collect()
}

/// Maximum pixels accepted for one slot raster.
fn max_slot_pixels() -> u64 {
    u64::from(MAX_SLOT_PX) * u64::from(MAX_SLOT_PX)
}

fn deflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(data)
        .map_err(|err| format!("无法压缩打印布局图像：{err}"))?;
    encoder
        .finish()
        .map_err(|err| format!("无法完成打印布局图像压缩：{err}"))
}

/// Escape a caption for a PDF literal string, mapping Latin-1 to WinAnsi
/// octal escapes and replacing characters outside WinAnsi with `?`.
fn escape_pdf_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\\' => out.push_str("\\\\"),
            '\r' | '\n' => out.push(' '),
            ' '..='~' => out.push(ch),
            '\u{00a0}'..='\u{00ff}' => {
                let byte = ch as u32;
                out.push_str(&format!("\\{byte:03o}"));
            }
            _ => out.push('?'),
        }
    }
    out
}

/// Truncate a caption so it fits the caption strip (approximate Helvetica
/// average advance of half an em).
fn fit_caption_text(name: &str, strip_w: f64) -> String {
    let char_w = CAPTION_FONT_PT * 0.5;
    let max_chars = (((strip_w - 4.0).max(char_w) / char_w).floor() as usize).max(1);
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_string();
    }
    if max_chars <= 3 {
        return name.chars().take(max_chars).collect();
    }
    let mut out: String = name.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

/// Minimal PDF object table: reserve ids up front, fill bodies later, then
/// serialise header, objects, xref table and trailer in one pass.
struct PdfObjects {
    bodies: Vec<Vec<u8>>,
}

impl PdfObjects {
    fn new() -> Self {
        Self { bodies: Vec::new() }
    }

    fn reserve(&mut self) -> u32 {
        self.bodies.push(Vec::new());
        self.bodies.len() as u32
    }

    fn set(&mut self, id: u32, body: Vec<u8>) {
        self.bodies[(id - 1) as usize] = body;
    }

    fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(self.bodies.len());
        for (index, body) in self.bodies.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", self.bodies.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                self.bodies.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

/// Encode rendered layout pages into a multi-page print-ready PDF 1.4.
pub fn build_layout_pdf(pages: &[PageRaster]) -> Result<Vec<u8>, String> {
    if pages.is_empty() {
        return Err("没有可打印的布局页面".to_string());
    }
    let has_captions = pages
        .iter()
        .any(|page| page.slots.iter().any(|slot| slot.caption.is_some()));
    let mut objects = PdfObjects::new();
    objects.reserve(); // 1: catalog
    objects.reserve(); // 2: pages
    let font_id = if has_captions {
        let id = objects.reserve();
        objects.set(
            id,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );
        Some(id)
    } else {
        None
    };

    let mut page_ids = Vec::with_capacity(pages.len());
    for page in pages {
        let page_w = page.page.page_w;
        let page_h = page.page.page_h;
        if !(page_w.is_finite() && page_h.is_finite()) || page_w <= 0.0 || page_h <= 0.0 {
            return Err("打印布局页面尺寸无效".to_string());
        }
        let page_id = objects.reserve();
        let content_id = objects.reserve();
        let mut content = String::new();
        let mut xobjects: Vec<(String, u32)> = Vec::new();

        for (slot_index, slot) in page.slots.iter().enumerate() {
            match &slot.image {
                Some(image) => {
                    let pixels = u64::from(image.width) * u64::from(image.height);
                    if image.width == 0 || image.height == 0 || pixels > max_slot_pixels() {
                        return Err("打印布局槽位图像尺寸超出上限".to_string());
                    }
                    let expected = (pixels as usize) * 3;
                    if image.rgb.len() != expected {
                        return Err("打印布局槽位 RGB 像素不足".to_string());
                    }
                    let stream = deflate(&image.rgb)?;
                    let image_id = objects.reserve();
                    objects.set(
                        image_id,
                        format!(
                            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
                            image.width,
                            image.height,
                            stream.len()
                        )
                        .into_bytes(),
                    );
                    // Image streams are binary: append directly to the body.
                    let body = &mut objects.bodies[(image_id - 1) as usize];
                    body.extend_from_slice(&stream);
                    body.extend_from_slice(b"\nendstream");
                    let name = format!("Im{slot_index}");
                    let rect = fit_in_slot(&slot.slot.image, image.width, image.height);
                    content.push_str(&format!(
                        "q {:.4} 0 0 {:.4} {:.4} {:.4} cm /{name} Do Q\n",
                        rect.w, rect.h, rect.x, rect.y
                    ));
                    xobjects.push((name, image_id));
                }
                None => {
                    let placeholder = slot.slot.image;
                    content.push_str(&format!(
                        "q 0.93 0.93 0.93 rg {:.4} {:.4} {:.4} {:.4} re f Q\n",
                        placeholder.x, placeholder.y, placeholder.w, placeholder.h
                    ));
                }
            }
            if let (Some(caption), Some(strip), Some(_)) =
                (&slot.caption, &slot.slot.caption, font_id)
            {
                let text = fit_caption_text(caption, strip.w);
                let baseline = strip.y + (strip.h - CAPTION_FONT_PT) / 2.0 + 1.0;
                content.push_str(&format!(
                    "BT /F1 {} Tf 0 0 0 rg {:.4} {:.4} Td ({}) Tj ET\n",
                    CAPTION_FONT_PT,
                    strip.x + 2.0,
                    baseline,
                    escape_pdf_text(&text)
                ));
            }
        }

        let mut resources = String::from("<< ");
        if !xobjects.is_empty() {
            resources.push_str("/XObject << ");
            for (name, id) in &xobjects {
                resources.push_str(&format!("/{name} {id} 0 R "));
            }
            resources.push_str(">> ");
        }
        if let Some(font_id) = font_id {
            resources.push_str(&format!("/Font << /F1 {font_id} 0 R >> "));
        }
        resources.push_str(">>");

        objects.set(
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        );
        objects.set(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.2} {page_h:.2}] /Resources {resources} /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
        page_ids.push(page_id);
    }

    let kids: String = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objects.set(
        2,
        format!(
            "<< /Type /Pages /Kids [{kids}] /Count {} >>",
            page_ids.len()
        )
        .into_bytes(),
    );
    objects.set(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());

    let pdf = objects.finish();
    if pdf.len() > MAX_PDF_BYTES {
        return Err("打印布局 PDF 超过 64 MiB 上限".to_string());
    }
    Ok(pdf)
}

/// Temporary layout PDF written to the system temp directory and removed on
/// `Drop` (immediately after the print flow returns).
#[derive(Debug)]
pub struct LayoutPdfFile {
    pub path: PathBuf,
    /// Slots whose image failed to decode (drawn as a grey placeholder).
    pub failed: usize,
    /// Images included in the job.
    pub included: usize,
    /// Images left out because the job exceeded [`MAX_LAYOUT_IMAGES`].
    pub skipped: usize,
}

impl Drop for LayoutPdfFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Render `paths` into a temporary multi-page layout PDF (bounded decode per
/// slot, sources only read) and return the temp file guard.
pub fn render_layout_pdf_file(
    paths: &[PathBuf],
    settings: &LayoutSettings,
    paper: Paper,
    limits: DecodeLimits,
) -> Result<LayoutPdfFile, String> {
    if paths.is_empty() {
        return Err("没有可打印的图片".to_string());
    }
    let included = paths.len().min(MAX_LAYOUT_IMAGES);
    let rasters = render_layout_pages(&paths[..included], settings, paper, limits);
    let pdf = build_layout_pdf(&rasters)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "peekaboo-layout-{}-{nanos}-{seq}.pdf",
        std::process::id()
    ));
    std::fs::write(&path, &pdf).map_err(|err| format!("无法写入打印布局文件：{err}"))?;
    let failed = rasters
        .iter()
        .flat_map(|page| page.slots.iter())
        .filter(|slot| slot.image.is_none())
        .count();
    Ok(LayoutPdfFile {
        path,
        failed,
        included,
        skipped: paths.len().saturating_sub(included),
    })
}

/// Keeps only existing image files from a candidate list (helper for the shell
/// when it builds the layout job from the current strip). The job size cap is
/// applied by the preview and renderer so skipped images stay countable.
pub fn layout_candidate_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().filter(|path| path.is_file()).collect()
}

/// File name shown in captions and the preview.
pub fn caption_for_path(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "image".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    fn all_settings() -> Vec<LayoutSettings> {
        let mut out = Vec::new();
        for preset in LayoutPreset::ALL {
            for margins in [true, false] {
                for captions in [false, true] {
                    out.push(LayoutSettings {
                        preset,
                        margins,
                        captions,
                    });
                }
            }
        }
        out
    }

    #[test]
    fn presets_cover_grids_tokens_and_orientation() {
        let per_page: Vec<usize> = LayoutPreset::ALL.iter().map(|p| p.per_page()).collect();
        assert_eq!(per_page, vec![1, 2, 4, 9]);
        assert_eq!(LayoutPreset::FourUp.grid(), (2, 2));
        assert_eq!(LayoutPreset::ContactSheet.grid(), (3, 3));
        assert_eq!(LayoutPreset::OneUp.orientation(), Orientation::Portrait);
        for preset in LayoutPreset::ALL {
            assert_eq!(LayoutPreset::parse(preset.token()), Some(preset));
            assert!(!preset.label().is_empty());
            assert!(!preset.detail().is_empty());
        }
        assert_eq!(LayoutPreset::parse("9-up"), None);
        assert_eq!(LayoutSettings::default().preset, LayoutPreset::FourUp);
        assert!(LayoutSettings::default().margins);
        assert!(!LayoutSettings::default().captions);
    }

    #[test]
    fn pages_partition_images_in_row_major_order_without_overlap() {
        for settings in all_settings() {
            for paper in [Paper::A4, Paper::Letter] {
                let (page_w, page_h) = settings.page_size(paper);
                let margin = settings.page_margin_pt();
                let pages = layout_pages(11, &settings, paper);
                let per_page = settings.preset.per_page();
                assert_eq!(pages.len(), 11usize.div_ceil(per_page));
                let mut expected_index = 0usize;
                for (page_no, page) in pages.iter().enumerate() {
                    assert_eq!(page.page_index, page_no);
                    assert_eq!(page.page_w, page_w);
                    assert_eq!(page.page_h, page_h);
                    for (k, slot) in page.slots.iter().enumerate() {
                        assert_eq!(slot.image_index, expected_index);
                        expected_index += 1;
                        let img = slot.image;
                        assert!(img.w > 0.0 && img.h > 0.0);
                        assert!(img.x >= margin - 1e-6, "{settings:?} {img:?}");
                        assert!(img.y >= margin - 1e-6, "{settings:?} {img:?}");
                        assert!(img.right() <= page_w - margin + 1e-6);
                        assert!(img.top() <= page_h - margin + 1e-6);
                        if let Some(strip) = slot.caption {
                            assert!(strip.h > 0.0);
                            assert!((strip.top() - img.y).abs() < 1e-6);
                            assert!((strip.x - img.x).abs() < 1e-6);
                            assert!((strip.w - img.w).abs() < 1e-6);
                            assert!(strip.y >= margin - 1e-6);
                        }
                        for other in page.slots.iter().skip(k + 1) {
                            assert!(
                                !slot.image.overlaps(&other.image),
                                "{settings:?} slots overlap: {:?} {:?}",
                                slot.image,
                                other.image
                            );
                        }
                    }
                }
                assert_eq!(expected_index, 11);
                let last = pages.last().unwrap();
                assert_eq!(last.slots.len(), 11 - (pages.len() - 1) * per_page);
            }
        }
    }

    #[test]
    fn margins_and_captions_change_geometry_predictably() {
        let with_margins = LayoutSettings {
            preset: LayoutPreset::FourUp,
            margins: true,
            captions: true,
        };
        let pages = layout_pages(1, &with_margins, Paper::A4);
        let slot = pages[0].slots[0];
        assert!((slot.image.x - PAGE_MARGIN_PT).abs() < 1e-6);
        let strip = slot.caption.expect("caption strip");
        assert!((strip.h - CAPTION_HEIGHT_PT).abs() < 1e-6);
        assert!((pages[0].page_h - PAGE_MARGIN_PT - slot.image.top()).abs() < 1e-6);

        let borderless = LayoutSettings {
            margins: false,
            captions: false,
            ..with_margins
        };
        let pages = layout_pages(1, &borderless, Paper::A4);
        let slot = pages[0].slots[0];
        assert!(slot.caption.is_none());
        assert!(slot.image.x.abs() < 1e-6);
        assert!((pages[0].page_h - slot.image.top()).abs() < 1e-6);
        // Four-up: two columns share the page width with one thin gutter.
        assert!((slot.image.w - (pages[0].page_w - BORDERLESS_GUTTER_PT) / 2.0).abs() < 1e-6);
    }

    #[test]
    fn pagination_caps_at_max_images_and_empty_yields_no_pages() {
        assert!(layout_pages(0, &LayoutSettings::default(), Paper::A4).is_empty());
        let pages = layout_pages(10, &LayoutSettings::default(), Paper::A4);
        let lens: Vec<usize> = pages.iter().map(|p| p.slots.len()).collect();
        assert_eq!(lens, vec![4, 4, 2]);
        let capped = layout_pages(500, &LayoutSettings::default(), Paper::A4);
        let total: usize = capped.iter().map(|p| p.slots.len()).sum();
        assert_eq!(total, MAX_LAYOUT_IMAGES);
        assert_eq!(capped.len(), MAX_LAYOUT_IMAGES.div_ceil(4));
    }

    #[test]
    fn fit_in_slot_keeps_aspect_ratio_and_centres() {
        let slot = SlotRect {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 200.0,
        };
        let wide = fit_in_slot(&slot, 4000, 3000);
        assert!((wide.w - 266.6667).abs() < 0.001);
        assert!((wide.h - 200.0).abs() < 0.001);
        assert!((wide.x - (10.0 + (300.0 - wide.w) / 2.0)).abs() < 1e-9);
        assert!((wide.y - 20.0).abs() < 1e-9);

        let tall = fit_in_slot(&slot, 1000, 2000);
        assert!((tall.h - 200.0).abs() < 1e-6);
        assert!((tall.w - 100.0).abs() < 1e-6);
        assert!((tall.x - 110.0).abs() < 1e-6);
    }

    #[test]
    fn slot_thumb_px_is_bounded_for_every_preset() {
        for preset in LayoutPreset::ALL {
            let settings = LayoutSettings {
                preset,
                margins: true,
                captions: true,
            };
            let pages = layout_pages(1, &settings, Paper::A4);
            let px = slot_thumb_px(&pages[0].slots[0].image);
            assert!(
                (MIN_SLOT_PX..=MAX_SLOT_PX).contains(&px),
                "{preset:?} -> {px}"
            );
        }
        let tiny = SlotRect {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        };
        assert_eq!(slot_thumb_px(&tiny), MIN_SLOT_PX);
        let huge = SlotRect {
            x: 0.0,
            y: 0.0,
            w: 4000.0,
            h: 4000.0,
        };
        assert_eq!(slot_thumb_px(&huge), MAX_SLOT_PX);
    }

    #[test]
    fn rgba_to_rgb_composites_alpha_over_white() {
        let rgba = [255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 128];
        let rgb = rgba_to_rgb_on_white(&rgba);
        assert_eq!(rgb, vec![255, 0, 0, 255, 255, 255, 127, 127, 127]);
    }

    #[test]
    fn captions_escape_truncate_and_map_latin1() {
        assert_eq!(escape_pdf_text("a(1).jpg"), "a\\(1\\).jpg");
        assert_eq!(escape_pdf_text("a\\b"), "a\\\\b");
        assert_eq!(escape_pdf_text("caf\u{00e9}"), "caf\\351");
        assert_eq!(escape_pdf_text("照片.jpg"), "??.jpg");
        let long = "a-very-long-file-name-that-cannot-fit-in-a-contact-sheet-caption.jpg";
        let fitted = fit_caption_text(long, 120.0);
        assert!(fitted.ends_with("..."));
        assert!(fitted.chars().count() <= (120.0 / (CAPTION_FONT_PT * 0.5)).floor() as usize);
        assert_eq!(fit_caption_text("short.jpg", 120.0), "short.jpg");
    }

    fn inflate_image_streams(pdf: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut cursor = 0usize;
        while let Some(rel) = pdf[cursor..]
            .windows(b"/Filter /FlateDecode /Length ".len())
            .position(|w| w == b"/Filter /FlateDecode /Length ")
        {
            let start = cursor + rel;
            let after = &pdf[start + b"/Filter /FlateDecode /Length ".len()..];
            let len_end = after.iter().position(|b| b.is_ascii_whitespace()).unwrap();
            let len: usize = std::str::from_utf8(&after[..len_end])
                .unwrap()
                .parse()
                .unwrap();
            let marker = b"stream\n";
            let rel_stream = after
                .windows(marker.len())
                .position(|w| w == marker)
                .unwrap();
            let stream_start =
                start + b"/Filter /FlateDecode /Length ".len() + rel_stream + marker.len();
            let stream = &pdf[stream_start..stream_start + len];
            let mut inflated = Vec::new();
            ZlibDecoder::new(stream).read_to_end(&mut inflated).unwrap();
            out.push(inflated);
            cursor = stream_start + len;
        }
        out
    }

    fn assert_xref_consistent(pdf: &[u8]) {
        let marker = b"startxref\n";
        let tail = pdf
            .windows(marker.len())
            .rposition(|w| w == marker)
            .unwrap()
            + marker.len();
        let startxref: usize = std::str::from_utf8(&pdf[tail..])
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
        let entries: Vec<&str> = table.lines().skip(3).take(count - 1).collect();
        assert_eq!(entries.len(), count - 1);
        for (index, entry) in entries.iter().enumerate() {
            let offset: usize = entry[..10].parse().unwrap();
            assert!(
                pdf[offset..].starts_with(format!("{} 0 obj", index + 1).as_bytes()),
                "xref entry {} does not point to its object",
                index + 1
            );
        }
        assert!(pdf.ends_with(b"%%EOF\n"));
    }

    fn synthetic_pages() -> Vec<PageRaster> {
        let settings = LayoutSettings {
            preset: LayoutPreset::FourUp,
            margins: true,
            captions: true,
        };
        let pages = layout_pages(3, &settings, Paper::A4);
        assert_eq!(pages.len(), 1);
        let page = pages.into_iter().next().unwrap();
        let slots = page
            .slots
            .iter()
            .enumerate()
            .map(|(i, slot)| SlotRaster {
                slot: *slot,
                caption: Some(format!("a({i}).jpg")),
                image: if i == 1 {
                    None
                } else {
                    Some(RasterImage {
                        rgb: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255],
                        width: 2,
                        height: 2,
                    })
                },
                error: if i == 1 {
                    Some("cannot decode".to_string())
                } else {
                    None
                },
            })
            .collect();
        vec![PageRaster { page, slots }]
    }

    #[test]
    fn layout_pdf_embeds_slot_images_captions_and_placeholders() {
        let pages = synthetic_pages();
        let pdf = build_layout_pdf(&pages).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        let text = String::from_utf8_lossy(&pdf).into_owned();
        assert!(text.contains("/Type /Pages /Kids [4 0 R] /Count 1 >>"));
        assert!(text.contains("/MediaBox [0 0 841.89 595.28]"));
        assert!(text.contains("/BaseFont /Helvetica"));
        // Two decoded slots share the same 2x2 synthetic raster, one failed slot
        // draws a grey placeholder instead of an image.
        let streams = inflate_image_streams(&pdf);
        assert_eq!(streams.len(), 2);
        for stream in &streams {
            assert_eq!(
                stream,
                &vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]
            );
        }
        assert!(text.contains("/Width 2 /Height 2"));
        assert!(text.contains("(a\\(0\\).jpg) Tj"));
        assert!(text.contains("(a\\(2\\).jpg) Tj"));
        assert!(text.contains("0.93 0.93 0.93 rg"));
        assert!(text.contains("/Im0 Do"));
        assert!(text.contains("/Im2 Do"));
        assert!(!text.contains("/Im1 Do"));
        assert_xref_consistent(&pdf);
    }

    #[test]
    fn layout_pdf_paginates_multiple_pages_and_rejects_empty_jobs() {
        let mut page_one = synthetic_pages();
        let settings = LayoutSettings {
            preset: LayoutPreset::TwoUp,
            margins: false,
            captions: false,
        };
        let layouts = layout_pages(5, &settings, Paper::Letter);
        assert_eq!(layouts.len(), 3);
        let pages: Vec<PageRaster> = layouts
            .into_iter()
            .map(|page| PageRaster {
                slots: page
                    .slots
                    .iter()
                    .map(|slot| SlotRaster {
                        slot: *slot,
                        caption: None,
                        image: Some(RasterImage {
                            rgb: vec![10, 20, 30],
                            width: 1,
                            height: 1,
                        }),
                        error: None,
                    })
                    .collect(),
                page,
            })
            .collect();
        page_one.extend(pages);
        let pdf = build_layout_pdf(&page_one).unwrap();
        let text = String::from_utf8_lossy(&pdf).into_owned();
        assert!(text.contains("/Count 4 >>"));
        assert!(text.contains("/MediaBox [0 0 792.00 612.00]"));
        assert_eq!(inflate_image_streams(&pdf).len(), 7);
        assert_xref_consistent(&pdf);
        assert!(build_layout_pdf(&[]).is_err());
    }

    #[test]
    fn render_layout_pdf_file_is_bounded_read_only_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-layout-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("one.png");
        let second = dir.join("two.png");
        let broken = dir.join("broken.png");
        image::RgbaImage::from_pixel(6, 4, image::Rgba([200, 10, 20, 255]))
            .save(&first)
            .unwrap();
        image::RgbaImage::from_pixel(3, 5, image::Rgba([10, 200, 20, 128]))
            .save(&second)
            .unwrap();
        std::fs::write(&broken, b"not an image").unwrap();
        let before_first = std::fs::read(&first).unwrap();
        let before_second = std::fs::read(&second).unwrap();

        let settings = LayoutSettings {
            preset: LayoutPreset::FourUp,
            margins: true,
            captions: true,
        };
        let file = render_layout_pdf_file(
            &[first.clone(), broken.clone(), second.clone()],
            &settings,
            Paper::A4,
            DecodeLimits::default(),
        )
        .unwrap();
        assert_eq!(file.included, 3);
        assert_eq!(file.failed, 1);
        assert_eq!(file.skipped, 0);
        let pdf_path = file.path.clone();
        let bytes = std::fs::read(&pdf_path).unwrap();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(text.contains("/Count 1 >>"));
        assert!(text.contains("(one.png) Tj"));
        assert!(text.contains("(two.png) Tj"));
        assert!(text.contains("(broken.png) Tj"));
        // Two decoded slots, two bounded thumbnails; the broken file is a placeholder.
        assert_eq!(inflate_image_streams(&bytes).len(), 2);
        assert_eq!(std::fs::read(&first).unwrap(), before_first);
        assert_eq!(std::fs::read(&second).unwrap(), before_second);

        drop(file);
        assert!(!pdf_path.exists(), "temporary layout PDF must be removed");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn render_layout_pdf_file_skips_images_beyond_the_cap() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-layout-cap-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<PathBuf> = (0..(MAX_LAYOUT_IMAGES + 2))
            .map(|i| dir.join(format!("missing-{i}.png")))
            .collect();
        let settings = LayoutSettings {
            preset: LayoutPreset::ContactSheet,
            margins: true,
            captions: false,
        };
        let file =
            render_layout_pdf_file(&paths, &settings, Paper::A4, DecodeLimits::default()).unwrap();
        assert_eq!(file.included, MAX_LAYOUT_IMAGES);
        assert_eq!(file.skipped, 2);
        assert_eq!(file.failed, MAX_LAYOUT_IMAGES);
        let pdf = String::from_utf8_lossy(&std::fs::read(&file.path).unwrap()).into_owned();
        assert!(pdf.contains(&format!("/Count {} >>", MAX_LAYOUT_IMAGES.div_ceil(9))));
        drop(file);
        assert!(
            render_layout_pdf_file(&[], &settings, Paper::A4, DecodeLimits::default()).is_err()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn layout_candidate_paths_keeps_only_existing_files() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-layout-candidates-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("a.png");
        std::fs::write(&existing, b"x").unwrap();
        let missing = dir.join("missing.png");
        let found = layout_candidate_paths([existing.clone(), missing, existing.clone()]);
        assert_eq!(found, vec![existing.clone(), existing]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
