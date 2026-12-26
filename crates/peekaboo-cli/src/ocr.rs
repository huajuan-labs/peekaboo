//! Thin `peekaboo ocr <PATH>` alias over an installed OCR sidecar.
//!
//! This is a convenience wrapper, not an AI feature: it never downloads a model,
//! never spawns a daemon and never links an OCR engine into the core viewer.
//! Discovery is offline: `PEEKABOO_OCR_BIN`, `PATH`, then the newest installed
//! `ocr/<version>/<SIDECAR_FILE>` in the pack store.

use std::error::Error;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::{CliError, emit};

/// Pack name whose quarantine state guards this alias (shared with the pack store).
const OCR_PACK_NAME: &str = "ocr";

pub const SIDECAR_ENV: &str = "PEEKABOO_OCR_BIN";
#[cfg(target_os = "windows")]
pub const SIDECAR_FILE: &str = "peekaboo-ocr.exe";
#[cfg(not(target_os = "windows"))]
pub const SIDECAR_FILE: &str = "peekaboo-ocr";

pub(crate) fn resolve_sidecar() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(env) = std::env::var_os(SIDECAR_ENV).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env);
        if is_executable(&path) {
            return Ok(path);
        }
        return Err(CliError::boxed(
            "pack_missing",
            format!(
                "OCR sidecar from {SIDECAR_ENV} not found or not executable: {}",
                path.display()
            ),
        ));
    }
    if let Some(path) = std::env::var_os("PATH").and_then(|path| find_in_path(SIDECAR_FILE, &path))
    {
        return Ok(path);
    }
    if let Some(path) = installed_ocr_pack() {
        return Ok(path);
    }
    Err(CliError::boxed(
        "pack_missing",
        format!(
            "OCR sidecar '{SIDECAR_FILE}' is not installed; run 'bash packs/ocr/build.sh' (macOS) or 'powershell -File packs\\ocr-windows\\build.ps1' (Windows), or set {SIDECAR_ENV}"
        ),
    ))
}

pub(crate) fn run_ocr(image: &Path, compact: bool) -> Result<(), Box<dyn Error>> {
    let quarantine = peekaboo_packs::PackStore::default_root()
        .ok()
        .map(|root| peekaboo_packs::QuarantineStore::new(&root));
    if let Some(store) = &quarantine
        && let Ok(Some(reason)) = store.quarantine_reason(OCR_PACK_NAME)
    {
        return Err(CliError::boxed(
            "pack_quarantined",
            format!("OCR sidecar is quarantined: {reason}"),
        ));
    }
    let sidecar = resolve_sidecar()?;
    let record_crash = || {
        if let Some(store) = &quarantine {
            let _ = store.record_crash(OCR_PACK_NAME, peekaboo_packs::quarantine::now_secs());
        }
    };
    let output = Command::new(&sidecar).arg(image).output().map_err(|err| {
        record_crash();
        CliError::boxed(
            "pack_error",
            format!("failed to run OCR sidecar '{}': {err}", sidecar.display()),
        )
    })?;
    if !output.status.success() {
        record_crash();
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CliError::boxed(
            "pack_error",
            format!(
                "OCR sidecar '{}' failed (exit {}): {}",
                sidecar.display(),
                output.status,
                stderr.trim()
            ),
        ));
    }
    let result: Value = serde_json::from_slice(&output.stdout).map_err(|err| {
        CliError::boxed(
            "pack_error",
            format!("OCR sidecar returned invalid JSON: {err}"),
        )
    })?;
    if !result.is_object() {
        return Err(CliError::boxed(
            "pack_error",
            "OCR sidecar must return a JSON object",
        ));
    }
    emit(
        &json!({
            "path": image.display().to_string(),
            "result": result,
            "schema_version": 1,
        }),
        !compact,
    );
    Ok(())
}

fn installed_ocr_pack() -> Option<PathBuf> {
    let root = std::env::var_os("PEEKABOO_PACKS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(packs_root)?;
    installed_ocr_pack_in(&root)
}

fn packs_root() -> Option<PathBuf> {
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

fn installed_ocr_pack_in(root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(root.join("ocr"))
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path().join(SIDECAR_FILE))
        .filter(|candidate| is_executable(candidate))
        .collect();
    candidates.sort();
    candidates.pop()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-cli-ocr-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discovers_windows_exe_in_pack_store() {
        let root = temp_dir("store");
        let p = root.join("ocr/0.1.0").join(SIDECAR_FILE);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"fake").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }
        assert_eq!(installed_ocr_pack_in(&root), Some(p));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn finds_platform_filename_in_path() {
        let dir = temp_dir("path");
        let p = dir.join(SIDECAR_FILE);
        std::fs::write(&p, b"fake").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }
        assert_eq!(find_in_path(SIDECAR_FILE, OsStr::new(&dir)), Some(p));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
