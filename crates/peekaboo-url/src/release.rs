//! Explicit, user-initiated release status lookup (UXH-03).
//!
//! No background timer, no automatic network request, no telemetry: a host only
//! calls [`fetch_text`] after the person triggers "check for updates" / `peekaboo check-updates`.
//! The manifest shape is `packaging/releases.json` (version → target → file/sha256).

use std::io::Read;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{DownloadPolicy, UrlInputError, is_http_url};

/// Canonical raw URL of the release manifest on the default branch.
pub const RELEASE_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/huajuan-labs/peekaboo/main/packaging/releases.json";
/// Human-facing releases page.
pub const RELEASES_URL: &str = "https://github.com/huajuan-labs/peekaboo/releases";
/// Bounded upper limit for the release manifest response.
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// Opt-in policy used only for a single explicit lookup (10 s timeout, 256 KiB cap).
pub fn manifest_policy() -> DownloadPolicy {
    DownloadPolicy::opt_in(MAX_MANIFEST_BYTES, Duration::from_secs(10))
}

/// Structured result shared by the CLI and the GUI so both surfaces report the same facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseStatus {
    pub schema_version: u32,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub up_to_date: Option<bool>,
    pub status: String,
    pub release_url: String,
    pub message: String,
    pub source: String,
}

/// Fetches a bounded UTF-8 text body from an explicit http(s) URL.
///
/// Disabled by [`DownloadPolicy::default`], so no caller can perform a network
/// request without an explicit opt-in.
pub fn fetch_text(url: &str, policy: &DownloadPolicy) -> Result<String, UrlInputError> {
    if !is_http_url(url) {
        return Err(UrlInputError::Invalid(format!(
            "unsupported URL '{url}' (only http:// and https:// are accepted)"
        )));
    }
    if !policy.allow_download() {
        return Err(UrlInputError::Disabled(format!(
            "network access is disabled; explicit opt-in is required for '{url}'"
        )));
    }
    let response = ureq::get(url)
        .timeout(policy.timeout)
        .call()
        .map_err(|e| UrlInputError::Fetch(format!("cannot fetch '{url}': {e}")))?;
    if let Some(len) = response
        .header("content-length")
        .and_then(|value| value.parse::<u64>().ok())
        && len > policy.max_bytes
    {
        return Err(UrlInputError::Fetch(format!(
            "fetch '{url}' declares {len} bytes, exceeding {} bytes",
            policy.max_bytes
        )));
    }
    let mut bytes = Vec::new();
    let mut reader = response.into_reader().take(policy.max_bytes + 1);
    reader
        .read_to_end(&mut bytes)
        .map_err(|e| UrlInputError::Fetch(format!("cannot read '{url}': {e}")))?;
    if bytes.len() as u64 > policy.max_bytes {
        return Err(UrlInputError::Fetch(format!(
            "fetch '{url}' exceeds {} bytes",
            policy.max_bytes
        )));
    }
    String::from_utf8(bytes)
        .map_err(|e| UrlInputError::Fetch(format!("invalid UTF-8 in '{url}': {e}")))
}

fn version_tuple(version: &str) -> Option<(u32, u32, u32)> {
    let trimmed = version.strip_prefix('v').unwrap_or(version);
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn canonical_version(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.starts_with('v') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

/// Parses `packaging/releases.json` and compares the newest published tag with `current_version`.
pub fn parse_manifest(
    body: &str,
    current_version: &str,
    source: &str,
) -> Result<ReleaseStatus, UrlInputError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| UrlInputError::Fetch(format!("invalid release manifest JSON: {e}")))?;
    let map = value
        .as_object()
        .ok_or_else(|| UrlInputError::Fetch("release manifest must be a JSON object".into()))?;
    let latest = map
        .keys()
        .filter(|key| version_tuple(key).is_some())
        .max_by_key(|key| version_tuple(key))
        .ok_or_else(|| UrlInputError::Fetch("release manifest has no version entries".into()))?
        .clone();
    let current = canonical_version(current_version);
    let up_to_date = version_tuple(&current) >= version_tuple(&latest);
    let status = if up_to_date {
        "up-to-date"
    } else {
        "update-available"
    };
    let release_url = if up_to_date {
        RELEASES_URL.to_string()
    } else {
        format!("{RELEASES_URL}/tag/{latest}")
    };
    let message = if up_to_date {
        format!("Peekaboo {current} is up to date (latest published: {latest}).")
    } else {
        format!("Peekaboo {latest} is available (current: {current}). Release: {release_url}")
    };
    Ok(ReleaseStatus {
        schema_version: 1,
        current_version: current,
        latest_version: Some(latest),
        up_to_date: Some(up_to_date),
        status: status.into(),
        release_url,
        message,
        source: source.into(),
    })
}

/// Structured offline fallback when the explicit lookup fails or has no network permission.
pub fn offline_status(current_version: &str, source: &str, reason: &str) -> ReleaseStatus {
    let current = canonical_version(current_version);
    ReleaseStatus {
        schema_version: 1,
        current_version: current.clone(),
        latest_version: None,
        up_to_date: None,
        status: "offline".into(),
        release_url: RELEASES_URL.into(),
        message: format!(
            "Update information is unavailable offline (current: {current}, reason: {reason}). Release page: {RELEASES_URL}"
        ),
        source: source.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_refuses_explicit_fetch_without_network() {
        let err = fetch_text(RELEASE_MANIFEST_URL, &DownloadPolicy::default())
            .expect_err("network must be disabled by default");
        assert_eq!(err.code(), "unsupported_input");
        assert!(fetch_text("file:///etc/passwd", &manifest_policy()).is_err());
    }

    #[test]
    fn parses_canonical_release_manifest_and_compares_versions() {
        let body = r#"{"v0.3.0":{"macos-universal":{"file":"a.zip","sha256":"x"}},"v0.2.0":{}}"#;
        let same = parse_manifest(body, "0.3.0", RELEASE_MANIFEST_URL).unwrap();
        assert_eq!(same.status, "up-to-date");
        assert_eq!(same.latest_version.as_deref(), Some("v0.3.0"));
        assert_eq!(same.release_url, RELEASES_URL);

        let older = parse_manifest(body, "0.2.0", RELEASE_MANIFEST_URL).unwrap();
        assert_eq!(older.status, "update-available");
        assert_eq!(older.release_url, format!("{RELEASES_URL}/tag/v0.3.0"));
        assert!(older.message.contains("v0.3.0"));
        assert_eq!(older.schema_version, 1);
    }

    #[test]
    fn offline_status_is_structured_and_names_current_version() {
        let status = offline_status("0.3.0", RELEASE_MANIFEST_URL, "connection timed out");
        assert_eq!(status.status, "offline");
        assert_eq!(status.current_version, "v0.3.0");
        assert_eq!(status.latest_version, None);
        assert_eq!(status.up_to_date, None);
        assert_eq!(status.release_url, RELEASES_URL);
        assert!(status.message.contains("connection timed out"));
    }

    #[test]
    fn real_packaging_manifest_parses_to_v0_3_0() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/releases.json");
        let body = std::fs::read_to_string(path).unwrap();
        let status =
            parse_manifest(&body, env!("CARGO_PKG_VERSION"), "packaging/releases.json").unwrap();
        assert_eq!(status.latest_version.as_deref(), Some("v0.3.0"));
        assert_eq!(status.status, "up-to-date");
    }
}
