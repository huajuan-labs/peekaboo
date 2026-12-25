//! Local plugin discovery and sidecar runners for the viewer (PLUG-01 / PLUG-02).
//!
//! The viewer never links `peekaboo-packs` (M4-04); plugins are discovered from the
//! local pack store and executed as separate processes. Nothing is downloaded,
//! installed or started automatically: discovery only reads `<packs>/packs.json` and
//! OCR runs only after an explicit user action.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

/// Pack name and binary used by the local Apple Vision OCR sidecar.
pub const OCR_PACK_NAME: &str = "ocr";
pub const OCR_BINARY_NAME: &str = "peekaboo-ocr";
/// Local build/install command shown when the OCR pack is missing.
pub const OCR_INSTALL_HINT: &str = "bash packs/ocr/build.sh";

/// One declared pack from the local manifest and whether it is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackInfo {
    pub name: String,
    pub version: String,
    pub description: String,
    pub installed: bool,
}

/// Result of reading the local pack manifest. Never touches the network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackDiscovery {
    pub packs: Vec<PackInfo>,
    pub warning: Option<String>,
}

/// One recognised text block; `bbox` is `[x, y, width, height]` in source pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrBlock {
    pub text: String,
    pub confidence: Option<f32>,
    pub bbox: Option<[f32; 4]>,
}

/// Parsed result of one OCR sidecar invocation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrResult {
    pub text: String,
    pub blocks: Vec<OcrBlock>,
    pub languages: Vec<String>,
}

/// Pack store root: `PEEKABOO_PACKS_DIR` if set, otherwise the platform data directory.
fn packs_root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PEEKABOO_PACKS_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home = PathBuf::from(home);
    #[cfg(target_os = "macos")]
    let base = home.join("Library/Application Support/Peekaboo/packs");
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData/Local"))
        .join("Peekaboo/packs");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"))
        .join("peekaboo/packs");
    Some(base)
}

/// Manifest path: `PEEKABOO_PACKS_MANIFEST` if set, otherwise `<root>/packs.json`.
fn manifest_path(root: &Path) -> PathBuf {
    std::env::var_os("PEEKABOO_PACKS_MANIFEST")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("packs.json"))
}

/// Reads the local pack manifest using environment overrides. Never panics, never
/// performs network access, never installs anything.
pub fn discover_packs() -> PackDiscovery {
    let Some(root) = packs_root() else {
        return PackDiscovery {
            packs: Vec::new(),
            warning: Some(
                "cannot locate the local pack store (set PEEKABOO_PACKS_DIR)".to_string(),
            ),
        };
    };
    let manifest = manifest_path(&root);
    discover_packs_in(&root, &manifest)
}

/// Same as [`discover_packs`] with an explicit store root and manifest path.
pub fn discover_packs_in(root: &Path, manifest: &Path) -> PackDiscovery {
    let text = match std::fs::read_to_string(manifest) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return PackDiscovery::default();
        }
        Err(err) => {
            return PackDiscovery {
                packs: Vec::new(),
                warning: Some(format!(
                    "cannot read pack manifest '{}': {err}",
                    manifest.display()
                )),
            };
        }
    };
    match parse_manifest(&text, root) {
        Ok(packs) => PackDiscovery {
            packs,
            warning: None,
        },
        Err(err) => PackDiscovery {
            packs: Vec::new(),
            warning: Some(format!(
                "invalid pack manifest '{}': {err}",
                manifest.display()
            )),
        },
    }
}

fn parse_manifest(text: &str, root: &Path) -> Result<Vec<PackInfo>, String> {
    let value: Value = serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "expected a JSON object".to_string())?;
    if let Some(version) = object.get("schema_version")
        && version.as_u64() != Some(1)
    {
        return Err(format!("unsupported schema_version {version}"));
    }
    let entries = object
        .get("packs")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing 'packs' array".to_string())?;
    let mut packs = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("packs[{index}] must be an object"))?;
        let field = |key: &str| -> Result<String, String> {
            entry
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .ok_or_else(|| format!("packs[{index}].{key} must be a non-empty string"))
        };
        let name = field("name")?;
        let version = field("version")?;
        let binary = field("binary")?;
        if !safe_component(&name) {
            return Err(format!("packs[{index}].name is not a safe name"));
        }
        if !safe_component(&version) {
            return Err(format!("packs[{index}].version is not a safe version"));
        }
        if !safe_component(&binary) {
            return Err(format!("packs[{index}].binary is not a simple filename"));
        }
        let description = entry
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let installed = is_executable(&root.join(&name).join(&version).join(&binary));
        packs.push(PackInfo {
            name,
            version,
            description,
            installed,
        });
    }
    Ok(packs)
}

