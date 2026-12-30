//! `peekaboo view <PATH>` — launch the GUI shell with an image or folder.
//!
//! Foreground only: the CLI waits for the GUI to exit and reports its status as
//! JSON. No daemon or background process is created. The GUI binary is looked
//! up next to the CLI executable, or via `PEEKABOO_GUI` (useful for custom
//! installs and tests).

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::CliError;

/// JSON result of `peekaboo view`.
#[derive(Debug, Serialize)]
pub struct ViewOutput {
    pub gui: String,
    pub path: String,
    pub exit_code: i32,
}

fn gui_executable() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(path) = std::env::var_os("PEEKABOO_GUI") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(CliError::boxed(
            "io_error",
            format!("PEEKABOO_GUI not found: {}", path.display()),
        ));
    }
    let exe = std::env::current_exe()?;
    let name = if cfg!(windows) {
        "peekaboo-gui.exe"
    } else {
        "peekaboo-gui"
    };
    let candidate = exe.parent().unwrap_or_else(|| Path::new("")).join(name);
    if candidate.is_file() {
        return Ok(candidate);
    }
    Err(CliError::boxed(
        "io_error",
        format!(
            "GUI binary not found next to peekaboo: {} (set PEEKABOO_GUI to override)",
            candidate.display()
        ),
    ))
}

/// A/B comparison launch flags forwarded to `peekaboo-gui` (VIEW-03).
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewCompare<'a> {
    pub path: Option<&'a Path>,
    pub mode: Option<&'a str>,
    pub split: Option<f64>,
    pub diff: bool,
}

pub fn run_view(
    path: &Path,
    profile: Option<&str>,
    control_stdio: bool,
    allow_ui_control: bool,
    compare: &ViewCompare<'_>,
    rendering_intent: Option<&str>,
) -> Result<ViewOutput, Box<dyn Error>> {
    if !path.exists() {
        return Err(CliError::boxed(
            "io_error",
            format!("path does not exist: {}", path.display()),
        ));
    }
    let gui = gui_executable()?;
    let mut cmd = Command::new(&gui);
    cmd.arg(path);
    if let Some(profile) = profile {
        cmd.args(["--profile", profile]);
    }
    if let Some(other) = compare.path {
        cmd.arg("--compare").arg(other);
    }
    if let Some(mode) = compare.mode {
        cmd.args(["--compare-mode", mode]);
    }
    if let Some(split) = compare.split {
        cmd.arg("--split").arg(split.to_string());
    }
    if compare.diff {
        cmd.arg("--diff");
    }
    if let Some(intent) = rendering_intent {
        cmd.args(["--rendering-intent", intent]);
    }
    // Control channel (VIEW-05): the GUI speaks line-JSON on stdio, so the CLI
    // inherits the handles and waits instead of capturing output for its own
    // JSON result — the channel owns stdout while the window runs.
    if control_stdio {
        if allow_ui_control {
            cmd.arg("--allow-ui-control");
        }
        let status = cmd.status()?;
        let exit_code = status.code().unwrap_or(-1);
        if exit_code != 0 {
            return Err(CliError::boxed(
                "error",
                format!("peekaboo-gui exited with status {exit_code} (control channel)"),
            ));
        }
        return Ok(ViewOutput {
            gui: gui.display().to_string(),
            path: path.display().to_string(),
            exit_code,
        });
    }
    let out = cmd.output()?;
    let exit_code = out.status.code().unwrap_or(-1);
    if exit_code != 0 {
        return Err(gui_failure(exit_code, &out.stderr));
    }
    Ok(ViewOutput {
        gui: gui.display().to_string(),
        path: path.display().to_string(),
        exit_code,
    })
}

/// Wraps a non-zero GUI exit and its captured stderr pipe into a `CliError` so the
/// CLI's outer handler emits structured error JSON on its own stderr. Works with
/// release GUI-subsystem binaries on Windows because `cmd.output()` passes pipe
/// handles directly rather than relying on an attached console.
fn gui_failure(exit_code: i32, stderr: &[u8]) -> Box<dyn Error> {
    let detail = String::from_utf8_lossy(stderr).trim().to_string();
    CliError::boxed(
        "error",
        format!(
            "peekaboo-gui exited with status {exit_code}: {}",
            if detail.is_empty() {
                "no diagnostic"
            } else {
                &detail
            }
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorDetail, ErrorOutput, SCHEMA_VERSION, classify};

    fn structured_json(err: &(dyn Error + 'static)) -> serde_json::Value {
        let (code, message, format) = classify(err);
        serde_json::to_value(ErrorOutput {
            error: ErrorDetail {
                code,
                message,
                format,
            },
            schema_version: SCHEMA_VERSION,
        })
        .unwrap()
    }

    #[test]
    fn missing_path_and_gui_stderr_map_to_structured_error_json() {
        let err = run_view(
            Path::new("/nonexistent/peekaboo-view-test"),
            None,
            false,
            false,
            &ViewCompare::default(),
            None,
        )
        .unwrap_err();
        let json = structured_json(&*err);
        assert_eq!(json["schema_version"], serde_json::json!(SCHEMA_VERSION));
        assert_eq!(json["error"]["code"], "io_error");

        let err = gui_failure(1, b"peekaboo-gui: decode failed: unsupported AVIF");
        let json = structured_json(&*err);
        assert_eq!(json["error"]["code"], "error");
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("decode failed: unsupported AVIF")
        );
        let empty = structured_json(&*gui_failure(2, b"  \n"));
        assert!(
            empty["error"]["message"]
                .as_str()
                .unwrap()
                .ends_with("no diagnostic")
        );
    }

    #[cfg(unix)]
    #[test]
    fn piped_stderr_from_child_gui_reaches_cli_error_json() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Mutex;

        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap();

        let dir = std::env::temp_dir().join(format!("peekaboo-view-stub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("photo.png");
        std::fs::write(&input, b"not a real png").unwrap();
        let stub = dir.join("fake-gui");
        std::fs::write(
            &stub,
            b"#!/bin/sh\nprintf 'gui diagnostic: cannot open' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let previous = std::env::var_os("PEEKABOO_GUI");
        // SAFETY: serialized by ENV_LOCK and restored before returning.
        unsafe { std::env::set_var("PEEKABOO_GUI", &stub) };
        let result = run_view(&input, None, false, false, &ViewCompare::default(), None);
        // SAFETY: same ENV_LOCK guard still held; previous environment restored.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("PEEKABOO_GUI", value),
                None => std::env::remove_var("PEEKABOO_GUI"),
            }
        }

        let err = result.unwrap_err();
        let json = structured_json(&*err);
        assert_eq!(json["error"]["code"], "error");
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("gui diagnostic: cannot open")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
