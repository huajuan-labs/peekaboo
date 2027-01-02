//! Explicit opt-in HTTP(S) URL input for agent hosts (AGENT-02).
//!
//! `peekaboo-core` stays network-free. Hosts that want to pass an image URL to a tool must
//! launch the CLI or MCP server with `--allow-download`; without it, a URL argument fails with
//! the structured `unsupported_input` code and makes no network call. When enabled, the URL is
//! fetched into a bounded temporary file with a timeout and passed to the existing local path
//! pipeline.

pub mod release;

pub use release::{ReleaseStatus, fetch_text, manifest_policy, offline_status, parse_manifest};

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Default upper bound on one downloaded input (64 MiB).
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Default connect/read timeout for an opt-in download.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Host-level download policy. Disabled by default: no network traffic without explicit opt-in.
#[derive(Debug, Clone, Copy)]
pub struct DownloadPolicy {
    allow_download: bool,
    max_bytes: u64,
    timeout: Duration,
}

impl Default for DownloadPolicy {
    fn default() -> Self {
        Self {
            allow_download: false,
            max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl DownloadPolicy {
    pub fn opt_in(max_bytes: u64, timeout: Duration) -> Self {
        Self {
            allow_download: true,
            max_bytes: max_bytes.max(1),
            timeout,
        }
    }

    pub fn allow_download(&self) -> bool {
        self.allow_download
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

#[derive(Debug)]
pub enum UrlInputError {
    Disabled(String),
    Invalid(String),
    Fetch(String),
}

impl UrlInputError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled(_) => "unsupported_input",
            Self::Invalid(_) => "invalid_argument",
            Self::Fetch(_) => "download_error",
        }
    }
}

impl fmt::Display for UrlInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled(msg) | Self::Invalid(msg) | Self::Fetch(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for UrlInputError {}

/// True for an absolute http(s) URL. Other schemes (file://, ftp://, data:) are rejected as
/// unsupported input so no non-HTTP scheme can reach the downloader.
pub fn is_http_url(value: &str) -> bool {
    (value.starts_with("http://") || value.starts_with("https://"))
        && value.len() > "http://".len()
        && !value[..value.find("://").unwrap_or(0)].is_empty()
}

/// Removes an unresolved temporary download file when dropped.
#[derive(Debug)]
pub struct TempDownload {
    path: PathBuf,
}

impl TempDownload {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn keep(mut self) -> PathBuf {
        let path = std::mem::take(&mut self.path);
        std::mem::forget(self);
        path
    }
}

impl Drop for TempDownload {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Resolves an http(s) URL argument into a bounded temporary file. Returns `Ok(None)` for
/// non-URL arguments so the caller can pass them through unchanged.
pub fn resolve_arg(
    arg: &str,
    policy: &DownloadPolicy,
) -> Result<Option<TempDownload>, UrlInputError> {
    if !arg.starts_with("http://") && !arg.starts_with("https://") {
        return Ok(None);
    }
    if !is_http_url(arg) {
        return Err(UrlInputError::Invalid(format!(
            "unsupported URL '{arg}' (only http:// and https:// image URLs are accepted)"
        )));
    }
    if !policy.allow_download {
        return Err(UrlInputError::Disabled(format!(
            "URL input requires --allow-download; download the image locally or pass a file path ('{arg}')"
        )));
    }
    let response = ureq::get(arg)
        .timeout(policy.timeout)
        .call()
        .map_err(|e| UrlInputError::Fetch(format!("cannot download '{arg}': {e}")))?;
    if let Some(len) = response
        .header("content-length")
        .and_then(|value| value.parse::<u64>().ok())
        && len > policy.max_bytes
    {
        return Err(UrlInputError::Fetch(format!(
            "download '{arg}' declares {len} bytes, exceeding --max-download-bytes ({})",
            policy.max_bytes
        )));
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(policy.max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| UrlInputError::Fetch(format!("cannot read '{arg}': {e}")))?;
    if bytes.len() as u64 > policy.max_bytes {
        return Err(UrlInputError::Fetch(format!(
            "download '{arg}' exceeds --max-download-bytes ({})",
            policy.max_bytes
        )));
    }
    let extension = url_extension(arg);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "peekaboo-download-{}-{id}{extension}",
        std::process::id()
    ));
    std::fs::write(&path, &bytes)
        .map_err(|e| UrlInputError::Fetch(format!("cannot write temporary download: {e}")))?;
    Ok(Some(TempDownload { path }))
}

/// Extracts a safe extension from the URL path for downstream format inference.
fn url_extension(url: &str) -> String {
    let path = url
        .split('?')
        .next()
        .unwrap_or(url)
        .split('#')
        .next()
        .unwrap_or(url);
    let Some(name) = path.rsplit('/').next() else {
        return String::new();
    };
    let Some((_, ext)) = name.rsplit_once('.') else {
        return String::new();
    };
    if ext.is_empty() || ext.len() > 8 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return String::new();
    }
    format!(".{}", ext.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_detection_only_accepts_http_and_https() {
        assert!(is_http_url("https://example.com/a.png"));
        assert!(is_http_url("http://127.0.0.1:8080/a.jpg"));
        assert!(!is_http_url("file:///tmp/a.png"));
        assert!(!is_http_url("ftp://example.com/a.png"));
        assert!(!is_http_url("/tmp/a.png"));
    }

    #[test]
    fn disabled_policy_rejects_url_without_network_and_structured_code() {
        let err = resolve_arg("https://example.com/a.png", &DownloadPolicy::default())
            .expect_err("URL must be rejected by default");
        assert_eq!(err.code(), "unsupported_input");
        assert!(err.to_string().contains("--allow-download"));
        assert!(
            resolve_arg("/tmp/a.png", &DownloadPolicy::default())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn extension_is_sanitised() {
        assert_eq!(url_extension("https://example.com/a.JPEG?token=1"), ".jpeg");
        assert_eq!(url_extension("https://example.com/image"), "");
        assert_eq!(url_extension("https://example.com/a.<script>"), "");
    }
}
