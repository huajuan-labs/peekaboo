//! Headless core for Peekaboo. Must stay free of UI, windowing and networking crates.

pub mod cache;
pub mod quota;
pub mod render;
pub mod stream;
pub mod viewport;

pub use cache::{
    DEFAULT_CACHE_QUOTA_BYTES, RawTileDecoder, RegionDecoder, TileCache, TileData, TileDecoder,
    TileGrid,
};
pub use quota::{Category, QuotaError, QuotaManager, Reservation};
pub use render::{BACKGROUND_RGB, Framebuffer, TileRef, blit_overview, blit_tile};
pub use stream::{NEIGHBOUR_RADIUS, OVERVIEW_ZOOM_THRESHOLD, StreamRenderer, StreamStats};
pub use viewport::{ImageRect, PixelRect, Rotation, Viewport};

use image::ImageDecoder;
use serde::Serialize;
use std::error::Error;
use std::path::{Path, PathBuf};

/// Header-only image metadata. Field names are part of the public JSON contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageInfo {
    pub path: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub color_type: String,
    pub bytes: u64,
}

/// Memory profile: the set of caps the quota manager enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// 96 MB total.
    Lean,
    /// 140 MB total (default).
    #[default]
    Default,
    /// 256 MB total.
    Roomy,
}

impl Profile {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "lean" => Some(Profile::Lean),
            "default" => Some(Profile::Default),
            "roomy" => Some(Profile::Roomy),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Profile::Lean => "lean",
            Profile::Default => "default",
            Profile::Roomy => "roomy",
        }
    }
}

/// Memory budget policy in MB, enforced by [`QuotaManager`]. Field names are part of the
/// public JSON contract of `peekaboo budget`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Budget {
    pub profile: &'static str,
    pub ui_shell_mb: u32,
    pub framebuffer_mb: u32,
    pub tile_cache_mb: u32,
    pub decode_buffers_mb: u32,
    pub thumbnail_cache_mb: u32,
    pub misc_mb: u32,
    pub total_mb: u32,
    pub note: &'static str,
}

impl Budget {
    /// Caps for one profile. Components always sum to `total_mb`.
    pub fn for_profile(profile: Profile) -> Self {
        let (
            ui_shell_mb,
            framebuffer_mb,
            tile_cache_mb,
            decode_buffers_mb,
            thumbnail_cache_mb,
            misc_mb,
            total_mb,
        ) = match profile {
            Profile::Lean => (24, 8, 32, 16, 8, 8, 96),
            Profile::Default => (32, 12, 48, 24, 12, 12, 140),
            Profile::Roomy => (48, 24, 96, 48, 24, 16, 256),
        };
        Self {
            profile: profile.name(),
            ui_shell_mb,
            framebuffer_mb,
            tile_cache_mb,
            decode_buffers_mb,
            thumbnail_cache_mb,
            misc_mb,
            total_mb,
            note: "Enforced by peekaboo_core::QuotaManager: every large allocation is reserved against its category cap and the profile total; exceeding a cap triggers LRU eviction, never swapping.",
        }
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::for_profile(Profile::Default)
    }
}

pub fn color_name(color: image::ColorType) -> &'static str {
    match color {
        image::ColorType::L8 => "L8",
        image::ColorType::La8 => "La8",
        image::ColorType::Rgb8 => "Rgb8",
        image::ColorType::Rgba8 => "Rgba8",
        image::ColorType::L16 => "L16",
        image::ColorType::La16 => "La16",
        image::ColorType::Rgb16 => "Rgb16",
        image::ColorType::Rgba16 => "Rgba16",
        image::ColorType::Rgb32F => "Rgb32F",
        image::ColorType::Rgba32F => "Rgba32F",
        _ => "unknown",
    }
}

/// Reads only the image header; no pixel buffer is decoded.
pub fn inspect(path: &Path) -> Result<ImageInfo, Box<dyn Error>> {
    let bytes = std::fs::metadata(path)?.len();
    let reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let format = reader
        .format()
        .map(|f| format!("{f:?}"))
        .unwrap_or_else(|| "Unknown".to_string());
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    Ok(ImageInfo {
        path: path.display().to_string(),
        format,
        width,
        height,
        color_type: color_name(decoder.color_type()).to_string(),
        bytes,
    })
}

/// Default thumbnail destination: `<stem>_thumb.png` next to the input file.
pub fn default_thumb_path(input: &Path) -> PathBuf {
    let mut out = input.to_path_buf();
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    out.set_file_name(format!("{stem}_thumb.png"));
    out
}

/// Temporary thumbnail implementation: full decode + downscale (replaced by scaled decode in M1).
pub fn write_thumbnail(
    input: &Path,
    size: u32,
    out: Option<&Path>,
) -> Result<PathBuf, Box<dyn Error>> {
    let img = image::open(input)?;
    let thumb = img.thumbnail(size, size);
    let out = out.map_or_else(|| default_thumb_path(input), Path::to_path_buf);
    thumb.save(&out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_components_sum_to_total() {
        let b = Budget::default();
        assert_eq!(
            b.ui_shell_mb
                + b.framebuffer_mb
                + b.tile_cache_mb
                + b.decode_buffers_mb
                + b.thumbnail_cache_mb
                + b.misc_mb,
            b.total_mb
        );
    }

    #[test]
    fn default_thumbnail_stays_beside_input() {
        let p = default_thumb_path(Path::new("some/dir/photo.jpeg"));
        assert_eq!(p, PathBuf::from("some/dir/photo_thumb.png"));
    }
}