/// A single safe path component: no separators, no traversal, no control characters.
fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}

/// Locates the local OCR sidecar: `PEEKABOO_OCR_BIN` when set and executable,
/// otherwise the newest installed `ocr/<version>/peekaboo-ocr` in the pack store,
/// otherwise `peekaboo-ocr` on `PATH`. Purely local; never downloads anything.
pub fn find_ocr_binary() -> Option<PathBuf> {
    let env_bin = std::env::var_os("PEEKABOO_OCR_BIN");
    let root = packs_root();
    let path_var = std::env::var_os("PATH");
    find_ocr_binary_in(env_bin.as_deref(), root.as_deref(), path_var.as_deref())
}

/// Same as [`find_ocr_binary`] with explicit inputs (used by tests).
pub fn find_ocr_binary_in(
    env_bin: Option<&OsStr>,
    root: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(bin) = env_bin.filter(|value| !value.is_empty()) {
        let bin = PathBuf::from(bin);
        if is_executable(&bin) {
            return Some(bin);
        }
    }
    if let Some(root) = root
        && let Some(bin) = newest_ocr_pack_in(root)
    {
        return Some(bin);
    }
    path_var.and_then(|var| find_in_path(OCR_BINARY_NAME, var))
}

/// Picks the highest installed `ocr/<version>/peekaboo-ocr`.
///
/// Versions are compared as dot-separated numeric components (`0.10.0` > `0.9.0`),
/// with a lexicographic name tie-break for non-numeric suffixes. Kept deliberately
/// simple: no semver dependency and no manifest lookup.
fn newest_ocr_pack_in(root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<(Vec<u64>, String, PathBuf)> = std::fs::read_dir(root.join("ocr"))
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let candidate = entry.path().join(OCR_BINARY_NAME);
            is_executable(&candidate).then(|| (version_key(&name), name, candidate))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.pop().map(|(_, _, path)| path)
}

fn version_key(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

fn find_in_path(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

fn missing_ocr_error() -> String {
    format!(
        "OCR pack '{OCR_PACK_NAME}' is not installed; build and install it locally with '{OCR_INSTALL_HINT}' (no download)"
    )
}

/// Runs the local OCR sidecar on `image_path` with a timeout and cooperative cancel.
///
/// The image path is passed directly as a process argument (no shell), stdout/stderr
/// are drained on helper threads so a chatty child can never block the pipe, and the
/// child is killed if the timeout elapses or `cancel` is set.
pub fn run_ocr(
    image_path: &Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<OcrResult, String> {
    let binary = find_ocr_binary();
    run_ocr_with_binary(binary.as_deref(), image_path, timeout, cancel)
}

/// Same as [`run_ocr`] with an explicit binary (used by tests).
pub fn run_ocr_with_binary(
    binary: Option<&Path>,
    image_path: &Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<OcrResult, String> {
    let Some(binary) = binary else {
        return Err(missing_ocr_error());
    };
    if !is_executable(binary) {
        return Err(format!(
            "OCR pack '{OCR_PACK_NAME}' binary '{}' is missing or not executable; build and install it locally with '{OCR_INSTALL_HINT}'",
            binary.display()
        ));
    }
    let mut child = Command::new(binary)
        .arg(image_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            format!(
                "failed to start OCR pack '{OCR_PACK_NAME}' ('{}'): {err}",
                binary.display()
            )
        })?;
    let stdout_reader = child.stdout.take().map(spawn_reader);
    let stderr_reader = child.stderr.take().map(spawn_reader);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            stop_child(&mut child, stdout_reader, stderr_reader);
            return Err("OCR cancelled".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    stop_child(&mut child, stdout_reader, stderr_reader);
                    return Err(format!("OCR timed out after {} ms", timeout.as_millis()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                stop_child(&mut child, stdout_reader, stderr_reader);
                return Err(format!(
                    "failed to wait for OCR pack '{OCR_PACK_NAME}': {err}"
                ));
            }
        }
    };
    let stdout = join_reader(stdout_reader);
    let stderr = join_reader(stderr_reader);
    let stdout_text = String::from_utf8_lossy(&stdout);
    let stderr_text = String::from_utf8_lossy(&stderr);
    let trimmed = stdout_text.trim();
    if !status.success() {
        if let Some(message) = error_from_json(trimmed) {
            return Err(format!("OCR pack '{OCR_PACK_NAME}' failed: {message}"));
        }
        let detail = stderr_text.trim();
        return Err(format!(
            "OCR pack '{OCR_PACK_NAME}' exited with {status}: {}",
            if detail.is_empty() {
                "no error output"
            } else {
                detail
            }
        ));
    }
    if trimmed.is_empty() {
        return Err(format!("OCR pack '{OCR_PACK_NAME}' produced no output"));
    }
    parse_ocr_json(trimmed)
        .map_err(|err| format!("OCR pack '{OCR_PACK_NAME}' returned invalid output: {err}"))
}

fn spawn_reader<R: Read + Send + 'static>(mut reader: R) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = reader.read_to_end(&mut buffer);
        buffer
    })
}

