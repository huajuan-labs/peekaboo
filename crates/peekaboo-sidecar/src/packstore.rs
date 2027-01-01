//! MCP-safe mirror of the `peekaboo-packs` lifecycle (AGENT-18).
//!
//! `peekaboo-mcp` must not depend on `peekaboo-packs` (M4-04), so this module
//! re-implements the subset the MCP `pack_list` / `pack_status` / `pack_install`
//! / `pack_run` / `pack_reset` tools need with the exact on-disk formats used
//! by the real store: `<root>/packs.json` manifest, `<root>/<name>/<version>/<binary>`,
//! `<root>/quarantine/<name>.json`, SHA-256 verification and curl-based downloads.
//! Keep field names, validation rules and error prefixes in sync with
//! `crates/peekaboo-packs/src/{manifest,store}.rs`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

/// Environment override for the manifest path (`<root>/packs.json` otherwise).
pub const PACKS_MANIFEST_ENV: &str = "PEEKABOO_PACKS_MANIFEST";
const DEFAULT_IDLE_SECS: u64 = 30;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_IDLE_SECS: u64 = 3600;
const MAX_TIMEOUT_SECS: u64 = 300;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_URL_LEN: usize = 2048;
const MAX_MODEL_FIELD_LEN: usize = 200;
const MAX_ARGS: usize = 32;
const MAX_ARG_LEN: usize = 200;
const MAX_DESCRIPTION_LEN: usize = 500;
const COMMERCIAL_USE_SCOPES: [&str; 4] = [
    "allowed",
    "attribution-required",
    "non-commercial-only",
    "restricted",
];
const PLATFORMS: [&str; 3] = ["linux", "macos", "windows"];

/// Structured pack lifecycle error (`code` matches the CLI structured codes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryError {
    pub code: &'static str,
    pub message: String,
}

impl EntryError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// One validated manifest entry (mirrors `peekaboo_packs::PackSpec`).
#[derive(Debug, Clone)]
struct PackEntry {
    name: String,
    version: String,
    url: Option<String>,
    sha256: String,
    binary: Option<String>,
    platforms: Vec<String>,
    args: Vec<String>,
    idle_secs: Option<u64>,
    timeout_secs: Option<u64>,
    description: Option<String>,
    semantic: bool,
    model_id: Option<String>,
    weight_license: Option<String>,
    commercial_use: Option<String>,
}

