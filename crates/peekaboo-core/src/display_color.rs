//! Display colour pass with a generation-tagged derived tile cache (M3-09).
//!
//! Raw tiles and the on-disk prepared tile cache stay colour-neutral: they are the exact
//! decoded pixels of the source file, so a display profile change never re-decodes or
//! rewrites them. A [`DisplayColorPass`] is a small value type describing the transform
//! from the source's embedded profile to the destination display profile; it is a no-op
//! when nothing applies, and a non-no-op pass transforms each tile once into a bounded
//! derived cache keyed by `(tile, pass_hash)` inside the existing tile-cache cap.
//!
//! No external ICC library, no pixel decode for metadata, no UI or windowing dependency.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::cache::{TileData, TilePixels};
use crate::color::{
    SrgbTransform, ToneCurve, color_info_from_header, encode_srgb, encode_with_trc,
    extract_icc_from_header, known_profile_transform, linearize, read_header,
};

/// FNV-1a 64-bit hash used for profile and pass identities.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// HDR transfer mode reported by a source profile (M3-04 metadata, M3-10 tone map).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum HdrMode {
    #[default]
    None,
    Pq,
    Hlg,
    /// HDR tagged with a transfer function that is neither PQ nor HLG.
    Unsupported,
}

impl HdrMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pq => "pq",
            Self::Hlg => "hlg",
            Self::Unsupported => "unsupported",
        }
    }
}

/// ICC rendering intent selected by the display colour pass (M3-11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RenderingIntent {
    /// Relative colorimetric (default): exact matrix + TRC conversion with hard
    /// clipping of out-of-gamut values. Preserves the pre-M3-11 output byte for byte.
    #[default]
    RelativeColorimetric,
    /// Perceptual: bounded, saturation-weighted soft gamut compression above a
    /// linear shoulder so chromatic out-of-gamut colours roll off smoothly instead
    /// of clipping, while neutral tones and the display white point stay unchanged.
    Perceptual,
}

impl RenderingIntent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RelativeColorimetric => "relative-colorimetric",
            Self::Perceptual => "perceptual",
        }
    }

    /// Parses a CLI / MCP / preference token into a rendering intent.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "relative-colorimetric" | "relative" => Some(Self::RelativeColorimetric),
            "perceptual" => Some(Self::Perceptual),
            _ => None,
        }
    }
}

/// Colour tag of one source image, derived from its bounded header without pixel decode.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ColorTag {
    /// FNV-1a hash of the embedded ICC profile bytes (`None` for untagged sources).
    pub icc_hash: Option<u64>,
    /// ICC profile description, when present.
    pub icc_name: Option<String>,
    /// Human-readable colour space from the ICC metadata, when present.
    pub color_space: Option<String>,
    /// HDR transfer mode, when the source is HDR tagged.
    pub hdr_mode: HdrMode,
    /// Header bit depth, when derivable (8 or 16).
    pub bits_per_channel: Option<u32>,
}

impl ColorTag {
    /// Extracts the colour tag from at most `L1_HEADER_BYTES` of `header`.
    pub fn from_header(header: &[u8]) -> Self {
        let bits = bits_per_channel(header);
        let icc = extract_icc_from_header(header);
        let icc_hash = icc.as_deref().map(fnv1a64);
        let info = color_info_from_header(header, bits);
        let hdr_mode = if info.hdr == Some(true) {
            let lower = info.icc_name.as_deref().unwrap_or("").to_ascii_lowercase();
            if lower.contains("hlg") {
                HdrMode::Hlg
            } else if lower.contains("pq") || lower.contains("2084") {
                HdrMode::Pq
            } else {
                HdrMode::Unsupported
            }
        } else {
            HdrMode::None
        };
        Self {
            icc_hash,
            icc_name: info.icc_name,
            color_space: info.space,
            hdr_mode,
            bits_per_channel: bits,
        }
    }

    /// Reads the bounded header of `path` and returns its colour tag.
    pub fn from_file(path: &Path) -> Self {
        Self::from_header(&read_header(path).unwrap_or_default())
    }
}

