//! Non-destructive edit stack: crop, adjust, mosaic, redact, rotate and flip composed
//! without touching the source.
//!
//! An [`EditOp`] is pure serialisable data, so the GUI, CLI and MCP share the same model.
//! [`EditStack`] wraps an ordered op list with an undo/redo cursor; undo and redo never
//! mutate or write the source image, they only move the cursor over the list.
//!
//! # Coordinates and ordering
//!
//! Every crop, mosaic and redact rectangle is expressed in **source-image pixel
//! coordinates** (origin top-left, x right, y down). Pixel coordinates are mapped into
//! the current working-image frame by the [`EditOp::Rotate`] / [`EditOp::Flip`] ops that
//! precede the rect op, so reordering a geometric op relative to a rect op changes which
//! pixels are affected. Crops never shift the source coordinate system:
//!
//! * `Adjust` is pointwise and applies to every pixel at its position in the op order.
//! * `Mosaic` pixelates its source-coordinate rect (mapped through preceding geometry)
//!   from the pixel values present at its position in the op order (so an `Adjust` before
//!   a `Mosaic` is averaged, an `Adjust` after a `Mosaic` is applied to the averaged
//!   blocks).
//! * `Crop` only selects the output window, mapped through preceding geometry. It does
//!   not shift the coordinate system of later ops, and when several crops appear the
//!   **last crop wins** for output geometry. Crop does not clip pixel ops, so a mosaic
//!   rect crossing the crop edge averages the full source rect (including pixels outside
//!   the output window). A geometric op after a crop transforms the crop window itself.
//!
//! # Clamping and validation
//!
//! [`EditStack::validate`], [`EditStack::output_dimensions`], [`compose_from_tiles`] and
//! [`apply_ops_to_rgba`] validate the active ops before doing any pixel work:
//!
//! * crop/mosaic rects are clamped to the source image bounds; a zero-sized rect, or a
//!   rect whose origin lies outside the image, is rejected as a structured [`EditError`];
//! * `Mosaic.block` must be at least 2;
//! * `Adjust.brightness` and `Adjust.contrast` must lie in `-100..=100`; out-of-range values
//!   are rejected (not silently clamped) by validation. The pure [`AdjustLut`] builder
//!   clamps its inputs defensively so live-preview callers cannot overflow.
//!
//! # Bounded composition
//!
//! [`compose_from_tiles`] reads prepared `tile_{tx}_{ty}.rgba` files lazily through a
//! read-only [`RawTileDecoder`]. At most one tile row (`tile_count_x()` tiles) is resident
//! at a time, only tiles actually sampled by the output window and its mosaic blocks are
//! opened, and the cropped output size is checked against `max_output_bytes` before the
//! output buffer is allocated. [`apply_ops_to_rgba`] is the in-memory reference with the
//! same semantics used to cross-check tile composition in tests.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::cache::{RawTileDecoder, TileDecoder, TileGrid, TilePixels};

/// Inclusive range accepted for `Adjust.brightness` and `Adjust.contrast`.
pub const ADJUST_MIN: i16 = -100;
/// Inclusive range accepted for `Adjust.brightness` and `Adjust.contrast`.
pub const ADJUST_MAX: i16 = 100;
/// Smallest accepted mosaic block edge in pixels.
pub const MIN_MOSAIC_BLOCK: u32 = 2;

/// Rectangle in source-image pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Brightness/contrast/grayscale adjustment parameters.
///
/// `brightness` and `contrast` are in `-100..=100`. Brightness is added first
/// (`brightness * 255 / 100`), then contrast scales around mid-grey
/// (`(v - 128) * (100 + contrast) / 100 + 128`). When `grayscale` is set, the adjusted
/// RGB channels are converted to Rec. 601 luma (`(299 R + 587 G + 114 B + 500) / 1000`)
/// and written back to R, G and B. Alpha is never changed by an adjust op.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adjust {
    pub brightness: i16,
    pub contrast: i16,
    pub grayscale: bool,
}

/// One non-destructive edit operation.
///
/// Serialises as a tagged JSON object, for example
/// `{"op":"crop","x":10,"y":20,"width":100,"height":80}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditOp {
    /// Selects the output window in source-image pixels. Last crop wins.
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// Pointwise brightness/contrast/grayscale adjustment applied to all pixels.
    Adjust {
        brightness: i16,
        contrast: i16,
        grayscale: bool,
    },
    /// Pixelates `(x, y, width, height)` in source-image pixels with `block`-sized blocks.
    /// `block` must be at least 2.
    Mosaic {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        block: u32,
    },
    /// Opaque solid-colour redaction (black or white bar) over `(x, y, width, height)` in
    /// source-image pixels. Unlike mosaic, no block average or underlying pixel is kept:
    /// every covered pixel becomes the exact opaque redaction colour with alpha 255, so
    /// no residual signal remains inside the box for models or OCR to guess from.
    Redact {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        color: RedactColor,
    },
    /// Clockwise quarter-turn rotation of the working image; `degrees` must be 90, 180
    /// or 270. Pixel mapping matches `image::imageops::rotate90` / `rotate180` /
    /// `rotate270` and the CLI `rotate` batch operation.
    Rotate { degrees: u16 },
    /// Mirror of the working image along the horizontal or vertical axis. Pixel mapping
    /// matches `image::imageops::flip_horizontal` / `flip_vertical` and CLI `flip`.
    Flip { axis: FlipAxis },
}

/// Mirror axis for [`EditOp::Flip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlipAxis {
    Horizontal,
    Vertical,
}

impl FlipAxis {
    /// Short CLI token (`h` / `v`), matching `batch::FlipAxis::as_str`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "h",
            Self::Vertical => "v",
        }
    }
}

/// Solid fill colour for [`EditOp::Redact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactColor {
    Black,
    White,
}

impl RedactColor {
    /// Opaque straight RGBA8 value written to covered pixels.
    pub const fn rgba(self) -> [u8; 4] {
        match self {
            Self::Black => [0, 0, 0, 255],
            Self::White => [255, 255, 255, 255],
        }
    }
}

/// Structured edit validation, composition and tile-reading error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    /// Source image dimensions are zero.
    ZeroDimensions,
    /// A crop or mosaic rectangle has zero width or height.
    DegenerateRect {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// A crop or mosaic rectangle starts outside the source image.
    RectOutOfBounds {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        image_w: u32,
        image_h: u32,
    },
    /// A mosaic block edge is smaller than [`MIN_MOSAIC_BLOCK`].
    InvalidBlock { block: u32 },
    /// Brightness or contrast lies outside `-100..=100`.
    AdjustOutOfRange { brightness: i16, contrast: i16 },
    /// Rotation degrees are not one of 90, 180 or 270.
    InvalidRotation { degrees: u16 },
    /// An RGBA buffer length does not match `width * height * 4`.
    BufferLength { expected: usize, actual: usize },
    /// The cropped output would exceed the caller's byte cap.
    OutputTooLarge {
        width: u32,
        height: u32,
        bytes: u64,
        max_bytes: u64,
    },
    /// A prepared tile could not be read or had an unexpected size.
    Tile { tx: u32, ty: u32, message: String },
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimensions => write!(f, "source image dimensions must be non-zero"),
            Self::DegenerateRect {
                x,
                y,
                width,
                height,
            } => write!(
                f,
                "edit rectangle ({x}, {y}, {width}x{height}) is degenerate"
            ),
            Self::RectOutOfBounds {
                x,
                y,
                width,
                height,
                image_w,
                image_h,
            } => write!(
                f,
                "edit rectangle ({x}, {y}, {width}x{height}) starts outside the {image_w}x{image_h} image"
            ),
            Self::InvalidBlock { block } => write!(
                f,
                "mosaic block must be at least {MIN_MOSAIC_BLOCK} pixels, got {block}"
            ),
            Self::AdjustOutOfRange {
                brightness,
                contrast,
            } => write!(
                f,
                "adjust brightness {brightness} / contrast {contrast} must be within {ADJUST_MIN}..={ADJUST_MAX}"
            ),
            Self::InvalidRotation { degrees } => {
                write!(f, "rotation must be 90, 180 or 270 degrees, got {degrees}")
            }
            Self::BufferLength { expected, actual } => {
                write!(f, "expected {expected} RGBA bytes, got {actual}")
            }
            Self::OutputTooLarge {
                width,
                height,
                bytes,
                max_bytes,
            } => write!(
                f,
                "cropped output {width}x{height} needs {bytes} bytes, more than the {max_bytes} byte cap"
            ),
            Self::Tile { tx, ty, message } => {
                write!(f, "tile ({tx}, {ty}): {message}")
            }
        }
    }
}

