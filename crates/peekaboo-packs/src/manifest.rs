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
const MAX_MODEL_FIELD_LEN: usize = 200;

/// Permitted values for `PackSpec::commercial_use` (AGENT-12 weight governance).
pub const COMMERCIAL_USE_SCOPES: [&str; 4] = [
    "allowed",
    "attribution-required",
    "non-commercial-only",
    "restricted",
];

/// Host platform tokens accepted in the manifest `platforms` list and reported by
/// `PackStatus::platform` (matches `std::env::consts::OS`).
pub const PLATFORMS: [&str; 3] = ["macos", "windows", "linux"];

/// Executable naming family used to validate a pack binary filename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// macOS and Linux: native executables have no extension (or an arbitrary one);
    /// Windows-only and script extensions are rejected.
    Unix,
    /// Windows: native executables must end with `.exe`.
    Windows,
}

/// The executable naming family of the current host.
pub fn current_executable_platform() -> Platform {
    if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Unix
    }
}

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
    /// Platforms this pack supports (`macos`, `windows`, `linux`). Empty means every
    /// platform; a pack declared for other platforms reports `available: false` with a
    /// reason instead of being launched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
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
    /// True for a semantic-AI model pack (AGENT-12). Semantic packs MUST declare
    /// `model_id`, `weight_license` and `commercial_use` and are subject to
    /// crash-loop quarantine and MCP `tools/list` omission.
    #[serde(default)]
    pub semantic: bool,
    /// Upstream model/weight identifier, e.g. `lama` or `briaai/RMBG-1.4`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Licence of the model weights (not just the wrapper code), e.g. `Apache-2.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_license: Option<String>,
    /// Commercial-use scope: one of `allowed`, `attribution-required`,
    /// `non-commercial-only` or `restricted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commercial_use: Option<String>,
}

impl PackSpec {
    /// Executable filename inside the installed pack directory. When `binary` is omitted
    /// it defaults to the pack name, with `.exe` appended on Windows.
    pub fn binary_name(&self) -> String {
        match &self.binary {
            Some(name) => name.clone(),
            None if cfg!(target_os = "windows") => format!("{}.exe", self.name),
            None => self.name.clone(),
        }
    }