fn bits_per_channel(header: &[u8]) -> Option<u32> {
    if header.starts_with(b"\x89PNG\r\n\x1a\n") && header.len() >= 25 {
        return Some(u32::from(header[24]));
    }
    if header.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 9 < header.len() {
            if header[i] != 0xff {
                i += 1;
                continue;
            }
            let marker = header[i + 1];
            if marker == 0xd9 || marker == 0xda {
                break;
            }
            let len = usize::from(u16::from_be_bytes([header[i + 2], header[i + 3]]));
            if len < 2 || i + 2 + len > header.len() {
                break;
            }
            if (0xc0..=0xc3).contains(&marker) || (0xc5..=0xc7).contains(&marker) {
                return Some(u32::from(header[i + 6]));
            }
            i += 2 + len;
        }
    }
    None
}

/// Destination display profile. Known profiles are resolved from the platform API;
/// anything unavailable or unrecognised falls back to sRGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DisplayProfile {
    #[default]
    Srgb,
    DisplayP3,
    AdobeRgb,
}

impl DisplayProfile {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::DisplayP3 => "display-p3",
            Self::AdobeRgb => "adobe-rgb",
        }
    }

    /// Maps an ICC or platform profile name to a known destination profile.
    pub fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.contains("display p3") || lower.contains("p3-d65") || lower.contains("p3 d65") {
            Self::DisplayP3
        } else if lower.contains("adobe rgb") || lower.contains("adobergb") {
            Self::AdobeRgb
        } else {
            Self::Srgb
        }
    }

    /// Transform from this profile's encoded RGB to linear sRGB.
    pub(crate) fn srgb_transform(self) -> SrgbTransform {
        match self {
            Self::Srgb => known_profile_transform("srgb"),
            Self::DisplayP3 => known_profile_transform("Display P3"),
            Self::AdobeRgb => known_profile_transform("Adobe RGB"),
        }
        .unwrap_or_else(|| SrgbTransform {
            color_space: self.id().to_string(),
            color_unmanaged: false,
            matrix: Some(IDENTITY),
            trc: Some(ToneCurve::Gamma(1.0)),
        })
    }
}

const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

#[derive(Debug, Clone, PartialEq)]
struct DisplayTransform {
    source_matrix: [[f32; 3]; 3],
    source_trc: ToneCurve,
    dest_inv_matrix: [[f32; 3]; 3],
    dest_trc: ToneCurve,
    /// Set for the opt-in PQ/HLG → SDR tone map (M3-10).
    hdr_mode: HdrMode,
    /// ICC rendering intent for the final destination gamut mapping (M3-11).
    rendering_intent: RenderingIntent,
    /// 256-entry EOTF LUT built once per pass (avoids per-pixel `powf`/`exp`).
    eotf_lut: Option<[f32; 256]>,
    /// 4096-entry ACES + sRGB OETF LUT for an sRGB destination (linear step 1/256).
    tone_encode_lut: Option<Vec<u8>>,
}

impl DisplayTransform {
    fn hdr(
        dest_inv_matrix: [[f32; 3]; 3],
        dest_trc: ToneCurve,
        hdr_mode: HdrMode,
        rendering_intent: RenderingIntent,
    ) -> Self {
        let eotf = match hdr_mode {
            HdrMode::Pq => pq_eotf,
            HdrMode::Hlg => hlg_eotf,
            _ => |_| 0.0,
        };
        let mut eotf_lut = [0.0_f32; 256];
        for (i, slot) in eotf_lut.iter_mut().enumerate() {
            *slot = eotf(i as f32 / 255.0);
        }
        let tone_encode_lut = (dest_inv_matrix == IDENTITY && dest_trc == ToneCurve::Gamma(1.0))
            .then(|| {
                (0..4096)
                    .map(|i| encode_srgb(aces_tone_map(i as f32 / 256.0)))
                    .collect()
            });
        Self {
            source_matrix: BT2020_TO_SRGB,
            source_trc: ToneCurve::Gamma(1.0),
            dest_inv_matrix,
            dest_trc,
            hdr_mode,
            rendering_intent,
            eotf_lut: Some(eotf_lut),
            tone_encode_lut,
        }
    }