impl Error for EditError {}

/// Ordered edit list with an undo/redo cursor.
///
/// [`EditStack::ops`] returns only the currently applied ops (`ops[..cursor]`); undone ops
/// remain available for [`EditStack::redo`] until a new [`EditStack::push`] truncates the
/// redo tail or [`EditStack::clear`] empties the stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditStack {
    ops: Vec<EditOp>,
    cursor: usize,
}

impl EditStack {
    /// Creates an empty stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `op`, discarding any redo tail, and makes it the applied head.
    pub fn push(&mut self, op: EditOp) {
        self.ops.truncate(self.cursor);
        self.ops.push(op);
        self.cursor = self.ops.len();
    }

    /// Moves the cursor back one op. Returns `false` when nothing can be undone.
    pub fn undo(&mut self) -> bool {
        if self.cursor > 0 {
            self.cursor -= 1;
            true
        } else {
            false
        }
    }

    /// Moves the cursor forward one op. Returns `false` when nothing can be redone.
    pub fn redo(&mut self) -> bool {
        if self.cursor < self.ops.len() {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    /// True when there is an applied op to undo.
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    /// True when there is an undone op to redo.
    pub fn can_redo(&self) -> bool {
        self.cursor < self.ops.len()
    }

    /// Drops every op and resets the cursor.
    pub fn clear(&mut self) {
        self.ops.clear();
        self.cursor = 0;
    }

    /// True when no ops are currently applied.
    pub fn is_empty(&self) -> bool {
        self.cursor == 0
    }

    /// Number of currently applied ops.
    pub fn len(&self) -> usize {
        self.cursor
    }

    /// The currently applied ops in order.
    pub fn ops(&self) -> &[EditOp] {
        &self.ops[..self.cursor]
    }

    /// Validates the applied ops against `source_w` x `source_h`, clamping rects.
    pub fn validate(&self, source_w: u32, source_h: u32) -> Result<(), EditError> {
        prepare_ops(self.ops(), source_w, source_h).map(|_| ())
    }

    /// Output dimensions after applying the stack: the last clamped crop, or the source
    /// dimensions when no crop is applied.
    pub fn output_dimensions(&self, source_w: u32, source_h: u32) -> Result<(u32, u32), EditError> {
        let prepared = prepare_ops(self.ops(), source_w, source_h)?;
        Ok((prepared.output.width, prepared.output.height))
    }
}

/// Precomputed 8-bit channel lookup table for one [`Adjust`] op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjustLut {
    channel: [u8; 256],
    grayscale: bool,
}

impl AdjustLut {
    /// Builds the LUT for `brightness`, `contrast` and `grayscale`.
    ///
    /// Brightness and contrast are clamped to `-100..=100` defensively; stack validation
    /// rejects out-of-range values before composition.
    pub fn new(brightness: i16, contrast: i16, grayscale: bool) -> Self {
        let brightness = i32::from(brightness.clamp(ADJUST_MIN, ADJUST_MAX));
        let contrast = i32::from(contrast.clamp(ADJUST_MIN, ADJUST_MAX));
        let offset = brightness * 255 / 100;
        let scale = 100 + contrast;
        let mut channel = [0_u8; 256];
        for (value, slot) in channel.iter_mut().enumerate() {
            let x = value as i32 + offset;
            let y = (x - 128) * scale / 100 + 128;
            *slot = y.clamp(0, 255) as u8;
        }
        Self { channel, grayscale }
    }

    /// Builds the LUT for an [`Adjust`] parameter block.
    pub fn from_adjust(adjust: &Adjust) -> Self {
        Self::new(adjust.brightness, adjust.contrast, adjust.grayscale)
    }

    /// Maps one RGB triple through the LUT.
    pub fn map_rgb(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let r = self.channel[usize::from(r)];
        let g = self.channel[usize::from(g)];
        let b = self.channel[usize::from(b)];
        if self.grayscale {
            let luma = (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) + 500) / 1000;
            let luma = luma as u8;
            [luma, luma, luma]
        } else {
            [r, g, b]
        }
    }

    /// Applies the LUT to a straight RGBA8 buffer, preserving alpha.
    pub fn apply(&self, rgba: &mut [u8]) {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            let rgb = self.map_rgb(pixel[0], pixel[1], pixel[2]);
            pixel[0] = rgb[0];
            pixel[1] = rgb[1];
            pixel[2] = rgb[2];
        }
    }
}

/// Builds the LUT for an [`Adjust`] parameter block.
pub fn adjust_lut(adjust: &Adjust) -> AdjustLut {
    AdjustLut::from_adjust(adjust)
}

/// Applies a sequence of adjust ops in order to a straight RGBA8 buffer.
///
/// Alpha is preserved; each adjust uses its own LUT and grayscale conversion, so
/// `[Adjust::grayscale, Adjust::brightness]` matches applying the ops sequentially.
pub fn apply_adjust_rgba(rgba: &mut [u8], adjusts: &[Adjust]) {
    for adjust in adjusts {
        adjust_lut(adjust).apply(rgba);
    }
}

/// Clamps `rect` to `image_w` x `image_h`, rejecting zero-sized or out-of-bounds rects.
fn clamp_rect(rect: EditRect, image_w: u32, image_h: u32) -> Result<EditRect, EditError> {
    if rect.width == 0 || rect.height == 0 {
        return Err(EditError::DegenerateRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        });
    }
    if rect.x >= image_w || rect.y >= image_h {
        return Err(EditError::RectOutOfBounds {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            image_w,
            image_h,
        });
    }
    let x1 = rect.x.saturating_add(rect.width).min(image_w);
    let y1 = rect.y.saturating_add(rect.height).min(image_h);
    Ok(EditRect {
        x: rect.x,
        y: rect.y,
        width: x1 - rect.x,
        height: y1 - rect.y,
    })
}

fn validate_adjust(brightness: i16, contrast: i16) -> Result<(), EditError> {
    if !(ADJUST_MIN..=ADJUST_MAX).contains(&brightness)
        || !(ADJUST_MIN..=ADJUST_MAX).contains(&contrast)
    {
        return Err(EditError::AdjustOutOfRange {
            brightness,
            contrast,
        });
    }
    Ok(())
}

/// Pixelates `rect` in an RGBA8 buffer with `block`-sized blocks.
///
/// Blocks are aligned to the top-left of the clamped rect and clipped at the rect edges.
/// Each block's RGBA channels are averaged with round-half-up and written back to every
/// pixel of the block. Coordinates are in buffer pixels.
pub fn apply_mosaic_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    rect: EditRect,
    block: u32,
) -> Result<(), EditError> {
    if width == 0 || height == 0 {
        return Err(EditError::ZeroDimensions);
    }
    if block < MIN_MOSAIC_BLOCK {
        return Err(EditError::InvalidBlock { block });
    }
    let rect = clamp_rect(rect, width, height)?;
    let expected = check_buffer_len(width, height, rgba.len())?;
    debug_assert_eq!(expected, rgba.len());

    let stride = width as usize * 4;
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    let blocks_x = rect.width.div_ceil(block);
    let blocks_y = rect.height.div_ceil(block);
    for by in 0..blocks_y {
        let y0 = rect.y + by * block;
        let y1 = y0.saturating_add(block).min(bottom);
        for bx in 0..blocks_x {
            let x0 = rect.x + bx * block;
            let x1 = x0.saturating_add(block).min(right);
            let (mut sr, mut sg, mut sb, mut sa, mut count) = (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
            for py in y0..y1 {
                let row = py as usize * stride;
                for px in x0..x1 {
                    let i = row + px as usize * 4;
                    sr += u64::from(rgba[i]);
                    sg += u64::from(rgba[i + 1]);
                    sb += u64::from(rgba[i + 2]);
                    sa += u64::from(rgba[i + 3]);
                    count += 1;
                }
            }
            let avg = [
                ((sr + count / 2) / count) as u8,
                ((sg + count / 2) / count) as u8,
                ((sb + count / 2) / count) as u8,
                ((sa + count / 2) / count) as u8,
            ];
            for py in y0..y1 {
                let row = py as usize * stride;
                for px in x0..x1 {
                    let i = row + px as usize * 4;
                    rgba[i..i + 4].copy_from_slice(&avg);
                }
            }
        }
    }
    Ok(())
}

fn check_buffer_len(width: u32, height: u32, actual: usize) -> Result<usize, EditError> {
    let pixels = u64::from(width) * u64::from(height);
    let expected = usize::try_from(pixels)
        .ok()
        .and_then(|pixels| pixels.checked_mul(4));
    match expected {
        Some(expected) if expected == actual => Ok(expected),
        Some(expected) => Err(EditError::BufferLength { expected, actual }),
        None => Err(EditError::BufferLength {
            expected: usize::MAX,
            actual,
        }),
    }
}

/// Writes an opaque solid redaction fill into `rect` (clamped to image bounds) of a
/// straight RGBA8 buffer, setting alpha to 255 so transparency never peeks through.
///
/// # Errors
/// Structured [`EditError`] for zero dimensions, degenerate/out-of-bounds rects or a
/// mismatched buffer length.
pub fn apply_redact_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    rect: EditRect,
    color: RedactColor,
) -> Result<(), EditError> {
    if width == 0 || height == 0 {
        return Err(EditError::ZeroDimensions);
    }
    let rect = clamp_rect(rect, width, height)?;
    check_buffer_len(width, height, rgba.len())?;
    let fill = color.rgba();
    let stride = width as usize * 4;
    let x_start = rect.x as usize * 4;
    let row_bytes = rect.width as usize * 4;
    for y in rect.y..(rect.y + rect.height) {
        let row = y as usize * stride + x_start;
        for pixel in rgba[row..row + row_bytes].as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&fill);
        }
    }
    Ok(())
}

