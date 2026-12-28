//! On-demand ingest pipeline: turn any supported image into cached prepared tiles.
//!
//! The viewer never decodes a full large image into memory. [`ingest_first_frame`] reads
//! the header, fingerprints the source and either reuses a cached entry or decodes a
//! reduced preview for the first frame. [`IngestCache::prepare`] then streams the source
//! through [`RowStream`] (bounded band scratch under the profile quota) into 512 px raw
//! RGBA tiles plus an overview PNG, writes `manifest.json` atomically and opens the result
//! as a [`PreparedImage`].
//!
//! Entries live under the user cache directory (or `PEEKABOO_CACHE_DIR`) and are keyed by
//! the source fingerprint (content hash + size + mtime + dimensions). The source file is
//! only ever opened for reading.

use std::error::Error;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::decode::{DecodeLimits, decode_limited, inspect_limited};
use crate::prepared::PreparedImage;
use crate::quota::QuotaManager;
use crate::streaming::RowStream;
use crate::thumb::{ThumbnailImage, thumbnail_rgba};
use crate::{Budget, ImageInfo, Profile};

/// Tile edge written by the ingest pipeline (raw RGBA, same layout as prepared tiles).
pub const INGEST_TILE_SIZE: u32 = 512;
/// Longest edge of the reduced preview used for the first frame.
pub const PREVIEW_MAX_EDGE: u32 = 1024;
/// Default cap for the on-disk ingest cache (1 GiB, least-recently-used eviction).
pub const DEFAULT_CACHE_MAX_BYTES: u64 = crate::cache_policy::DEFAULT_TILES_CAP_BYTES;
/// Manifest schema version written by this pipeline. Bumped to 2 for EXIF
/// orientation normalisation (M1-20) so pre-normalisation cached tiles are never reused.
const CACHE_SCHEMA: u32 = 2;

/// Fingerprint of a source image: metadata plus a content hash of the whole file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFingerprint {
    pub size: u64,
    pub mtime_ns: u64,
    /// 16 lowercase hex digits of the FNV-1a 64-bit hash of the file contents.
    pub content_hash: String,
}

impl SourceFingerprint {
    /// Reads metadata and hashes the file contents (streamed in 64 KiB chunks).
    pub fn of(path: &Path) -> io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        let mtime_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        let content_hash = format!("{:016x}", fnv1a_file(path)?);
        Ok(Self {
            size: metadata.len(),
            mtime_ns,
            content_hash,
        })
    }

    /// Cache directory name for this fingerprint and image dimensions.
    pub fn cache_key(&self, info: &ImageInfo) -> String {
        format!(
            "v{CACHE_SCHEMA}-{}-{:x}-{:x}-{}x{}",
            self.content_hash, self.size, self.mtime_ns, info.width, info.height
        )
    }
}

fn fnv1a_file(path: &Path) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut buffer = [0_u8; 64 * 1024];
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        for &byte in &buffer[..read] {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Ok(hash)
}

/// Resolves the cache root: `PEEKABOO_CACHE_DIR`, else the OS user cache directory.
pub fn default_cache_root() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(dir) = std::env::var_os("PEEKABOO_CACHE_DIR")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Caches")
            .join("Peekaboo"));
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(local).join("Peekaboo").join("cache"));
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("peekaboo"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        return Ok(PathBuf::from(home).join(".cache").join("peekaboo"));
    }
    Err("cannot determine a user cache directory; set PEEKABOO_CACHE_DIR".into())
}

/// Report returned by [`IngestCache::evict`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CacheEviction {
    pub removed: usize,
    pub freed_bytes: u64,
    pub removed_keys: Vec<String>,
}

/// On-disk cache of prepared entries with least-recently-used eviction.
#[derive(Debug, Clone)]
pub struct IngestCache {
    root: PathBuf,
    max_bytes: u64,
    ephemeral: bool,
}

