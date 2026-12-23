use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const TILE_SIZE: u32 = 512;
pub const OVERVIEW_DIV: u32 = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub image_w: u32,
    pub image_h: u32,
    pub tile_size: u32,
    pub overview_w: u32,
    pub overview_h: u32,
    pub overview_file: String,
    pub source_file: String,
}

impl Manifest {
    pub fn load(cache_dir: &Path) -> Result<Self, Box<dyn Error>> {
        let text = std::fs::read_to_string(cache_dir.join("manifest.json"))?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn tile_count_x(&self) -> u32 {
        self.image_w.div_ceil(self.tile_size)
    }

    pub fn tile_count_y(&self) -> u32 {
        self.image_h.div_ceil(self.tile_size)
    }

    pub fn tile_path(&self, cache_dir: &Path, tx: u32, ty: u32) -> PathBuf {
        cache_dir.join(format!("tile_{tx}_{ty}.rgba"))
    }
}

/// Generates a deterministic high-detail synthetic 50 MP JPEG (no external photo needed).
pub fn generate_synthetic_jpeg(
    out: &Path,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<(), Box<dyn Error>> {
    let mut rgb = vec![0_u8; width as usize * height as usize * 3];
    for y in 0..height {
        let fy = y as f32 / height as f32;
        for x in 0..width {
            let fx = x as f32 / width as f32;
            let idx = (y as usize * width as usize + x as usize) * 3;
            // Smooth gradients + diagonal bands + fine grain give JPEG realistic texture work.
            let wave = ((x as f32 * 0.035).sin() * (y as f32 * 0.029).cos() * 0.5 + 0.5) * 180.0;
            let grain = ((x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 31) as f32;
            rgb[idx] = ((fx * 140.0 + wave + grain) % 255.0) as u8;
            rgb[idx + 1] = ((fy * 160.0 + wave * 0.6 + grain) % 255.0) as u8;
            rgb[idx + 2] = ((0.4 * fx * fy * 255.0 + wave * 0.4 + grain) % 255.0) as u8;
        }
    }
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(out)?;
    let mut writer = BufWriter::new(file);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality);
    encoder.encode(&rgb, width, height, image::ExtendedColorType::Rgb8)?;
    writer.flush()?;
    Ok(())
}

/// Offline build step: decode the JPEG once, write overview PNG and full-res raw RGBA tiles,
/// then exit so the GUI viewer process never holds the whole decoded 50 MP image.
pub fn prepare_tiles(jpeg: &Path, cache_dir: &Path) -> Result<Manifest, Box<dyn Error>> {
    std::fs::create_dir_all(cache_dir)?;
    let rgb = image::open(jpeg)?.into_rgb8();
    let (w, h) = (rgb.width(), rgb.height());
    let tw_total = w.div_ceil(TILE_SIZE);
    let th_total = h.div_ceil(TILE_SIZE);

    for ty in 0..th_total {
        for tx in 0..tw_total {
            let x0 = tx * TILE_SIZE;
            let y0 = ty * TILE_SIZE;
            let tw = (w - x0).min(TILE_SIZE) as usize;
            let th = (h - y0).min(TILE_SIZE) as usize;
            let mut rgba = Vec::with_capacity(tw * th * 4);
            for y in y0..(y0 + th as u32) {
                for x in x0..(x0 + tw as u32) {
                    let p = rgb.get_pixel(x, y);
                    rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
            let path = Manifest {
                image_w: w,
                image_h: h,
                tile_size: TILE_SIZE,
                overview_w: 0,
                overview_h: 0,
                overview_file: String::new(),
                source_file: String::new(),
            }
            .tile_path(cache_dir, tx, ty);
            let mut writer = BufWriter::new(File::create(path)?);
            writer.write_all(&rgba)?;
            writer.flush()?;
        }
    }

    let ow = (w / OVERVIEW_DIV).max(1);
    let oh = (h / OVERVIEW_DIV).max(1);
    let overview = image::imageops::resize(&rgb, ow, oh, image::imageops::FilterType::Triangle);
    drop(rgb); // Free the ~150 MB RGB image before returning.

    let overview_rgba = image::DynamicImage::ImageRgb8(overview).into_rgba8();
    overview_rgba.save(cache_dir.join("overview.png"))?;

    let manifest = Manifest {
        image_w: w,
        image_h: h,
        tile_size: TILE_SIZE,
        overview_w: ow,
        overview_h: oh,
        overview_file: "overview.png".to_string(),
        source_file: jpeg.display().to_string(),
    };
    std::fs::write(
        cache_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    Ok(manifest)
}