/// Forward mapping of a working-image point `(x, y)` under one geometric op.
/// Dimensions are `(in_w, in_h)` before the op; the output dimensions are returned too.
fn forward_geom(geom: Geom, in_w: u32, in_h: u32, x: i64, y: i64) -> (i64, i64, u32, u32) {
    match geom {
        Geom::Rotate(90) => (i64::from(in_h) - 1 - y, x, in_h, in_w),
        Geom::Rotate(180) => (i64::from(in_w) - 1 - x, i64::from(in_h) - 1 - y, in_w, in_h),
        Geom::Rotate(270) => (y, i64::from(in_w) - 1 - x, in_h, in_w),
        Geom::Rotate(_) => unreachable!("validated in prepare_ops"),
        Geom::Flip(FlipAxis::Horizontal) => (i64::from(in_w) - 1 - x, y, in_w, in_h),
        Geom::Flip(FlipAxis::Vertical) => (x, i64::from(in_h) - 1 - y, in_w, in_h),
    }
}

/// Inverse mapping from a post-geometric-op point `(x, y)` to the input point.
/// `in_w` / `in_h` are the dimensions *before* the op.
fn inverse_geom(geom: Geom, in_w: u32, in_h: u32, x: u32, y: u32) -> (u32, u32) {
    let (x, y) = (i64::from(x), i64::from(y));
    let (sx, sy) = match geom {
        Geom::Rotate(90) => (y, i64::from(in_h) - 1 - x),
        Geom::Rotate(180) => (i64::from(in_w) - 1 - x, i64::from(in_h) - 1 - y),
        Geom::Rotate(270) => (i64::from(in_w) - 1 - y, x),
        Geom::Rotate(_) => unreachable!("validated in prepare_ops"),
        Geom::Flip(FlipAxis::Horizontal) => (i64::from(in_w) - 1 - x, y),
        Geom::Flip(FlipAxis::Vertical) => (x, i64::from(in_h) - 1 - y),
    };
    (sx as u32, sy as u32)
}

/// Maps a working-image rect under one geometric op (exact axis-aligned bbox).
fn geom_rect(geom: Geom, in_w: u32, in_h: u32, rect: EditRect) -> EditRect {
    let corners = [
        (i64::from(rect.x), i64::from(rect.y)),
        (i64::from(rect.x + rect.width - 1), i64::from(rect.y)),
        (i64::from(rect.x), i64::from(rect.y + rect.height - 1)),
        (
            i64::from(rect.x + rect.width - 1),
            i64::from(rect.y + rect.height - 1),
        ),
    ];
    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_x = i64::MIN;
    let mut max_y = i64::MIN;
    for (x, y) in corners {
        let (nx, ny, _, _) = forward_geom(geom, in_w, in_h, x, y);
        min_x = min_x.min(nx);
        min_y = min_y.min(ny);
        max_x = max_x.max(nx);
        max_y = max_y.max(ny);
    }
    EditRect {
        x: min_x as u32,
        y: min_y as u32,
        width: (max_x - min_x + 1) as u32,
        height: (max_y - min_y + 1) as u32,
    }
}

#[derive(Debug, Clone, Copy)]
enum Geom {
    Rotate(u16),
    Flip(FlipAxis),
}

/// Affine map from source-image pixel coordinates to the current working-image frame.
///
/// Produced by a prefix of geometric edit ops ([`EditOp::Rotate`] / [`EditOp::Flip`]).
/// All supported geometric ops are axis-aligned, so the linear part has entries in
/// `{-1, 0, 1}` and the translation is exact in `i64` (no rounding). GUI callers use
/// this to keep their live preview aligned with the composed export.
#[derive(Debug, Clone, Copy)]
pub struct EditFrame {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    tx: i64,
    ty: i64,
    w: u32,
    h: u32,
}

impl EditFrame {
    /// Identity frame for a `w` x `h` source image.
    pub fn new(w: u32, h: u32) -> Self {
        Self {
            a: 1,
            b: 0,
            c: 0,
            d: 1,
            tx: 0,
            ty: 0,
            w,
            h,
        }
    }

    /// Current working-image dimensions after the geometric ops applied so far.
    pub fn dims(self) -> (u32, u32) {
        (self.w, self.h)
    }

    /// Applies one geometric op in the current working frame. Returns `false` for
    /// non-geometric ops (which leave the frame untouched).
    pub fn push(&mut self, op: EditOp) -> bool {
        let geom = match op {
            EditOp::Rotate { degrees: 90 } => Geom::Rotate(90),
            EditOp::Rotate { degrees: 180 } => Geom::Rotate(180),
            EditOp::Rotate { degrees: 270 } => Geom::Rotate(270),
            EditOp::Flip { axis } => Geom::Flip(axis),
            _ => return false,
        };
        *self = self.then(geom);
        true
    }

    /// Clockwise quarter turns of the displayed image relative to the source frame,
    /// after factoring out a possible horizontal mirror (see [`Self::mirror_in_rotation_frame`]).
    pub fn turns_cw(self) -> u8 {
        match (self.a, self.b, self.c, self.d) {
            (1, 0, 0, 1) | (-1, 0, 0, 1) => 0,
            (0, -1, 1, 0) | (0, -1, -1, 0) => 1,
            (-1, 0, 0, -1) | (1, 0, 0, -1) => 2,
            (0, 1, -1, 0) | (0, 1, 1, 0) => 3,
            _ => 0,
        }
    }

    /// True when the frame includes a horizontal mirror before the clockwise turns
    /// reported by [`Self::turns_cw`]. Together the two values reproduce all eight
    /// axis-aligned orientations of a rectangle.
    pub fn mirror_in_rotation_frame(self) -> bool {
        matches!(
            (self.a, self.b, self.c, self.d),
            (-1, 0, 0, 1) | (0, -1, -1, 0) | (1, 0, 0, -1) | (0, 1, 1, 0)
        )
    }

    /// Composes `geom` (in the current working frame) after `self`.
    fn then(self, geom: Geom) -> Self {
        let Self {
            a,
            b,
            c,
            d,
            tx,
            ty,
            w,
            h,
        } = self;
        let (na, nb, nc, nd, ntx, nty, nw, nh) = match geom {
            Geom::Rotate(90) => (-c, -d, a, b, i64::from(h) - 1 - ty, tx, h, w),
            Geom::Rotate(180) => (
                -a,
                -b,
                -c,
                -d,
                i64::from(w) - 1 - tx,
                i64::from(h) - 1 - ty,
                w,
                h,
            ),
            Geom::Rotate(270) => (c, d, -a, -b, ty, i64::from(w) - 1 - tx, h, w),
            Geom::Rotate(_) => unreachable!("validated in prepare_ops"),
            Geom::Flip(FlipAxis::Horizontal) => (-a, -b, c, d, i64::from(w) - 1 - tx, ty, w, h),
            Geom::Flip(FlipAxis::Vertical) => (a, b, -c, -d, tx, i64::from(h) - 1 - ty, w, h),
        };
        Self {
            a: na,
            b: nb,
            c: nc,
            d: nd,
            tx: ntx,
            ty: nty,
            w: nw,
            h: nh,
        }
    }