    fn convert_rgba8(&self, r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        let map_intent = |dest_lin: [f32; 3]| -> [f32; 3] {
            match self.rendering_intent {
                RenderingIntent::RelativeColorimetric => dest_lin,
                RenderingIntent::Perceptual => perceptual_gamut_map(dest_lin),
            }
        };
        if self.hdr_mode != HdrMode::None {
            let lut = self.eotf_lut.as_ref().expect("HDR pass has an EOTF LUT");
            let lin = [lut[r as usize], lut[g as usize], lut[b as usize]];
            let sdr = mul3(&self.source_matrix, lin);
            let dest_lin = map_intent(mul3(
                &self.dest_inv_matrix,
                [
                    aces_tone_map(sdr[0]),
                    aces_tone_map(sdr[1]),
                    aces_tone_map(sdr[2]),
                ],
            ));
            if let Some(encode_lut) = self.tone_encode_lut.as_ref() {
                let lookup = |x: f32| {
                    let idx = (x * 256.0).clamp(0.0, 4095.0) as usize;
                    encode_lut[idx]
                };
                return (
                    lookup(dest_lin[0]),
                    lookup(dest_lin[1]),
                    lookup(dest_lin[2]),
                );
            }
            return (
                encode_with_trc(dest_lin[0], &self.dest_trc),
                encode_with_trc(dest_lin[1], &self.dest_trc),
                encode_with_trc(dest_lin[2], &self.dest_trc),
            );
        }
        let lin = [
            linearize(r, &self.source_trc),
            linearize(g, &self.source_trc),
            linearize(b, &self.source_trc),
        ];
        let srgb_lin = mul3(&self.source_matrix, lin);
        let dest_lin = map_intent(mul3(&self.dest_inv_matrix, srgb_lin));
        (
            encode_with_trc(dest_lin[0], &self.dest_trc),
            encode_with_trc(dest_lin[1], &self.dest_trc),
            encode_with_trc(dest_lin[2], &self.dest_trc),
        )
    }
}

/// Lightweight perceptual gamut compression on linear destination RGB (M3-11).
///
/// A saturation-weighted soft shoulder above `KNEE` rolls chromatic values smoothly
/// into the destination gamut instead of hard-clipping them. Neutral tones (`sat == 0`,
/// including white) and all values below `KNEE` are untouched, so the display white
/// point and ordinary in-gamut midtones stay exact. This is a bounded CPU approximation
/// suitable for the streaming tile path, not a full ICC CMM lookup-table evaluation.
pub(crate) fn perceptual_gamut_map(rgb: [f32; 3]) -> [f32; 3] {
    const KNEE: f32 = 0.6;
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    let min_c = rgb[0].min(rgb[1]).min(rgb[2]);
    if max_c <= KNEE || max_c <= 0.0 {
        return rgb;
    }
    let sat = ((max_c - min_c) / max_c).clamp(0.0, 1.0);
    if sat <= 0.0 {
        return rgb;
    }
    let shoulder = |x: f32| {
        if x <= KNEE {
            x
        } else {
            KNEE + (1.0 - KNEE) * (1.0 - (-((x - KNEE) / (1.0 - KNEE))).exp())
        }
    };
    [
        rgb[0] + (shoulder(rgb[0]) - rgb[0]) * sat,
        rgb[1] + (shoulder(rgb[1]) - rgb[1]) * sat,
        rgb[2] + (shoulder(rgb[2]) - rgb[2]) * sat,
    ]
}

/// SMPTE ST 2084 PQ EOTF normalised to 100-nit SDR white (10000-nit peak = 100× white)
/// before the tone map compresses highlights into the SDR range.
fn pq_eotf(code: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;
    let n = code.clamp(0.0, 1.0).powf(1.0 / M2);
    let l = ((n - C1).max(0.0) / (C2 - C3 * n)).max(0.0).powf(1.0 / M1);
    l * 100.0
}

/// ITU-R BT.2100 HLG EOTF (β = γ = 1.2), normalised to SDR reference white.
fn hlg_eotf(code: f32) -> f32 {
    const A: f32 = 0.17883277;
    const B: f32 = 0.28466892;
    const C: f32 = 0.559_910_7;
    let e = code.clamp(0.0, 1.0);
    let l = if e <= 0.5 {
        e * e / 3.0
    } else {
        ((e - C) / A).exp() + B
    } / 12.0;
    l / 3.0
}

