//! Prepared image source: `manifest.json` + raw RGBA tiles + optional overview PNG.
//!
//! This is the offline-prepared format written by the M0.5 prep step. The viewer process
//! only reads raw tiles and the small overview, so it never decodes the original image.
//! Rendering goes through [`StreamRenderer`], which keeps only the visible tiles plus a
//! neighbour ring resident under the tile-cache quota.

use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::cache::{RawTileDecoder, TileGrid};
use crate::histogram::{Histogram, histogram_tiles};
use crate::ingest::{INGEST_TILE_SIZE, SourceFingerprint};
use crate::render::Framebuffer;
use crate::stream::{StreamRenderer, StreamStats};
use crate::viewport::Viewport;

#[derive(Debug, Deserialize)]
struct Manifest {
    image_w: u32,
    image_h: u32,
    tile_size: u32,
    overview_w: u32,
    overview_h: u32,
    overview_file: String,
    #[serde(default)]
    source_file: String,
    #[serde(default)]
    source_size: u64,
    #[serde(default)]
    source_mtime_ns: u64,
    #[serde(default)]
    content_hash: String,
}

#[derive(Debug, Clone)]
struct Overview {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// A prepared image opened for streaming display.
pub struct PreparedImage {
    dir: PathBuf,
    grid: TileGrid,
    quota_bytes: usize,
    overview: Option<Overview>,
    renderer: StreamRenderer<RawTileDecoder>,
    source_file: Option<PathBuf>,
    fingerprint: Option<SourceFingerprint>,
    preview_only: bool,
}

impl PreparedImage {
    /// Opens `<dir>/manifest.json`, its raw tiles and its overview.
    ///
    /// `quota_bytes` is the tile-cache quota handed to the streaming renderer.
    pub fn open(dir: &Path, quota_bytes: usize) -> Result<Self, Box<dyn Error>> {
        let manifest_path = dir.join("manifest.json");
        let manifest: Manifest = serde_json::from_str(&std::fs::read_to_string(&manifest_path)?)?;
        if manifest.tile_size == 0 {
            return Err(format!("{}: tile_size must be non-zero", manifest_path.display()).into());
        }
        let grid = TileGrid::new(manifest.image_w, manifest.image_h, manifest.tile_size);
        let overview = if manifest.overview_file.is_empty() {
            None
        } else {
            let image = image::open(dir.join(&manifest.overview_file))?.into_rgba8();
            if (image.width(), image.height()) != (manifest.overview_w, manifest.overview_h) {
                return Err(format!(
                    "overview is {}x{}, manifest says {}x{}",
                    image.width(),
                    image.height(),
                    manifest.overview_w,
                    manifest.overview_h
                )
                .into());
            }
            Some(Overview {
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw(),
            })
        };
        let source_file =
            (!manifest.source_file.is_empty()).then(|| PathBuf::from(manifest.source_file));
        let fingerprint = (!manifest.content_hash.is_empty()).then_some(SourceFingerprint {
            size: manifest.source_size,
            mtime_ns: manifest.source_mtime_ns,
            content_hash: manifest.content_hash,
        });
        Ok(Self {
            dir: dir.to_path_buf(),
            grid,
            quota_bytes,
            overview,
            renderer: StreamRenderer::new(grid, RawTileDecoder::new(dir), quota_bytes),
            source_file,
            fingerprint,
            preview_only: false,
        })
    }

    /// First-frame preview: renders a reduced RGBA preview at any zoom until the ingest
    /// pipeline has written tiles and a real [`PreparedImage::open`] replaces it.
    pub fn preview(
        info: &crate::ImageInfo,
        preview: crate::ThumbnailImage,
        quota_bytes: usize,
    ) -> Self {
        let grid = TileGrid::new(info.width, info.height, INGEST_TILE_SIZE);
        let overview = Overview {
            width: preview.width,
            height: preview.height,
            rgba: preview.rgba,
        };
        let mut renderer = StreamRenderer::new(grid, RawTileDecoder::new(""), quota_bytes);
        renderer.set_force_overview(true);
        Self {
            dir: PathBuf::new(),
            grid,
            quota_bytes,
            overview: Some(overview),
            renderer,
            source_file: (!info.path.is_empty()).then(|| PathBuf::from(&info.path)),
            fingerprint: None,
            preview_only: true,
        }
    }

    /// True while this image only holds the reduced first-frame preview.
    pub fn is_preview_only(&self) -> bool {
        self.preview_only
    }

    /// Switches between forced-preview rendering and normal tile rendering.
    pub fn set_preview_only(&mut self, preview_only: bool) {
        self.preview_only = preview_only;
        self.renderer.set_force_overview(preview_only);
    }