fn join_reader(reader: Option<JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

fn stop_child(
    child: &mut std::process::Child,
    stdout_reader: Option<JoinHandle<Vec<u8>>>,
    stderr_reader: Option<JoinHandle<Vec<u8>>>,
) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = join_reader(stdout_reader);
    let _ = join_reader(stderr_reader);
}

/// Returns the `error` string from a sidecar error object, if the text is one.
fn error_from_json(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    let error = value.as_object()?.get("error")?;
    Some(
        error
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string()),
    )
}

/// Parses one OCR sidecar JSON object (`text`, `blocks`, `languages`).
pub fn parse_ocr_json(text: &str) -> Result<OcrResult, String> {
    let value: Value = serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "expected a JSON object".to_string())?;
    if let Some(error) = object.get("error") {
        let message = error
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        return Err(format!("OCR failed: {message}"));
    }
    let text = object
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let blocks = object
        .get("blocks")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| {
                    let block = block.as_object()?;
                    let text = block.get("text")?.as_str()?.to_string();
                    let confidence = block
                        .get("confidence")
                        .and_then(Value::as_f64)
                        .map(|value| value as f32);
                    let bbox = block.get("bbox").and_then(|bbox| {
                        let array = bbox.as_array()?;
                        if array.len() != 4 {
                            return None;
                        }
                        let mut out = [0.0_f32; 4];
                        for (slot, value) in out.iter_mut().zip(array) {
                            *slot = value.as_f64()? as f32;
                        }
                        Some(out)
                    });
                    Some(OcrBlock {
                        text,
                        confidence,
                        bbox,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let languages = object
        .get("languages")
        .and_then(Value::as_array)
        .map(|languages| {
            languages
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(OcrResult {
        text,
        blocks,
        languages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(unix)]
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-plugins-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn fake_executable(path: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
        path.to_path_buf()
    }

    #[cfg(unix)]
    #[test]
    fn discovery_parses_manifest_and_installed_flags() {
        let root = temp_dir("discover");
        let manifest = root.join("packs.json");
        std::fs::write(
            &manifest,
            r#"{
                "schema_version": 1,
                "packs": [
                    {"name":"ocr","version":"0.1.0","binary":"peekaboo-ocr","description":"Local OCR"},
                    {"name":"codec","version":"0.2.0","binary":"peekaboo-codec"}
                ]
            }"#,
        )
        .unwrap();
        fake_executable(&root.join("ocr/0.1.0/peekaboo-ocr"), "exit 0");
        // Present but not executable: still reported as not installed.
        let codec = root.join("codec/0.2.0/peekaboo-codec");
        std::fs::create_dir_all(codec.parent().unwrap()).unwrap();
        std::fs::write(&codec, b"not executable").unwrap();

        let discovery = discover_packs_in(&root, &manifest);
        assert!(discovery.warning.is_none(), "{:?}", discovery.warning);
        assert_eq!(discovery.packs.len(), 2);
        assert_eq!(
            discovery.packs[0],
            PackInfo {
                name: "ocr".to_string(),
                version: "0.1.0".to_string(),
                description: "Local OCR".to_string(),
                installed: true,
            }
        );
        assert_eq!(discovery.packs[1].name, "codec");
        assert_eq!(discovery.packs[1].description, "");
        assert!(!discovery.packs[1].installed);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_manifest_is_empty_without_warning() {
        let root = temp_dir("missing-manifest");
        let discovery = discover_packs_in(&root, &root.join("packs.json"));
        assert!(discovery.packs.is_empty());
        assert!(discovery.warning.is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn malformed_manifest_yields_warning() {
        let root = temp_dir("bad-manifest");
        let manifest = root.join("packs.json");
        std::fs::write(&manifest, "{not json").unwrap();
        let discovery = discover_packs_in(&root, &manifest);
        assert!(discovery.packs.is_empty());
        assert!(
            discovery
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("invalid pack manifest")),
            "{:?}",
            discovery.warning
        );

        std::fs::write(
            &manifest,
            r#"{"schema_version":1,"packs":[{"name":"../evil"}]}"#,
        )
        .unwrap();
        let discovery = discover_packs_in(&root, &manifest);
        assert!(discovery.packs.is_empty());
        assert!(discovery.warning.is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn find_ocr_binary_prefers_env_then_newest_version_then_path() {
        let root = temp_dir("find-bin");
        let old = fake_executable(&root.join("ocr/0.9.0/peekaboo-ocr"), "exit 0");
        let new = fake_executable(&root.join("ocr/0.10.0/peekaboo-ocr"), "exit 0");

        assert_eq!(
            find_ocr_binary_in(None, Some(&root), None),
            Some(new.clone())
        );

        let env_bin = fake_executable(&root.join("custom-ocr"), "exit 0");
        assert_eq!(
            find_ocr_binary_in(Some(env_bin.as_os_str()), Some(&root), None),
            Some(env_bin.clone())
        );

        // A non-executable env override falls through to the installed pack.
        let broken = root.join("broken-ocr");
        std::fs::write(&broken, b"nope").unwrap();
        assert_eq!(
            find_ocr_binary_in(Some(broken.as_os_str()), Some(&root), None),
            Some(new.clone())
        );

        // Removing the newest version falls back to the older one.
        std::fs::remove_file(&new).unwrap();
        assert_eq!(find_ocr_binary_in(None, Some(&root), None), Some(old));

        // PATH fallback when the pack store has nothing.
        let path_dir = root.join("bin");
        let on_path = fake_executable(&path_dir.join(OCR_BINARY_NAME), "exit 0");
        let path_var = std::ffi::OsString::from(path_dir.as_os_str());
        let empty_root = root.join("empty");
        std::fs::create_dir_all(&empty_root).unwrap();
        assert_eq!(
            find_ocr_binary_in(None, Some(&empty_root), Some(path_var.as_os_str())),
            Some(on_path)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn environment_overrides_drive_discovery() {
        let _guard = ENV_LOCK.lock().unwrap();
        let root = temp_dir("env");
        let manifest = root.join("custom.json");
        std::fs::write(
            &manifest,
            r#"{"schema_version":1,"packs":[{"name":"ocr","version":"1.2.3","binary":"peekaboo-ocr","description":"d"}]}"#,
        )
        .unwrap();
        let binary = fake_executable(&root.join("ocr/1.2.3/peekaboo-ocr"), "exit 0");
        // SAFETY: the test holds ENV_LOCK and restores both variables below.
        unsafe {
            std::env::set_var("PEEKABOO_PACKS_DIR", &root);
            std::env::set_var("PEEKABOO_PACKS_MANIFEST", &manifest);
            std::env::remove_var("PEEKABOO_OCR_BIN");
        }
        let discovery = discover_packs();
        assert_eq!(discovery.packs.len(), 1);
        assert_eq!(discovery.packs[0].version, "1.2.3");
        assert!(discovery.packs[0].installed);
        assert_eq!(find_ocr_binary(), Some(binary));
        unsafe {
            std::env::remove_var("PEEKABOO_PACKS_DIR");
            std::env::remove_var("PEEKABOO_PACKS_MANIFEST");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_ocr_parses_text_blocks_and_languages() {
        let dir = temp_dir("parse");
        let script = fake_executable(
            &dir.join("peekaboo-ocr"),
            r#"printf '%s' '{"schema_version":1,"text":"Hello\n你好","blocks":[{"text":"Hello","confidence":0.9,"bbox":[1,2,30,40]},{"text":"你好","confidence":0.8,"bbox":[1,50,30,40]}],"languages":["zh-Hans","en-US"]}'"#,
        );
        let image = dir.join("my shot.png");
        std::fs::write(&image, b"fake").unwrap();
        let cancel = AtomicBool::new(false);
        let result =
            run_ocr_with_binary(Some(&script), &image, Duration::from_secs(5), &cancel).unwrap();
        assert_eq!(result.text, "Hello\n你好");
        assert_eq!(result.blocks.len(), 2);
        assert_eq!(result.blocks[0].text, "Hello");
        assert!((result.blocks[0].confidence.unwrap() - 0.9).abs() < 1e-5);
        assert_eq!(result.blocks[0].bbox, Some([1.0, 2.0, 30.0, 40.0]));
        assert_eq!(result.languages, vec!["zh-Hans", "en-US"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_ocr_passes_the_image_path_as_one_argument() {
        let dir = temp_dir("args");
        let script = fake_executable(
            &dir.join("peekaboo-ocr"),
            r#"case "$1" in *"my shot"*) printf '%s' '{"text":"ok","blocks":[],"languages":[]}' ;; *) echo "bad arg: $1" >&2; exit 4 ;; esac"#,
        );
        let image = dir.join("my shot.png");
        std::fs::write(&image, b"fake").unwrap();
        let cancel = AtomicBool::new(false);
        let result =
            run_ocr_with_binary(Some(&script), &image, Duration::from_secs(5), &cancel).unwrap();
        assert_eq!(result.text, "ok");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_ocr_surfaces_error_json_and_nonzero_exit() {
        let dir = temp_dir("errors");
        let image = dir.join("photo.png");
        std::fs::write(&image, b"fake").unwrap();
        let cancel = AtomicBool::new(false);

        let error_json = fake_executable(
            &dir.join("error-json"),
            r#"printf '%s' '{"schema_version":1,"error":"cannot read image"}'"#,
        );
        let err = run_ocr_with_binary(Some(&error_json), &image, Duration::from_secs(5), &cancel)
            .unwrap_err();
        assert!(err.contains("cannot read image"), "{err}");

        let failing = fake_executable(&dir.join("failing"), "echo boom >&2; exit 3");
        let err = run_ocr_with_binary(Some(&failing), &image, Duration::from_secs(5), &cancel)
            .unwrap_err();
        assert!(err.contains("boom") && err.contains("3"), "{err}");

        let invalid = fake_executable(&dir.join("invalid"), r#"printf '%s' 'not json'"#);
        let err = run_ocr_with_binary(Some(&invalid), &image, Duration::from_secs(5), &cancel)
            .unwrap_err();
        assert!(err.contains("invalid"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_binary_error_names_pack_and_install_command() {
        let cancel = AtomicBool::new(false);
        let err = run_ocr_with_binary(
            None,
            Path::new("photo.png"),
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("ocr"), "{err}");
        assert!(err.contains("packs/ocr/build.sh"), "{err}");

        let missing = PathBuf::from("/nonexistent/peekaboo-ocr");
        let err = run_ocr_with_binary(
            Some(&missing),
            Path::new("photo.png"),
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("packs/ocr/build.sh"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn run_ocr_times_out_and_kills_the_child() {
        let dir = temp_dir("timeout");
        let script = fake_executable(&dir.join("peekaboo-ocr"), "exec sleep 5");
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let err = run_ocr_with_binary(
            Some(&script),
            Path::new("photo.png"),
            Duration::from_millis(200),
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout must not wait for the sleeping child"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_ocr_honours_cancellation() {
        let dir = temp_dir("cancel");
        let script = fake_executable(&dir.join("peekaboo-ocr"), "exec sleep 5");
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let err = run_ocr_with_binary(
            Some(&script),
            Path::new("photo.png"),
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