impl PackEntry {
    fn from_json(value: &Value) -> Result<Self, String> {
        let map = value
            .as_object()
            .ok_or_else(|| "manifest pack entry must be a JSON object".to_string())?;
        let name = required_string(map, "name")?;
        let version = required_string(map, "version")?;
        let sha256 = required_string(map, "sha256")?;
        let entry = Self {
            name,
            version,
            url: opt_string(map, "url")?,
            sha256,
            binary: opt_string(map, "binary")?,
            platforms: opt_string_list(map, "platforms")?,
            args: opt_string_list(map, "args")?,
            idle_secs: opt_u64(map, "idle_secs")?,
            timeout_secs: opt_u64(map, "timeout_secs")?,
            description: opt_string(map, "description")?,
            semantic: match map.get("semantic") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(flag)) => *flag,
                Some(_) => return Err("manifest field 'semantic' must be a boolean".into()),
            },
            model_id: opt_string(map, "model_id")?,
            weight_license: opt_string(map, "weight_license")?,
            commercial_use: opt_string(map, "commercial_use")?,
        };
        entry.validate()?;
        Ok(entry)
    }

    fn binary_name(&self) -> String {
        match &self.binary {
            Some(name) => name.clone(),
            None if cfg!(target_os = "windows") => format!("{}.exe", self.name),
            None => self.name.clone(),
        }
    }

    fn supports_platform(&self, platform: &str) -> bool {
        self.platforms.is_empty() || self.platforms.iter().any(|item| item == platform)
    }

    fn idle_secs(&self) -> u64 {
        self.idle_secs.unwrap_or(DEFAULT_IDLE_SECS)
    }

    fn timeout_secs(&self) -> u64 {
        self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS)
    }

    /// Mirrors `PackSpec::validate` closely enough to reject every unsafe path,
    /// URL, digest and missing semantic governance field.
    fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        validate_version(&self.version)?;
        if let Some(url) = &self.url {
            validate_url(url)?;
        }
        validate_sha256(&self.sha256)?;
        let binary = self.binary_name();
        if binary.is_empty()
            || binary.len() > 128
            || binary.contains('/')
            || binary.contains('\\')
            || binary.contains(':')
            || binary.contains("..")
            || binary.chars().any(char::is_control)
        {
            return Err(format!(
                "pack '{}': invalid pack binary filename '{binary}'",
                self.name
            ));
        }
        for platform in &self.platforms {
            if !PLATFORMS.contains(&platform.as_str()) {
                return Err(format!(
                    "pack '{}': unknown platform '{platform}' (expected one of {})",
                    self.name,
                    PLATFORMS.join(", ")
                ));
            }
        }
        if self.args.len() > MAX_ARGS
            || self.args.iter().any(|arg| {
                arg.is_empty() || arg.len() > MAX_ARG_LEN || arg.chars().any(char::is_control)
            })
        {
            return Err(format!(
                "pack '{}': args must be at most {MAX_ARGS} strings of 1..={MAX_ARG_LEN} control-free characters",
                self.name
            ));
        }
        let idle = self.idle_secs();
        if !(1..=MAX_IDLE_SECS).contains(&idle) {
            return Err(format!(
                "pack '{}': idle_secs must be between 1 and {MAX_IDLE_SECS}",
                self.name
            ));
        }
        let timeout = self.timeout_secs();
        if !(1..=MAX_TIMEOUT_SECS).contains(&timeout) {
            return Err(format!(
                "pack '{}': timeout_secs must be between 1 and {MAX_TIMEOUT_SECS}",
                self.name
            ));
        }
        if let Some(description) = &self.description
            && (description.is_empty()
                || description.len() > MAX_DESCRIPTION_LEN
                || description.chars().any(char::is_control))
        {
            return Err(format!(
                "pack '{}': description must be 1..={MAX_DESCRIPTION_LEN} control-free characters",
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
        Ok(())
    }
}

fn required_string(map: &Map<String, Value>, key: &str) -> Result<String, String> {
    match map.get(key) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err(format!("manifest field '{key}' must be a non-empty string")),
    }
}

fn opt_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("manifest field '{key}' must be a string")),
    }
}

fn opt_u64(map: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("manifest field '{key}' must be a non-negative integer")),
        Some(_) => Err(format!(
            "manifest field '{key}' must be a non-negative integer"
        )),
    }
}

fn opt_string_list(map: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("manifest field '{key}' must be an array of strings"))
            })
            .collect(),
        Some(_) => Err(format!(
            "manifest field '{key}' must be an array of strings"
        )),
    }
}