impl IngestCache {
    /// Cache rooted at `root` (created on demand) with the default 1 GiB cap.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_bytes: crate::cache_policy::CacheBudgets::from_env().tiles_bytes,
            ephemeral: false,
        }
    }

    /// Cache at the platform user cache directory (or `PEEKABOO_CACHE_DIR`).
    pub fn default_location() -> Result<Self, Box<dyn Error>> {
        Ok(Self::new(default_cache_root()?))
    }

    /// Session-only cache in the OS temp directory; call [`IngestCache::remove_ephemeral`]
    /// when done (the GUI shell does this on exit).
    pub fn ephemeral() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("peekaboo-cache-{}-{stamp}", std::process::id()));
        Self {
            root,
            max_bytes: crate::cache_policy::CacheBudgets::from_env().tiles_bytes,
            ephemeral: true,
        }
    }

    /// Overrides the byte cap used by [`IngestCache::evict`].
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn is_ephemeral(&self) -> bool {
        self.ephemeral
    }

    /// Removes the cache directory when this is an ephemeral cache; no-op otherwise.
    pub fn remove_ephemeral(&self) -> io::Result<()> {
        if self.ephemeral && self.root.exists() {
            std::fs::remove_dir_all(&self.root)?;
        }
        Ok(())
    }

    /// Directory for a cache key.
    pub fn entry_dir(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    /// Opens a cached entry when its manifest fingerprint matches; touches it for LRU.
    pub fn open_cached(
        &self,
        key: &str,
        fingerprint: &SourceFingerprint,
        quota_bytes: usize,
    ) -> Option<PreparedImage> {
        let dir = self.entry_dir(key);
        let prepared = PreparedImage::open(&dir, quota_bytes).ok()?;
        if prepared.source_fingerprint() != Some(fingerprint) {
            return None;
        }
        let _ = touch_entry(&dir);
        Some(prepared)
    }

    /// Streams `path` into a new cache entry (or reuses an existing valid one), writes the
    /// manifest atomically and evicts least-recently-used entries over the byte cap.
    pub fn prepare(
        &self,
        path: &Path,
        info: &ImageInfo,
        fingerprint: &SourceFingerprint,
        preview: Option<&ThumbnailImage>,
        profile: Profile,
    ) -> Result<PreparedImage, Box<dyn Error>> {
        let quota_bytes = Budget::for_profile(profile).tile_cache_mb as usize * 1024 * 1024;
        let key = fingerprint.cache_key(info);
        if let Some(prepared) = self.open_cached(&key, fingerprint, quota_bytes) {
            return Ok(prepared);
        }
        std::fs::create_dir_all(&self.root)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp_dir = self.root.join(format!(".tmp-{key}-{stamp}"));
        std::fs::create_dir_all(&temp_dir)?;
        let written = write_prepared_entry(&temp_dir, path, info, fingerprint, preview, profile);
        if let Err(err) = written {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(err);
        }
        let final_dir = self.entry_dir(&key);
        if final_dir.exists() {
            let _ = std::fs::remove_dir_all(&final_dir);
        }
        if let Err(err) = std::fs::rename(&temp_dir, &final_dir) {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(format!(
                "cannot publish cache entry '{}': {err}",
                final_dir.display()
            )
            .into());
        }
        let _ = touch_entry(&final_dir);
        let prepared = PreparedImage::open(&final_dir, quota_bytes)?;
        let _ = crate::cache_policy::enforce_tiles_budget(
            &self.root,
            self.max_bytes,
            crate::cache_policy::CacheBudgets::from_env().tile_ttl_secs,
            SystemTime::now(),
            Some(&key),
        );
        Ok(prepared)
    }

    /// Removes least-recently-used entries until the cache fits `max_bytes`.
    /// `keep_key` (normally the entry just written) is never evicted.
    pub fn evict(&self, keep_key: Option<&str>) -> Result<CacheEviction, Box<dyn Error>> {
        if !self.root.exists() {
            return Ok(CacheEviction::default());
        }
        let mut entries: Vec<(PathBuf, String, u64, SystemTime)> = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let size = directory_bytes(&path);
            let last_used = entry_last_used(&path);
            entries.push((path, name, size, last_used));
        }
        let total: u64 = entries.iter().map(|(_, _, size, _)| *size).sum();
        if total <= self.max_bytes {
            return Ok(CacheEviction::default());
        }
        entries.sort_by_key(|(_, _, _, last_used)| *last_used);
        let mut report = CacheEviction::default();
        for (path, name, size, _) in entries {
            if total - report.freed_bytes <= self.max_bytes {
                break;
            }
            if Some(name.as_str()) == keep_key {
                continue;
            }
            std::fs::remove_dir_all(&path)?;
            report.removed += 1;
            report.freed_bytes += size;
            report.removed_keys.push(name);
        }
        Ok(report)
    }

    /// Deletes every cached entry; returns the number of bytes freed.
    pub fn clear(&self) -> Result<u64, Box<dyn Error>> {
        if !self.root.exists() {
            return Ok(0);
        }
        let mut freed = 0;
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                freed += directory_bytes(&path);
                std::fs::remove_dir_all(&path)?;
            } else {
                freed += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                std::fs::remove_file(&path)?;
            }
        }
        Ok(freed)
    }
}

