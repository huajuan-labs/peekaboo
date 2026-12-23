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
#[derive(Serialize)]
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

pub fn run_view(path: &Path, profile: Option<&str>) -> Result<ViewOutput, Box<dyn Error>> {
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
    // Capture the GUI's output so the CLI contract (JSON on stdout, structured
    // error JSON on stderr) holds even when the child prints diagnostics.
    let out = cmd.output()?;
    let exit_code = out.status.code().unwrap_or(-1);
    if exit_code != 0 {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(CliError::boxed(
            "error",
            format!(
                "peekaboo-gui exited with status {exit_code}: {}",
                if detail.is_empty() {
                    "no diagnostic"
                } else {
                    &detail
                }
            ),
        ));
    }
    Ok(ViewOutput {
        gui: gui.display().to_string(),
        path: path.display().to_string(),
        exit_code,
    })
}
