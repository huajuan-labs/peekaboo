//! Routes formats the Rust core does not decode to optional local codecs.
//!
//! Static SVG/SVGZ always goes through [`peekaboo_codecs`] (FMT-06) — the same bounded
//! host route used by CLI thumbnails and MCP thumbnails, preferring the pure-Rust `codec`
//! pack over OS-only shims. On macOS the remaining OS-codec formats use ImageIO
//! (`crate::macos_imageio`); other targets pass them through so core reports its
//! structured `UnsupportedFormat` error. The core crate stays free of platform frameworks
//! and network dependencies (INF-01).

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use peekaboo_core::{DecodeLimits, IngestCache, ThumbnailImage};

#[cfg(target_os = "macos")]
use crate::macos_imageio;

/// Source prepared for the ingest pipeline.
pub struct IngestSource {
    /// Path handed to `ingest_first_frame` / `IngestCache::prepare` (the proxy PNG on the
    /// OS codec route, the original file otherwise).
    pub ingest_path: PathBuf,
    /// Original path shown in the UI, used for EXIF and thumbnail-strip selection.
    pub original_path: PathBuf,
    /// Display format label; empty keeps whatever core reported (e.g. "Png").
    pub format: String,
}

#[cfg(target_os = "macos")]
fn is_os_codec_path(path: &Path) -> bool {
    macos_imageio::is_os_codec_path(path)
}

fn passthrough(path: &Path) -> IngestSource {
    IngestSource {
        ingest_path: path.to_path_buf(),
        original_path: path.to_path_buf(),
        format: String::new(),
    }
}

/// Human-facing format label for an OS-codec file.
#[cfg(target_os = "macos")]
pub fn format_label(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "heic" => "HEIC".into(),
        "heif" => "HEIF".into(),
        "avif" => "AVIF".into(),
        "webp" => "WebP".into(),
        "jxl" => "JPEG XL".into(),
        "cr2" | "cr3" | "nef" | "arw" | "dng" | "raf" | "rw2" | "orf" => "RAW".into(),
        "gif" => "GIF".into(),
        "tiff" | "tif" => "TIFF".into(),
        "bmp" => "BMP".into(),
        "ico" => "ICO".into(),
        "psd" => "PSD".into(),
        "svg" | "svgz" => "SVG".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Prepares `path` for core ingest. Native JPEG/PNG is returned untouched; OS-codec
/// formats are transcoded once into a bounded proxy PNG under `<cache>/.codec/`.
///
/// The hidden `.codec` directory is skipped by `IngestCache::evict` and cleared with the
/// rest of the cache by `IngestCache::clear`.
pub fn prepare_ingest_source(
    path: &Path,
    cache: &IngestCache,
    limits: &DecodeLimits,
) -> Result<IngestSource, String> {
    prepare_ingest_source_at(path, cache, limits, 0)
}

/// Prepares a specific animation frame (`frame_index > 0`) of an OS-codec source
/// as a separate bounded proxy PNG, leaving frame 0's cached proxy untouched.
pub fn prepare_ingest_source_at(
    path: &Path,
    cache: &IngestCache,
    limits: &DecodeLimits,
    frame_index: usize,
) -> Result<IngestSource, String> {
    if let Some(proxy) = svg_host_proxy(path, cache, limits)? {
        return Ok(IngestSource {
            ingest_path: proxy,
            original_path: path.to_path_buf(),
            format: "SVG".into(),
        });
    }
    #[cfg(target_os = "macos")]
    {
        if !is_os_codec_path(path) {
            return Ok(passthrough(path));
        }
        let proxy = proxy_png_path(path, cache, limits, frame_index)?;
        Ok(IngestSource {
            ingest_path: proxy,
            original_path: path.to_path_buf(),
            format: format_label(path),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (cache, limits, frame_index);
        Ok(passthrough(path))
    }
}

/// Shared codec-proxy cache key (path, size, mtime, allocation budget).
fn proxy_key(path: &Path, limits: &DecodeLimits, frame_index: usize) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "peekaboo-codec-v1".hash(&mut hasher);
    canonical.hash(&mut hasher);
    metadata.len().hash(&mut hasher);
    mtime_ns.hash(&mut hasher);
    limits.max_alloc_bytes.hash(&mut hasher);
    if frame_index > 0 {
        frame_index.hash(&mut hasher);
    }
    Ok(format!("{:016x}", hasher.finish()))
}

/// Routes static SVG/SVGZ through the shared `peekaboo-codecs` host route (FMT-06),
/// caching the bounded PNG proxy under `<cache>/.codec/`. Returns `Ok(None)` for other
/// formats or when no backend is installed.
fn svg_host_proxy(
    path: &Path,
    cache: &IngestCache,
    limits: &DecodeLimits,
) -> Result<Option<PathBuf>, String> {
    let Ok(Some(format)) = peekaboo_core::formats::sniff_path(path) else {
        return Ok(None);
    };
    if format != peekaboo_core::OptionalFormat::Svg {
        return Ok(None);
    }
    let Some(backend) = peekaboo_codecs::discover_backend_for(format) else {
        return Err(format!(
            "SVG/SVGZ static preview requires the optional 'codec' pack: {}",
            peekaboo_core::pack_unavailable_reason("SVG")
        ));
    };
    let dir = cache.root().join(".codec");
    let key = proxy_key(path, limits, 0)?;
    let out = dir.join(format!("{key}.png"));
    if out.metadata().is_ok_and(|meta| meta.len() > 0) {
        return Ok(Some(out));
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("cannot create codec cache '{}': {err}", dir.display()))?;
    let proxy =
        peekaboo_codecs::transcode(path, format, &backend).map_err(|err| err.to_string())?;
    let png = std::fs::read(&proxy.path).map_err(|err| err.to_string())?;
    let tmp = dir.join(format!(".tmp-{key}-{}.png", std::process::id()));
    std::fs::write(&tmp, &png)
        .map_err(|err| format!("cannot write codec proxy '{}': {err}", tmp.display()))?;
    match std::fs::rename(&tmp, &out) {
        Ok(()) => Ok(Some(out)),
        Err(_) if out.exists() => {
            let _ = std::fs::remove_file(&tmp);
            Ok(Some(out))
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!(
                "cannot publish codec proxy '{}': {err}",
                out.display()
            ))
        }
    }
}

#[cfg(target_os = "macos")]
fn proxy_png_path(
    path: &Path,
    cache: &IngestCache,
    limits: &DecodeLimits,
    frame_index: usize,
) -> Result<PathBuf, String> {
    let dir = cache.root().join(".codec");
    let key = proxy_key(path, limits, frame_index)?;
    let out = dir.join(format!("{key}.png"));
    if out.metadata().is_ok_and(|meta| meta.len() > 0) {
        return Ok(out);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("cannot create codec cache '{}': {err}", dir.display()))?;
    let proxy = macos_imageio::decode_proxy_png_at(path, frame_index, limits)?;
    let tmp = dir.join(format!(".tmp-{key}-{}.png", std::process::id()));
    std::fs::write(&tmp, &proxy.png)
        .map_err(|err| format!("cannot write codec proxy '{}': {err}", tmp.display()))?;
    match std::fs::rename(&tmp, &out) {
        Ok(()) => Ok(out),
        Err(_) if out.exists() => {
            let _ = std::fs::remove_file(&tmp);
            Ok(out)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!(
                "cannot publish codec proxy '{}': {err}",
                out.display()
            ))
        }
    }
}