/// Result of the first, latency-sensitive open phase.
pub enum IngestFirstFrame {
    /// A valid cache entry was reused; no decode was needed.
    Cached {
        info: ImageInfo,
        prepared: Box<PreparedImage>,
    },
    /// Cache miss: a reduced preview is ready and tiles can be prepared next.
    Preview {
        info: ImageInfo,
        fingerprint: SourceFingerprint,
        preview: ThumbnailImage,
    },
}

/// Opens `path` far enough to show a first frame: header inspect + fingerprint, then
/// either the cached [`PreparedImage`] or a reduced preview. The source is never written.
pub fn ingest_first_frame(
    path: &Path,
    cache: &IngestCache,
    profile: Profile,
) -> Result<IngestFirstFrame, Box<dyn Error>> {
    ingest_first_frame_with_preview(path, cache, profile, None)
}

/// Same as [`ingest_first_frame`], but reuses a prefetched L1 reduced preview when the
/// ingest disk cache misses, skipping the preview decode entirely (M1-34). The caller
/// must have decoded `cached_preview` for the same path at `PREVIEW_MAX_EDGE`.
pub fn ingest_first_frame_with_preview(
    path: &Path,
    cache: &IngestCache,
    profile: Profile,
    cached_preview: Option<ThumbnailImage>,
) -> Result<IngestFirstFrame, Box<dyn Error>> {
    let limits = DecodeLimits::for_profile(profile);
    let info = inspect_limited(path, limits)?;
    let fingerprint = SourceFingerprint::of(path)?;
    let quota_bytes = Budget::for_profile(profile).tile_cache_mb as usize * 1024 * 1024;
    let key = fingerprint.cache_key(&info);
    if let Some(prepared) = cache.open_cached(&key, &fingerprint, quota_bytes) {
        return Ok(IngestFirstFrame::Cached {
            info,
            prepared: Box::new(prepared),
        });
    }
    let preview = match cached_preview {
        Some(preview) => preview,
        None => thumbnail_rgba(path, PREVIEW_MAX_EDGE, limits)?,
    };
    Ok(IngestFirstFrame::Preview {
        info,
        fingerprint,
        preview,
    })
}

/// Synchronous convenience: first frame plus tile preparation (used by tests and the CLI).
pub fn ingest_image(
    path: &Path,
    cache: &IngestCache,
    profile: Profile,
) -> Result<PreparedImage, Box<dyn Error>> {
    match ingest_first_frame(path, cache, profile)? {
        IngestFirstFrame::Cached { prepared, .. } => Ok(*prepared),
        IngestFirstFrame::Preview {
            info,
            fingerprint,
            preview,
        } => cache.prepare(path, &info, &fingerprint, Some(&preview), profile),
    }
}

fn write_prepared_entry(
    dir: &Path,
    path: &Path,
    info: &ImageInfo,
    fingerprint: &SourceFingerprint,
    preview: Option<&ThumbnailImage>,
    profile: Profile,
) -> Result<(), Box<dyn Error>> {
    let limits = DecodeLimits::for_profile(profile);
    let preview_owned;
    let preview = match preview {
        Some(preview) => preview,
        None => {
            preview_owned = thumbnail_rgba(path, PREVIEW_MAX_EDGE, limits)?;
            &preview_owned
        }
    };
    let overview = image::RgbaImage::from_raw(preview.width, preview.height, preview.rgba.clone())
        .ok_or("preview dimensions do not match its pixel buffer")?;
    overview.save(dir.join("overview.png"))?;

    write_tiles(path, info, dir, profile)?;

    let manifest = serde_json::json!({
        "schema": CACHE_SCHEMA,
        "image_w": info.width,
        "image_h": info.height,
        "tile_size": INGEST_TILE_SIZE,
        "overview_w": preview.width,
        "overview_h": preview.height,
        "overview_file": "overview.png",
        "source_file": path.display().to_string(),
        "source_size": fingerprint.size,
        "source_mtime_ns": fingerprint.mtime_ns,
        "content_hash": fingerprint.content_hash,
        "cache_key": fingerprint.cache_key(info),
    });
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest)? + "\n",
    )?;
    Ok(())
}