    /// Whether this pack declares support for `platform` (a `PLATFORMS` token).
    pub fn supports_platform(&self, platform: &str) -> bool {
        self.platforms.is_empty() || self.platforms.iter().any(|p| p == platform)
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
        validate_filename(&self.binary_name())?;
        for platform in &self.platforms {
            if !PLATFORMS.contains(&platform.as_str()) {
                return Err(format!(
                    "pack '{}': unknown platform '{platform}' (expected one of {})",
                    self.name,
                    PLATFORMS.join(", ")
                ));
            }
        }
        if self.platforms.len()
            != self
                .platforms
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        {
            return Err(format!("pack '{}': duplicate platform entry", self.name));
        }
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
        for (label, value) in [
            ("model_id", &self.model_id),
            ("weight_license", &self.weight_license),
            ("commercial_use", &self.commercial_use),
        ] {
            if let Some(text) = value
                && (text.is_empty()
                    || text.len() > MAX_MODEL_FIELD_LEN
                    || text.chars().any(char::is_control))
            {
                return Err(format!(
                    "pack '{}': {label} must be 1..={MAX_MODEL_FIELD_LEN} control-free characters",
                    self.name
                ));
            }
        }
        if let Some(scope) = &self.commercial_use
            && !COMMERCIAL_USE_SCOPES.contains(&scope.as_str())
        {
            return Err(format!(
                "pack '{}': invalid commercial_use '{scope}' (expected one of {})",
                self.name,
                COMMERCIAL_USE_SCOPES.join(", ")
            ));
        }
        if self.semantic {
            for (label, value) in [
                ("model_id", &self.model_id),
                ("weight_license", &self.weight_license),
                ("commercial_use", &self.commercial_use),
            ] {
                if value.as_deref().is_none_or(str::is_empty) {
                    return Err(format!(
                        "pack '{}': semantic pack requires {label}",
                        self.name
                    ));
                }
            }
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

/// Validates a pack binary filename for the current host platform.
///
/// Only a single relative filename inside the installed pack directory is accepted:
/// absolute paths, directory separators (`/`, `\`), drive prefixes (`:`), `..`
/// traversal and non-native executable extensions are rejected (M4-06).
pub fn validate_filename(name: &str) -> Result<(), String> {
    validate_executable_filename(name, current_executable_platform())
}

/// Platform-explicit form of [`validate_filename`] (deterministically testable on any OS).
pub fn validate_executable_filename(name: &str, platform: Platform) -> Result<(), String> {
    let invalid = |reason: &str| format!("invalid pack binary filename '{name}': {reason}");
    if name.is_empty() || name.len() > 128 {
        return Err(invalid("expected 1-128 characters"));
    }
    if name.contains('/') || name.contains('\\') || name.contains(':') {
        return Err(invalid(
            "absolute paths and directory separators are not allowed",
        ));
    }
    if name.contains("..") {
        return Err(invalid("'..' traversal is not allowed"));
    }
    if name.ends_with('.') {
        return Err(invalid("trailing '.' is not allowed"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(invalid("expected ASCII letters, digits, '.', '_' or '-'"));
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match platform {
        Platform::Windows => {
            if extension.as_deref() != Some("exe") || name.eq_ignore_ascii_case(".exe") {
                return Err(invalid("Windows executables must end with .exe"));
            }
            let stem = &name[..name.len() - 4];
            if let Some((_, inner)) = stem.rsplit_once('.') {
                let inner = inner.to_ascii_lowercase();
                if NON_NATIVE_EXTENSIONS.contains(&inner.as_str()) {
                    return Err(invalid(&format!(
                        "'.{inner}' before .exe is not a native executable extension"
                    )));
                }
            }
        }
        Platform::Unix => {
            if let Some(ext) = extension
                && NON_NATIVE_EXTENSIONS.contains(&ext.as_str())
            {
                return Err(invalid(&format!(
                    "'.{ext}' is not a native executable extension on this platform"
                )));
            }
        }
    }
    Ok(())
}

/// Extensions that are never a native sidecar executable on the platform being validated:
/// Windows/DOS binary and script types plus common script wrappers.
const NON_NATIVE_EXTENSIONS: [&str; 30] = [
    "exe", "bat", "cmd", "ps1", "psm1", "psd1", "msi", "dll", "com", "scr", "vbs", "vbe", "wsf",
    "wsh", "hta", "cpl", "lnk", "reg", "jar", "sh", "bash", "zsh", "py", "pl", "rb", "js", "mjs",
    "cjs", "php", "app",
];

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
            platforms: vec![],
            args: vec![],
            idle_secs: None,
            timeout_secs: None,
            description: None,
            semantic: false,
            model_id: None,
            weight_license: None,
            commercial_use: None,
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
        let expected_binary = if cfg!(target_os = "windows") {
            "ocr.exe"
        } else {
            "ocr"
        };
        assert_eq!(manifest.find("ocr").unwrap().binary_name(), expected_binary);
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
        for bad in [
            "",
            "..",
            "../bin",
            "a/b",
            "a\\b",
            "/usr/bin/ocr",
            "C:\\packs\\ocr.exe",
            "C:ocr",
            "foo/../bar",
            "..hidden",
            "tool..exe",
            "tool.",
            "bad name",
        ] {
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

    #[test]
    fn executable_validation_rejects_traversal_and_non_native_extensions() {
        // Windows: only `.exe` is a native executable; scripts and bare names are rejected.
        for ok in ["peekaboo-ocr.exe", "PEEKABOO-OCR.EXE", "tool-v2.exe"] {
            validate_executable_filename(ok, Platform::Windows).unwrap();
        }
        for bad in [
            "peekaboo-ocr",
            "tool.sh",
            "tool.bat",
            "tool.cmd",
            "tool.ps1",
            "tool.dll",
            "tool.exe.exe",
            "tool.sh.exe",
            "../tool.exe",
            "dir/tool.exe",
            "C:\\tool.exe",
            "..\\tool.exe",
            "tool.exe.",
        ] {
            assert!(
                validate_executable_filename(bad, Platform::Windows).is_err(),
                "windows binary {bad:?}"
            );
        }

        // Unix: native binaries have no extension; Windows/script extensions are rejected.
        for ok in ["peekaboo-ocr", "peekaboo-codec", "tool-v2", "tool.bin"] {
            validate_executable_filename(ok, Platform::Unix).unwrap();
        }
        for bad in [
            "tool.exe",
            "tool.EXE",
            "tool.bat",
            "tool.cmd",
            "tool.ps1",
            "tool.dll",
            "tool.msi",
            "tool.sh",
            "tool.py",
            "tool.js",
            "tool.jar",
            "tool.app",
            "/usr/local/bin/tool",
            "dir/tool",
            "dir\\tool",
            "C:tool",
            "../tool",
            "a/../tool",
            "tool..",
            "",
            "tool.",
        ] {
            assert!(
                validate_executable_filename(bad, Platform::Unix).is_err(),
                "unix binary {bad:?}"
            );
        }
    }

    #[test]
    fn platforms_filter_support_and_reject_unknown_entries() {
        let mut spec = valid_spec();
        spec.platforms = vec!["macos".into(), "windows".into()];
        spec.validate().unwrap();
        assert!(spec.supports_platform("macos"));
        assert!(spec.supports_platform("windows"));
        assert!(!spec.supports_platform("linux"));
        let json = serde_json::to_string(&spec).unwrap();
        assert!(json.contains("\"platforms\":[\"macos\",\"windows\"]"));
        let roundtrip: PackSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, spec);

        // Empty means every platform and is omitted from JSON.
        let mut any = valid_spec();
        any.platforms = vec![];
        any.validate().unwrap();
        assert!(any.supports_platform("linux"));
        assert!(!serde_json::to_string(&any).unwrap().contains("platforms"));

        for bad in [
            vec!["macos".to_string(), "macos".to_string()],
            vec!["ios".to_string()],
            vec!["".to_string()],
        ] {
            let mut spec = valid_spec();
            spec.platforms = bad;
            assert!(spec.validate().is_err(), "platforms {:?}", spec.platforms);
        }
    }
}

#[cfg(test)]
mod semantic_governance_tests {
    use super::*;

    fn sha() -> String {
        "a".repeat(64)
    }

    fn semantic_spec() -> PackSpec {
        PackSpec {
            name: "lama-erase".into(),
            version: "0.1.0".into(),
            url: None,
            sha256: sha(),
            binary: Some("lama-erase".into()),
            platforms: vec![],
            args: vec![],
            idle_secs: None,
            timeout_secs: None,
            description: None,
            semantic: true,
            model_id: Some("Sanster/LaMa".into()),
            weight_license: Some("Apache-2.0".into()),
            commercial_use: Some("allowed".into()),
        }
    }

    #[test]
    fn semantic_packs_must_record_model_licence_and_commercial_scope() {
        let spec = semantic_spec();
        assert!(spec.validate().is_ok());

        for field in 0..3 {
            let mut broken = spec.clone();
            match field {
                0 => broken.model_id = None,
                1 => broken.weight_license = None,
                _ => broken.commercial_use = None,
            }
            let err = broken.validate().unwrap_err();
            assert!(err.contains("semantic pack requires"), "{err}");
        }

        // Code licence and weight licence can differ: licence string is not assumed open.
        let mut non_commercial = spec.clone();
        non_commercial.weight_license = Some("CC-BY-NC-4.0".into());
        non_commercial.commercial_use = Some("non-commercial-only".into());
        assert!(non_commercial.validate().is_ok());

        // Invalid commercial_use scope is rejected even on non-semantic packs.
        let mut bad_scope = semantic_spec();
        bad_scope.commercial_use = Some("probably-ok".into());
        assert!(
            bad_scope
                .validate()
                .unwrap_err()
                .contains("invalid commercial_use")
        );

        let mut non_semantic_bad = spec.clone();
        non_semantic_bad.semantic = false;
        non_semantic_bad.commercial_use = Some("everything".into());
        assert!(non_semantic_bad.validate().is_err());

        // Round-trip through JSON keeps all governance fields.
        let manifest = PackManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            packs: vec![spec],
        };
        let parsed = PackManifest::from_json(&serde_json::to_string(&manifest).unwrap()).unwrap();
        assert!(parsed.packs[0].semantic);
        assert_eq!(
            parsed.packs[0].weight_license.as_deref(),
            Some("Apache-2.0")
        );
    }
}
