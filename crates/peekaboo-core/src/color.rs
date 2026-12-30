//! Header-only ICC colour metadata and sRGB normalisation (M3-04).
//!
//! No external ICC library and no pixel decode: PNG `iCCP` / JPEG `APP2` ICC_PROFILE
//! segments are extracted from the bounded header buffer, and the ICC v2/v4 tag table
//! is parsed with explicit bounds checks and capped allocations. Matrix + TRC profiles
//! (sRGB, Display P3, Adobe RGB and generic ICC RGB profiles) can be normalised to sRGB;
//! unsupported profiles report `color_unmanaged: true` instead of wrong numbers.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};

use crate::display_color::{RenderingIntent, perceptual_gamut_map};
use crate::info_schema::ColorInfoV1;
use crate::scan::L1_HEADER_BYTES;

/// Colour space of values returned by `pick-color` and `histogram`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpace {
    /// File's decoded values unchanged (default; preserves existing JSON numbers).
    #[default]
    Raw,
    /// Normalise matrix + TRC ICC profiles to sRGB; unsupported profiles stay raw and
    /// set `color_unmanaged: true`.
    Srgb,
}

impl ColorSpace {
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "raw" => Some(Self::Raw),
            "srgb" => Some(Self::Srgb),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Srgb => "srgb",
        }
    }
}

/// Reads at most [`L1_HEADER_BYTES`] from the start of `path` for header-only colour parsing.
pub(crate) fn read_header(path: &Path) -> Option<Vec<u8>> {
    let mut header = Vec::with_capacity(L1_HEADER_BYTES);
    File::open(path)
        .ok()?
        .take(L1_HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .ok()?;
    (!header.is_empty()).then_some(header)
}

/// Hard cap on extracted ICC profile bytes (1 MiB).
pub const MAX_ICC_BYTES: usize = 1024 * 1024;
/// Hard cap on any single ICC tag payload (256 KiB).
pub const MAX_ICC_TAG_BYTES: usize = 256 * 1024;
/// Hard cap on sampled TRC entries.
pub const MAX_TRC_POINTS: usize = 4096;

/// Tone response curve parsed from an ICC `rTRC` / `gTRC` / `bTRC` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToneCurve {
    /// s15Fixed16 parametric gamma (`curv` with count 1).
    Gamma(f32),
    /// Sampled `u16` curve in 0..=65535 (`curv` with count >= 2).
    Sampled(Vec<u16>),
}

/// Parsed ICC profile facts relevant to colour reporting and sRGB normalisation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IccProfileInfo {
    pub name: Option<String>,
    pub space: Option<String>,
    pub wide_gamut: Option<bool>,
    pub hdr: Option<bool>,
    pub transfer: Option<String>,
    /// Profile RGB -> linear sRGB matrix (D65, row-major), when derivable from the profile.
    pub matrix: Option<[[f32; 3]; 3]>,
    /// Tone curve shared by all three channels, when derivable from the profile.
    pub trc: Option<ToneCurve>,
}

/// Result of building an sRGB normalisation transform for a file's header.
#[derive(Debug, Clone, PartialEq)]
pub struct SrgbTransform {
    /// Colour space of the returned values (e.g. `srgb`, `display-p3`, `unmanaged`).
    pub color_space: String,
    /// True when normalisation is unsupported and the raw values must not be converted.
    pub color_unmanaged: bool,
    pub(crate) matrix: Option<[[f32; 3]; 3]>,
    pub(crate) trc: Option<ToneCurve>,
}

impl SrgbTransform {
    /// Builds the transform from the bounded header bytes (no pixel decode).
    pub fn from_header(header: &[u8]) -> Self {
        let profile = extract_icc_from_header(header).and_then(|icc| parse_icc(&icc));
        match profile {
            None => Self {
                color_space: "srgb".to_string(),
                color_unmanaged: false,
                matrix: Some(IDENTITY),
                trc: Some(ToneCurve::Gamma(1.0)),
            },
            Some(info) => {
                if let Some((space, matrix, trc)) = info.name.as_deref().and_then(known_profile) {
                    return Self {
                        color_space: space.to_string(),
                        color_unmanaged: false,
                        matrix: Some(matrix),
                        trc: Some(trc),
                    };
                }
                if info.matrix.is_some() && info.trc.is_some() && info.hdr != Some(true) {
                    Self {
                        color_space: info.space.unwrap_or_else(|| "rgb-icc".to_string()),
                        color_unmanaged: false,
                        matrix: info.matrix,
                        trc: info.trc,
                    }
                } else {
                    Self {
                        color_space: "unmanaged".to_string(),
                        color_unmanaged: true,
                        matrix: None,
                        trc: None,
                    }
                }
            }
        }
    }