/// Streams rows into `tile_{tx}_{ty}.rgba` files. At most one tile row (`nx` files) is
/// open at a time, so memory stays bounded regardless of image dimensions.
fn write_tiles(
    path: &Path,
    info: &ImageInfo,
    dir: &Path,
    profile: Profile,
) -> Result<(), Box<dyn Error>> {
    let limits = DecodeLimits::for_profile(profile);
    let quota = QuotaManager::new(profile);
    let mut writer = TileRowWriter::new(dir, info.width, info.height, INGEST_TILE_SIZE)?;
    if let Some(mut stream) = RowStream::open(path, limits, &quota)? {
        if (stream.width(), stream.height()) != (info.width, info.height) {
            return Err(format!(
                "stream decoded {}x{}, header said {}x{}",
                stream.width(),
                stream.height(),
                info.width,
                info.height
            )
            .into());
        }
        let row_bytes = stream.width() as usize * 4;
        while let Some(band) = stream.next_band()? {
            writer.write_rows(band, row_bytes)?;
        }
    } else {
        // Progressive JPEG / interlaced PNG: full decode under the same bounded limits.
        let image = decode_limited(path, limits)?;
        let rgba = image.to_rgba8();
        writer.write_rows(rgba.as_raw(), info.width as usize * 4)?;
    }
    writer.finish()?;
    Ok(())
}

struct TileRowWriter {
    dir: PathBuf,
    image_w: u32,
    image_h: u32,
    tile_size: u32,
    nx: u32,
    row: u32,
    current_ty: Option<u32>,
    files: Vec<BufWriter<File>>,
}

impl TileRowWriter {
    fn new(dir: &Path, image_w: u32, image_h: u32, tile_size: u32) -> io::Result<Self> {
        let nx = image_w.div_ceil(tile_size).max(1);
        Ok(Self {
            dir: dir.to_path_buf(),
            image_w,
            image_h,
            tile_size,
            nx,
            row: 0,
            current_ty: None,
            files: Vec::new(),
        })
    }

    fn write_rows(&mut self, pixels: &[u8], row_bytes: usize) -> Result<(), Box<dyn Error>> {
        if row_bytes == 0 {
            return Err("tile writer received a zero-width row".into());
        }
        let rows = pixels.len() / row_bytes;
        for r in 0..rows {
            let y = self.row;
            if y >= self.image_h {
                return Err(format!(
                    "decode stream produced more than the declared {} rows",
                    self.image_h
                )
                .into());
            }
            let ty = y / self.tile_size;
            if self.current_ty != Some(ty) {
                self.finish_tile_row()?;
                self.open_tile_row(ty)?;
            }
            let src_row = &pixels[r * row_bytes..(r + 1) * row_bytes];
            for tx in 0..self.nx {
                let x0 = tx * self.tile_size;
                let width = (self.image_w - x0).min(self.tile_size) as usize;
                let start = x0 as usize * 4;
                self.files[tx as usize].write_all(&src_row[start..start + width * 4])?;
            }
            self.row += 1;
        }
        Ok(())
    }

    fn open_tile_row(&mut self, ty: u32) -> io::Result<()> {
        self.files.clear();
        for tx in 0..self.nx {
            let file = File::create(self.dir.join(format!("tile_{tx}_{ty}.rgba")))?;
            self.files.push(BufWriter::with_capacity(64 * 1024, file));
        }
        self.current_ty = Some(ty);
        Ok(())
    }

    fn finish_tile_row(&mut self) -> io::Result<()> {
        for writer in &mut self.files {
            writer.flush()?;
        }
        self.files.clear();
        Ok(())
    }

    fn finish(mut self) -> Result<(), Box<dyn Error>> {
        self.finish_tile_row()?;
        if self.row != self.image_h {
            return Err(format!(
                "decode stream ended at row {} of {}",
                self.row, self.image_h
            )
            .into());
        }
        Ok(())
    }
}

fn touch_entry(dir: &Path) -> io::Result<()> {
    let file = File::create(dir.join("used"))?;
    // File::create uses the kernel's coarse clock for existing files, which can
    // leave mtime unchanged within one clock tick; set SystemTime::now() explicitly.
    file.set_modified(SystemTime::now())
}