fn validate_name(name: &str) -> Result<(), String> {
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

fn validate_version(version: &str) -> Result<(), String> {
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

fn validate_sha256(sha: &str) -> Result<(), String> {
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("pack sha256 must be 64 lowercase hex characters".to_string());
    }
    Ok(())
}

fn validate_url(url: &str) -> Result<(), String> {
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

/// `PEEKABOO_PACKS_MANIFEST` if set, otherwise `<root>/packs.json`.
pub fn manifest_path(root: &Path) -> PathBuf {
    std::env::var_os(PACKS_MANIFEST_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("packs.json"))
}

/// Reads the manifest; an absent manifest means zero declared packs (fully offline).
fn load_manifest(path: &Path) -> Result<Vec<PackEntry>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("cannot read manifest '{}': {err}", path.display()))?;
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "manifest '{}' is too large ({} bytes; limit {MAX_MANIFEST_BYTES})",
            path.display(),
            meta.len()
        ));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("cannot read manifest '{}': {err}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|err| format!("invalid manifest '{}': {err}", path.display()))?;
    let schema = value
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if schema != 1 {
        return Err(format!(
            "unsupported manifest schema_version {schema} (expected 1)"
        ));
    }
    let packs = value
        .get("packs")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("invalid manifest '{}': missing packs array", path.display()))?;
    let mut entries: Vec<PackEntry> = Vec::new();
    for item in packs {
        let entry = PackEntry::from_json(item)?;
        if entries.iter().any(|existing| existing.name == entry.name) {
            return Err(format!("duplicate pack name '{}'", entry.name));
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn binary_path(root: &Path, entry: &PackEntry) -> PathBuf {
    root.join(&entry.name)
        .join(&entry.version)
        .join(entry.binary_name())
}

fn status_json(entry: &PackEntry, root: &Path) -> Value {
    let platform = std::env::consts::OS;
    let binary = binary_path(root, entry);
    let exists = binary.is_file();
    let actual = if exists {
        sha256_file(&binary).ok()
    } else {
        None
    };
    let digest_ok = actual.as_deref() == Some(entry.sha256.as_str());
    let installed = digest_ok;
    let quarantine_reason = crate::quarantine_reason_in(root, &entry.name);
    let quarantined = quarantine_reason.is_some();
    let supported = entry.supports_platform(platform);
    let available = installed && supported && !quarantined;
    let reason = if !supported {
        Some(format!(
            "not supported on {platform} (declared for {})",
            entry.platforms.join(", ")
        ))
    } else if let Some(reason) = &quarantine_reason {
        Some(reason.clone())
    } else if !exists {
        Some("not installed".to_string())
    } else if !digest_ok {
        Some(format!(
            "digest mismatch: expected {}, found {}",
            entry.sha256,
            actual.as_deref().unwrap_or("unreadable")
        ))
    } else {
        None
    };
    let mut value = json!({
        "name": entry.name,
        "version": entry.version,
        "platform": platform,
        "installed": installed,
        "available": available,
        "quarantined": quarantined,
        "reason": reason,
        "path": if installed { Some(binary.display().to_string()) } else { None },
        "sha256": entry.sha256,
        "idle_secs": entry.idle_secs(),
        "timeout_secs": entry.timeout_secs(),
        "downloadable": entry.url.is_some(),
        "description": entry.description,
    });
    if let Some(object) = value.as_object_mut() {
        if let Some(model_id) = &entry.model_id {
            object.insert("model_id".to_string(), json!(model_id));
        }
        if let Some(weight_license) = &entry.weight_license {
            object.insert("weight_license".to_string(), json!(weight_license));
        }
        if let Some(commercial_use) = &entry.commercial_use {
            object.insert("commercial_use".to_string(), json!(commercial_use));
        }
    }
    value
}

/// Lists declared packs with installed / available / quarantine status. No
/// network, no process spawn — same fields as `peekaboo pack list` / `pack status`.
pub fn list_packs(root: &Path) -> Result<Vec<Value>, String> {
    let entries = load_manifest(&manifest_path(root))?;
    Ok(entries
        .iter()
        .map(|entry| status_json(entry, root))
        .collect())
}

struct ResolvedEntry {
    name: String,
    version: String,
    path: PathBuf,
    args: Vec<String>,
    timeout_secs: u64,
}

fn resolve_entry(root: &Path, name: &str) -> Result<ResolvedEntry, EntryError> {
    let manifest_file = manifest_path(root);
    let entries =
        load_manifest(&manifest_file).map_err(|err| EntryError::new("invalid_argument", err))?;
    let entry = entries
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| {
            EntryError::new(
                "pack_not_found",
                format!(
                    "pack '{name}' is not declared in '{}'",
                    manifest_file.display()
                ),
            )
        })?;
    let platform = std::env::consts::OS;
    if !entry.supports_platform(platform) {
        return Err(EntryError::new(
            "pack_unsupported",
            format!(
                "pack '{name}' is not supported on {platform} (declared for {})",
                entry.platforms.join(", ")
            ),
        ));
    }
    let path = binary_path(root, entry);
    if !path.is_file() {
        return Err(EntryError::new(
            "pack_missing",
            format!(
                "pack '{name}' is not installed; run 'peekaboo pack install --allow-writes {name}'"
            ),
        ));
    }
    let actual = sha256_file(&path).map_err(|err| EntryError::new("pack_error", err))?;
    if actual != entry.sha256 {
        return Err(EntryError::new(
            "pack_digest_mismatch",
            format!(
                "pack '{name}' digest mismatch (expected {}, found {actual}); reinstall it",
                entry.sha256
            ),
        ));
    }
    if let Some(reason) = crate::quarantine_reason_in(root, name) {
        return Err(EntryError::new(
            "pack_quarantined",
            format!("pack '{name}' is quarantined: {reason}"),
        ));
    }
    Ok(ResolvedEntry {
        name: entry.name.clone(),
        version: entry.version.clone(),
        path,
        args: entry.args.clone(),
        timeout_secs: entry.timeout_secs(),
    })
}

fn install_into(root: &Path, entry: &PackEntry, staged: &Path) -> Result<PathBuf, EntryError> {
    let dir = root.join(&entry.name).join(&entry.version);
    std::fs::create_dir_all(&dir).map_err(|err| {
        EntryError::new(
            "pack_error",
            format!("cannot create pack directory '{}': {err}", dir.display()),
        )
    })?;
    let dest = binary_path(root, entry);
    if let Err(err) = std::fs::rename(staged, &dest) {
        if err.kind() == std::io::ErrorKind::CrossesDevices {
            std::fs::copy(staged, &dest).map_err(|copy_err| {
                EntryError::new(
                    "pack_error",
                    format!(
                        "cannot install pack binary '{}': {copy_err}",
                        dest.display()
                    ),
                )
            })?;
            let _ = std::fs::remove_file(staged);
        } else {
            return Err(EntryError::new(
                "pack_error",
                format!("cannot install pack binary '{}': {err}", dest.display()),
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&dest)
            .map_err(|err| EntryError::new("pack_error", format!("cannot stat pack: {err}")))?
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&dest, perms)
            .map_err(|err| EntryError::new("pack_error", format!("cannot chmod pack: {err}")))?;
    }
    Ok(dest)
}

fn find_entry(root: &Path, name: &str) -> Result<PackEntry, EntryError> {
    let manifest_file = manifest_path(root);
    let entries =
        load_manifest(&manifest_file).map_err(|err| EntryError::new("invalid_argument", err))?;
    entries
        .into_iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| {
            EntryError::new(
                "pack_not_found",
                format!(
                    "pack '{name}' is not declared in '{}'",
                    manifest_file.display()
                ),
            )
        })
}

/// Installs a locally built executable after verifying its SHA-256 against the
/// manifest. Never touches the network and never modifies `source`.
pub fn install_local(root: &Path, name: &str, source: &Path) -> Result<Value, EntryError> {
    let entry = find_entry(root, name)?;
    if !source.is_file() {
        return Err(EntryError::new(
            "invalid_argument",
            format!("local pack binary '{}' does not exist", source.display()),
        ));
    }
    let actual = sha256_file(source).map_err(|err| EntryError::new("pack_error", err))?;
    if actual != entry.sha256 {
        return Err(EntryError::new(
            "pack_digest_mismatch",
            format!(
                "pack '{name}' SHA-256 mismatch: expected {}, found {actual}",
                entry.sha256
            ),
        ));
    }
    std::fs::create_dir_all(root).map_err(|err| {
        EntryError::new(
            "pack_error",
            format!("cannot create pack store '{}': {err}", root.display()),
        )
    })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staged = root.join(format!(".local-{name}-{}-{stamp}.tmp", std::process::id()));
    if let Err(err) = std::fs::copy(source, &staged) {
        let _ = std::fs::remove_file(&staged);
        return Err(EntryError::new(
            "pack_error",
            format!("cannot stage local pack '{}': {err}", source.display()),
        ));
    }
    let dest = install_into(root, &entry, &staged)?;
    Ok(json!({
        "name": entry.name,
        "version": entry.version,
        "path": dest.display().to_string(),
        "sha256": entry.sha256,
        "downloaded": false,
        "source": source.display().to_string(),
    }))
}

/// Downloads the manifest's https payload with the OS curl (or PowerShell on
/// Windows), verifies SHA-256 and installs it. Only reachable through the
/// explicit `pack_install.allow_download` opt-in.
pub fn install_download(root: &Path, name: &str) -> Result<Value, EntryError> {
    let entry = find_entry(root, name)?;
    let url = entry.url.as_deref().ok_or_else(|| {
        EntryError::new(
            "pack_download_error",
            format!("pack '{name}' has no download URL (install locally with `from_local`)"),
        )
    })?;
    validate_url(url).map_err(|err| EntryError::new("invalid_argument", err))?;
    std::fs::create_dir_all(root).map_err(|err| {
        EntryError::new(
            "pack_error",
            format!("cannot create pack store '{}': {err}", root.display()),
        )
    })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staged = root.join(format!(
        ".download-{name}-{}-{stamp}.tmp",
        std::process::id()
    ));
    let result = (|| -> Result<PathBuf, EntryError> {
        run_download(url, &staged).map_err(|err| EntryError::new("pack_download_error", err))?;
        let meta = std::fs::metadata(&staged).map_err(|err| {
            EntryError::new(
                "pack_download_error",
                format!("pack download did not produce a file: {err}"),
            )
        })?;
        if meta.len() == 0 {
            return Err(EntryError::new(
                "pack_download_error",
                "pack download produced an empty file",
            ));
        }
        let actual = sha256_file(&staged).map_err(|err| EntryError::new("pack_error", err))?;
        if actual != entry.sha256 {
            return Err(EntryError::new(
                "pack_digest_mismatch",
                format!(
                    "pack '{name}' SHA-256 mismatch: expected {}, found {actual}",
                    entry.sha256
                ),
            ));
        }
        install_into(root, &entry, &staged)
    })();
    match result {
        Ok(dest) => Ok(json!({
            "name": entry.name,
            "version": entry.version,
            "path": dest.display().to_string(),
            "sha256": entry.sha256,
            "downloaded": true,
        })),
        Err(err) => {
            let _ = std::fs::remove_file(&staged);
            Err(err)
        }
    }
}

#[cfg(not(windows))]
fn run_download(url: &str, dest: &Path) -> Result<(), String> {
    let output = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "--output",
        ])
        .arg(dest)
        .arg(url)
        .output()
        .map_err(|err| format!("pack download requires 'curl': {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "pack download failed (exit {}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn run_download(url: &str, dest: &Path) -> Result<(), String> {
    let curl = Command::new("curl.exe")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "--output",
        ])
        .arg(dest)
        .arg(url)
        .output();
    let output = match curl {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let ps = format!(
                "$ErrorActionPreference='Stop'; Invoke-WebRequest -Uri '{}' -OutFile '{}' -UseBasicParsing",
                url.replace('\'', "''"),
                dest.display().to_string().replace('\'', "''")
            );
            Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
                .output()
                .map_err(|err| format!("pack download requires curl.exe or PowerShell: {err}"))?
        }
        Err(err) => return Err(format!("pack download requires 'curl.exe': {err}")),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "pack download failed (exit {}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

/// Clears the crash-quarantine record for `name` (never touches pack files or
/// the manifest). Returns whether a record existed.
pub fn reset_quarantine(root: &Path, name: &str) -> Result<bool, EntryError> {
    validate_name(name).map_err(|err| EntryError::new("invalid_argument", err))?;
    let path = root.join("quarantine").join(format!("{name}.json"));
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path).map_err(|err| {
        EntryError::new(
            "pack_error",
            format!("cannot reset quarantine record '{}': {err}", path.display()),
        )
    })?;
    Ok(true)
}

fn terminate(child: &mut Child) {
    // Each pack runs in its own process group so grandchildren that inherited
    // stdout/stderr cannot keep the reader thread alive past a timeout.
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Sends one JSON request line to the pack executable and returns its first
/// JSON object reply line.
///
/// Unlike `peekaboo-packs`' long-lived supervisor, MCP keeps no background
/// child processes or threads: the child is started for this call and reaped
/// immediately after the reply (an idle timeout of zero), which is the same
/// observable contract (one reply per request, crash counted via M4-06
/// quarantine, timeout bounded by `timeout_secs`).
pub fn run_pack(root: &Path, name: &str, request: &Value) -> Result<(String, Value), EntryError> {
    if !request.is_object() {
        return Err(EntryError::new(
            "invalid_argument",
            "pack request must be a JSON object",
        ));
    }
    let resolved = resolve_entry(root, name)?;
    let mut command = Command::new(&resolved.path);
    command
        .args(&resolved.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| {
        crate::record_crash_in(root, name);
        EntryError::new(
            "pack_error",
            format!("cannot start pack '{}': {err}", resolved.name),
        )
    })?;
    let mut stdin = child.stdin.take().expect("stdin pipe was requested");
    let stdout = child.stdout.take().expect("stdout pipe was requested");
    let line = serde_json::to_string(request).map_err(|err| {
        terminate(&mut child);
        EntryError::new("invalid_argument", format!("cannot encode request: {err}"))
    })?;

    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut buf = String::new();
            match reader.read_line(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = buf.trim();
                    if !trimmed.is_empty() && tx.send(trimmed.to_string()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let write_result = stdin
        .write_all(line.as_bytes())
        .and_then(|_| stdin.write_all(b"\n"))
        .and_then(|_| stdin.flush());
    drop(stdin);
    if let Err(err) = write_result
        && err.kind() != std::io::ErrorKind::BrokenPipe
    {
        terminate(&mut child);
        let _ = reader.join();
        crate::record_crash_in(root, name);
        return Err(EntryError::new(
            "pack_error",
            format!("cannot write to pack '{}': {err}", resolved.name),
        ));
    }

    let reply = match rx.recv_timeout(Duration::from_secs(resolved.timeout_secs)) {
        Ok(reply) => reply,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            terminate(&mut child);
            let _ = reader.join();
            crate::record_crash_in(root, name);
            return Err(EntryError::new(
                "pack_error",
                format!(
                    "pack '{}' did not return a JSON line within {}s (timeout)",
                    resolved.name, resolved.timeout_secs
                ),
            ));
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            terminate(&mut child);
            let _ = reader.join();
            crate::record_crash_in(root, name);
            return Err(EntryError::new(
                "pack_error",
                format!("pack '{}' exited before replying", resolved.name),
            ));
        }
    };
    // One-shot: the reply is complete, reap the child so MCP never keeps a
    // background process alive between calls.
    terminate(&mut child);
    let _ = reader.join();

    let value: Value = serde_json::from_str(&reply).map_err(|err| {
        EntryError::new(
            "pack_error",
            format!("pack '{}' returned invalid JSON line: {err}", resolved.name),
        )
    })?;
    if !value.is_object() {
        return Err(EntryError::new(
            "pack_error",
            format!("pack '{}' must return a JSON object", resolved.name),
        ));
    }
    Ok((resolved.version, value))
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4), pure Rust, same implementation as peekaboo-packs::fetch
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    len: usize,
    total_bits: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            len: 0,
            total_bits: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        for &byte in data {
            self.buf[self.len] = byte;
            self.len += 1;
            if self.len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.len = 0;
            }
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.total_bits;
        self.update(&[0x80]);
        if self.len > 56 {
            let pad = 64 - self.len;
            self.update(&vec![0u8; pad]);
        }
        let pad = 56 - self.len;
        self.update(&vec![0u8; pad]);
        self.update(&bits.to_be_bytes());
        let mut out = String::with_capacity(64);
        for word in self.h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

#[cfg(test)]
fn sha256_bytes(data: &[u8]) -> String {
    let mut state = Sha256::new();
    state.update(data);
    state.finalize_hex()
}

/// Lowercase hex SHA-256 of a file in bounded chunks.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|err| format!("cannot read '{}': {err}", path.display()))?;
    let mut buf = [0u8; 64 * 1024];
    let mut state = Sha256::new();
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("cannot read '{}': {err}", path.display()))?;
        if n == 0 {
            break;
        }
        state.update(&buf[..n]);
    }
    Ok(state.finalize_hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-packstore-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_manifest(root: &Path, packs: Value) {
        std::fs::write(
            root.join("packs.json"),
            json!({"schema_version": 1, "packs": packs}).to_string(),
        )
        .unwrap();
    }

    fn spec(name: &str, sha: &str, extra: Value) -> Value {
        let mut base = json!({
            "name": name,
            "version": "0.1.0",
            "sha256": sha,
            "binary": "fake-pack",
            "platforms": ["linux", "macos", "windows"],
            "idle_secs": 5,
            "timeout_secs": 5,
            "semantic": true,
            "model_id": "u2net",
            "weight_license": "Apache-2.0",
            "commercial_use": "allowed",
        });
        if let Some(extra) = extra.as_object() {
            for (key, value) in extra {
                base[key] = value.clone();
            }
        }
        base
    }

    #[cfg(unix)]
    fn write_exec(path: &Path, content: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, content).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn manifest_validation_and_status_listing() {
        let root = temp_root("manifest");
        let sha = "a".repeat(64);
        write_manifest(
            &root,
            json!([spec("demo-pack", &sha, json!({"description": "demo"}))]),
        );

        // Not installed: unavailable with reason "not installed" and governance surfaced.
        let packs = list_packs(&root).unwrap();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0]["name"], "demo-pack");
        assert_eq!(packs[0]["installed"], false);
        assert_eq!(packs[0]["available"], false);
        assert_eq!(packs[0]["reason"], "not installed");
        assert_eq!(packs[0]["model_id"], "u2net");
        assert_eq!(packs[0]["weight_license"], "Apache-2.0");
        assert_eq!(packs[0]["commercial_use"], "allowed");
        assert_eq!(packs[0]["downloadable"], false);

        // Semantic pack missing governance fields is rejected; unknown scope too.
        for field in ["model_id", "weight_license", "commercial_use"] {
            let mut broken = spec("bad-pack", &sha, json!({}));
            broken.as_object_mut().unwrap().remove(field);
            write_manifest(&root, json!([broken]));
            let err = list_packs(&root).unwrap_err();
            assert!(err.contains("semantic pack requires"), "{field}: {err}");
        }
        write_manifest(
            &root,
            json!([spec(
                "bad-pack",
                &sha,
                json!({"commercial_use": "anything"})
            )]),
        );
        assert!(
            list_packs(&root)
                .unwrap_err()
                .contains("invalid commercial_use")
        );

        // Unsafe names / non-https URLs / duplicate names are rejected.
        write_manifest(&root, json!([spec("../escape", &sha, json!({}))]));
        assert!(list_packs(&root).unwrap_err().contains("invalid pack name"));
        write_manifest(
            &root,
            json!([spec(
                "demo-pack",
                &sha,
                json!({"url": "http://insecure.example/p"})
            )]),
        );
        assert!(list_packs(&root).unwrap_err().contains("https://"));
        write_manifest(
            &root,
            json!([
                spec("demo-pack", &sha, json!({})),
                spec("demo-pack", &sha, json!({}))
            ]),
        );
        assert!(
            list_packs(&root)
                .unwrap_err()
                .contains("duplicate pack name")
        );

        // Absent manifest means zero declared packs (offline default).
        let empty = temp_root("empty");
        assert!(list_packs(&empty).unwrap().is_empty());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&empty).unwrap();
    }

    #[test]
    fn install_local_verifies_sha256_and_resolve_checks_quarantine() {
        let root = temp_root("install");
        let source = root.join("fake-pack-src");
        std::fs::write(&source, b"#!/bin/sh\necho '{\"ok\":true}'\n").unwrap();
        let sha = sha256_bytes(&std::fs::read(&source).unwrap());
        write_manifest(&root, json!([spec("demo-pack", &sha, json!({}))]));

        // Wrong digest is refused before anything is installed.
        let wrong = spec("demo-pack", &"b".repeat(64), json!({}));
        write_manifest(&root, json!([wrong]));
        let err = install_local(&root, "demo-pack", &source).unwrap_err();
        assert_eq!(err.code, "pack_digest_mismatch");
        let installed_path = root.join("demo-pack/0.1.0/fake-pack");
        assert!(!installed_path.exists());

        // Correct digest installs into <root>/<name>/<version>/<binary>.
        write_manifest(&root, json!([spec("demo-pack", &sha, json!({}))]));
        let installed = install_local(&root, "demo-pack", &source).unwrap();
        assert_eq!(installed["downloaded"], false);
        assert_eq!(installed["version"], "0.1.0");
        assert_eq!(installed["sha256"], sha);
        assert_eq!(installed["path"], installed_path.display().to_string());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed_path)
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "installed pack must be executable");
        }
        // Undeclared pack names fail with pack_not_found.
        assert_eq!(
            install_local(&root, "missing-pack", &source)
                .unwrap_err()
                .code,
            "pack_not_found"
        );

        // Installed + digest ok -> available.
        let packs = list_packs(&root).unwrap();
        assert_eq!(packs[0]["installed"], true);
        assert_eq!(packs[0]["available"], true);
        assert!(packs[0]["reason"].is_null());

        // Three crashes quarantine the pack; resolve refuses; reset restores it.
        let resolved = resolve_entry(&root, "demo-pack").unwrap();
        assert_eq!(resolved.version, "0.1.0");
        crate::record_crash_in(&root, "demo-pack");
        crate::record_crash_in(&root, "demo-pack");
        crate::record_crash_in(&root, "demo-pack");
        let packs = list_packs(&root).unwrap();
        assert_eq!(packs[0]["quarantined"], true);
        assert_eq!(packs[0]["available"], false);
        let err = resolve_entry(&root, "demo-pack").err().unwrap();
        assert_eq!(err.code, "pack_quarantined");
        assert!(reset_quarantine(&root, "demo-pack").unwrap());
        assert!(!reset_quarantine(&root, "demo-pack").unwrap());
        assert!(resolve_entry(&root, "demo-pack").is_ok());

        // Tampering with the installed binary flips available=false with a digest reason.
        std::fs::write(&installed_path, b"tampered").unwrap();
        let packs = list_packs(&root).unwrap();
        assert_eq!(packs[0]["installed"], false);
        assert!(
            packs[0]["reason"]
                .as_str()
                .unwrap()
                .starts_with("digest mismatch")
        );
        let err = resolve_entry(&root, "demo-pack").err().unwrap();
        assert_eq!(err.code, "pack_digest_mismatch");

        // Invalid name on reset is rejected.
        assert_eq!(
            reset_quarantine(&root, "../x").unwrap_err().code,
            "invalid_argument"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn run_pack_one_shot_returns_reply_and_counts_crashes_until_quarantine() {
        let root = temp_root("run");
        let ok_bin = root.join("ok-src");
        write_exec(
            &ok_bin,
            "#!/bin/sh\nread -r line\nprintf '{\"ok\":true}\\n'\n",
        );
        let ok_sha = sha256_bytes(&std::fs::read(&ok_bin).unwrap());
        write_manifest(&root, json!([spec("ok-pack", &ok_sha, json!({}))]));
        install_local(&root, "ok-pack", &ok_bin).unwrap();

        let (version, reply) = run_pack(&root, "ok-pack", &json!({"op": "ping"})).unwrap();
        assert_eq!(version, "0.1.0");
        assert_eq!(reply["ok"], true);
        // Request must be a JSON object.
        assert_eq!(
            run_pack(&root, "ok-pack", &json!("not-an-object"))
                .unwrap_err()
                .code,
            "invalid_argument"
        );

        // A pack that exits without replying is a crash; three crashes quarantine it.
        let crash_bin = root.join("crash-src");
        write_exec(&crash_bin, "#!/bin/sh\nexit 1\n");
        let crash_sha = sha256_bytes(&std::fs::read(&crash_bin).unwrap());
        write_manifest(&root, json!([spec("crash-pack", &crash_sha, json!({}))]));
        install_local(&root, "crash-pack", &crash_bin).unwrap();
        for attempt in 1..=3 {
            let err = run_pack(&root, "crash-pack", &json!({"op": "ping"})).unwrap_err();
            assert_eq!(err.code, "pack_error", "attempt {attempt}");
            assert!(
                err.message.contains("exited before replying"),
                "{attempt}: {err:?}"
            );
        }
        assert_eq!(
            run_pack(&root, "crash-pack", &json!({"op": "ping"}))
                .unwrap_err()
                .code,
            "pack_quarantined"
        );
        assert!(reset_quarantine(&root, "crash-pack").unwrap());
        assert_eq!(
            run_pack(&root, "crash-pack", &json!({"op": "ping"}))
                .unwrap_err()
                .code,
            "pack_error"
        );

        // A pack that never replies is bounded by timeout_secs and counted as a crash.
        let slow_bin = root.join("slow-src");
        write_exec(&slow_bin, "#!/bin/sh\nread -r line\nsleep 5\n");
        let slow_sha = sha256_bytes(&std::fs::read(&slow_bin).unwrap());
        write_manifest(
            &root,
            json!([spec("slow-pack", &slow_sha, json!({"timeout_secs": 1}))]),
        );
        install_local(&root, "slow-pack", &slow_bin).unwrap();
        let started = std::time::Instant::now();
        let err = run_pack(&root, "slow-pack", &json!({"op": "ping"})).unwrap_err();
        assert_eq!(err.code, "pack_error");
        assert!(err.message.contains("(timeout)"), "{err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "timeout was enforced"
        );
        let packs = list_packs(&root).unwrap();
        let slow = packs.iter().find(|p| p["name"] == "slow-pack").unwrap();
        assert_eq!(
            slow["quarantined"], false,
            "one timeout is not yet a quarantine"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn download_without_url_is_an_explicit_error() {
        let root = temp_root("download");
        let sha = "a".repeat(64);
        write_manifest(&root, json!([spec("demo-pack", &sha, json!({}))]));
        let err = install_download(&root, "demo-pack").unwrap_err();
        assert_eq!(err.code, "pack_download_error");
        assert!(err.message.contains("no download URL"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