    /// Normalises one RGBA8 pixel triple in place, leaving alpha untouched, using the
    /// default relative-colorimetric rendering intent.
    pub fn convert_rgba8(&self, r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        self.convert_rgba8_with_intent(r, g, b, RenderingIntent::RelativeColorimetric)
    }

    /// Normalises one RGBA8 pixel triple with an explicit ICC rendering intent (M3-11).
    /// Relative colorimetric preserves the pre-M3-11 output byte for byte; perceptual
    /// applies the shared saturation-weighted soft gamut shoulder before sRGB encoding.
    pub fn convert_rgba8_with_intent(
        &self,
        r: u8,
        g: u8,
        b: u8,
        intent: RenderingIntent,
    ) -> (u8, u8, u8) {
        if self.color_unmanaged {
            return (r, g, b);
        }
        let (Some(matrix), Some(trc)) = (self.matrix, &self.trc) else {
            return (r, g, b);
        };
        let lin = [linearize(r, trc), linearize(g, trc), linearize(b, trc)];
        let out = [
            matrix[0][0] * lin[0] + matrix[0][1] * lin[1] + matrix[0][2] * lin[2],
            matrix[1][0] * lin[0] + matrix[1][1] * lin[1] + matrix[1][2] * lin[2],
            matrix[2][0] * lin[0] + matrix[2][1] * lin[1] + matrix[2][2] * lin[2],
        ];
        let out = match intent {
            RenderingIntent::RelativeColorimetric => out,
            RenderingIntent::Perceptual => perceptual_gamut_map(out),
        };
        (
            encode_srgb(out[0]),
            encode_srgb(out[1]),
            encode_srgb(out[2]),
        )
    }
}

/// Builds the sRGB-normalisation transform for a known profile name, when recognised.
pub(crate) fn known_profile_transform(name: &str) -> Option<SrgbTransform> {
    known_profile(name).map(|(space, matrix, trc)| SrgbTransform {
        color_space: space.to_string(),
        color_unmanaged: false,
        matrix: Some(matrix),
        trc: Some(trc),
    })
}

const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// sRGB / Display P3 / Adobe RGB reference transforms (8-bit and 16-bit sources share the
/// same normalised 8-bit RGBA output contract).
// Published ICC/sRGB matrices are kept at their full standard precision and cast to f32.
#[allow(clippy::excessive_precision)]
fn known_profile(name: &str) -> Option<(&'static str, [[f32; 3]; 3], ToneCurve)> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("display p3") || lower.contains("p3-d65") || lower.contains("p3 d65") {
        Some((
            "display-p3",
            [
                [1.2249401, -0.2249404, 0.0],
                [-0.0420569, 1.0420571, 0.0],
                [-0.0196376, -0.0786361, 1.0982735],
            ],
            ToneCurve::Gamma(1.0), // sRGB piecewise TRC, handled specially below
        ))
    } else if lower.contains("adobe rgb") || lower.contains("adobergb") {
        Some((
            "adobe-rgb",
            [
                [0.57666904, -0.18555824, -0.03822823],
                [-0.29734498, 1.27536342, 0.02799109],
                [-0.02703158, -0.07068885, 1.10647057],
            ],
            ToneCurve::Gamma(2.19921875),
        ))
    } else if lower.contains("srgb") {
        Some(("srgb", IDENTITY, ToneCurve::Gamma(1.0)))
    } else {
        None
    }
}