pub(crate) fn entry_last_used(dir: &Path) -> SystemTime {
    let used = dir.join("used");
    if let Ok(when) = std::fs::metadata(&used).and_then(|meta| meta.modified()) {
        return when;
    }
    // Without an explicit `used` marker (for example a synthetic test entry), fall back
    // to the most recent mtime among descendant files; the directory's own mtime is its
    // creation time and would mask the age of the files inside.
    fn newest_descendant(path: &Path) -> Option<SystemTime> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.is_dir() {
            let mut latest = None;
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    if let Some(when) = newest_descendant(&entry.path()) {
                        latest = Some(latest.map_or(when, |cur: SystemTime| cur.max(when)));
                    }
                }
            }
            latest
        } else {
            meta.modified().ok()
        }
    }
    newest_descendant(dir)
        .or_else(|| std::fs::metadata(dir).and_then(|meta| meta.modified()).ok())
        .unwrap_or(UNIX_EPOCH)
}

pub(crate) fn directory_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    total += directory_bytes(&entry.path());
                } else {
                    total += meta.len();
                }
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThumbnailStrip;
    use crate::render::Framebuffer;
    use crate::viewport::Viewport;
    use std::time::Duration;

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-ingest-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn close_to_red(pixel: [u8; 4]) -> bool {
        pixel[3] == 255
            && (pixel[0] as i16 - 220).abs() <= 4
            && (pixel[1] as i16 - 40).abs() <= 4
            && (pixel[2] as i16 - 40).abs() <= 4
    }

    fn write_test_jpeg(path: &Path, width: u32, height: u32) {
        let mut image = image::RgbImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            let quadrant = (x >= width / 2) as u8 + 2 * (y >= height / 2) as u8;
            *pixel = match quadrant {
                0 => image::Rgb([220, 40, 40]),
                1 => image::Rgb([40, 200, 40]),
                2 => image::Rgb([40, 40, 220]),
                _ => image::Rgb([220, 200, 40]),
            };
        }
        image.save(path).unwrap();
    }

    #[test]
    fn ingest_jpeg_streams_tiles_and_reuses_the_cache_without_touching_the_source() {
        let root = temp_dir("cache");
        let source_dir = temp_dir("source");
        let source = source_dir.join("photo.jpg");
        write_test_jpeg(&source, 700, 520);
        let before_bytes = std::fs::read(&source).unwrap();
        let before_mtime = std::fs::metadata(&source).unwrap().modified().unwrap();
        let cache = IngestCache::new(&root);

        let mut prepared = ingest_image(&source, &cache, Profile::Default).unwrap();
        assert_eq!(prepared.grid(), crate::TileGrid::new(700, 520, 512));
        assert!(!prepared.is_preview_only());
        assert!(prepared.source_fingerprint().is_some());
        let key = prepared
            .source_fingerprint()
            .unwrap()
            .cache_key(&crate::inspect_limited(&source, DecodeLimits::default()).unwrap());
        let entry = root.join(&key);
        assert!(entry.join("manifest.json").is_file());
        assert!(entry.join("overview.png").is_file());
        assert!(entry.join("tile_0_0.rgba").is_file());
        assert!(entry.join("tile_1_0.rgba").is_file());
        assert!(entry.join("tile_0_1.rgba").is_file());
        assert!(entry.join("tile_1_1.rgba").is_file());

        // Renders at 1:1 from the generated tiles.
        let mut fb = Framebuffer::new(700, 520);
        let mut viewport = Viewport::new(700, 520);
        viewport.zoom = 1.0;
        viewport.center_x = 350.0;
        viewport.center_y = 260.0;
        prepared.render(&mut fb, &viewport, 1.0);
        let left = fb.pixel(100, 100).unwrap();
        let right = fb.pixel(600, 100).unwrap();
        assert!(left[0] > 150 && right[1] > 150, "{left:?} {right:?}");

        // Source is untouched.
        assert_eq!(std::fs::read(&source).unwrap(), before_bytes);
        assert_eq!(
            std::fs::metadata(&source).unwrap().modified().unwrap(),
            before_mtime
        );

        // Second open hits the cache (no preview phase needed).
        match ingest_first_frame(&source, &cache, Profile::Default).unwrap() {
            IngestFirstFrame::Cached { info, prepared } => {
                assert_eq!((info.width, info.height), (700, 520));
                assert_eq!(prepared.grid(), crate::TileGrid::new(700, 520, 512));
            }
            IngestFirstFrame::Preview { .. } => panic!("expected a cache hit"),
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn ingest_invalidates_the_cache_when_content_or_mtime_changes() {
        let root = temp_dir("invalidate");
        let source_dir = temp_dir("source-invalidate");
        let source = source_dir.join("photo.jpg");
        write_test_jpeg(&source, 320, 240);
        let cache = IngestCache::new(&root);
        ingest_image(&source, &cache, Profile::Default).unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

        std::thread::sleep(Duration::from_millis(20));
        // Same bytes, new mtime: the fingerprint changes, so a new entry is prepared.
        std::fs::write(&source, std::fs::read(&source).unwrap()).unwrap();
        match ingest_first_frame(&source, &cache, Profile::Default).unwrap() {
            IngestFirstFrame::Preview { .. } => {}
            IngestFirstFrame::Cached { .. } => panic!("mtime change must invalidate"),
        }
        ingest_image(&source, &cache, Profile::Default).unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);

        // Different content produces another key and invalidates again.
        std::thread::sleep(Duration::from_millis(20));
        write_test_jpeg(&source, 200, 200);
        match ingest_first_frame(&source, &cache, Profile::Default).unwrap() {
            IngestFirstFrame::Preview { .. } => {}
            IngestFirstFrame::Cached { .. } => panic!("content change must invalidate"),
        }

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn ingest_streams_images_larger_than_the_decode_buffer_limit() {
        let root = temp_dir("stream");
        let source_dir = temp_dir("source-stream");
        let source = source_dir.join("large.jpg");
        // 3600x2400 RGB is 25.9 MB, above the default 24 MB decode buffer limit.
        write_test_jpeg(&source, 3600, 2400);
        assert!(
            decode_limited(&source, DecodeLimits::for_profile(Profile::Default)).is_err(),
            "full decode should exceed the default buffer budget"
        );
        let cache = IngestCache::new(&root);
        let prepared = ingest_image(&source, &cache, Profile::Default).unwrap();
        assert_eq!(prepared.grid().tile_count_x(), 8);
        assert_eq!(prepared.grid().tile_count_y(), 5);
        let entry = root.join(
            prepared
                .source_fingerprint()
                .unwrap()
                .cache_key(&crate::inspect_limited(&source, DecodeLimits::default()).unwrap()),
        );
        assert!(entry.join("tile_7_4.rgba").is_file());
        assert!(entry.join("tile_0_0.rgba").is_file());

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn cache_evicts_least_recently_used_entries_over_the_cap() {
        let root = temp_dir("evict");
        let source_dir = temp_dir("source-evict");
        let first = source_dir.join("first.jpg");
        let second = source_dir.join("second.jpg");
        // Distinct dimensions so content hashes differ even on coarse-mtime filesystems.
        write_test_jpeg(&first, 64, 64);
        write_test_jpeg(&second, 80, 48);

        let probe_cache = IngestCache::new(&root);
        let prepared = ingest_image(&first, &probe_cache, Profile::Default).unwrap();
        let first_key = prepared
            .source_fingerprint()
            .unwrap()
            .cache_key(&crate::inspect_limited(&first, DecodeLimits::default()).unwrap());
        let entry_size = directory_bytes(&root.join(&first_key));
        assert!(entry_size > 0);
        std::fs::remove_dir_all(&root).unwrap();

        let cache = IngestCache::new(&root).with_max_bytes(entry_size + entry_size / 2);
        ingest_image(&first, &cache, Profile::Default).unwrap();
        // Pin the first entry's last-used marker strictly in the past so LRU order
        // is deterministic on filesystems with coarse mtime granularity.
        File::options()
            .write(true)
            .open(cache.entry_dir(&first_key).join("used"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        let _prepared = ingest_image(&second, &cache, Profile::Default).unwrap();
        let remaining: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            remaining.len(),
            1,
            "only the newest entry stays: {remaining:?}"
        );
        assert!(!remaining.contains(&first_key));

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn preview_first_frame_renders_before_tiles_and_refines_afterwards() {
        let root = temp_dir("preview");
        let source_dir = temp_dir("source-preview");
        let source = source_dir.join("photo.jpg");
        write_test_jpeg(&source, 640, 480);
        let cache = IngestCache::new(&root);
        let (info, fingerprint, preview) =
            match ingest_first_frame(&source, &cache, Profile::Default).unwrap() {
                IngestFirstFrame::Preview {
                    info,
                    fingerprint,
                    preview,
                } => (info, fingerprint, preview),
                IngestFirstFrame::Cached { .. } => panic!("expected a cache miss"),
            };
        assert!(preview.width <= PREVIEW_MAX_EDGE && preview.height <= PREVIEW_MAX_EDGE);

        // Preview-only image draws at 1:1 even though no tiles exist yet.
        let mut image = PreparedImage::preview(&info, preview.clone(), 4 * 1024 * 1024);
        assert!(image.is_preview_only());
        let mut fb = Framebuffer::new(640, 480);
        let mut viewport = Viewport::new(640, 480);
        viewport.zoom = 1.0;
        viewport.center_x = 320.0;
        viewport.center_y = 240.0;
        let stats = image.render_dirty(&mut fb, &viewport, 1.0);
        assert!(stats.overview_used);
        let preview_pixel = fb.pixel(100, 100).unwrap();
        assert!(close_to_red(preview_pixel), "{preview_pixel:?}");
        assert!(image.histogram(1).is_err());

        // Tiles finish and the image refines to full resolution.
        let prepared = cache
            .prepare(
                &source,
                &info,
                &fingerprint,
                Some(&preview),
                Profile::Default,
            )
            .unwrap();
        assert!(!prepared.is_preview_only());
        let mut refined = prepared;
        let mut fb = Framebuffer::new(640, 480);
        refined.render(&mut fb, &viewport, 1.0);
        let tile_pixel = fb.pixel(100, 100).unwrap();
        assert!(close_to_red(tile_pixel), "{tile_pixel:?}");

        // The folder strip still lists the source after ingest.
        let strip = ThumbnailStrip::open(&source_dir, 72, 1024 * 1024).unwrap();
        assert_eq!(strip.names(), &["photo.jpg"]);

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn ephemeral_cache_removes_its_root() {
        let cache = IngestCache::ephemeral();
        assert!(cache.is_ephemeral());
        assert!(cache.root().starts_with(std::env::temp_dir()));
        let source_dir = temp_dir("source-ephemeral");
        let source = source_dir.join("photo.jpg");
        write_test_jpeg(&source, 64, 64);
        ingest_image(&source, &cache, Profile::Lean).unwrap();
        assert!(cache.root().exists());
        cache.remove_ephemeral().unwrap();
        assert!(!cache.root().exists());
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn clear_removes_all_entries_and_reports_freed_bytes() {
        let root = temp_dir("clear");
        let source_dir = temp_dir("source-clear");
        let source = source_dir.join("photo.jpg");
        write_test_jpeg(&source, 64, 64);
        let cache = IngestCache::new(&root);
        ingest_image(&source, &cache, Profile::Default).unwrap();
        let freed = cache.clear().unwrap();
        assert!(freed > 0);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn fingerprint_changes_with_content_and_cache_key_includes_dimensions() {
        let dir = temp_dir("fingerprint");
        let path = dir.join("a.bin");
        std::fs::write(&path, b"hello").unwrap();
        let first = SourceFingerprint::of(&path).unwrap();
        assert_eq!(first.content_hash.len(), 16);
        assert_eq!(first.size, 5);
        let info = ImageInfo {
            path: path.display().to_string(),
            format: "JPEG".to_string(),
            width: 100,
            height: 50,
            color_type: "Rgb8".to_string(),
            bytes: 5,
        };
        assert!(first.cache_key(&info).contains("-100x50"));
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, b"world").unwrap();
        let second = SourceFingerprint::of(&path).unwrap();
        assert_ne!(first.content_hash, second.content_hash);
        assert_ne!(first, second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exif_orientation_produces_upright_preview_tiles_and_cache() {
        let root = temp_dir("orientation");
        let source_dir = temp_dir("source-orientation");
        let cache = IngestCache::new(&root);
        for value in 2..=8_u8 {
            let source = source_dir.join(format!("o{value}.jpg"));
            crate::test_support::write_oriented_jpeg(&source, 64, 48, value);
            let (ew, eh) = crate::test_support::oriented_dims(64, 48, value);
            let expected = crate::test_support::expected_quadrants(value);

            let (info, preview) =
                match ingest_first_frame(&source, &cache, Profile::Default).unwrap() {
                    IngestFirstFrame::Preview { info, preview, .. } => (info, preview),
                    IngestFirstFrame::Cached { .. } => panic!("fresh source must miss cache"),
                };
            assert_eq!((info.width, info.height), (ew, eh), "orientation {value}");
            assert_eq!(
                (preview.width, preview.height),
                (ew, eh),
                "orientation {value}"
            );
            let at = |x: u32, y: u32| {
                let i = ((y * preview.width + x) * 4) as usize;
                [preview.rgba[i], preview.rgba[i + 1], preview.rgba[i + 2]]
            };
            for (qx, qy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let x = if qx == 0 { ew / 4 } else { ew * 3 / 4 };
                let y = if qy == 0 { eh / 4 } else { eh * 3 / 4 };
                let got = at(x, y);
                let want = expected.get_pixel(qx, qy).0;
                assert!(
                    got.iter()
                        .zip(want.iter())
                        .all(|(a, b)| a.abs_diff(*b) <= 45),
                    "orientation {value} preview quadrant ({qx},{qy}): got {got:?}, want {want:?}"
                );
            }

            let mut prepared = ingest_image(&source, &cache, Profile::Default).unwrap();
            assert_eq!(
                prepared.grid(),
                crate::TileGrid::new(ew, eh, 512),
                "orientation {value}"
            );
            let mut fb = Framebuffer::new(ew, eh);
            let mut viewport = Viewport::new(ew, eh);
            viewport.zoom = 1.0;
            viewport.center_x = ew as f32 / 2.0;
            viewport.center_y = eh as f32 / 2.0;
            prepared.render(&mut fb, &viewport, 1.0);
            for (qx, qy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let x = if qx == 0 { ew / 4 } else { ew * 3 / 4 };
                let y = if qy == 0 { eh / 4 } else { eh * 3 / 4 };
                let got = fb.pixel(x, y).unwrap();
                let want = expected.get_pixel(qx, qy).0;
                assert!(
                    got[..3]
                        .iter()
                        .zip(want.iter())
                        .all(|(a, b)| a.abs_diff(*b) <= 45),
                    "orientation {value} tile quadrant ({qx},{qy}): got {got:?}, want {want:?}"
                );
            }

            match ingest_first_frame(&source, &cache, Profile::Default).unwrap() {
                IngestFirstFrame::Cached { info, prepared } => {
                    assert_eq!((info.width, info.height), (ew, eh), "orientation {value}");
                    assert_eq!(prepared.grid(), crate::TileGrid::new(ew, eh, 512));
                }
                IngestFirstFrame::Preview { .. } => panic!("expected cache hit after prepare"),
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&source_dir).unwrap();
    }

    #[test]
    fn versioned_cache_key_never_reuses_legacy_sideways_entries() {
        let source = temp_dir("key-version-src").join("photo.jpg");
        write_test_jpeg(&source, 64, 48);
        let fp = SourceFingerprint::of(&source).unwrap();
        let info = crate::inspect(&source).unwrap();
        let key = fp.cache_key(&info);
        assert!(key.starts_with(&format!("v{CACHE_SCHEMA}-")), "{key}");

        // Simulate a legacy (schema 1) cached directory whose fingerprint matches
        // (same orientation width/height, e.g. EXIF 2/3/4): open_cached must ignore it
        // because lookups now go through the versioned cache_key directory.
        let cache = IngestCache::new(temp_dir("key-version-cache"));
        let legacy_dir = cache.entry_dir(&format!(
            "{}-{:x}-{:x}-{}x{}",
            fp.content_hash, fp.size, fp.mtime_ns, info.width, info.height
        ));
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join("manifest.json"),
            serde_json::to_string(&serde_json::json!({
                "image_w": info.width,
                "image_h": info.height,
                "tile_size": 512,
                "overview_w": 0,
                "overview_h": 0,
                "overview_file": "",
                "source_file": source.display().to_string(),
                "source_size": fp.size,
                "source_mtime_ns": fp.mtime_ns,
                "content_hash": fp.content_hash,
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            cache.open_cached(&key, &fp, 16 * 1024 * 1024,).map(|_| ()),
            None,
            "versioned lookup key does not point at legacy unversioned directory"
        );
        std::fs::remove_dir_all(source.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(cache.root()).unwrap();
    }
}
