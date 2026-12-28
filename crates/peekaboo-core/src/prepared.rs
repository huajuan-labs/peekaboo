//! Prepared image source: `manifest.json` + raw RGBA tiles + optional overview PNG.
//!
//! This is the offline-prepared format written by the M0.5 prep step. The viewer process
//! only reads raw tiles and the small overview, so it never decodes the original image.
//! Rendering goes through [`StreamRenderer`], which keeps only the visible tiles plus a
//! neighbour ring resident under the tile-cache quota.

use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};

use image::{ImageDecoder, ImageReader};
use serde::Deserialize;

use crate::Profile;
use crate::cache::{RawTileDecoder, TileData, TileDecoder, TileGrid};
use crate::decode::DecodeLimits;
use crate::display_color::DisplayColorPass;
use crate::histogram::{Histogram, histogram_tiles};
use crate::ingest::{INGEST_TILE_SIZE, SourceFingerprint};
use crate::inspect::{PixelGrid, downscale_rgba, sample_grid, sample_grid_from_overview};
use crate::render::Framebuffer;
use crate::stream::{RenderReport, StreamRenderer, StreamStats};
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

/// Validates `overview_file` as a purely relative, non-traversing path inside the
/// prepared directory (rejects absolute paths, `..`, `.` prefixes and backslashes).
fn confined_overview_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.len() > 1024 || raw.contains('\\') || raw.contains('\0') {
        return Err(format!("invalid overview_file in manifest: {raw:?}"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("overview_file must be relative: {raw:?}"));
    }
    let mut normal_parts = 0_usize;
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) if !part.is_empty() => normal_parts += 1,
            _ => {
                return Err(format!(
                    "overview_file must not traverse directories: {raw:?}"
                ));
            }
        }
    }
    if normal_parts == 0 {
        return Err(format!("overview_file has no file name: {raw:?}"));
    }
    Ok(path.to_path_buf())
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
        let grid = TileGrid::try_new(manifest.image_w, manifest.image_h, manifest.tile_size)?;
        let overview = if manifest.overview_file.is_empty() {
            None
        } else {
            if manifest.overview_w == 0 || manifest.overview_h == 0 {
                return Err(format!(
                    "overview dimensions must be non-zero, got {}x{}",
                    manifest.overview_w, manifest.overview_h
                )
                .into());
            }
            let relative = confined_overview_path(&manifest.overview_file)?;
            let overview_path = dir.join(&relative);
            // Also confine after symlink resolution so a symlinked overview cannot point outside `dir`.
            let canonical_dir = dir.canonicalize()?;
            let canonical_overview = overview_path.canonicalize().map_err(|err| {
                format!(
                    "overview {} cannot be opened: {err}",
                    overview_path.display()
                )
            })?;
            if !canonical_overview.starts_with(&canonical_dir) {
                return Err(format!(
                    "overview {} escapes the prepared directory",
                    manifest.overview_file
                )
                .into());
            }

            let limits = DecodeLimits::for_profile(Profile::Default);
            limits.check_dimensions(manifest.overview_w, manifest.overview_h)?;
            limits
                .check_alloc(u64::from(manifest.overview_w) * u64::from(manifest.overview_h) * 4)?;
            let mut reader = ImageReader::open(&canonical_overview)?.with_guessed_format()?;
            reader.limits(limits.image_limits());
            let decoder = reader.into_decoder()?;
            let (width, height) = decoder.dimensions();
            limits.check_dimensions(width, height)?;
            limits.check_alloc(decoder.total_bytes())?;
            if (width, height) != (manifest.overview_w, manifest.overview_h) {
                return Err(format!(
                    "overview is {width}x{height}, manifest says {}x{}",
                    manifest.overview_w, manifest.overview_h
                )
                .into());
            }
            let rgba = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
            Some(Overview {
                width,
                height,
                rgba: rgba.into_raw(),
            })
        };
        // `source_file` is an informational reference to the user's original file outside the
        // cache directory (ingest records its absolute path for EXIF/display). It is never
        // joined onto `dir` or used to locate tiles; only guard length and control characters.
        if manifest.source_file.len() > 4096 || manifest.source_file.chars().any(char::is_control) {
            return Err("manifest source_file contains invalid characters or is too long".into());
        }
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
            renderer: StreamRenderer::new(grid, RawTileDecoder::new(dir), quota_bytes)
                .with_background_prefetch(true),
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

    /// Sets the display colour pass (M3-09). A changed pass drops only derived tiles;
    /// raw tiles and the on-disk prepared cache stay colour-neutral and untouched.
    pub fn set_display_color_pass(&mut self, pass: DisplayColorPass) {
        self.renderer.set_color_pass(pass);
    }

    pub fn display_color_pass(&self) -> &DisplayColorPass {
        self.renderer.color_pass()
    }

    /// Number of derived display-transformed tiles resident for the active pass.
    pub fn derived_tile_count(&self) -> usize {
        self.renderer.derived_tile_count()
    }

    /// Bytes held by derived display-transformed tiles.
    pub fn derived_used_bytes(&self) -> usize {
        self.renderer.derived_used_bytes()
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
    ) -> RenderReport {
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
    ) -> RenderReport {
        let overview = self
            .overview
            .as_ref()
            .map(|o| (o.rgba.as_slice(), (o.width, o.height)));
        self.renderer
            .render_dirty(fb, viewport, scale_factor, overview)
    }

    /// Neighbour-ring tiles to decode off the UI thread for the given view (M1-30).
    pub fn prefetch_plan(
        &self,
        viewport: &Viewport,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
    ) -> Vec<(u32, u32)> {
        let overview_used = (self.renderer.force_overview()
            || viewport.zoom < crate::stream::OVERVIEW_ZOOM_THRESHOLD)
            && self.overview.is_some();
        self.renderer
            .prefetch_plan(viewport, fb_w, fb_h, scale_factor, overview_used)
    }

    pub fn background_prefetch(&self) -> bool {
        self.renderer.background_prefetch()
    }

    /// Decodes one tile from the prepared directory on the calling (background) thread.
    /// Only `PathBuf` + `TileGrid` are needed, so the shell can run this on its executor.
    pub fn decode_tile_for_prefetch(&self, tx: u32, ty: u32) -> io::Result<TileData> {
        RawTileDecoder::new(&self.dir).decode_tile(&self.grid, tx, ty)
    }

    /// Backfills a background-decoded tile into the bounded cache without repainting.
    /// Returns `false` when the tile is stale or invalid.
    pub fn backfill_prefetched_tile(&mut self, tx: u32, ty: u32, tile: TileData) -> bool {
        self.renderer.backfill_tile(tx, ty, tile)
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

    /// Samples the magnifier grid around source coordinate `(cx, cy)` (VIEW-02).
    ///
    /// Reads only the tiles covering the small window through the renderer's tile
    /// cache, so the tiles stay resident for the next frame and no full frame is
    /// allocated. While the image is still preview-only, or when the tiles cannot be
    /// read, the reduced overview is sampled instead (approximate pixels).
    pub fn sample_pixels(
        &mut self,
        cx: u32,
        cy: u32,
        side: u32,
        bounds: Option<crate::Region>,
    ) -> Result<PixelGrid, Box<dyn Error>> {
        let image_size = (self.grid.image_w, self.grid.image_h);
        let overview = self
            .overview
            .as_ref()
            .map(|o| (o.rgba.as_slice(), (o.width, o.height)));
        if self.preview_only || self.dir.as_os_str().is_empty() {
            let Some((rgba, size)) = overview else {
                return Err("image tiles are still being prepared".into());
            };
            return sample_grid_from_overview(rgba, size, image_size, cx, cy, side, bounds);
        }
        match sample_grid(&mut self.renderer.cache, cx, cy, side, bounds) {
            Ok(grid) => Ok(grid),
            Err(err) => match overview {
                Some((rgba, size)) => {
                    sample_grid_from_overview(rgba, size, image_size, cx, cy, side, bounds)
                        .map_err(|_| err)
                }
                None => Err(err),
            },
        }
    }

    /// Downscaled overview raster for the minimap (longest edge `max_edge`), or `None`
    /// when this image has no overview. Bounded by `max_edge² × 4` bytes.
    pub fn minimap_raster(&self, max_edge: u32) -> Option<(Vec<u8>, u32, u32)> {
        let overview = self.overview.as_ref()?;
        Some(downscale_rgba(
            &overview.rgba,
            overview.width,
            overview.height,
            max_edge,
        ))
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
        let stats = image.render(&mut fb, &viewport, 1.0);
        assert!(stats.overview_used);
        assert_eq!(fb.pixel(200, 150), Some([0, 200, 0, 255]));

        // 1:1: the visible tiles come from the raw tile files.
        let mut fb = Framebuffer::new(512, 512);
        let mut viewport = Viewport::new(1024, 1024);
        viewport.zoom = 1.0;
        viewport.center_x = 256.0;
        viewport.center_y = 256.0;
        let stats = image.render(&mut fb, &viewport, 1.0);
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

        image.render_dirty(&mut fb, &viewport, 1.0);
        assert_eq!(
            fb.take_dirty_rect(),
            crate::viewport::PixelRect::full(fb_w, fb_h)
        );

        // Idle frame: no tile is drawn and nothing is marked for upload.
        let stats = image.render_dirty(&mut fb, &viewport, 1.0);
        assert_eq!(stats.drawn_tiles, 0);
        assert_eq!(fb.dirty_rect(), None);

        // Pan: the framebuffer scrolls in place; the newly exposed 10 px letterbox strip
        // is cleared without blitting any tile (M1-30), and the columns stay untouched.
        let mut moved = viewport;
        moved.center_x += 10.0;
        let stats = image.render_dirty(&mut fb, &moved, 1.0);
        assert_eq!(stats.drawn_tiles, 0);
        let dirty = fb.take_dirty_rect().expect("pan dirties a region");
        assert!(dirty.width() < fb_w, "letterbox columns stay clean");
        assert_eq!((dirty.y0, dirty.y1), (0, fb_h));

        // Partial repaint matches a fresh full render pixel for pixel.
        let mut fresh = PreparedImage::open(&dir, 4 * 1024 * 1024).unwrap();
        let mut full_fb = Framebuffer::new(fb_w, fb_h);
        fresh.render(&mut full_fb, &moved, 1.0);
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

    fn edit_manifest(dir: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
        let path = dir.join("manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        edit(&mut value);
        std::fs::write(path, value.to_string()).unwrap();
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// Minimal PNG header advertising `width x height` without any pixel payload:
    /// limit checks must reject it before decoding/allocating pixels.
    fn write_png_header_only(path: &Path, width: u32, height: u32) {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&13_u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn prepared_manifest_rejects_zero_huge_and_overflow_dimensions() {
        for (tag, field, value) in [
            ("zero-w", "image_w", serde_json::json!(0)),
            ("zero-h", "image_h", serde_json::json!(0)),
            ("u32max-w", "image_w", serde_json::json!(u32::MAX)),
            ("u32max-h", "image_h", serde_json::json!(4_294_967_000_u32)),
            ("zero-tile", "tile_size", serde_json::json!(0)),
            (
                "huge-tile",
                "tile_size",
                serde_json::json!(4_000_000_000_u32),
            ),
        ] {
            let dir = prepared_fixture(tag);
            edit_manifest(&dir, |m| m[field] = value.clone());
            assert!(
                PreparedImage::open(&dir, 4 * 1024 * 1024).is_err(),
                "{field}={value} must fail"
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }

        // Tile-count DoS: 32768x32768 with tile_size 1 asks for >1 billion tiles.
        let dir = prepared_fixture("tile-dos");
        edit_manifest(&dir, |m| {
            m["image_w"] = serde_json::json!(32_768);
            m["image_h"] = serde_json::json!(32_768);
            m["tile_size"] = serde_json::json!(1);
        });
        assert!(PreparedImage::open(&dir, 4 * 1024 * 1024).is_err());
        std::fs::remove_dir_all(&dir).unwrap();

        // Oversized manifest overview dimensions are rejected before file decode.
        let dir = prepared_fixture("ov-dims");
        edit_manifest(&dir, |m| m["overview_w"] = serde_json::json!(40_000));
        assert!(PreparedImage::open(&dir, 4 * 1024 * 1024).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepared_overview_rejects_traversal_absolute_paths_and_symlink_escape() {
        let parent = temp_dir("ov-escape-parent");
        let outside_png = parent.join("outside.png");
        image::RgbImage::from_pixel(64, 48, image::Rgb([255, 0, 0]))
            .save(&outside_png)
            .unwrap();

        // 1. ../ traversal pointing at a real readable PNG outside the prepared dir.
        let dir = parent.join("prepared");
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "../outside.png",
            "..\\outside.png",
            "./overview.png",
            "/etc/passwd",
        ] {
            edit_manifest_for_dir(&dir, name);
            assert!(
                PreparedImage::open(&dir, 4 * 1024 * 1024).is_err(),
                "overview_file {name} must be rejected"
            );
        }

        // Absolute path pointing to a valid PNG is also rejected.
        edit_manifest(&dir, |m| {
            m["overview_file"] = serde_json::json!(outside_png.to_string_lossy());
        });
        assert!(PreparedImage::open(&dir, 4 * 1024 * 1024).is_err());

        // Symlink inside the directory pointing outside is caught by canonicalization.
        #[cfg(unix)]
        {
            let link = dir.join("linked.png");
            std::os::unix::fs::symlink(&outside_png, &link).unwrap();
            edit_manifest(&dir, |m| {
                m["overview_file"] = serde_json::json!("linked.png")
            });
            assert!(PreparedImage::open(&dir, 4 * 1024 * 1024).is_err());
        }

        std::fs::remove_dir_all(&parent).unwrap();
    }

    fn edit_manifest_for_dir(dir: &Path, overview_file: &str) {
        let manifest = serde_json::json!({
            "image_w": 1024,
            "image_h": 1024,
            "tile_size": 512,
            "overview_w": 64,
            "overview_h": 48,
            "overview_file": overview_file,
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    }

    #[test]
    fn prepared_overview_with_hostile_png_header_is_rejected_before_pixel_allocation() {
        let dir = prepared_fixture("ov-bomb");
        // Manifest claims normal 64x48 so dimension check passes, but the PNG header itself
        // advertises a 60000x60000 image that exceeds DecodeLimits::max_width/max_height.
        write_png_header_only(&dir.join("overview.png"), 60_000, 60_000);
        assert!(PreparedImage::open(&dir, 4 * 1024 * 1024).is_err());

        // Header dimensions within max_dimension but over max_alloc_bytes on low-memory limits:
        // verify DecodeLimits pre-allocation check via check_alloc directly as well.
        let limits = DecodeLimits::for_profile(Profile::Default);
        assert!(limits.check_alloc(u64::MAX).is_err());
        assert!(limits.check_alloc(limits.max_alloc_bytes).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