/// Decodes a thumbnail through the OS codec when needed, else through the core decoder.
pub fn thumbnail_rgba(
    path: &Path,
    size: u32,
    limits: DecodeLimits,
) -> Result<ThumbnailImage, String> {
    if let Some(proxy) = svg_host_proxy(
        path,
        &IngestCache::new(std::env::temp_dir().join("peekaboo-svg-thumb")),
        &limits,
    )? {
        return peekaboo_core::thumbnail_rgba(&proxy, size, limits).map_err(|err| err.to_string());
    }
    #[cfg(target_os = "macos")]
    if is_os_codec_path(path) {
        return macos_imageio::thumbnail_rgba(path, size, &limits);
    }
    peekaboo_core::thumbnail_rgba(path, size, limits).map_err(|err| err.to_string())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use peekaboo_core::Profile;

    #[test]
    fn native_png_passes_through_and_heic_uses_proxy_cache() {
        let dir = std::env::temp_dir().join(format!("peekaboo-bridge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cache = IngestCache::new(dir.join("cache"));
        let limits = DecodeLimits::for_profile(Profile::Default);

        let png = dir.join("native.png");
        let rgba = vec![255_u8; 8 * 8 * 4];
        image::save_buffer(&png, &rgba, 8, 8, image::ColorType::Rgba8).unwrap();
        let source = prepare_ingest_source(&png, &cache, &limits).unwrap();
        assert_eq!(source.ingest_path, png);
        assert!(source.format.is_empty());

        let heic = dir.join("photo.heic");
        let converted = std::process::Command::new("sips")
            .args(["-s", "format", "heic"])
            .arg(&png)
            .arg("--out")
            .arg(&heic)
            .output();
        if let Ok(output) = converted
            && output.status.success()
            && heic.exists()
        {
            let source = prepare_ingest_source(&heic, &cache, &limits).unwrap();
            assert_eq!(source.original_path, heic);
            assert_eq!(source.format, "HEIC");
            assert!(source.ingest_path.starts_with(cache.root().join(".codec")));
            assert!(source.ingest_path.exists());
            // Second call reuses the cached proxy.
            let again = prepare_ingest_source(&heic, &cache, &limits).unwrap();
            assert_eq!(again.ingest_path, source.ingest_path);
            // And core can ingest the proxy end to end.
            let prepared =
                peekaboo_core::ingest_image(&source.ingest_path, &cache, Profile::Default);
            if let Err(err) = prepared {
                panic!("proxy PNG must ingest: {err}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn animated_gif_frames_get_distinct_bounded_proxies() {
        let dir = std::env::temp_dir().join(format!("peekaboo-bridge-gif-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cache = IngestCache::new(dir.join("cache"));
        let limits = DecodeLimits::for_profile(Profile::Default);
        let mut bytes = b"GIF89a\x40\x00\x30\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        for _ in 0..2 {
            bytes.push(0x21);
            bytes.extend_from_slice(&[0xf9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00]);
            bytes.push(0x2c);
            bytes.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0]);
            bytes.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00]);
        }
        bytes.push(0x3b);
        let gif = dir.join("two-frames.gif");
        std::fs::write(&gif, &bytes).unwrap();
        let first = prepare_ingest_source_at(&gif, &cache, &limits, 0).unwrap();
        let second = prepare_ingest_source_at(&gif, &cache, &limits, 1).unwrap();
        assert_ne!(first.ingest_path, second.ingest_path);
        assert_eq!(first.original_path, gif);
        assert_eq!(second.original_path, gif);
        assert_eq!(second.format, "GIF");
        assert!(peekaboo_core::ingest_image(&second.ingest_path, &cache, Profile::Default).is_ok());
        assert_eq!(std::fs::read(&gif).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