    /// Maps a source-image rect into the current working frame (exact axis-aligned bbox).
    pub fn map_rect(self, rect: EditRect) -> EditRect {
        let corners = [
            (i64::from(rect.x), i64::from(rect.y)),
            (i64::from(rect.x + rect.width - 1), i64::from(rect.y)),
            (i64::from(rect.x), i64::from(rect.y + rect.height - 1)),
            (
                i64::from(rect.x + rect.width - 1),
                i64::from(rect.y + rect.height - 1),
            ),
        ];
        let mut min_x = i64::MAX;
        let mut min_y = i64::MAX;
        let mut max_x = i64::MIN;
        let mut max_y = i64::MIN;
        for (x, y) in corners {
            let mx = self.a * x + self.b * y + self.tx;
            let my = self.c * x + self.d * y + self.ty;
            min_x = min_x.min(mx);
            min_y = min_y.min(my);
            max_x = max_x.max(mx);
            max_y = max_y.max(my);
        }
        EditRect {
            x: min_x as u32,
            y: min_y as u32,
            width: (max_x - min_x + 1) as u32,
            height: (max_y - min_y + 1) as u32,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PreparedOp {
    Crop,
    Adjust(Adjust),
    Mosaic {
        rect: EditRect,
        block: u32,
    },
    Redact {
        rect: EditRect,
        rgba: [u8; 4],
    },
    Rotate {
        degrees: u16,
        in_w: u32,
        in_h: u32,
    },
    Flip {
        axis: FlipAxis,
        in_w: u32,
        in_h: u32,
    },
}

struct PreparedOps {
    ops: Vec<PreparedOp>,
    output: EditRect,
    final_w: u32,
    final_h: u32,
}

/// Validates ops against the source dimensions, clamps rects, resolves the geometric
/// coordinate frame and the output rect.
fn prepare_ops(ops: &[EditOp], source_w: u32, source_h: u32) -> Result<PreparedOps, EditError> {
    if source_w == 0 || source_h == 0 {
        return Err(EditError::ZeroDimensions);
    }
    let mut prepared = Vec::with_capacity(ops.len());
    let mut transform = EditFrame::new(source_w, source_h);
    let mut last_crop: Option<EditRect> = None;
    for op in ops {
        match *op {
            EditOp::Crop {
                x,
                y,
                width,
                height,
            } => {
                let rect = clamp_rect(
                    EditRect {
                        x,
                        y,
                        width,
                        height,
                    },
                    source_w,
                    source_h,
                )?;
                let rect = clamp_rect(transform.map_rect(rect), transform.w, transform.h)?;
                last_crop = Some(rect);
                prepared.push(PreparedOp::Crop);
            }
            EditOp::Adjust {
                brightness,
                contrast,
                grayscale,
            } => {
                validate_adjust(brightness, contrast)?;
                prepared.push(PreparedOp::Adjust(Adjust {
                    brightness,
                    contrast,
                    grayscale,
                }));
            }
            EditOp::Mosaic {
                x,
                y,
                width,
                height,
                block,
            } => {
                if block < MIN_MOSAIC_BLOCK {
                    return Err(EditError::InvalidBlock { block });
                }
                let rect = clamp_rect(
                    EditRect {
                        x,
                        y,
                        width,
                        height,
                    },
                    source_w,
                    source_h,
                )?;
                let rect = clamp_rect(transform.map_rect(rect), transform.w, transform.h)?;
                prepared.push(PreparedOp::Mosaic { rect, block });
            }
            EditOp::Redact {
                x,
                y,
                width,
                height,
                color,
            } => {
                let rect = clamp_rect(
                    EditRect {
                        x,
                        y,
                        width,
                        height,
                    },
                    source_w,
                    source_h,
                )?;
                let rect = clamp_rect(transform.map_rect(rect), transform.w, transform.h)?;
                prepared.push(PreparedOp::Redact {
                    rect,
                    rgba: color.rgba(),
                });
            }
            EditOp::Rotate { degrees } => {
                if !matches!(degrees, 90 | 180 | 270) {
                    return Err(EditError::InvalidRotation { degrees });
                }
                let (in_w, in_h) = (transform.w, transform.h);
                if let Some(crop) = last_crop {
                    last_crop = Some(geom_rect(Geom::Rotate(degrees), in_w, in_h, crop));
                }
                prepared.push(PreparedOp::Rotate {
                    degrees,
                    in_w,
                    in_h,
                });
                transform = transform.then(Geom::Rotate(degrees));
            }
            EditOp::Flip { axis } => {
                let (in_w, in_h) = (transform.w, transform.h);
                if let Some(crop) = last_crop {
                    last_crop = Some(geom_rect(Geom::Flip(axis), in_w, in_h, crop));
                }
                prepared.push(PreparedOp::Flip { axis, in_w, in_h });
                transform = transform.then(Geom::Flip(axis));
            }
        }
    }
    let output = last_crop.unwrap_or(EditRect {
        x: 0,
        y: 0,
        width: transform.w,
        height: transform.h,
    });
    Ok(PreparedOps {
        ops: prepared,
        output,
        final_w: transform.w,
        final_h: transform.h,
    })
}

/// Result of composing an edit stack from prepared tiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditedImage {
    pub width: u32,
    pub height: u32,
    /// Row-major straight RGBA8 pixels, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// In-memory reference implementation of the edit semantics.
///
/// Applies non-crop ops in order to `rgba` (interpreted as a `width` x `height` source
/// image), then crops to the last clamped crop rect (or keeps the full image). Returns the
/// output dimensions; after a crop, the first `out_w * out_h * 4` bytes of `rgba` hold the
/// cropped result and any remaining tail bytes are left untouched (a slice cannot shrink).
///
/// # Errors
/// Returns the same structured validation errors as [`EditStack::validate`], plus
/// [`EditError::BufferLength`] when `rgba.len() != width * height * 4`.
pub fn apply_ops_to_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    ops: &[EditOp],
) -> Result<(u32, u32), EditError> {
    let prepared = prepare_ops(ops, width, height)?;
    check_buffer_len(width, height, rgba.len())?;
    let mut buffer = rgba.to_vec();
    let mut cur_w = width;
    let mut cur_h = height;

    for op in &prepared.ops {
        match *op {
            PreparedOp::Crop => {}
            PreparedOp::Adjust(adjust) => adjust_lut(&adjust).apply(&mut buffer),
            PreparedOp::Mosaic { rect, block } => {
                apply_mosaic_rgba(&mut buffer, cur_w, cur_h, rect, block)?;
            }
            PreparedOp::Redact { rect, rgba: fill } => {
                let stride = cur_w as usize * 4;
                let x_start = rect.x as usize * 4;
                let row_bytes = rect.width as usize * 4;
                for y in rect.y..(rect.y + rect.height) {
                    let row = y as usize * stride + x_start;
                    for pixel in buffer[row..row + row_bytes].as_chunks_mut::<4>().0 {
                        pixel.copy_from_slice(&fill);
                    }
                }
            }
            PreparedOp::Rotate {
                degrees,
                in_w,
                in_h,
            } => {
                let geom = Geom::Rotate(degrees);
                let (out_w, out_h) = if degrees == 180 {
                    (cur_w, cur_h)
                } else {
                    (cur_h, cur_w)
                };
                debug_assert_eq!(
                    (out_w, out_h),
                    if degrees == 180 {
                        (in_w, in_h)
                    } else {
                        (in_h, in_w)
                    }
                );
                buffer = apply_geom_rgba(&buffer, cur_w, cur_h, geom, out_w, out_h);
                cur_w = out_w;
                cur_h = out_h;
            }
            PreparedOp::Flip { axis, in_w, in_h } => {
                let geom = Geom::Flip(axis);
                debug_assert_eq!((cur_w, cur_h), (in_w, in_h));
                buffer = apply_geom_rgba(&buffer, cur_w, cur_h, geom, cur_w, cur_h);
            }
        }
    }

    let out = prepared.output;
    debug_assert_eq!((prepared.final_w, prepared.final_h), (cur_w, cur_h));
    rgba.copy_from_slice(&buffer);
    if out.width == cur_w && out.height == cur_h && out.x == 0 && out.y == 0 {
        return Ok((out.width, out.height));
    }
    let src_stride = cur_w as usize * 4;
    let dst_stride = out.width as usize * 4;
    for row in 0..out.height as usize {
        let src_start = (out.y as usize + row) * src_stride + out.x as usize * 4;
        let dst_start = row * dst_stride;
        rgba.copy_within(src_start..src_start + dst_stride, dst_start);
    }
    Ok((out.width, out.height))
}

/// Applies one axis-aligned geometric op to a straight RGBA8 buffer, returning a new
/// buffer of `out_w` x `out_h`. Output pixel `(x, y)` reads the inverse-mapped input
/// pixel, matching `image::imageops` and the CLI `rotate` / `flip` batch operations.
fn apply_geom_rgba(
    src: &[u8],
    in_w: u32,
    in_h: u32,
    geom: Geom,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let mut dst = vec![0_u8; out_w as usize * out_h as usize * 4];
    for y in 0..out_h {
        for x in 0..out_w {
            let (sx, sy) = inverse_geom(geom, in_w, in_h, x, y);
            let src_off = (sy as usize * in_w as usize + sx as usize) * 4;
            let dst_off = (y as usize * out_w as usize + x as usize) * 4;
            dst[dst_off..dst_off + 4].copy_from_slice(&src[src_off..src_off + 4]);
        }
    }
    dst
}

/// Lazily decodes prepared tiles while keeping at most one tile row resident.
struct TileRow {
    ty: Option<u32>,
    tiles: Vec<Option<TilePixels>>,
}

impl TileRow {
    fn new() -> Self {
        Self {
            ty: None,
            tiles: Vec::new(),
        }
    }

    fn pixel(
        &mut self,
        grid: TileGrid,
        decoder: &mut RawTileDecoder,
        x: u32,
        y: u32,
    ) -> Result<[u8; 4], EditError> {
        let tx = x / grid.tile_size;
        let ty = y / grid.tile_size;
        if self.ty != Some(ty) {
            self.ty = Some(ty);
            self.tiles.clear();
            self.tiles
                .resize_with(grid.tile_count_x() as usize, || None);
        }
        let idx = tx as usize;
        if idx >= self.tiles.len() {
            return Err(EditError::Tile {
                tx,
                ty,
                message: "tile column outside grid".into(),
            });
        }
        if self.tiles[idx].is_none() {
            let tile = decoder
                .decode_tile(&grid, tx, ty)
                .map_err(|err| EditError::Tile {
                    tx,
                    ty,
                    message: err.to_string(),
                })?;
            self.tiles[idx] = Some(tile.rgba);
        }
        let (tile_w, _) = grid.tile_dims(tx, ty);
        let lx = x - tx * grid.tile_size;
        let ly = y - ty * grid.tile_size;
        let offset = ((ly * tile_w + lx) * 4) as usize;
        let pixels = self.tiles[idx]
            .as_ref()
            .expect("tile was just loaded")
            .as_slice();
        let Some(pixel) = pixels.get(offset..offset + 4) else {
            return Err(EditError::Tile {
                tx,
                ty,
                message: "tile pixel outside tile bounds".into(),
            });
        };
        Ok([pixel[0], pixel[1], pixel[2], pixel[3]])
    }
}

type MosaicBlockCache = HashMap<(u32, u32), [u8; 4]>;

struct Composer<'a> {
    grid: TileGrid,
    decoder: RawTileDecoder,
    row: TileRow,
    ops: &'a [PreparedOp],
    luts: Vec<Option<AdjustLut>>,
    caches: Vec<Option<MosaicBlockCache>>,
}

impl<'a> Composer<'a> {
    fn sample(&mut self, depth: usize, x: u32, y: u32) -> Result<[u8; 4], EditError> {
        if depth == 0 {
            return self.row.pixel(self.grid, &mut self.decoder, x, y);
        }
        let op = self.ops[depth - 1];
        match op {
            PreparedOp::Crop => self.sample(depth - 1, x, y),
            PreparedOp::Rotate {
                degrees,
                in_w,
                in_h,
            } => {
                let (sx, sy) = inverse_geom(Geom::Rotate(degrees), in_w, in_h, x, y);
                self.sample(depth - 1, sx, sy)
            }
            PreparedOp::Flip { axis, in_w, in_h } => {
                let (sx, sy) = inverse_geom(Geom::Flip(axis), in_w, in_h, x, y);
                self.sample(depth - 1, sx, sy)
            }
            PreparedOp::Adjust(_) => {
                let mut pixel = self.sample(depth - 1, x, y)?;
                if let Some(lut) = &self.luts[depth - 1] {
                    let rgb = lut.map_rgb(pixel[0], pixel[1], pixel[2]);
                    pixel[0] = rgb[0];
                    pixel[1] = rgb[1];
                    pixel[2] = rgb[2];
                }
                Ok(pixel)
            }
            PreparedOp::Redact { rect, rgba } => {
                if x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
                {
                    // Never sample underlying pixels inside a solid redaction box.
                    return Ok(rgba);
                }
                self.sample(depth - 1, x, y)
            }
            PreparedOp::Mosaic { rect, block } => {
                let right = rect.x + rect.width;
                let bottom = rect.y + rect.height;
                if x < rect.x || y < rect.y || x >= right || y >= bottom {
                    return self.sample(depth - 1, x, y);
                }
                let bx = (x - rect.x) / block;
                let by = (y - rect.y) / block;
                let key = (bx, by);
                if let Some(cached) = self.caches[depth - 1]
                    .as_ref()
                    .and_then(|cache| cache.get(&key))
                {
                    return Ok(*cached);
                }
                let x0 = rect.x + bx * block;
                let y0 = rect.y + by * block;
                let x1 = x0.saturating_add(block).min(right);
                let y1 = y0.saturating_add(block).min(bottom);
                let (mut sr, mut sg, mut sb, mut sa, mut count) =
                    (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
                for py in y0..y1 {
                    for px in x0..x1 {
                        let pixel = self.sample(depth - 1, px, py)?;
                        sr += u64::from(pixel[0]);
                        sg += u64::from(pixel[1]);
                        sb += u64::from(pixel[2]);
                        sa += u64::from(pixel[3]);
                        count += 1;
                    }
                }
                let avg = [
                    ((sr + count / 2) / count) as u8,
                    ((sg + count / 2) / count) as u8,
                    ((sb + count / 2) / count) as u8,
                    ((sa + count / 2) / count) as u8,
                ];
                if let Some(cache) = &mut self.caches[depth - 1] {
                    cache.insert(key, avg);
                }
                Ok(avg)
            }
        }
    }
}

/// Composes `ops` from a prepared tile directory without modifying the tiles.
///
/// Tile files are opened read-only through [`RawTileDecoder`] on demand: at most one tile
/// row (`tile_count_x()` tiles) stays resident, and only tiles needed by the output window
/// and mosaic blocks are read. Ops are validated and rects clamped first; the cropped
/// output size is checked against `max_output_bytes` before the output buffer is allocated.
///
/// # Errors
/// Structured [`EditError`] for invalid ops, a missing/corrupt tile, or an output that
/// exceeds `max_output_bytes`.
pub fn compose_from_tiles(
    tiles_dir: &Path,
    grid: TileGrid,
    ops: &[EditOp],
    max_output_bytes: u64,
) -> Result<EditedImage, EditError> {
    let prepared = prepare_ops(ops, grid.image_w, grid.image_h)?;
    let out = prepared.output;
    let bytes = u64::from(out.width)
        .checked_mul(u64::from(out.height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(EditError::OutputTooLarge {
            width: out.width,
            height: out.height,
            bytes: u64::MAX,
            max_bytes: max_output_bytes,
        })?;
    if bytes > max_output_bytes {
        return Err(EditError::OutputTooLarge {
            width: out.width,
            height: out.height,
            bytes,
            max_bytes: max_output_bytes,
        });
    }
    let capacity = usize::try_from(bytes).map_err(|_| EditError::OutputTooLarge {
        width: out.width,
        height: out.height,
        bytes,
        max_bytes: max_output_bytes,
    })?;

    let luts = prepared
        .ops
        .iter()
        .map(|op| match op {
            PreparedOp::Adjust(adjust) => Some(adjust_lut(adjust)),
            _ => None,
        })
        .collect();
    let caches = prepared
        .ops
        .iter()
        .map(|op| match op {
            PreparedOp::Mosaic { .. } => Some(HashMap::new()),
            _ => None,
        })
        .collect();
    let mut composer = Composer {
        grid,
        decoder: RawTileDecoder::new(tiles_dir),
        row: TileRow::new(),
        ops: &prepared.ops,
        luts,
        caches,
    };

    let mut rgba = Vec::with_capacity(capacity);
    let x_end = out.x.saturating_add(out.width);
    let y_end = out.y.saturating_add(out.height);
    for y in out.y..y_end {
        for x in out.x..x_end {
            let pixel = composer.sample(prepared.ops.len(), x, y)?;
            rgba.extend_from_slice(&pixel);
        }
    }
    Ok(EditedImage {
        width: out.width,
        height: out.height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-edit-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn crop(x: u32, y: u32, width: u32, height: u32) -> EditOp {
        EditOp::Crop {
            x,
            y,
            width,
            height,
        }
    }

    fn adjust(brightness: i16, contrast: i16, grayscale: bool) -> EditOp {
        EditOp::Adjust {
            brightness,
            contrast,
            grayscale,
        }
    }

    fn mosaic(x: u32, y: u32, width: u32, height: u32, block: u32) -> EditOp {
        EditOp::Mosaic {
            x,
            y,
            width,
            height,
            block,
        }
    }

    #[test]
    fn edit_op_json_round_trips_every_variant() {
        let mut ops = vec![
            (crop(10, 20, 100, 80), "crop"),
            (adjust(-15, 25, true), "adjust"),
            (mosaic(1, 2, 30, 40, 8), "mosaic"),
            (
                EditOp::Redact {
                    x: 4,
                    y: 6,
                    width: 20,
                    height: 10,
                    color: RedactColor::Black,
                },
                "redact",
            ),
        ];
        ops.extend([
            (EditOp::Rotate { degrees: 90 }, "rotate"),
            (
                EditOp::Flip {
                    axis: FlipAxis::Horizontal,
                },
                "flip",
            ),
        ]);
        for (op, tag) in ops {
            let json = serde_json::to_string(&op).unwrap();
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value["op"], tag);
            let back: EditOp = serde_json::from_str(&json).unwrap();
            assert_eq!(op, back);
        }
        assert_eq!(
            serde_json::to_value(EditOp::Flip {
                axis: FlipAxis::Vertical
            })
            .unwrap(),
            serde_json::json!({"op": "flip", "axis": "vertical"})
        );
        // Exact wire shape of one variant.
        let value = serde_json::to_value(adjust(5, -5, true)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "op": "adjust",
                "brightness": 5,
                "contrast": -5,
                "grayscale": true
            })
        );
    }

    #[test]
    fn redact_leaves_no_underlying_signal_and_matches_composer() {
        let (dir, grid, full) = prepared_fixture("redact");
        // Brightness applied first in all_edit_ops order must NOT lighten the black bar.
        let ops = vec![
            adjust(80, 30, false),
            EditOp::Redact {
                x: 495,
                y: 100,
                width: 40,
                height: 30,
                color: RedactColor::Black,
            },
            EditOp::Redact {
                x: 10,
                y: 20,
                width: 25,
                height: 15,
                color: RedactColor::White,
            },
            crop(0, 0, 600, 200),
        ];
        let composed = compose_from_tiles(&dir, grid, &ops, 64 * 1024 * 1024).unwrap();
        let expected = reference(&full, grid, &ops);
        assert_eq!(composed, expected);
        // Covered pixels are exact opaque black/white, including across the x=512 tile seam.
        let px = |x: u32, y: u32| {
            let i = ((y * composed.width + x) * 4) as usize;
            &composed.rgba[i..i + 4]
        };
        for (x, y) in [(495, 100), (512, 115), (534, 129)] {
            assert_eq!(px(x, y), &[0, 0, 0, 255], "black bar pixel ({x},{y})");
        }
        for (x, y) in [(10, 20), (34, 34)] {
            assert_eq!(px(x, y), &[255, 255, 255, 255], "white bar pixel ({x},{y})");
        }
        // Outside the boxes the source shows through (brightened, non-black).
        assert_ne!(px(535, 115), &[0, 0, 0, 255]);

        // Degenerate and out-of-bounds redaction rects are rejected.
        let bad = [EditOp::Redact {
            x: 2000,
            y: 0,
            width: 10,
            height: 10,
            color: RedactColor::Black,
        }];
        assert!(compose_from_tiles(&dir, grid, &bad, 64 * 1024 * 1024).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edit_stack_supports_undo_redo_push_and_clear() {
        let mut stack = EditStack::new();
        assert!(stack.is_empty());
        assert_eq!(stack.ops(), &[]);
        assert!(!stack.undo());
        assert!(!stack.redo());

        let first = crop(0, 0, 10, 10);
        let second = crop(0, 0, 20, 20);
        let third = adjust(10, 0, false);
        stack.push(first);
        stack.push(second);
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.ops(), &[first, second]);
        assert!(stack.can_undo());
        assert!(!stack.can_redo());

        assert!(stack.undo());
        assert_eq!(stack.ops(), &[first]);
        assert!(stack.can_redo());
        assert_eq!(stack.output_dimensions(100, 100).unwrap(), (10, 10));
        assert!(stack.redo());
        assert_eq!(stack.ops(), &[first, second]);
        assert_eq!(stack.output_dimensions(100, 100).unwrap(), (20, 20));

        // Undo twice, then push: the redo tail is discarded.
        assert!(stack.undo());
        assert!(stack.undo());
        assert!(stack.is_empty());
        assert!(!stack.undo());
        stack.push(third);
        assert_eq!(stack.ops(), &[third]);
        assert!(!stack.can_redo());
        assert!(!stack.redo());

        stack.clear();
        assert!(stack.is_empty());
        assert_eq!(stack.ops(), &[]);
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());
    }

    #[test]
    fn output_dimensions_clamps_rects_and_last_crop_wins() {
        assert_eq!(
            EditStack::new().output_dimensions(1300, 900).unwrap(),
            (1300, 900)
        );

        // Crop extending past the right/bottom edges clamps to the image bounds.
        let mut stack = EditStack::new();
        stack.push(crop(1200, 850, 500, 500));
        assert_eq!(stack.output_dimensions(1300, 900).unwrap(), (100, 50));

        // Last crop wins, and its coordinates are in source pixels, not crop-relative.
        stack.push(crop(10, 20, 50, 40));
        assert_eq!(stack.output_dimensions(1300, 900).unwrap(), (50, 40));

        // Undo restores the previous crop geometry.
        assert!(stack.undo());
        assert_eq!(stack.output_dimensions(1300, 900).unwrap(), (100, 50));

        // A mosaic that extends past the image bounds is clamped, not rejected.
        let mut stack = EditStack::new();
        stack.push(mosaic(1250, 880, 500, 500, 4));
        assert!(stack.validate(1300, 900).is_ok());
    }

    #[test]
    fn invalid_ops_return_structured_errors() {
        let mut stack = EditStack::new();
        stack.push(crop(0, 0, 0, 10));
        assert_eq!(
            stack.validate(100, 100),
            Err(EditError::DegenerateRect {
                x: 0,
                y: 0,
                width: 0,
                height: 10
            })
        );

        let mut stack = EditStack::new();
        stack.push(crop(100, 0, 10, 10));
        assert_eq!(
            stack.validate(100, 100),
            Err(EditError::RectOutOfBounds {
                x: 100,
                y: 0,
                width: 10,
                height: 10,
                image_w: 100,
                image_h: 100
            })
        );

        let mut stack = EditStack::new();
        stack.push(mosaic(0, 0, 10, 10, 1));
        assert_eq!(
            stack.validate(100, 100),
            Err(EditError::InvalidBlock { block: 1 })
        );

        let mut stack = EditStack::new();
        stack.push(adjust(101, 0, false));
        assert_eq!(
            stack.validate(100, 100),
            Err(EditError::AdjustOutOfRange {
                brightness: 101,
                contrast: 0
            })
        );

        let mut stack = EditStack::new();
        stack.push(adjust(0, -101, true));
        assert_eq!(
            stack.validate(100, 100),
            Err(EditError::AdjustOutOfRange {
                brightness: 0,
                contrast: -101
            })
        );

        assert_eq!(
            EditStack::new().validate(0, 100),
            Err(EditError::ZeroDimensions)
        );
        // Errors implement std::error::Error and display a readable message.
        let err: Box<dyn Error> = Box::new(EditError::InvalidBlock { block: 1 });
        assert!(err.to_string().contains("at least 2"));
    }

    #[test]
    fn adjust_lut_matches_reference_values() {
        // Identity.
        let identity = AdjustLut::new(0, 0, false);
        for v in 0..=255_u8 {
            assert_eq!(identity.map_rgb(v, v, v), [v, v, v]);
        }

        // Brightness: +20 adds 20*255/100 = 51, -20 subtracts 51, extremes clamp.
        let brighter = AdjustLut::new(20, 0, false);
        assert_eq!(brighter.map_rgb(100, 100, 100), [151, 151, 151]);
        let darker = AdjustLut::new(-20, 0, false);
        assert_eq!(darker.map_rgb(100, 100, 100), [49, 49, 49]);
        let white = AdjustLut::new(100, 0, false);
        assert_eq!(white.map_rgb(10, 10, 10), [255, 255, 255]);
        let black = AdjustLut::new(-100, 0, false);
        assert_eq!(black.map_rgb(200, 200, 200), [0, 0, 0]);

        // Contrast around mid-grey 128: scale = (100 + contrast) / 100.
        let contrast_up = AdjustLut::new(0, 50, false);
        assert_eq!(contrast_up.map_rgb(128, 200, 64), [128, 236, 32]);
        let contrast_max = AdjustLut::new(0, 100, false);
        assert_eq!(contrast_max.map_rgb(100, 200, 64), [72, 255, 0]);
        let contrast_flat = AdjustLut::new(0, -100, false);
        assert_eq!(contrast_flat.map_rgb(0, 100, 255), [128, 128, 128]);

        // Grayscale uses Rec. 601 luma with round-half-up.
        let gray = AdjustLut::new(0, 0, true);
        assert_eq!(gray.map_rgb(255, 0, 0), [76, 76, 76]);
        assert_eq!(gray.map_rgb(0, 255, 0), [150, 150, 150]);
        assert_eq!(gray.map_rgb(0, 0, 255), [29, 29, 29]);
        assert_eq!(gray.map_rgb(100, 100, 100), [100, 100, 100]);

        // apply_adjust_rgba applies adjusts in order and preserves alpha.
        let mut rgba = vec![100, 100, 100, 77, 200, 0, 0, 42];
        apply_adjust_rgba(
            &mut rgba,
            &[Adjust {
                brightness: 20,
                contrast: 0,
                grayscale: false,
            }],
        );
        assert_eq!(rgba, vec![151, 151, 151, 77, 251, 51, 51, 42]);
        let mut gray_rgba = vec![255, 0, 0, 99];
        apply_adjust_rgba(
            &mut gray_rgba,
            &[Adjust {
                brightness: 0,
                contrast: 0,
                grayscale: true,
            }],
        );
        assert_eq!(gray_rgba, vec![76, 76, 76, 99]);
    }

    #[test]
    fn mosaic_averages_blocks_aligned_to_rect_origin() {
        let (width, height) = (4_u32, 4_u32);
        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..height {
            for x in 0..width {
                rgba.extend_from_slice(&[(4 * x + y) as u8, 100, 200, 255]);
            }
        }
        let original = rgba.clone();
        apply_mosaic_rgba(
            &mut rgba,
            width,
            height,
            EditRect {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            },
            2,
        )
        .unwrap();
        // 2x2 block averages of r = 4*x + y: 3, 11, 5, 13 (round half up).
        for y in 0..4_usize {
            for x in 0..4_usize {
                let expected_r = match (x / 2, y / 2) {
                    (0, 0) => 3,
                    (1, 0) => 11,
                    (0, 1) => 5,
                    _ => 13,
                };
                let i = (y * 4 + x) * 4;
                assert_eq!(&rgba[i..i + 4], &[expected_r, 100, 200, 255]);
            }
        }

        // Blocks are anchored at the rect origin (1, 1) and clipped at the rect edges.
        let mut offset = original.clone();
        apply_mosaic_rgba(
            &mut offset,
            width,
            height,
            EditRect {
                x: 1,
                y: 1,
                width: 3,
                height: 3,
            },
            2,
        )
        .unwrap();
        for y in 0..4_usize {
            for x in 0..4_usize {
                if x == 0 || y == 0 {
                    assert_eq!(
                        &offset[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4],
                        &original[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4]
                    );
                    continue;
                }
                let expected_r = match ((x - 1) / 2, (y - 1) / 2) {
                    (0, 0) => 8,
                    (1, 0) => 14,
                    (0, 1) => 9,
                    _ => 15,
                };
                let i = (y * 4 + x) * 4;
                assert_eq!(&offset[i..i + 4], &[expected_r, 100, 200, 255]);
            }
        }

        // Invalid block and degenerate rects are rejected.
        let mut tiny = vec![0_u8; 4 * 4 * 4];
        assert_eq!(
            apply_mosaic_rgba(
                &mut tiny,
                4,
                4,
                EditRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4
                },
                1
            ),
            Err(EditError::InvalidBlock { block: 1 })
        );
        assert_eq!(
            apply_mosaic_rgba(
                &mut tiny,
                4,
                4,
                EditRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 4
                },
                2
            ),
            Err(EditError::DegenerateRect {
                x: 0,
                y: 0,
                width: 0,
                height: 4
            })
        );
    }