fn srgb_eotf(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_oetf(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

pub(crate) fn linearize(value: u8, trc: &ToneCurve) -> f32 {
    let v = f32::from(value) / 255.0;
    match trc {
        ToneCurve::Gamma(1.0) => srgb_eotf(v), // sRGB / Display P3 piecewise TRC
        ToneCurve::Gamma(gamma) => v.powf(*gamma),
        ToneCurve::Sampled(points) => sample_inverse(v, points),
    }
}

fn sample_inverse(v: f32, points: &[u16]) -> f32 {
    if points.len() < 2 {
        return v;
    }
    let max = f32::from(points[points.len() - 1]);
    if max <= 0.0 {
        return v;
    }
    let target = v * max;
    for (i, pair) in points.windows(2).enumerate() {
        let a = f32::from(pair[0]);
        let b = f32::from(pair[1]);
        if target <= b {
            let frac = (target - a) / (b - a).max(f32::EPSILON);
            return (i as f32 + frac.clamp(0.0, 1.0)) / (points.len() - 1) as f32;
        }
    }
    v
}

pub(crate) fn encode_srgb(linear: f32) -> u8 {
    (srgb_oetf(linear) * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Inverse of [`linearize`]: encodes a linear light value with the target tone curve.
pub(crate) fn encode_with_trc(linear: f32, trc: &ToneCurve) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    match trc {
        ToneCurve::Gamma(1.0) => encode_srgb(linear),
        ToneCurve::Gamma(gamma) if *gamma > 0.0 => {
            (linear.powf(1.0 / gamma) * 255.0 + 0.5).clamp(0.0, 255.0) as u8
        }
        ToneCurve::Gamma(_) => encode_srgb(linear),
        ToneCurve::Sampled(points) => {
            if points.len() < 2 {
                return encode_srgb(linear);
            }
            let max = f32::from(points[points.len() - 1]);
            if max <= 0.0 {
                return encode_srgb(linear);
            }
            let target = linear * max;
            for (i, pair) in points.windows(2).enumerate() {
                let a = f32::from(pair[0]);
                let b = f32::from(pair[1]);
                if target <= b {
                    let frac = (target - a) / (b - a).max(f32::EPSILON);
                    let encoded = (i as f32 + frac.clamp(0.0, 1.0)) / (points.len() - 1) as f32;
                    return (encoded * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
            255
        }
    }
}

/// Extracts an embedded ICC profile from the PNG `iCCP` or JPEG `APP2` ICC_PROFILE
/// segments present in `header`. Bounded by [`MAX_ICC_BYTES`]; returns `None` when absent
/// or malformed.
pub fn extract_icc_from_header(header: &[u8]) -> Option<Vec<u8>> {
    if header.starts_with(b"\x89PNG\r\n\x1a\n") {
        extract_png_icc(header)
    } else if header.starts_with(&[0xFF, 0xD8]) {
        extract_jpeg_icc(header)
    } else {
        None
    }
}

fn extract_png_icc(header: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 8usize;
    while pos + 8 <= header.len() {
        let len = u32::from_be_bytes(header[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &header[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end > header.len() {
            return None;
        }
        if kind == b"iCCP" {
            let data = &header[data_start..data_end];
            let nul = data.iter().position(|&b| b == 0)?;
            if data.get(nul + 1) != Some(&0) {
                return None; // only zlib compression method 0 is defined
            }
            let compressed = &data[nul + 2..];
            let mut decoder = ZlibDecoder::new(compressed);
            let mut profile = Vec::new();
            decoder
                .by_ref()
                .take(MAX_ICC_BYTES as u64 + 1)
                .read_to_end(&mut profile)
                .ok()?;
            if profile.is_empty() || profile.len() > MAX_ICC_BYTES {
                return None;
            }
            return Some(profile);
        }
        pos = data_end.checked_add(4)?; // skip CRC
    }
    None
}

fn extract_jpeg_icc(header: &[u8]) -> Option<Vec<u8>> {
    const MARKER: &[u8] = b"ICC_PROFILE\0";
    let mut pos = 2usize;
    let mut chunks: Vec<(u8, u8, Vec<u8>)> = Vec::new();
    let mut total: usize = 0;
    while pos + 4 <= header.len() {
        if header[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while header.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let marker = *header.get(pos)?;
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break; // EOI or start of scan; no more metadata markers
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        let len = u16::from_be_bytes(header.get(pos..pos + 2)?.try_into().ok()?) as usize;
        if len < 2 {
            return None;
        }
        let seg_end = pos.checked_add(len)?;
        if seg_end > header.len() {
            break; // header truncated before segment ends
        }
        let data = &header[pos + 2..seg_end];
        if marker == 0xE2 && data.starts_with(MARKER) && data.len() >= MARKER.len() + 2 {
            let seq = data[MARKER.len()];
            let count = data[MARKER.len() + 1];
            let payload = &data[MARKER.len() + 2..];
            total += payload.len();
            if total > MAX_ICC_BYTES || seq == 0 || count == 0 || seq > count {
                return None;
            }
            chunks.push((seq, count, payload.to_vec()));
        }
        pos = seg_end;
    }
    if chunks.is_empty() {
        return None;
    }
    let count = chunks[0].1;
    if chunks.len() != usize::from(count) {
        return None; // truncated header cannot contain every ICC segment
    }
    chunks.sort_by_key(|(seq, _, _)| *seq);
    let mut profile = Vec::with_capacity(total);
    for (i, (seq, n, chunk)) in chunks.iter().enumerate() {
        if *seq as usize != i + 1 || *n != count {
            return None;
        }
        profile.extend_from_slice(chunk);
    }
    (!profile.is_empty()).then_some(profile)
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn tag_entry<'a>(icc: &'a [u8], signature: &[u8; 4]) -> Option<&'a [u8]> {
    let size = read_be_u32(icc, 0)? as usize;
    if !(132..=MAX_ICC_BYTES).contains(&size) {
        return None;
    }
    let count = read_be_u32(icc, 128)? as usize;
    if count > 512 {
        return None;
    }
    for i in 0..count {
        let entry = 132 + i * 12;
        if icc.get(entry..entry + 4)? != signature {
            continue;
        }
        let offset = read_be_u32(icc, entry + 4)? as usize;
        let tag_size = read_be_u32(icc, entry + 8)? as usize;
        if tag_size > MAX_ICC_TAG_BYTES {
            return None;
        }
        let end = offset.checked_add(tag_size)?;
        if end > icc.len() || end > size {
            return None;
        }
        return Some(&icc[offset..end]);
    }
    None
}

fn parse_desc(tag: &[u8]) -> Option<String> {
    if tag.starts_with(b"desc") {
        let count = read_be_u32(tag, 8)? as usize;
        let end = 12usize.checked_add(count)?;
        if end > tag.len() {
            return None;
        }
        return Some(
            String::from_utf8_lossy(&tag[12..end])
                .trim_matches('\0')
                .trim()
                .to_string(),
        )
        .filter(|s| !s.is_empty());
    }
    if tag.starts_with(b"mluc") {
        let records = read_be_u32(tag, 8)? as usize;
        let record_size = read_be_u32(tag, 12)? as usize;
        if records == 0 || records > 64 || record_size < 12 {
            return None;
        }
        for i in 0..records {
            let entry = 16 + i * record_size;
            let len = read_be_u32(tag, entry + 4)? as usize;
            let offset = read_be_u32(tag, entry + 8)? as usize;
            let end = offset.checked_add(len)?;
            if len == 0 || !len.is_multiple_of(2) || end > tag.len() {
                continue;
            }
            let units: Vec<u16> = tag[offset..end]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            let text: String = String::from_utf16_lossy(&units);
            let text = text.trim_matches('\0').trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn s15_fixed16(bytes: &[u8]) -> Option<f32> {
    let raw = i32::from_be_bytes(bytes.try_into().ok()?);
    Some(raw as f32 / 65536.0)
}

fn parse_xyz(tag: &[u8]) -> Option<[f32; 3]> {
    if !tag.starts_with(b"XYZ ") || tag.len() < 20 {
        return None;
    }
    Some([
        s15_fixed16(&tag[8..12])?,
        s15_fixed16(&tag[12..16])?,
        s15_fixed16(&tag[16..20])?,
    ])
}

fn parse_trc(tag: &[u8]) -> Option<ToneCurve> {
    if !tag.starts_with(b"curv") || tag.len() < 12 {
        return None;
    }
    let count = read_be_u32(tag, 8)? as usize;
    if count == 1 {
        if tag.len() < 16 {
            return None;
        }
        return Some(ToneCurve::Gamma(s15_fixed16(&tag[12..16])?));
    }
    if count == 0 {
        return Some(ToneCurve::Gamma(1.0));
    }
    if count > MAX_TRC_POINTS || 12 + count * 2 > tag.len() {
        return None;
    }
    let points = tag[12..12 + count * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    Some(ToneCurve::Sampled(points))
}

/// Bradford D50 -> D65 chromatic adaptation matrix.
const BRADFORD_D50_TO_D65: [[f32; 3]; 3] = [
    [1.0479298, 0.0229463, -0.0501923],
    [0.0296278, 0.9904344, -0.0170738],
    [-0.0092430, 0.0150552, 0.7518743],
];

fn apply_matrix(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// XYZ (D65) -> linear sRGB (D65) matrix.
#[allow(clippy::excessive_precision)]
const XYZ_TO_LINEAR_SRGB: [[f32; 3]; 3] = [
    [3.2404542, -1.5371385, -0.4985314],
    [-0.9692660, 1.8760108, 0.0415560],
    [0.0556434, -0.2040259, 1.0572252],
];

fn icc_matrix_to_srgb(r: [f32; 3], g: [f32; 3], b: [f32; 3]) -> Option<[[f32; 3]; 3]> {
    let white = [r[0] + g[0] + b[0], r[1] + g[1] + b[1], r[2] + g[2] + b[2]];
    if white[1] <= 0.0 {
        return None;
    }
    let adapted_white = apply_matrix(BRADFORD_D50_TO_D65, white);
    let scale = 1.0 / adapted_white[1];
    let mut matrix = [[0.0; 3]; 3];
    for (i, primary) in [r, g, b].iter().enumerate() {
        let adapted = apply_matrix(BRADFORD_D50_TO_D65, *primary);
        let linear = apply_matrix(
            XYZ_TO_LINEAR_SRGB,
            [adapted[0] * scale, adapted[1] * scale, adapted[2] * scale],
        );
        for j in 0..3 {
            matrix[j][i] = linear[j];
        }
    }
    Some(matrix)
}

/// Parses ICC v2 `desc` / v4 `mluc` descriptions plus `rXYZ/gXYZ/bXYZ` and `rTRC/gTRC/bTRC`
/// from a bounded ICC profile. Pure-stdlib, bounds checked, no external profile library.
pub fn parse_icc(icc: &[u8]) -> Option<IccProfileInfo> {
    if icc.len() < 132 {
        return None;
    }
    let size = read_be_u32(icc, 0)? as usize;
    if size > MAX_ICC_BYTES || size > icc.len() {
        return None;
    }
    let name = tag_entry(icc, b"desc")
        .and_then(parse_desc)
        .or_else(|| tag_entry(icc, b"mluc").and_then(parse_desc));
    let device_class = &icc[12..16];
    if device_class != b"mntr" && device_class != b"prtr" && device_class != b"scnr" {
        return None;
    }
    let pcs = &icc[20..24];
    let hdr = name.as_deref().is_some_and(|n| {
        let l = n.to_ascii_lowercase();
        l.contains("hdr") || l.contains("pq") || l.contains("hlg")
    });
    let (space, wide_gamut, transfer) = match name.as_deref().map(|n| n.to_ascii_lowercase()) {
        Some(n) if n.contains("display p3") || n.contains("p3-d65") || n.contains("p3 d65") => (
            Some("Display P3".to_string()),
            Some(true),
            Some("sRGB".to_string()),
        ),
        Some(n) if n.contains("adobe rgb") || n.contains("adobergb") => (
            Some("Adobe RGB".to_string()),
            Some(true),
            Some("gamma 2.2".to_string()),
        ),
        Some(n) if n.contains("rec.2020") || n.contains("rec 2020") || n.contains("bt.2020") => (
            Some("Rec.2020".to_string()),
            Some(true),
            Some("BT.1886".to_string()),
        ),
        Some(n) if n.contains("srgb") => (
            Some("sRGB".to_string()),
            Some(false),
            Some("sRGB".to_string()),
        ),
        Some(_) if hdr => (
            Some("RGB (ICC)".to_string()),
            Some(true),
            Some("HDR".to_string()),
        ),
        Some(_) => (
            Some(if pcs == b"XYZ " { "RGB (ICC)" } else { "RGB" }.to_string()),
            None,
            None,
        ),
        None => (None, None, None),
    };
    let r_xyz = tag_entry(icc, b"rXYZ").and_then(parse_xyz);
    let g_xyz = tag_entry(icc, b"gXYZ").and_then(parse_xyz);
    let b_xyz = tag_entry(icc, b"bXYZ").and_then(parse_xyz);
    let matrix = match (r_xyz, g_xyz, b_xyz) {
        (Some(r), Some(g), Some(b)) => icc_matrix_to_srgb(r, g, b),
        _ => None,
    };
    let trcs = [
        tag_entry(icc, b"rTRC").and_then(parse_trc),
        tag_entry(icc, b"gTRC").and_then(parse_trc),
        tag_entry(icc, b"bTRC").and_then(parse_trc),
    ];
    let trc = match trcs {
        [Some(t), Some(g), Some(b)] if t == g && g == b => Some(t),
        [Some(t), None, None] => Some(t),
        _ => None,
    };
    let transfer = transfer.or_else(|| match &trc {
        Some(ToneCurve::Gamma(g)) => Some(format!("gamma {g:.2}")),
        Some(ToneCurve::Sampled(_)) => Some("sampled TRC".to_string()),
        None => None,
    });
    Some(IccProfileInfo {
        name,
        space,
        wide_gamut,
        hdr: Some(hdr),
        transfer,
        matrix,
        trc,
    })
}

/// Fills the canonical [`ColorInfoV1`] block from header bytes alone (no pixel decode).
pub fn color_info_from_header(header: &[u8], bits_per_channel: Option<u32>) -> ColorInfoV1 {
    let profile = extract_icc_from_header(header).and_then(|icc| parse_icc(&icc));
    match profile {
        Some(info) => ColorInfoV1 {
            space: info.space,
            icc_present: Some(true),
            icc_name: info.name,
            wide_gamut: info.wide_gamut,
            hdr: info.hdr,
            transfer: info.transfer,
            bits_per_channel,
        },
        None => ColorInfoV1 {
            space: None,
            icc_present: Some(false),
            icc_name: None,
            wide_gamut: None,
            hdr: None,
            transfer: None,
            bits_per_channel,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn be32(v: u32) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    /// Builds a minimal ICC v2 or v4 profile with a `desc` / `mluc` tag and optional TRC.
    fn icc_profile(name: &str, v4: bool, gamma: Option<f32>) -> Vec<u8> {
        let mut desc = Vec::new();
        if v4 {
            let units: Vec<u16> = name.encode_utf16().collect();
            let text: Vec<u8> = units.iter().flat_map(|u| u.to_be_bytes()).collect();
            desc.extend_from_slice(b"mluc");
            desc.extend_from_slice(&[0; 4]);
            desc.extend_from_slice(&be32(1)); // record count
            desc.extend_from_slice(&be32(12)); // record size
            desc.extend_from_slice(&0x656E_u16.to_be_bytes()); // "en"
            desc.extend_from_slice(&0x5553_u16.to_be_bytes()); // "US"
            desc.extend_from_slice(&be32(text.len() as u32));
            desc.extend_from_slice(&be32(28));
            desc.extend_from_slice(&text);
        } else {
            desc.extend_from_slice(b"desc");
            desc.extend_from_slice(&[0; 4]);
            desc.extend_from_slice(&be32(name.len() as u32 + 1));
            desc.extend_from_slice(name.as_bytes());
            desc.push(0);
            desc.extend_from_slice(&be32(0)); // unicode count
            desc.extend_from_slice(&[0; 72]); // scriptCode + Pascal string
        }

        let mut tags: Vec<([u8; 4], Vec<u8>)> = vec![(*b"desc", desc)];
        if let Some(gamma) = gamma {
            let mut trc = Vec::from(&b"curv"[..]);
            trc.extend_from_slice(&[0; 4]);
            trc.extend_from_slice(&be32(1));
            let fixed = (gamma * 65536.0).round() as i32;
            trc.extend_from_slice(&fixed.to_be_bytes());
            tags.push((*b"rTRC", trc.clone()));
            tags.push((*b"gTRC", trc.clone()));
            tags.push((*b"bTRC", trc));
        }

        let mut icc = vec![0_u8; 132];
        icc[12..16].copy_from_slice(b"mntr");
        icc[16..20].copy_from_slice(b"RGB ");
        icc[20..24].copy_from_slice(b"XYZ ");
        icc[128..132].copy_from_slice(&be32(tags.len() as u32));
        let mut offset = 132 + tags.len() * 12;
        for (sig, payload) in &tags {
            icc.extend_from_slice(sig);
            icc.extend_from_slice(&be32(offset as u32));
            icc.extend_from_slice(&be32(payload.len() as u32));
            offset += payload.len();
        }
        for (_, payload) in tags {
            icc.extend_from_slice(&payload);
        }
        let size = icc.len() as u32;
        icc[0..4].copy_from_slice(&size.to_be_bytes());
        icc
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = be32(data.len() as u32);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0; 4]); // CRC placeholder (not validated by the parser)
        out
    }

    fn png_with_icc(icc: &[u8]) -> Vec<u8> {
        let mut header = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        let mut ihdr = be32(4);
        ihdr.extend_from_slice(&be32(3));
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        header.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        let mut iccp = b"ICC Profile\0\0".to_vec();
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(icc).unwrap();
        iccp.extend_from_slice(&encoder.finish().unwrap());
        header.extend_from_slice(&png_chunk(b"iCCP", &iccp));
        header
    }

    fn jpeg_with_icc(icc: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        let chunks = icc.chunks(60).collect::<Vec<_>>();
        let count = chunks.len() as u8;
        for (i, chunk) in chunks.iter().enumerate() {
            let mut data = b"ICC_PROFILE\0".to_vec();
            data.push(i as u8 + 1);
            data.push(count);
            data.extend_from_slice(chunk);
            let seg_len = (data.len() + 2) as u16;
            out.push(0xFF);
            out.push(0xE2);
            out.extend_from_slice(&seg_len.to_be_bytes());
            out.extend_from_slice(&data);
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn parses_icc_v2_desc_from_png_iccp() {
        let icc = icc_profile("sRGB IEC61966-2.1", false, Some(2.2));
        assert!(parse_icc(&icc).is_some(), "ICC profile failed to parse");
        let header = png_with_icc(&icc);
        assert!(
            extract_icc_from_header(&header).is_some(),
            "PNG iCCP failed to extract"
        );
        let info = color_info_from_header(&header, Some(8));
        assert_eq!(info.icc_present, Some(true));
        assert_eq!(info.icc_name.as_deref(), Some("sRGB IEC61966-2.1"));
        assert_eq!(info.space.as_deref(), Some("sRGB"));
        assert_eq!(info.wide_gamut, Some(false));
        assert_eq!(info.hdr, Some(false));
        assert_eq!(info.transfer.as_deref(), Some("sRGB"));
        assert_eq!(info.bits_per_channel, Some(8));
    }

    #[test]
    fn parses_icc_v4_mluc_from_jpeg_app2() {
        let icc = icc_profile("Display P3", true, None);
        let header = jpeg_with_icc(&icc);
        let info = color_info_from_header(&header, Some(8));
        assert_eq!(info.icc_present, Some(true));
        assert_eq!(info.icc_name.as_deref(), Some("Display P3"));
        assert_eq!(info.space.as_deref(), Some("Display P3"));
        assert_eq!(info.wide_gamut, Some(true));
        assert_eq!(info.hdr, Some(false));
        assert_eq!(info.transfer.as_deref(), Some("sRGB"));
    }

    #[test]
    fn hdr_profile_is_flagged_and_unmanaged_for_srgb() {
        let icc = icc_profile("HDR PQ Rec.2020", false, None);
        let header = png_with_icc(&icc);
        let info = color_info_from_header(&header, Some(16));
        assert_eq!(info.hdr, Some(true));
        assert_eq!(info.wide_gamut, Some(true));
        assert_eq!(info.bits_per_channel, Some(16));
        let transform = SrgbTransform::from_header(&header);
        assert!(transform.color_unmanaged);
        assert_eq!(transform.color_space, "unmanaged");
    }

    #[test]
    fn untagged_header_reports_no_icc_and_identity_srgb() {
        let header = png_with_icc(&[]);
        let info = color_info_from_header(&header, Some(8));
        assert_eq!(info.icc_present, Some(false));
        assert_eq!(info.space, None);
        let transform = SrgbTransform::from_header(&header);
        assert!(!transform.color_unmanaged);
        assert_eq!(transform.convert_rgba8(12, 34, 56), (12, 34, 56));
    }

    #[test]
    fn display_p3_and_adobe_rgb_normalise_to_srgb() {
        let p3 = SrgbTransform::from_header(&png_with_icc(&icc_profile("Display P3", false, None)));
        assert!(!p3.color_unmanaged);
        assert_eq!(p3.color_space, "display-p3");
        // P3 primaries are more saturated than sRGB; normalisation brings them into sRGB.
        let (r, g, b) = p3.convert_rgba8(255, 0, 0);
        assert!(r > 200 && g < 60 && b < 60, "got ({r},{g},{b})");

        let adobe = SrgbTransform::from_header(&png_with_icc(&icc_profile(
            "Adobe RGB (1998)",
            false,
            None,
        )));
        assert!(!adobe.color_unmanaged);
        assert_eq!(adobe.color_space, "adobe-rgb");
        let (r, g, b) = adobe.convert_rgba8(0, 255, 0);
        assert!(r < 80 && g > 200 && b < 80, "got ({r},{g},{b})");
    }
}
