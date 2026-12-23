//! Optional OCR sidecar discovery and invocation.
//!
//! OCR is an opt-in sidecar process, never linked into the core binary. The MCP adapter
//! looks for `peekaboo-ocr` (`PEEKABOO_OCR_BIN` or `PATH`), runs `<sidecar> <PATH>`, and
//! expects a JSON object on stdout. When the sidecar is absent the tool fails clearly.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

pub const SIDECAR_NAME: &str = "peekaboo-ocr";
pub const SIDECAR_ENV: &str = "PEEKABOO_OCR_BIN";

/// Sidecar binaries resolved at startup.
#[derive(Debug, Clone, Default)]
pub struct Sidecars {
    pub ocr: Option<PathBuf>,
}

impl Sidecars {
    /// Resolves the OCR sidecar from `PEEKABOO_OCR_BIN`, otherwise from `PATH`.
    pub fn from_env() -> Self {
        let ocr = match std::env::var_os(SIDECAR_ENV) {
            Some(path) => Some(PathBuf::from(path)),
            None => std::env::var_os("PATH").and_then(|path| find_in_path(SIDECAR_NAME, &path)),
        };
        Self { ocr }
    }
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

/// Runs the OCR sidecar on `image` and returns `{"path": ..., "result": <sidecar JSON>}`.
pub fn run_ocr(sidecars: &Sidecars, image: &Path) -> Result<Value, String> {
    let sidecar = sidecars.ocr.as_ref().ok_or_else(|| {
        format!(
            "OCR sidecar '{SIDECAR_NAME}' is not installed; install the optional OCR sidecar or set {SIDECAR_ENV}"
        )
    })?;
    if !is_executable(sidecar) {
        return Err(format!(
            "OCR sidecar '{}' was not found or is not executable",
            sidecar.display()
        ));
    }
    let output = Command::new(sidecar)
        .arg(image)
        .output()
        .map_err(|err| format!("failed to run OCR sidecar '{}': {err}", sidecar.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(format!(
            "OCR sidecar '{}' failed (exit {}): {}",
            sidecar.display(),
            output.status,
            if stderr.is_empty() {
                "no stderr"
            } else {
                stderr
            }
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).map_err(|err| {
        format!(
            "OCR sidecar '{}' returned invalid JSON: {err}",
            sidecar.display()
        )
    })?;
    if !parsed.is_object() {
        return Err(format!(
            "OCR sidecar '{}' must return a JSON object",
            sidecar.display()
        ));
    }
    Ok(json!({ "path": image.display().to_string(), "result": parsed }))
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
        let dir = std::env::temp_dir().join(format!("peekaboo-ocr-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn absent_sidecar_fails_clearly() {
        let err = run_ocr(&Sidecars::default(), Path::new("photo.png")).unwrap_err();
        assert!(err.contains("peekaboo-ocr"), "{err}");
        assert!(err.contains("PEEKABOO_OCR_BIN"), "{err}");

        let missing = Sidecars {
            ocr: Some(PathBuf::from("/nonexistent/peekaboo-ocr")),
        };
        let err = run_ocr(&missing, Path::new("photo.png")).unwrap_err();
        assert!(err.contains("not found or is not executable"), "{err}");
    }

    #[test]
    fn find_in_path_requires_an_executable_file() {
        let dir = temp_dir("path");
        let candidate = dir.join(SIDECAR_NAME);
        std::fs::write(&candidate, b"not executable").unwrap();
        let path_var = std::ffi::OsString::from(dir.as_os_str());
        if cfg!(unix) {
            assert!(find_in_path(SIDECAR_NAME, &path_var).is_none());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&candidate).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&candidate, perms).unwrap();
            assert_eq!(find_in_path(SIDECAR_NAME, &path_var), Some(candidate));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn fake_sidecar(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(SIDECAR_NAME);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn sidecar_json_is_returned_and_failures_are_reported() {
        let dir = temp_dir("run");
        let image = dir.join("shot.png");
        std::fs::write(&image, b"not decoded by the adapter").unwrap();

        let ok = Sidecars {
            ocr: Some(fake_sidecar(
                &dir,
                r#"printf '{"text":"hello","blocks":[]}'"#,
            )),
        };
        let result = run_ocr(&ok, &image).unwrap();
        assert_eq!(result["path"], image.display().to_string());
        assert_eq!(result["result"]["text"], "hello");

        let invalid = Sidecars {
            ocr: Some(fake_sidecar(&dir, "printf 'not json'")),
        };
        assert!(
            run_ocr(&invalid, &image)
                .unwrap_err()
                .contains("invalid JSON")
        );

        let failing = Sidecars {
            ocr: Some(fake_sidecar(&dir, "echo boom >&2; exit 3")),
        };
        let err = run_ocr(&failing, &image).unwrap_err();
        assert!(err.contains("exit") && err.contains("boom"), "{err}");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