    fn source_pixel(x: u32, y: u32) -> [u8; 4] {
        let r = ((x * 7 + y * 3) % 256) as u8;
        let g = ((x * 5 + y * 11 + 17) % 256) as u8;
        let b = ((x / 3 + y * 2) % 256) as u8;
        let a = 200 + ((x + y) % 56) as u8;
        [r, g, b, a]
    }

    /// Writes a 1300x900 image as a 3x2 grid of 512 px tiles (edge tiles clipped).
    fn prepared_fixture(tag: &str) -> (PathBuf, TileGrid, Vec<u8>) {
        let dir = temp_dir(tag);
        let (image_w, image_h) = (1300_u32, 900_u32);
        let grid = TileGrid::new(image_w, image_h, 512);
        let mut full = Vec::with_capacity((image_w * image_h * 4) as usize);
        for y in 0..image_h {
            for x in 0..image_w {
                full.extend_from_slice(&source_pixel(x, y));
            }
        }
        let manifest = serde_json::json!({
            "image_w": image_w,
            "image_h": image_h,
            "tile_size": 512,
            "overview_w": 0,
            "overview_h": 0,
            "overview_file": "",
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        for ty in 0..grid.tile_count_y() {
            for tx in 0..grid.tile_count_x() {
                let (tw, th) = grid.tile_dims(tx, ty);
                let (ox, oy) = grid.tile_origin(tx, ty);
                let mut tile = Vec::with_capacity((tw * th * 4) as usize);
                for row in 0..th {
                    for col in 0..tw {
                        let x = ox + col;
                        let y = oy + row;
                        let i = ((y * image_w + x) * 4) as usize;
                        tile.extend_from_slice(&full[i..i + 4]);
                    }
                }
                std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), tile).unwrap();
            }
        }
        (dir, grid, full)
    }

