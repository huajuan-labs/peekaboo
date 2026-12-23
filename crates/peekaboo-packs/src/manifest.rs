//! Pack manifest schema and validation.
//!
//! A manifest declares optional sidecar packs by name, version, SHA-256 digest and
//! the executable inside the single-file payload. A pack may declare an HTTPS `url`
//! for on-demand download, or omit `url` for a locally built pack installed with
//! `PackStore::install_local`.
//! It is data, never code: loading a manifest performs no network access and spawns
//! no process. Only `PackStore::install` / `PackSupervisor::call` act on it.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_IDLE_SECS: u64 = 30;
pub const MAX_IDLE_SECS: u64 = 3600;
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const MAX_TIMEOUT_SECS: u64 = 300;
const MAX_URL_LEN: usize = 2048;

/// One optional sidecar pack. Downloaded only when explicitly requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackSpec {
    pub name: String,
    pub version: String,
    /// HTTPS URL of a single executable file. Never fetched automatically.
    /// Omit for a local-only pack installed via `install_local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Lowercase hex SHA-256 of the downloaded payload.
    pub sha256: String,
    /// Filename of the executable inside the installed pack directory.
    #[serde(default)]
    pub binary: Option<String>,
    /// Fixed arguments passed to the sidecar on every launch.
    #[serde(default)]
    pub args: Vec<String>,
    /// Seconds without a request before the sidecar is killed (1..=3600).
    #[serde(default)]
    pub idle_secs: Option<u64>,
    /// Seconds to wait for one line-JSON reply (1..=300, default 30).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub description: Option<String>,
}

impl PackSpec {
    pub fn binary_name(&self) -> &str {
        self.binary.as_deref().unwrap_or(&self.name)
    }

    pub fn idle_secs(&self) -> u64 {
        self.idle_secs.unwrap_or(DEFAULT_IDLE_SECS)
    }

    pub fn timeout_secs(&self) -> u64 {
        self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS)
    }

    /// Validates every field that becomes a filesystem path or a network target.
    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        validate_version(&self.version)?;
        if let Some(url) = &self.url {
            validate_url(url)?;
        }
        validate_sha256(&self.sha256)?;
        validate_filename(self.binary_name())?;
        if self.args.len() > 16
            || self
                .args
                .iter()
                .any(|a| a.is_empty() || a.len() > 128 || a.chars().any(char::is_control))
        {
            return Err(format!("pack '{}': invalid args", self.name));
        }
        if let Some(idle) = self.idle_secs
            && !(1..=MAX_IDLE_SECS).contains(&idle)
        {
            return Err(format!(
                "pack '{}': idle_secs must be between 1 and {MAX_IDLE_SECS}",
                self.name
            ));
        }
        if let Some(timeout) = self.timeout_secs
            && !(1..=MAX_TIMEOUT_SECS).contains(&timeout)
        {
            return Err(format!(
                "pack '{}': timeout_secs must be between 1 and {MAX_TIMEOUT_SECS}",
                self.name
            ));
        }
        if let Some(desc) = &self.description
            && desc.len() > 512
        {
            return Err(format!("pack '{}': description is too long", self.name));
        }
        Ok(())
    }
}

/// A collection of declared optional packs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackManifest {
    #[serde(default = "schema_version_one")]
    pub schema_version: u32,
    #[serde(default)]
    pub packs: Vec<PackSpec>,
}

fn schema_version_one() -> u32 {
    MANIFEST_SCHEMA_VERSION
}

impl PackManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "unsupported manifest schema_version {} (expected {MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        let mut seen = Vec::new();
        for spec in &self.packs {
            spec.validate()?;
            if seen.contains(&spec.name) {
                return Err(format!("duplicate pack name '{}'", spec.name));
            }
            seen.push(spec.name.clone());
        }
        Ok(())
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let manifest: Self = serde_json::from_str(text)
            .map_err(|err| format!("invalid pack manifest JSON: {err}"))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("cannot read pack manifest '{}': {err}", path.display()))?;
        Self::from_json(&text)
    }

    pub fn find(&self, name: &str) -> Option<&PackSpec> {
        self.packs.iter().find(|spec| spec.name == name)
    }
}

pub fn validate_name(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_lowercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        || name.ends_with('-')
        || name.contains("--")
    {
        return Err(format!("invalid pack name '{name}'"));
    }
    Ok(())
}

pub fn validate_version(version: &str) -> Result<(), String> {
    if version.is_empty() || version.len() > 32 || version == "." || version == ".." {
        return Err(format!("invalid pack version '{version}'"));
    }
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        return Err(format!("invalid pack version '{version}'"));
    }
    Ok(())
}