    /// Source fingerprint recorded in the manifest, when the entry was written by the
    /// ingest cache.
    pub fn source_fingerprint(&self) -> Option<&SourceFingerprint> {
        self.fingerprint.as_ref()
    }

    pub fn grid(&self) -> TileGrid {
        self.grid
    }

    /// Directory holding the prepared raw RGBA tiles.
    pub fn tiles_dir(&self) -> &Path {
        &self.dir
    }

    /// Tile-cache quota handed to the streaming renderer and the histogram pass.
    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    /// Path of the original image recorded in the manifest, when there was one.
    pub fn source_file(&self) -> Option<&Path> {
        self.source_file.as_deref()
    }

    /// Overview RGBA pixels and their dimensions, when an overview was prepared.
    pub fn overview(&self) -> Option<(&[u8], (u32, u32))> {
        self.overview
            .as_ref()
            .map(|o| (o.rgba.as_slice(), (o.width, o.height)))
    }

    /// Renders the current view into `fb` through the core streaming renderer.
    pub fn render(
        &mut self,
        fb: &mut Framebuffer,
        viewport: &Viewport,
        scale_factor: f32,
    ) -> io::Result<StreamStats> {
        let overview = self
            .overview
            .as_ref()
            .map(|o| (o.rgba.as_slice(), (o.width, o.height)));
        self.renderer.render(fb, viewport, scale_factor, overview)
    }

    /// Renders only the region that changed since the previous dirty render.
    pub fn render_dirty(
        &mut self,
        fb: &mut Framebuffer,
        viewport: &Viewport,
        scale_factor: f32,
    ) -> io::Result<StreamStats> {
        let overview = self
            .overview
            .as_ref()
            .map(|o| (o.rgba.as_slice(), (o.width, o.height)));
        self.renderer
            .render_dirty(fb, viewport, scale_factor, overview)
    }

    /// Statistics of the last [`PreparedImage::render`] call.
    pub fn stats(&self) -> StreamStats {
        self.renderer.stats()
    }