    fn reference(full: &[u8], grid: TileGrid, ops: &[EditOp]) -> EditedImage {
        let mut buffer = full.to_vec();
        let (width, height) =
            apply_ops_to_rgba(&mut buffer, grid.image_w, grid.image_h, ops).unwrap();
        buffer.truncate(width as usize * height as usize * 4);
        EditedImage {
            width,
            height,
            rgba: buffer,
        }
    }

    #[test]
    fn compose_from_tiles_matches_in_memory_reference() {
        let (dir, grid, full) = prepared_fixture("compose");
        let cases: Vec<Vec<EditOp>> = vec![
            vec![],
            vec![crop(480, 470, 100, 90), adjust(15, -20, false)],
            vec![
                adjust(10, 20, false),
                // Block 13 straddles the 512 px tile boundary in both axes.
                mosaic(500, 490, 40, 40, 13),
                crop(490, 480, 80, 70),
            ],
            vec![
                // Crop in the middle must not shift source coordinates.
                crop(0, 0, 600, 600),
                mosaic(505, 495, 30, 30, 7),
                adjust(0, 0, true),
                mosaic(520, 500, 25, 25, 6),
            ],
            vec![
                // Clamped crop at the bottom-right edge tiles.
                crop(1200, 850, 500, 500),
                adjust(-5, 10, true),
            ],
            vec![
                // Clamped mosaic crossing the image edge plus a later adjust.
                mosaic(1250, 880, 500, 500, 9),
                adjust(8, 0, false),
                crop(1230, 860, 100, 100),
            ],
        ];
        for (case_index, ops) in cases.iter().enumerate() {
            let composed = compose_from_tiles(&dir, grid, ops, 64 * 1024 * 1024).unwrap();
            let expected = reference(&full, grid, ops);
            assert_eq!(
                composed, expected,
                "tile composition differs from reference for case {case_index}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compose_rejects_output_over_cap_before_allocating() {
        let (dir, grid, _) = prepared_fixture("cap");
        let ops = [crop(10, 10, 100, 50)];
        // Exact size succeeds.
        let exact = compose_from_tiles(&dir, grid, &ops, 100 * 50 * 4).unwrap();
        assert_eq!((exact.width, exact.height), (100, 50));
        assert_eq!(exact.rgba.len(), 100 * 50 * 4);

        // One byte short is refused with a structured error.
        let err = compose_from_tiles(&dir, grid, &ops, 100 * 50 * 4 - 1).unwrap_err();
        assert_eq!(
            err,
            EditError::OutputTooLarge {
                width: 100,
                height: 50,
                bytes: 100 * 50 * 4,
                max_bytes: 100 * 50 * 4 - 1,
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compose_reads_only_tiles_needed_by_the_crop() {
        let (dir, grid, full) = prepared_fixture("lazy");
        // Remove every tile except tile_0_0; a crop inside the top-left tile still works.
        for ty in 0..grid.tile_count_y() {
            for tx in 0..grid.tile_count_x() {
                if (tx, ty) != (0, 0) {
                    std::fs::remove_file(dir.join(format!("tile_{tx}_{ty}.rgba"))).unwrap();
                }
            }
        }
        let ops = [crop(0, 0, 100, 100), adjust(5, 0, false)];
        let composed = compose_from_tiles(&dir, grid, &ops, 1024 * 1024).unwrap();
        let expected = reference(&full, grid, &ops);
        assert_eq!(composed, expected);

        // A crop that needs a removed tile fails with a structured tile error.
        let err = compose_from_tiles(&dir, grid, &[crop(600, 0, 10, 10)], 1024 * 1024).unwrap_err();
        match err {
            EditError::Tile { tx, ty, .. } => assert_eq!((tx, ty), (1, 0)),
            other => panic!("expected tile error, got {other:?}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compose_leaves_source_files_byte_identical() {
        let (dir, grid, _) = prepared_fixture("immutable");
        let names = [
            "manifest.json",
            "tile_0_0.rgba",
            "tile_1_0.rgba",
            "tile_2_0.rgba",
            "tile_0_1.rgba",
            "tile_1_1.rgba",
            "tile_2_1.rgba",
        ];
        let before: Vec<Vec<u8>> = names
            .iter()
            .map(|name| std::fs::read(dir.join(name)).unwrap())
            .collect();

        let ops = [
            adjust(20, 30, true),
            mosaic(500, 480, 80, 80, 11),
            crop(450, 440, 200, 180),
        ];
        let _ = compose_from_tiles(&dir, grid, &ops, 1024 * 1024).unwrap();

        for (name, expected) in names.iter().zip(before) {
            let after = std::fs::read(dir.join(name)).unwrap();
            assert_eq!(after, expected, "{name} changed after composing edits");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rotate_and_flip_output_dimensions_and_validation() {
        let mut stack = EditStack::new();
        stack.push(EditOp::Rotate { degrees: 90 });
        assert_eq!(stack.output_dimensions(1300, 900).unwrap(), (900, 1300));
        stack.push(EditOp::Flip {
            axis: FlipAxis::Horizontal,
        });
        assert_eq!(stack.output_dimensions(1300, 900).unwrap(), (900, 1300));
        stack.push(EditOp::Rotate { degrees: 270 });
        assert_eq!(stack.output_dimensions(1300, 900).unwrap(), (1300, 900));

        let mut bad = EditStack::new();
        bad.push(EditOp::Rotate { degrees: 45 });
        assert_eq!(
            bad.validate(100, 100),
            Err(EditError::InvalidRotation { degrees: 45 })
        );
        assert!(
            bad.validate(100, 100)
                .unwrap_err()
                .to_string()
                .contains("90, 180 or 270")
        );
    }

    #[test]
    fn edit_frame_decomposes_all_eight_orientations() {
        let ops = [
            vec![],
            vec![EditOp::Rotate { degrees: 90 }],
            vec![EditOp::Rotate { degrees: 180 }],
            vec![EditOp::Rotate { degrees: 270 }],
            vec![EditOp::Flip {
                axis: FlipAxis::Horizontal,
            }],
            vec![EditOp::Flip {
                axis: FlipAxis::Vertical,
            }],
            vec![
                EditOp::Rotate { degrees: 90 },
                EditOp::Flip {
                    axis: FlipAxis::Horizontal,
                },
            ],
            vec![
                EditOp::Rotate { degrees: 270 },
                EditOp::Flip {
                    axis: FlipAxis::Horizontal,
                },
            ],
        ];
        let mut signatures = std::collections::HashSet::new();
        for ops in ops {
            let mut frame = EditFrame::new(13, 7);
            for op in &ops {
                assert!(frame.push(*op));
            }
            let (w, h) = frame.dims();
            assert_eq!(
                (w, h),
                if frame.turns_cw() % 2 == 1 {
                    (7, 13)
                } else {
                    (13, 7)
                }
            );
            assert!(signatures.insert((frame.turns_cw(), frame.mirror_in_rotation_frame())));
            let rect = EditRect {
                x: 2,
                y: 1,
                width: 4,
                height: 5,
            };
            let mapped = frame.map_rect(rect);
            assert!(mapped.x < w && mapped.y < h);
            assert!(mapped.x + mapped.width <= w && mapped.y + mapped.height <= h);
            assert_eq!(mapped.width * mapped.height, rect.width * rect.height);
        }
        assert_eq!(signatures.len(), 8);
    }

    #[test]
    fn geometric_ops_match_imageops_and_compose_from_tiles() {
        use image::imageops::{flip_horizontal, flip_vertical, rotate90, rotate180, rotate270};

        let (dir, grid, full) = prepared_fixture("geom");
        let (w, h) = (grid.image_w, grid.image_h);
        let source = image::RgbaImage::from_raw(w, h, full.clone()).unwrap();
        let cases: Vec<(EditOp, image::RgbaImage)> = vec![
            (EditOp::Rotate { degrees: 90 }, rotate90(&source)),
            (EditOp::Rotate { degrees: 180 }, rotate180(&source)),
            (EditOp::Rotate { degrees: 270 }, rotate270(&source)),
            (
                EditOp::Flip {
                    axis: FlipAxis::Horizontal,
                },
                flip_horizontal(&source),
            ),
            (
                EditOp::Flip {
                    axis: FlipAxis::Vertical,
                },
                flip_vertical(&source),
            ),
        ];
        for (op, expected) in cases {
            let ops = [op];
            let composed = compose_from_tiles(&dir, grid, &ops, 64 * 1024 * 1024).unwrap();
            assert_eq!(
                (composed.width, composed.height),
                expected.dimensions(),
                "dimensions for {op:?}"
            );
            assert_eq!(composed.rgba, expected.into_raw(), "pixels for {op:?}");
            let reference = reference(&full, grid, &ops);
            assert_eq!(composed, reference, "reference for {op:?}");
        }

        // Mixed stacks: geometry interleaved with rect ops and crop (order matters).
        let mixed: Vec<Vec<EditOp>> = vec![
            vec![
                EditOp::Rotate { degrees: 90 },
                mosaic(100, 200, 60, 40, 7),
                adjust(12, -8, true),
                crop(50, 60, 300, 200),
                EditOp::Flip {
                    axis: FlipAxis::Vertical,
                },
            ],
            vec![
                EditOp::Redact {
                    x: 480,
                    y: 470,
                    width: 80,
                    height: 60,
                    color: RedactColor::Black,
                },
                EditOp::Rotate { degrees: 270 },
                EditOp::Flip {
                    axis: FlipAxis::Horizontal,
                },
                crop(10, 20, 400, 300),
                mosaic(200, 100, 40, 40, 9),
            ],
            vec![
                crop(100, 80, 600, 400),
                EditOp::Rotate { degrees: 180 },
                crop(50, 50, 200, 150),
            ],
        ];
        for (index, ops) in mixed.iter().enumerate() {
            let composed = compose_from_tiles(&dir, grid, ops, 64 * 1024 * 1024).unwrap();
            let expected = reference(&full, grid, ops);
            assert_eq!(composed, expected, "mixed stack case {index}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