pub fn validate_filename(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("invalid pack binary filename '{name}'"));
    }
    Ok(())
}

pub fn validate_url(url: &str) -> Result<(), String> {
    if url.len() > MAX_URL_LEN
        || !url.starts_with("https://")
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("pack url must be an https:// URL without whitespace".to_string());
    }
    let rest = &url["https://".len()..];
    if rest.is_empty() || rest.starts_with('/') || rest.contains("..") || rest.contains('@') {
        return Err("pack url must name an https host and path".to_string());
    }
    Ok(())
}

pub fn validate_sha256(hash: &str) -> Result<(), String> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("pack sha256 must be 64 hex characters".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_spec() -> PackSpec {
        PackSpec {
            name: "ocr".into(),
            version: "0.1.0".into(),
            url: Some("https://example.invalid/peekaboo-ocr-0.1.0".into()),
            sha256: "a".repeat(64),
            binary: None,
            args: vec![],
            idle_secs: None,
            timeout_secs: None,
            description: None,
        }
    }

    #[test]
    fn valid_manifest_roundtrips() {
        let manifest = PackManifest {
            schema_version: 1,
            packs: vec![valid_spec()],
        };
        manifest.validate().unwrap();
        let json = serde_json::to_string(&manifest).unwrap();
        assert_eq!(PackManifest::from_json(&json).unwrap(), manifest);
        assert_eq!(manifest.find("ocr").unwrap().binary_name(), "ocr");
        assert_eq!(manifest.find("ocr").unwrap().idle_secs(), DEFAULT_IDLE_SECS);
        assert_eq!(
            manifest.find("ocr").unwrap().timeout_secs(),
            DEFAULT_TIMEOUT_SECS
        );
    }

    #[test]
    fn rejects_unsafe_names_versions_urls_hashes_and_filenames() {
        for bad in ["", "OCR", "-ocr", "ocr-", "a--b", "a/b", &"a".repeat(65)] {
            let mut spec = valid_spec();
            spec.name = bad.into();
            assert!(spec.validate().is_err(), "name {bad:?}");
        }
        for bad in ["", "..", "1.0/../2", "a b"] {
            let mut spec = valid_spec();
            spec.version = bad.into();
            assert!(spec.validate().is_err(), "version {bad:?}");
        }
        for bad in [
            "http://example.invalid/x",
            "file:///etc/passwd",
            "https://user@example.invalid/x",
            "https://example.invalid/../x",
            "https://example.invalid/a b",
        ] {
            let mut spec = valid_spec();
            spec.url = Some(bad.into());
            assert!(spec.validate().is_err(), "url {bad:?}");
        }
        for bad in ["", "abc", &"f".repeat(63), &"g".repeat(65)] {
            let mut spec = valid_spec();
            spec.sha256 = bad.into();
            assert!(spec.validate().is_err(), "sha256 len {}", bad.len());
        }
        for bad in ["", "..", "../bin", "a/b", "a\\b"] {
            let mut spec = valid_spec();
            spec.binary = Some(bad.into());
            assert!(spec.validate().is_err(), "binary {bad:?}");
        }
        for idle in [0, MAX_IDLE_SECS + 1] {
            let mut spec = valid_spec();
            spec.idle_secs = Some(idle);
            assert!(spec.validate().is_err(), "idle {idle}");
        }
        for timeout in [0, MAX_TIMEOUT_SECS + 1] {
            let mut spec = valid_spec();
            spec.timeout_secs = Some(timeout);
            assert!(spec.validate().is_err(), "timeout {timeout}");
        }
    }

    #[test]
    fn local_only_pack_may_omit_url() {
        let mut spec = valid_spec();
        spec.url = None;
        let manifest = PackManifest {
            schema_version: 1,
            packs: vec![spec.clone()],
        };
        manifest.validate().unwrap();
        let json = serde_json::to_string(&manifest).unwrap();
        assert!(!json.contains("\"url\""));
        assert_eq!(PackManifest::from_json(&json).unwrap(), manifest);
    }

    #[test]
    fn rejects_duplicate_names_and_bad_schema_version() {
        let dup = PackManifest {
            schema_version: 1,
            packs: vec![valid_spec(), valid_spec()],
        };
        assert!(dup.validate().unwrap_err().contains("duplicate"));

        let bad = PackManifest {
            schema_version: 2,
            packs: vec![],
        };
        assert!(bad.validate().unwrap_err().contains("schema_version"));
    }
}