    /// Computes an RGB + luma histogram from the prepared tiles (mmap, one tile at a
    /// time) within this image's tile-cache quota. `stride` subsamples pixels per axis.
    pub fn histogram(&self, stride: usize) -> Result<Histogram, Box<dyn Error>> {
        if self.preview_only {
            return Err("image tiles are still being prepared".into());
        }
        histogram_tiles(&self.dir, self.grid, self.quota_bytes, stride)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-prepared-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_solid_tile(dir: &Path, tx: u32, ty: u32, rgba: [u8; 4], w: u32, h: u32) {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&rgba);
        }
        std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), pixels).unwrap();
    }

    /// 1024x1024 image, 512 px tiles, 64x48 green overview, four solid-colour tiles.
    fn prepared_fixture(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        let manifest = serde_json::json!({
            "image_w": 1024,
            "image_h": 1024,
            "tile_size": 512,
            "overview_w": 64,
            "overview_h": 48,
            "overview_file": "overview.png",
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        image::RgbImage::from_pixel(64, 48, image::Rgb([0, 200, 0]))
            .save(dir.join("overview.png"))
            .unwrap();
        for (tx, ty, color) in [
            (0, 0, [10, 20, 30, 255]),
            (1, 0, [40, 50, 60, 255]),
            (0, 1, [70, 80, 90, 255]),
            (1, 1, [100, 110, 120, 255]),
        ] {
            write_solid_tile(&dir, tx, ty, color, 512, 512);
        }
        dir
    }

    #[test]
    fn prepared_image_opens_and_renders_overview_and_tiles() {
        let dir = prepared_fixture("render");
        let mut image = PreparedImage::open(&dir, 4 * 1024 * 1024).unwrap();
        assert_eq!(image.grid(), TileGrid::new(1024, 1024, 512));
        assert!(image.source_file().is_none());
        let (overview, dims) = image.overview().unwrap();
        assert_eq!(dims, (64, 48));
        assert_eq!(overview.len(), 64 * 48 * 4);

        // Fit zoom (< 0.6): the overview is drawn into the framebuffer.
        let mut fb = Framebuffer::new(400, 300);
        let mut viewport = Viewport::new(1024, 1024);
        viewport.fit(1024, 1024, 400, 300, 1.0);
        let stats = image.render(&mut fb, &viewport, 1.0).unwrap();
        assert!(stats.overview_used);
        assert_eq!(fb.pixel(200, 150), Some([0, 200, 0, 255]));

        // 1:1: the visible tiles come from the raw tile files.
        let mut fb = Framebuffer::new(512, 512);
        let mut viewport = Viewport::new(1024, 1024);
        viewport.zoom = 1.0;
        viewport.center_x = 256.0;
        viewport.center_y = 256.0;
        let stats = image.render(&mut fb, &viewport, 1.0).unwrap();
        assert!(!stats.overview_used);
        assert!(stats.drawn_tiles >= 1);
        assert_eq!(fb.pixel(100, 100), Some([10, 20, 30, 255]));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepared_image_render_dirty_skips_idle_frames_and_repaints_only_dirty() {
        let dir = prepared_fixture("dirty");
        let mut image = PreparedImage::open(&dir, 4 * 1024 * 1024).unwrap();
        let (fb_w, fb_h) = (1400_u32, 1000_u32);
        let mut fb = Framebuffer::new(fb_w, fb_h);
        let mut viewport = Viewport::new(1024, 1024);
        viewport.zoom = 1.0;
        viewport.center_x = 512.0;
        viewport.center_y = 512.0;

        image.render_dirty(&mut fb, &viewport, 1.0).unwrap();
        assert_eq!(
            fb.take_dirty_rect(),
            crate::viewport::PixelRect::full(fb_w, fb_h)
        );

        // Idle frame: no tile is drawn and nothing is marked for upload.
        let stats = image.render_dirty(&mut fb, &viewport, 1.0).unwrap();
        assert_eq!(stats.drawn_tiles, 0);
        assert_eq!(fb.dirty_rect(), None);

        // Pan: only the union of the old and new image rects is repainted; the letterbox
        // columns stay untouched.
        let mut moved = viewport;
        moved.center_x += 10.0;
        let stats = image.render_dirty(&mut fb, &moved, 1.0).unwrap();
        assert!(stats.drawn_tiles > 0);
        let dirty = fb.take_dirty_rect().expect("pan dirties a region");
        assert!(dirty.width() < fb_w, "letterbox columns stay clean");
        assert_eq!((dirty.y0, dirty.y1), (0, fb_h));

        // Partial repaint matches a fresh full render pixel for pixel.
        let mut fresh = PreparedImage::open(&dir, 4 * 1024 * 1024).unwrap();
        let mut full_fb = Framebuffer::new(fb_w, fb_h);
        fresh.render(&mut full_fb, &moved, 1.0).unwrap();
        assert_eq!(fb.rgba(), full_fb.rgba());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepared_image_rejects_missing_manifest_and_mismatched_overview() {
        let dir = temp_dir("bad");
        assert!(PreparedImage::open(&dir, 1024 * 1024).is_err());

        std::fs::write(
            dir.join("manifest.json"),
            r#"{"image_w":64,"image_h":64,"tile_size":0,"overview_w":0,"overview_h":0,"overview_file":""}"#,
        )
        .unwrap();
        assert!(PreparedImage::open(&dir, 1024 * 1024).is_err());

        std::fs::write(
            dir.join("manifest.json"),
            r#"{"image_w":64,"image_h":64,"tile_size":32,"overview_w":8,"overview_h":8,"overview_file":"overview.png"}"#,
        )
        .unwrap();
        image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
            .save(dir.join("overview.png"))
            .unwrap();
        let err = match PreparedImage::open(&dir, 1024 * 1024) {
            Ok(_) => panic!("overview dimensions must match the manifest"),
            Err(err) => err.to_string(),
        };
        assert!(err.contains("overview is 4x4"), "{err}");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepared_image_histogram_reads_tiles_within_the_quota() {
        let dir = prepared_fixture("histogram");
        let image = PreparedImage::open(&dir, 4 * 1024 * 1024).unwrap();
        let hist = image.histogram(1).unwrap();
        assert_eq!(hist.sampled_pixels, 1024 * 1024);
        // Four solid-colour quadrants of 512x512 = 262144 pixels each.
        for (r, g, b) in [(10, 20, 30), (40, 50, 60), (70, 80, 90), (100, 110, 120)] {
            assert_eq!(hist.red[r], 512 * 512);
            assert_eq!(hist.green[g], 512 * 512);
            assert_eq!(hist.blue[b], 512 * 512);
        }
        assert!(hist.peak_bytes <= 4 * 1024 * 1024);

        // Even with a larger quota, only one tile is resident at a time.
        let sub = image.histogram(4).unwrap();
        assert_eq!(sub.sampled_pixels, 256 * 256);
        assert_eq!(sub.red[10], 128 * 128);
        assert!(sub.peak_bytes <= 512 * 512 * 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