/// ACES fitted SDR shoulder: compresses highlights smoothly into 0..=1 without clipping.
fn aces_tone_map(x: f32) -> f32 {
    let x = x.max(0.0);
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

/// BT.2020 linear RGB → linear sRGB matrix (HDR PQ/HLG sources).
#[allow(clippy::excessive_precision)]
const BT2020_TO_SRGB: [[f32; 3]; 3] = [
    [1.7166512, -0.3556708, -0.2533663],
    [-0.6666844, 1.6164812, 0.0157685],
    [0.0176399, -0.0427706, 0.9421031],
];

fn mul3(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn invert3(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = m;
    let a = f64::from(a);
    let b = f64::from(b);
    let c = f64::from(c);
    let d = f64::from(d);
    let e = f64::from(e);
    let f = f64::from(f);
    let g = f64::from(g);
    let h = f64::from(h);
    let i = f64::from(i);
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-6 {
        return None;
    }
    let inv = 1.0 / det;
    let out = [
        [
            ((e * i - f * h) * inv) as f32,
            ((c * h - b * i) * inv) as f32,
            ((b * f - c * e) * inv) as f32,
        ],
        [
            ((f * g - d * i) * inv) as f32,
            ((a * i - c * g) * inv) as f32,
            ((c * d - a * f) * inv) as f32,
        ],
        [
            ((d * h - e * g) * inv) as f32,
            ((b * g - a * h) * inv) as f32,
            ((a * e - b * d) * inv) as f32,
        ],
    ];
    Some(out)
}

/// Value-type description of the display transform for one source image.
///
/// `generation` is bumped whenever the destination display profile changes, so derived
/// tiles from an older display are never reused. The pass is a no-op when the source is
/// untagged and `always_apply` is false, when the source is HDR with tone mapping off,
/// or when either profile cannot be described by a supported matrix + TRC transform.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayColorPass {
    pub source_icc_hash: Option<u64>,
    pub destination_profile_id: String,
    pub hdr_mode: HdrMode,
    pub generation: u64,
    pub always_apply: bool,
    /// Opt-in PQ/HLG → SDR tone map (M3-10), default `false`.
    pub hdr_tone_map: bool,
    /// ICC rendering intent (M3-11), default relative colorimetric.
    pub rendering_intent: RenderingIntent,
    /// True when an enabled transform was refused because the transfer function is
    /// unsupported; the frame stays untransformed instead of showing wrong numbers.
    pub color_unmanaged: bool,
    transform: Option<DisplayTransform>,
}

impl DisplayColorPass {
    /// A no-op pass suitable for untagged sRGB sources on an sRGB display.
    pub fn noop() -> Self {
        Self::build(&ColorTag::default(), DisplayProfile::Srgb, 0, false)
    }

    /// Builds the pass for `tag` on `destination` with HDR tone mapping off.
    pub fn build(
        tag: &ColorTag,
        destination: DisplayProfile,
        generation: u64,
        always_apply: bool,
    ) -> Self {
        Self::build_with_options(tag, destination, generation, always_apply, false)
    }

    /// Builds the pass with the opt-in HDR tone-map flag (M3-10).
    pub fn build_with_options(
        tag: &ColorTag,
        destination: DisplayProfile,
        generation: u64,
        always_apply: bool,
        hdr_tone_map: bool,
    ) -> Self {
        Self::build_with_intent(
            tag,
            destination,
            generation,
            always_apply,
            hdr_tone_map,
            RenderingIntent::RelativeColorimetric,
        )
    }

    /// Builds the pass with an explicit ICC rendering intent (M3-11).
    pub fn build_with_intent(
        tag: &ColorTag,
        destination: DisplayProfile,
        generation: u64,
        always_apply: bool,
        hdr_tone_map: bool,
        rendering_intent: RenderingIntent,
    ) -> Self {
        let color_unmanaged = hdr_tone_map && tag.hdr_mode == HdrMode::Unsupported;
        let transform = Self::build_transform(
            tag,
            destination,
            always_apply,
            hdr_tone_map,
            rendering_intent,
        );
        Self {
            source_icc_hash: tag.icc_hash,
            destination_profile_id: destination.id().to_string(),
            hdr_mode: tag.hdr_mode,
            generation,
            always_apply,
            hdr_tone_map,
            rendering_intent,
            color_unmanaged,
            transform,
        }
    }

    fn build_transform(
        tag: &ColorTag,
        destination: DisplayProfile,
        always_apply: bool,
        hdr_tone_map: bool,
        rendering_intent: RenderingIntent,
    ) -> Option<DisplayTransform> {
        let dest = destination.srgb_transform();
        let (Some(dest_matrix), Some(dest_trc)) = (dest.matrix, dest.trc) else {
            return None;
        };
        let dest_inv_matrix = invert3(dest_matrix)?;
        if tag.hdr_mode != HdrMode::None {
            if !hdr_tone_map {
                return None;
            }
            let hdr_mode = match tag.hdr_mode {
                HdrMode::Pq | HdrMode::Hlg => tag.hdr_mode,
                _ => return None,
            };
            return Some(DisplayTransform::hdr(
                dest_inv_matrix,
                dest_trc,
                hdr_mode,
                rendering_intent,
            ));
        }
        if tag.icc_hash.is_none() && !always_apply {
            return None;
        }
        let source_name = tag
            .icc_name
            .as_deref()
            .or(tag.color_space.as_deref())
            .unwrap_or("srgb");
        let source = known_profile_transform(source_name)?;
        if source.color_unmanaged {
            return None;
        }
        let (Some(source_matrix), Some(source_trc)) = (source.matrix, source.trc) else {
            return None;
        };
        // Identity transform: no allocation, no derived tile.
        if source_matrix == dest_matrix && source_trc == dest_trc {
            return None;
        }
        Some(DisplayTransform {
            source_matrix,
            source_trc,
            dest_inv_matrix,
            dest_trc,
            hdr_mode: HdrMode::None,
            rendering_intent,
            eotf_lut: None,
            tone_encode_lut: None,
        })
    }

    /// True when no display transform applies (the pass must not allocate anything).
    pub fn is_noop(&self) -> bool {
        self.transform.is_none()
    }

    /// Stable hash of the value fields describing this transform and generation.
    pub fn pass_hash(&self) -> u64 {
        let mut key = format!(
            "display-color-v3|{:?}|{}|{}|{}|{}|{}|{}|{}",
            self.source_icc_hash,
            self.destination_profile_id,
            self.hdr_mode.as_str(),
            self.generation,
            self.always_apply,
            self.hdr_tone_map,
            self.rendering_intent.as_str(),
            self.color_unmanaged
        );
        if let Some(t) = &self.transform {
            key.push('|');
            for row in t.source_matrix {
                for v in row {
                    key.push_str(&format!("{v:.6},"));
                }
            }
            key.push('|');
            for row in t.dest_inv_matrix {
                for v in row {
                    key.push_str(&format!("{v:.6},"));
                }
            }
            key.push('|');
            key.push_str(&format!(
                "{:?}|{:?}|{}|{}",
                t.source_trc,
                t.dest_trc,
                t.hdr_mode.as_str(),
                t.rendering_intent.as_str()
            ));
        }
        fnv1a64(key.as_bytes())
    }

    /// Transforms one RGBA8 pixel triple, leaving alpha untouched. Returns `false` for
    /// a no-op pass without touching `rgba`.
    pub fn convert_rgba8(&self, rgba: &mut [u8]) -> bool {
        let Some(t) = self.transform.as_ref() else {
            return false;
        };
        if rgba.len() >= 3 {
            let (r, g, b) = t.convert_rgba8(rgba[0], rgba[1], rgba[2]);
            rgba[0] = r;
            rgba[1] = g;
            rgba[2] = b;
        }
        true
    }

    /// Transforms an RGBA8 buffer in place (used for the bounded overview raster).
    pub fn transform_rgba8(&self, rgba: &mut [u8]) -> bool {
        let Some(t) = self.transform.as_ref() else {
            return false;
        };
        for px in rgba.as_chunks_mut::<4>().0 {
            let (r, g, b) = t.convert_rgba8(px[0], px[1], px[2]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
        true
    }

    /// Returns a new owned transformed tile, or `None` when the pass is a no-op.
    pub fn apply_to_tile(&self, tile: &TileData) -> Option<TileData> {
        let t = self.transform.as_ref()?;
        let mut bytes = Vec::with_capacity(tile.rgba.len());
        bytes.extend_from_slice(tile.rgba.as_slice());
        for px in bytes.as_chunks_mut::<4>().0 {
            let (r, g, b) = t.convert_rgba8(px[0], px[1], px[2]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
        Some(TileData {
            x: tile.x,
            y: tile.y,
            width: tile.width,
            height: tile.height,
            rgba: TilePixels::Owned(bytes),
        })
    }
}

/// Bounded LRU of derived display-transformed tiles, keyed by `(tx, ty, pass_hash)`.
///
/// Only derived entries live here; the raw [`crate::cache::TileCache`] is never touched
/// by a generation bump. The derived quota is set to the remaining space inside the
/// existing tile-cache cap before each raw decode.
pub struct DerivedTileCache {
    quota_bytes: usize,
    used_bytes: usize,
    tick: u64,
    map: HashMap<(u32, u32, u64), (TileData, u64)>,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

impl DerivedTileCache {
    pub fn new(quota_bytes: usize) -> Self {
        Self {
            quota_bytes,
            used_bytes: 0,
            tick: 0,
            map: HashMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn set_quota(&mut self, quota_bytes: usize) {
        self.quota_bytes = quota_bytes;
        self.enforce_quota();
    }

    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains(&self, tx: u32, ty: u32, pass_hash: u64) -> bool {
        self.map.contains_key(&(tx, ty, pass_hash))
    }

    /// Runs `f` with a derived tile pinned, or returns `None` when not cached.
    pub fn with_tile<R>(
        &mut self,
        tx: u32,
        ty: u32,
        pass_hash: u64,
        f: impl FnOnce(&TileData) -> R,
    ) -> Option<R> {
        let key = (tx, ty, pass_hash);
        self.tick += 1;
        let tick = self.tick;
        if let Some((data, last_used)) = self.map.get_mut(&key) {
            *last_used = tick;
            self.hits += 1;
            return Some(f(data));
        }
        self.misses += 1;
        None
    }

    /// Inserts one derived tile, evicting least-recently-used derived entries to stay
    /// inside the derived quota. Returns `false` when the tile alone cannot fit.
    pub fn insert(&mut self, tx: u32, ty: u32, pass_hash: u64, data: TileData) -> bool {
        let bytes = data.byte_len();
        if bytes > self.quota_bytes {
            return false;
        }
        self.enforce_quota_with(bytes);
        self.tick += 1;
        let tick = self.tick;
        let key = (tx, ty, pass_hash);
        if let Some((old, _)) = self.map.insert(key, (data, tick)) {
            self.used_bytes = self.used_bytes.saturating_sub(old.byte_len());
        }
        self.used_bytes += bytes;
        debug_assert!(self.used_bytes <= self.quota_bytes);
        true
    }

    /// Drops all derived entries without touching the raw tile cache.
    pub fn clear(&mut self) {
        self.map.clear();
        self.used_bytes = 0;
    }

    fn enforce_quota(&mut self) {
        self.enforce_quota_with(0);
    }

    fn enforce_quota_with(&mut self, incoming: usize) {
        while self.used_bytes + incoming > self.quota_bytes {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| *key);
            let Some(key) = oldest else {
                break;
            };
            if let Some((data, _)) = self.map.remove(&key) {
                self.used_bytes = self.used_bytes.saturating_sub(data.byte_len());
                self.evictions += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_tag_from_header_reads_icc_and_bits() {
        let mut header = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        header.extend_from_slice(&13_u32.to_be_bytes()); // IHDR length
        header.extend_from_slice(b"IHDR");
        header.extend_from_slice(&64_u32.to_be_bytes()); // width
        header.extend_from_slice(&64_u32.to_be_bytes()); // height
        header.push(16); // bit depth
        header.push(6); // RGBA
        let tag = ColorTag::from_header(&header);
        assert_eq!(tag.bits_per_channel, Some(16));
        assert_eq!(tag.icc_hash, None);
        assert_eq!(tag.hdr_mode, HdrMode::None);
    }

    #[test]
    fn noop_pass_does_not_mutate_pixels() {
        let pass = DisplayColorPass::noop();
        assert!(pass.is_noop());
        let mut rgba = [180, 120, 90, 255];
        assert!(!pass.convert_rgba8(&mut rgba));
        assert_eq!(rgba, [180, 120, 90, 255]);
        let tile = TileData {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: TilePixels::Owned(vec![180, 120, 90, 255]),
        };
        assert!(pass.apply_to_tile(&tile).is_none());
    }

    #[test]
    fn display_profile_maps_names() {
        assert_eq!(
            DisplayProfile::from_name("Display P3"),
            DisplayProfile::DisplayP3
        );
        assert_eq!(
            DisplayProfile::from_name("Adobe RGB (1998)"),
            DisplayProfile::AdobeRgb
        );
        assert_eq!(
            DisplayProfile::from_name("Generic RGB"),
            DisplayProfile::Srgb
        );
    }

    #[test]
    fn generation_bump_changes_pass_hash() {
        let tag = ColorTag {
            icc_hash: Some(42),
            icc_name: Some("Display P3".into()),
            color_space: Some("Display P3".into()),
            hdr_mode: HdrMode::None,
            bits_per_channel: Some(8),
        };
        let a = DisplayColorPass::build(&tag, DisplayProfile::Srgb, 1, false);
        let b = DisplayColorPass::build(&tag, DisplayProfile::Srgb, 2, false);
        assert!(!a.is_noop());
        assert_ne!(a.pass_hash(), b.pass_hash());
    }

    #[test]
    fn derived_cache_never_exceeds_quota_and_clear_drops_only_derived() {
        let mut derived = DerivedTileCache::new(16);
        let tile = |v: u8| TileData {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: TilePixels::Owned(vec![v, 0, 0, 255]),
        };
        assert!(derived.insert(0, 0, 1, tile(1)));
        assert!(derived.insert(0, 0, 2, tile(2)));
        assert!(derived.insert(0, 0, 3, tile(3)));
        assert!(derived.insert(0, 0, 4, tile(4)));
        assert!(derived.insert(0, 0, 5, tile(5)));
        assert_eq!(derived.used_bytes(), 16);
        assert!(derived.evictions > 0);
        derived.clear();
        assert_eq!(derived.used_bytes(), 0);
        assert!(derived.is_empty());
    }

    fn hdr_tag(mode: HdrMode) -> ColorTag {
        ColorTag {
            icc_hash: Some(99),
            icc_name: Some(format!("HDR {}", mode.as_str())),
            color_space: Some("Rec.2020".into()),
            hdr_mode: mode,
            bits_per_channel: Some(10),
        }
    }

    #[test]
    fn hdr_tone_map_is_opt_in_and_compresses_highlights() {
        for mode in [HdrMode::Pq, HdrMode::Hlg] {
            let tag = hdr_tag(mode);
            let off =
                DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 1, false, false);
            assert!(off.is_noop());
            assert!(!off.color_unmanaged);

            let on =
                DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 1, false, true);
            assert!(!on.is_noop());
            assert_ne!(off.pass_hash(), on.pass_hash());
            let mut mid = [128, 128, 128, 255];
            let mut bright = [255, 255, 255, 255];
            assert!(on.convert_rgba8(&mut mid));
            assert!(on.convert_rgba8(&mut bright));
            assert!(
                mid[0] > 0 && mid[0] < 255,
                "mid HDR code {}: {mid:?}",
                mode.as_str()
            );
            assert!(
                bright[0] >= mid[0],
                "bright HDR code {} must not darken",
                mode.as_str()
            );
            assert_eq!(mid[3], 255);
            assert_eq!(bright[3], 255);
        }
    }

    #[test]
    fn unsupported_hdr_transfer_falls_back_untransformed_and_reports_unmanaged() {
        let tag = hdr_tag(HdrMode::Unsupported);
        let pass = DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 1, false, true);
        assert!(pass.is_noop());
        assert!(pass.color_unmanaged);
        let mut rgba = [200, 150, 100, 255];
        assert!(!pass.convert_rgba8(&mut rgba));
        assert_eq!(rgba, [200, 150, 100, 255]);
    }

    /// Synthetic wide-gamut ICC tag: distinct profile hash, known matrix + TRC.
    fn synthetic_wide_gamut_tag() -> ColorTag {
        ColorTag {
            icc_hash: Some(fnv1a64(b"peekaboo-synthetic-display-p3-icc")),
            icc_name: Some("Synthetic Display P3".into()),
            color_space: Some("RGB ".into()),
            hdr_mode: HdrMode::None,
            bits_per_channel: Some(8),
        }
    }

    #[test]
    fn default_rendering_intent_is_relative_colorimetric_and_preserves_legacy_output() {
        assert_eq!(
            RenderingIntent::default(),
            RenderingIntent::RelativeColorimetric
        );
        assert_eq!(
            RenderingIntent::parse("relative-colorimetric"),
            Some(RenderingIntent::RelativeColorimetric)
        );
        assert_eq!(
            RenderingIntent::parse("perceptual"),
            Some(RenderingIntent::Perceptual)
        );
        assert_eq!(RenderingIntent::parse("unknown"), None);
        assert_eq!(
            RenderingIntent::RelativeColorimetric.as_str(),
            "relative-colorimetric"
        );

        let tag = synthetic_wide_gamut_tag();
        let legacy =
            DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 7, false, false);
        let default = DisplayColorPass::build_with_intent(
            &tag,
            DisplayProfile::Srgb,
            7,
            false,
            false,
            RenderingIntent::RelativeColorimetric,
        );
        assert_eq!(
            default.rendering_intent,
            RenderingIntent::RelativeColorimetric
        );
        assert!(!default.is_noop());
        assert_eq!(legacy.pass_hash(), default.pass_hash());
        for px in [
            [255, 0, 0, 255],
            [255, 128, 64, 255],
            [240, 240, 240, 255],
            [18, 52, 96, 255],
            [255, 255, 255, 255],
        ] {
            let mut a = px;
            let mut b = px;
            assert!(legacy.convert_rgba8(&mut a));
            assert!(default.convert_rgba8(&mut b));
            assert_eq!(
                a, b,
                "relative-colorimetric must preserve legacy pixels for {px:?}"
            );
        }
        // Relative colorimetric clips out-of-gamut chromatic values to the destination edge.
        let mut red = [255, 0, 0, 255];
        assert!(default.convert_rgba8(&mut red));
        assert_eq!(red, [255, 0, 0, 255]);
    }

    #[test]
    fn perceptual_intent_differs_from_relative_and_preserves_neutral_white() {
        let tag = synthetic_wide_gamut_tag();
        let relative = DisplayColorPass::build_with_intent(
            &tag,
            DisplayProfile::Srgb,
            7,
            false,
            false,
            RenderingIntent::RelativeColorimetric,
        );
        let perceptual = DisplayColorPass::build_with_intent(
            &tag,
            DisplayProfile::Srgb,
            7,
            false,
            false,
            RenderingIntent::Perceptual,
        );
        assert_ne!(relative.pass_hash(), perceptual.pass_hash());

        let mut rel_chroma = [255, 0, 0, 255];
        let mut per_chroma = [255, 0, 0, 255];
        assert!(relative.convert_rgba8(&mut rel_chroma));
        assert!(perceptual.convert_rgba8(&mut per_chroma));
        assert_ne!(
            rel_chroma, per_chroma,
            "perceptual must roll off clipped chroma"
        );
        assert!(per_chroma[0] < rel_chroma[0]);
        assert_eq!(per_chroma[3], 255);

        let mut rel_white = [255, 255, 255, 255];
        let mut per_white = [255, 255, 255, 255];
        assert!(relative.convert_rgba8(&mut rel_white));
        assert!(perceptual.convert_rgba8(&mut per_white));
        assert_eq!(rel_white, [255, 255, 255, 255]);
        assert_eq!(
            per_white, rel_white,
            "neutral display white point must be preserved"
        );

        // Changing intent at the same generation must invalidate derived tiles.
        let mut derived = DerivedTileCache::new(16);
        let tile = TileData {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: TilePixels::Owned(vec![255, 0, 0, 255]),
        };
        assert!(derived.insert(0, 0, relative.pass_hash(), tile.clone()));
        assert!(!derived.contains(0, 0, perceptual.pass_hash()));
        assert!(derived.insert(0, 0, perceptual.pass_hash(), tile));
        assert_eq!(derived.len(), 2);
    }

    #[test]
    fn perceptual_intent_applies_to_hdr_tone_map_pass() {
        let tag = hdr_tag(HdrMode::Pq);
        let relative = DisplayColorPass::build_with_intent(
            &tag,
            DisplayProfile::Srgb,
            3,
            false,
            true,
            RenderingIntent::RelativeColorimetric,
        );
        let perceptual = DisplayColorPass::build_with_intent(
            &tag,
            DisplayProfile::Srgb,
            3,
            false,
            true,
            RenderingIntent::Perceptual,
        );
        assert_ne!(relative.pass_hash(), perceptual.pass_hash());
        let mut diff_found = false;
        for g in [0_u8, 32, 64, 128, 200, 255] {
            for b in [0_u8, 96, 192, 255] {
                let mut a = [255, g, b, 255];
                let mut c = a;
                assert!(relative.convert_rgba8(&mut a));
                assert!(perceptual.convert_rgba8(&mut c));
                diff_found |= a != c;
            }
        }
        assert!(
            diff_found,
            "perceptual HDR tone map must differ on saturated highlights"
        );
    }
}
