//! Local AI retouch plugin protocol (PLUG-03).
//!
//! The viewer speaks one line of JSON on stdin to a user-supplied local backend
//! and reads line-JSON progress/result events from stdout. No network client,
//! model weights or `peekaboo-packs` linkage lives in the viewer (M4-04).
//!
//! Request (viewer -> backend stdin):
//! ```json
//! {"schema_version":1,"id":"...","op":"retouch","mode":"erase|inpaint|text_edit",
//!  "image":"/abs/source","output":"/abs/result.png","rect":[x,y,w,h]|null,
//!  "mask":"/abs/mask.png"|null,"prompt":"...","width":1000,"height":800}
//! ```
//! Response (backend -> viewer stdout, one JSON object per line):
//! ```json
//! {"schema_version":1,"event":"progress","progress":42,"stage":"denoise"}
//! {"schema_version":1,"event":"result","output":"/abs/result.png"}
//! {"schema_version":1,"event":"error","error":"model not found"}
//! ```

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::plugins;

/// Pack name and binary used by the local retouch sidecar.
pub const RETOUCH_PACK_NAME: &str = "retouch";
pub const RETOUCH_BINARY_NAME: &str = "peekaboo-retouch";
/// Documentation pointer shown when no local backend is configured.
pub const RETOUCH_INSTALL_HINT: &str = "docs/RETOUCH.md";
/// Upper bound on one retouch result PNG (64 MiB).
pub const MAX_RETOUCH_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Upper bound on one prompt (characters).
pub const MAX_PROMPT_LEN: usize = 200;
/// Default upper bound for one local retouch run.
pub const RETOUCH_TIMEOUT: Duration = Duration::from_secs(180);
/// Interval used to surface progress to the UI while a backend runs.
pub const PROGRESS_POLL_MS: u64 = 250;

/// The three local retouch operations exposed by the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetouchMode {
    /// Object erase / inpainting driven by a selection or mask.
    Erase,
    /// Restore or clean the selected region.
    Inpaint,
    /// Replace text inside the selected region with the prompt.
    TextEdit,
}

impl RetouchMode {
    pub const ALL: [Self; 3] = [Self::Erase, Self::Inpaint, Self::TextEdit];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Erase => "erase",
            Self::Inpaint => "inpaint",
            Self::TextEdit => "text_edit",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Erase => crate::i18n::tr("消除"),
            Self::Inpaint => crate::i18n::tr("修复"),
            Self::TextEdit => crate::i18n::tr("改字"),
        }
    }

    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::Erase => "remove the selected object and fill the area naturally",
            Self::Inpaint => "inpaint the selected area consistently with surrounding pixels",
            Self::TextEdit => "replace the text in the selected area with the requested text",
        }
    }
}

/// One retouch request sent to a local backend as a single JSON line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetouchRequest {
    pub id: String,
    pub mode: RetouchMode,
    /// Read-only source path (absolute).
    pub image: PathBuf,
    /// Selection in source pixels `[x, y, w, h]`, or `None` for the whole image.
    pub rect: Option<[u32; 4]>,
    /// Optional mask PNG path in source coordinates.
    pub mask: Option<PathBuf>,
    pub prompt: String,
    /// New PNG path; must never equal `image`.
    pub output: PathBuf,
    pub source_width: u32,
    pub source_height: u32,
}

impl RetouchRequest {
    pub fn new(
        mode: RetouchMode,
        image: PathBuf,
        rect: Option<[u32; 4]>,
        prompt: String,
        output: PathBuf,
        source_width: u32,
        source_height: u32,
    ) -> Self {
        let id = format!(
            "retouch-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        Self {
            id,
            mode,
            image,
            rect,
            mask: None,
            prompt,
            output,
            source_width,
            source_height,
        }
    }

    /// Serialises the request as one line of JSON (no embedded newlines).
    pub fn to_json_line(&self) -> String {
        json!({
            "schema_version": 1,
            "id": self.id,
            "op": "retouch",
            "mode": self.mode.as_str(),
            "image": self.image,
            "output": self.output,
            "rect": self.rect,
            "mask": self.mask,
            "prompt": self.prompt,
            "width": self.source_width,
            "height": self.source_height,
        })
        .to_string()
    }

    /// Picks a new, non-overwriting PNG path beside `image`.
    pub fn unique_output(image: &Path) -> Result<PathBuf, String> {
        let parent = image
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stem = image
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("image");
        for index in 1..=9999_u32 {
            let name = if index == 1 {
                format!("{stem}-retouch.png")
            } else {
                format!("{stem}-retouch-{index}.png")
            };
            let target = parent.join(name);
            if !target.exists() {
                return Ok(target);
            }
        }
        Err(format!(
            "cannot choose a free retouch output name beside '{}'",
            image.display()
        ))
    }
}

/// Progress event emitted by a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetouchProgressEvent {
    pub percent: u8,
    pub stage: String,
}

/// One parsed line-JSON event from a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetouchEvent {
    Progress(RetouchProgressEvent),
    Result { output: PathBuf },
    Error(String),
}

/// Parses one stdout line of the line-JSON protocol.
pub fn parse_retouch_line(line: &str) -> Result<RetouchEvent, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty line".to_string());
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|err| format!("invalid JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "expected a JSON object".to_string())?;
    if let Some(version) = object.get("schema_version")
        && version.as_u64() != Some(1)
    {
        return Err(format!("unsupported schema_version {version}"));
    }
    let event = object.get("event").and_then(Value::as_str);
    if let Some(error) = object.get("error")
        && (event.is_none() || event == Some("error"))
    {
        let message = error
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        return Ok(RetouchEvent::Error(message));
    }
    match event {
        Some("progress") => {
            let raw = object
                .get("progress")
                .and_then(Value::as_u64)
                .ok_or_else(|| "progress must be an integer 0..100".to_string())?;
            if raw > 100 {
                return Err(format!("progress {raw} out of range 0..100"));
            }
            Ok(RetouchEvent::Progress(RetouchProgressEvent {
                percent: raw as u8,
                stage: object
                    .get("stage")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            }))
        }
        Some("result") => {
            let output = object
                .get("output")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "result requires a non-empty 'output' path".to_string())?;
            Ok(RetouchEvent::Result {
                output: PathBuf::from(output),
            })
        }
        Some(other) => Err(format!("unknown event '{other}'")),
        None => Err("missing 'event' field".to_string()),
    }
}

/// Shared cooperative progress/cancel state for one in-flight retouch run.
#[derive(Debug, Default)]
pub struct RetouchControl {
    cancel: AtomicBool,
    percent: AtomicU8,
    stage: Mutex<String>,
}

impl RetouchControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn update(&self, percent: u8, stage: &str) {
        self.percent.store(percent.min(100), Ordering::Relaxed);
        if let Ok(mut slot) = self.stage.lock() {
            *slot = stage.chars().take(80).collect();
        }
    }

    pub fn snapshot(&self) -> (u8, String) {
        (
            self.percent.load(Ordering::Relaxed),
            self.stage
                .lock()
                .map(|slot| slot.clone())
                .unwrap_or_default(),
        )
    }
}

/// Locates the local retouch backend: `PEEKABOO_RETOUCH_BIN` when set and
/// executable, otherwise the newest installed `retouch/<version>/peekaboo-retouch`,
/// otherwise `peekaboo-retouch` on `PATH`. Purely local; never downloads anything.
pub fn find_retouch_binary() -> Option<PathBuf> {
    let env_bin = std::env::var_os("PEEKABOO_RETOUCH_BIN");
    let root = plugins::packs_root();
    let path_var = std::env::var_os("PATH");
    find_retouch_binary_in(env_bin.as_deref(), root.as_deref(), path_var.as_deref())
}

/// Same as [`find_retouch_binary`] with explicit inputs (used by tests).
pub fn find_retouch_binary_in(
    env_bin: Option<&OsStr>,
    root: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(bin) = env_bin.filter(|value| !value.is_empty()) {
        let bin = PathBuf::from(bin);
        if plugins::is_executable(&bin) {
            return Some(bin);
        }
    }
    if let Some(root) = root
        && let Some(bin) = plugins::newest_pack_binary(root, RETOUCH_PACK_NAME, RETOUCH_BINARY_NAME)
    {
        return Some(bin);
    }
    path_var.and_then(|var| plugins::find_in_path(RETOUCH_BINARY_NAME, var))
}

/// Quarantine reason for the retouch sidecar, if it is currently quarantined (M4-06).
pub fn retouch_quarantine_reason() -> Option<String> {
    let root = plugins::packs_root()?;
    plugins::quarantine_reason_in(&root, RETOUCH_PACK_NAME)
}

fn missing_retouch_error() -> String {
    format!(
        "local retouch backend '{RETOUCH_PACK_NAME}' is not installed; set PEEKABOO_RETOUCH_BIN to a local executable (see {RETOUCH_INSTALL_HINT}; no download)"
    )
}

/// Validates a request before launching any process.
pub fn validate_request(request: &RetouchRequest) -> Result<(), String> {
    if !request.image.is_absolute() || !request.output.is_absolute() {
        return Err("retouch image and output paths must be absolute".to_string());
    }
    if !request.image.is_file() {
        return Err(format!(
            "retouch source '{}' does not exist",
            request.image.display()
        ));
    }
    if same_path(&request.image, &request.output) {
        return Err("retouch output must never be the source image".to_string());
    }
    if request.output.exists() {
        return Err(format!(
            "retouch output '{}' already exists; refusing to overwrite",
            request.output.display()
        ));
    }
    if request.output.extension().and_then(OsStr::to_str) != Some("png") {
        return Err("retouch output must be a .png file".to_string());
    }
    if request.prompt.chars().count() > MAX_PROMPT_LEN {
        return Err(format!(
            "retouch prompt exceeds {MAX_PROMPT_LEN} characters"
        ));
    }
    if let Some([x, y, w, h]) = request.rect {
        if w == 0 || h == 0 {
            return Err("retouch selection must have positive width and height".to_string());
        }
        let x_end = u64::from(x) + u64::from(w);
        let y_end = u64::from(y) + u64::from(h);
        if x_end > u64::from(request.source_width) || y_end > u64::from(request.source_height) {
            return Err("retouch selection is outside the source image".to_string());
        }
    }
    if let Some(mask) = &request.mask
        && !mask.is_file()
    {
        return Err(format!("retouch mask '{}' does not exist", mask.display()));
    }
    Ok(())
}

fn same_path(a: &Path, b: &Path) -> bool {
    let canon_a = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let canon_b = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    canon_a == canon_b
}

/// Validates the PNG returned by a backend: bounded size, exact requested path,
/// valid PNG signature and never the source image.
pub fn validate_output(request: &RetouchRequest) -> Result<u64, String> {
    let output = &request.output;
    if same_path(&request.image, output) {
        return Err("retouch output must never be the source image".to_string());
    }
    let meta = std::fs::metadata(output).map_err(|err| {
        format!(
            "retouch backend did not write '{}': {err}",
            output.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "retouch output '{}' is not a file",
            output.display()
        ));
    }
    if meta.len() > MAX_RETOUCH_OUTPUT_BYTES {
        return Err(format!(
            "retouch output {} bytes exceeds the {MAX_RETOUCH_OUTPUT_BYTES} byte cap",
            meta.len()
        ));
    }
    let mut header = [0_u8; 8];
    use std::io::Read;
    let mut file = std::fs::File::open(output)
        .map_err(|err| format!("cannot read retouch output '{}': {err}", output.display()))?;
    if file.read_exact(&mut header).is_err() || header != *b"\x89PNG\r\n\x1a\n" {
        return Err(format!(
            "retouch output '{}' is not a valid PNG",
            output.display()
        ));
    }
    Ok(meta.len())
}

/// Runs the local retouch backend on `request` with timeout, cooperative cancel
/// and streaming progress. The source image is only ever passed by path.
pub fn run_retouch(
    request: &RetouchRequest,
    timeout: Duration,
    control: &RetouchControl,
) -> Result<PathBuf, String> {
    let binary = find_retouch_binary();
    run_retouch_in(
        binary.as_deref(),
        request,
        timeout,
        control,
        plugins::packs_root().as_deref(),
    )
}

/// Same as [`run_retouch`] with an explicit binary (used by tests; no quarantine writes).
#[cfg(test)]
pub fn run_retouch_with_binary(
    binary: Option<&Path>,
    request: &RetouchRequest,
    timeout: Duration,
    control: &RetouchControl,
) -> Result<PathBuf, String> {
    run_retouch_in(binary, request, timeout, control, None)
}

fn run_retouch_in(
    binary: Option<&Path>,
    request: &RetouchRequest,
    timeout: Duration,
    control: &RetouchControl,
    quarantine_root: Option<&Path>,
) -> Result<PathBuf, String> {
    validate_request(request)?;
    if let Some(root) = quarantine_root
        && let Some(reason) = plugins::quarantine_reason_in(root, RETOUCH_PACK_NAME)
    {
        return Err(format!(
            "retouch pack '{RETOUCH_PACK_NAME}' is quarantined: {reason}"
        ));
    }
    let Some(binary) = binary else {
        return Err(missing_retouch_error());
    };
    if !plugins::is_executable(binary) {
        return Err(format!(
            "retouch backend '{}' is missing or not executable; set PEEKABOO_RETOUCH_BIN to a local executable (see {RETOUCH_INSTALL_HINT})",
            binary.display()
        ));
    }

    let mut child = match Command::new(binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            if let Some(root) = quarantine_root {
                plugins::record_crash_in(root, RETOUCH_PACK_NAME);
            }
            return Err(format!(
                "failed to start retouch pack '{RETOUCH_PACK_NAME}' ('{}'): {err}",
                binary.display()
            ));
        }
    };
    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = writeln!(stdin, "{}", request.to_json_line())
    {
        stop_child::<(), ()>(&mut child, None, None);
        return Err(format!("failed to write retouch request: {err}"));
    }

    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let stdout_reader = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let item = line.map_err(|err| format!("stdout read failed: {err}"));
                if tx.send(item).is_err() {
                    break;
                }
            }
        })
    });
    let stderr_reader = child.stderr.take().map(plugins::spawn_reader);
    let deadline = Instant::now() + timeout;

    let mut outcome: Option<Result<PathBuf, String>> = None;
    let status;
    loop {
        if control.is_cancelled() {
            stop_child(&mut child, stdout_reader, stderr_reader);
            let _ = std::fs::remove_file(&request.output);
            return Err("retouch cancelled".to_string());
        }
        if Instant::now() >= deadline {
            stop_child(&mut child, stdout_reader, stderr_reader);
            let _ = std::fs::remove_file(&request.output);
            return Err(format!(
                "retouch timed out after {} ms",
                timeout.as_millis()
            ));
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => {
                if let Err(err) = handle_line(&line, request, control, &mut outcome) {
                    stop_child(&mut child, stdout_reader, stderr_reader);
                    let _ = std::fs::remove_file(&request.output);
                    return Err(err);
                }
            }
            Ok(Err(err)) => {
                stop_child(&mut child, stdout_reader, stderr_reader);
                let _ = std::fs::remove_file(&request.output);
                return Err(format!(
                    "retouch pack '{RETOUCH_PACK_NAME}' produced invalid output: {err}"
                ));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {}
        }
        match child.try_wait() {
            Ok(Some(exit)) => {
                // Drain any final buffered lines before deciding the run ended.
                while let Ok(Ok(line)) = rx.recv_timeout(Duration::from_millis(20)) {
                    if let Err(err) = handle_line(&line, request, control, &mut outcome) {
                        stop_child(&mut child, stdout_reader, stderr_reader);
                        let _ = std::fs::remove_file(&request.output);
                        return Err(err);
                    }
                }
                status = Some(exit);
                break;
            }
            Ok(None) => {}
            Err(err) => {
                stop_child(&mut child, stdout_reader, stderr_reader);
                let _ = std::fs::remove_file(&request.output);
                return Err(format!(
                    "failed to wait for retouch pack '{RETOUCH_PACK_NAME}': {err}"
                ));
            }
        }
    }
    join_reader(stdout_reader);
    let stderr = join_reader(stderr_reader);
    let stderr_text = String::from_utf8_lossy(&stderr);

    match outcome {
        Some(Ok(output)) => {
            if let Err(err) = validate_output(request) {
                let _ = std::fs::remove_file(&request.output);
                if let Some(root) = quarantine_root {
                    plugins::record_crash_in(root, RETOUCH_PACK_NAME);
                }
                return Err(format!(
                    "retouch pack '{RETOUCH_PACK_NAME}' returned an invalid result: {err}"
                ));
            }
            Ok(output)
        }
        Some(Err(message)) => {
            let _ = std::fs::remove_file(&request.output);
            if status.is_some_and(|s| !s.success())
                && let Some(root) = quarantine_root
            {
                plugins::record_crash_in(root, RETOUCH_PACK_NAME);
            }
            Err(message)
        }
        None => {
            let _ = std::fs::remove_file(&request.output);
            if status.is_some_and(|s| !s.success())
                && let Some(root) = quarantine_root
            {
                plugins::record_crash_in(root, RETOUCH_PACK_NAME);
            }
            let detail = stderr_text.trim();
            let status_text = status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "unknown status".to_string());
            Err(format!(
                "retouch pack '{RETOUCH_PACK_NAME}' exited with {status_text} without a result: {}",
                if detail.is_empty() {
                    "no error output"
                } else {
                    detail
                }
            ))
        }
    }
}

fn handle_line(
    line: &str,
    request: &RetouchRequest,
    control: &RetouchControl,
    outcome: &mut Option<Result<PathBuf, String>>,
) -> Result<(), String> {
    if line.trim().is_empty() {
        return Ok(());
    }
    match parse_retouch_line(line) {
        Ok(RetouchEvent::Progress(progress)) => {
            control.update(progress.percent, &progress.stage);
            Ok(())
        }
        Ok(RetouchEvent::Result { output }) => {
            // A backend may only report the exact output path we requested.
            if output != request.output {
                *outcome = Some(Err(format!(
                    "retouch pack '{RETOUCH_PACK_NAME}' reported unexpected output '{}' (expected '{}')",
                    output.display(),
                    request.output.display()
                )));
            } else {
                *outcome = Some(Ok(output));
            }
            Ok(())
        }
        Ok(RetouchEvent::Error(message)) => {
            *outcome = Some(Err(format!(
                "retouch pack '{RETOUCH_PACK_NAME}' failed: {message}"
            )));
            Ok(())
        }
        Err(err) => Err(format!(
            "retouch pack '{RETOUCH_PACK_NAME}' returned invalid output: {err} (line: {})",
            line.trim().chars().take(120).collect::<String>()
        )),
    }
}

fn stop_child<S: Send + 'static, E: Send + 'static>(
    child: &mut std::process::Child,
    stdout_reader: Option<JoinHandle<S>>,
    stderr_reader: Option<JoinHandle<E>>,
) {
    let _ = child.kill();
    let _ = child.wait();
    if let Some(handle) = stdout_reader {
        let _ = handle.join();
    }
    if let Some(handle) = stderr_reader {
        let _ = handle.join();
    }
}

fn join_reader<R: Send + Default + 'static>(reader: Option<JoinHandle<R>>) -> R {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-retouch-{tag}-{stamp}"));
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

    fn request_in(dir: &Path) -> RetouchRequest {
        let source = dir.join("photo.png");
        std::fs::write(&source, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let output = RetouchRequest::unique_output(&source).unwrap();
        RetouchRequest::new(
            RetouchMode::Erase,
            source,
            Some([10, 20, 30, 40]),
            "remove the object".to_string(),
            output,
            100,
            200,
        )
    }

    #[test]
    fn request_serialises_one_line_with_selection_and_prompt() {
        let dir = temp_dir("line");
        let req = request_in(&dir);
        let line = req.to_json_line();
        assert!(!line.contains('\n'));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["op"], "retouch");
        assert_eq!(value["mode"], "erase");
        assert_eq!(value["rect"], json!([10, 20, 30, 40]));
        assert_eq!(value["prompt"], "remove the object");
        assert_eq!(value["width"], 100);
        assert_eq!(value["height"], 200);
        assert_eq!(value["output"].as_str(), req.output.to_str());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_line_json_events_and_reject_malformed_output() {
        assert_eq!(
            parse_retouch_line(
                r#"{"schema_version":1,"event":"progress","progress":42,"stage":"denoise"}"#
            ),
            Ok(RetouchEvent::Progress(RetouchProgressEvent {
                percent: 42,
                stage: "denoise".to_string(),
            }))
        );
        assert_eq!(
            parse_retouch_line(r#"{"schema_version":1,"event":"result","output":"/tmp/out.png"}"#),
            Ok(RetouchEvent::Result {
                output: PathBuf::from("/tmp/out.png")
            })
        );
        assert_eq!(
            parse_retouch_line(r#"{"event":"error","error":"no model"}"#),
            Ok(RetouchEvent::Error("no model".to_string()))
        );
        for bad in [
            "not json",
            "{}",
            r#"{"event":"progress","progress":101}"#,
            r#"{"event":"result"}"#,
            r#"{"event":"unknown"}"#,
            r#"{"schema_version":2,"event":"result","output":"/tmp/x.png"}"#,
        ] {
            assert!(parse_retouch_line(bad).is_err(), "bad line {bad}");
        }
    }

    #[test]
    fn validation_protects_source_prompt_and_selection() {
        let dir = temp_dir("validate");
        let req = request_in(&dir);
        assert_eq!(validate_request(&req), Ok(()));

        let overwrite = RetouchRequest {
            output: req.image.clone(),
            ..req.clone()
        };
        assert!(
            validate_request(&overwrite)
                .unwrap_err()
                .contains("never be the source")
        );

        let mut bad_rect = req.clone();
        bad_rect.rect = Some([90, 0, 20, 10]);
        assert!(validate_request(&bad_rect).unwrap_err().contains("outside"));

        let mut long_prompt = req.clone();
        long_prompt.prompt = "x".repeat(MAX_PROMPT_LEN + 1);
        assert!(
            validate_request(&long_prompt)
                .unwrap_err()
                .contains("exceeds")
        );

        let mut non_png = req.clone();
        non_png.output = dir.join("result.jpg");
        assert!(validate_request(&non_png).unwrap_err().contains(".png"));

        let existing = req.clone();
        std::fs::write(&existing.output, b"already here").unwrap();
        assert!(
            validate_request(&existing)
                .unwrap_err()
                .contains("already exists")
        );
        std::fs::remove_file(&existing.output).unwrap();

        assert_eq!(
            RetouchRequest::unique_output(&req.image).unwrap(),
            req.output
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn find_binary_prefers_env_then_newest_pack_then_path() {
        let dir = temp_dir("find");
        let old = fake_executable(&dir.join("retouch/0.9.0/peekaboo-retouch"), "exit 0");
        let new = fake_executable(&dir.join("retouch/0.10.0/peekaboo-retouch"), "exit 0");
        assert_eq!(
            find_retouch_binary_in(None, Some(&dir), None),
            Some(new.clone())
        );
        let env_bin = fake_executable(&dir.join("custom-retouch"), "exit 0");
        assert_eq!(
            find_retouch_binary_in(Some(env_bin.as_os_str()), Some(&dir), None),
            Some(env_bin)
        );
        std::fs::remove_file(&new).unwrap();
        assert_eq!(find_retouch_binary_in(None, Some(&dir), None), Some(old));
        let bin_dir = dir.join("bin");
        let on_path = fake_executable(&bin_dir.join(RETOUCH_BINARY_NAME), "exit 0");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            find_retouch_binary_in(None, Some(&empty), Some(bin_dir.as_os_str())),
            Some(on_path)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_binary_error_names_pack_and_docs() {
        let dir = temp_dir("missing");
        let req = request_in(&dir);
        let control = RetouchControl::new();
        let err =
            run_retouch_with_binary(None, &req, Duration::from_secs(5), &control).unwrap_err();
        assert!(err.contains(RETOUCH_PACK_NAME), "{err}");
        assert!(err.contains(RETOUCH_INSTALL_HINT), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_retouch_streams_progress_and_writes_new_png() {
        let dir = temp_dir("success");
        let req = request_in(&dir);
        let script = fake_executable(
            &dir.join("backend"),
            r#"read -r line
case "$line" in
  *"remove the object"*) ;;
  *) echo "unexpected request" >&2; exit 3 ;;
esac
out=$(printf '%s' "$line" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
printf '%s\n' '{"schema_version":1,"event":"progress","progress":30,"stage":"masking"}'
printf '%s\n' '{"schema_version":1,"event":"progress","progress":90,"stage":"fill"}'
printf '\211PNG\r\n\032\nfake' > "$out"
printf '%s\n' "{\"schema_version\":1,\"event\":\"result\",\"output\":\"$out\"}""#,
        );
        let control = RetouchControl::new();
        let output =
            run_retouch_with_binary(Some(&script), &req, Duration::from_secs(5), &control).unwrap();
        assert_eq!(output, req.output);
        assert_eq!(control.snapshot(), (90, "fill".to_string()));
        assert_eq!(std::fs::read(&req.image).unwrap(), b"\x89PNG\r\n\x1a\nfake");
        assert!(
            std::fs::read(&output)
                .unwrap()
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_retouch_surfaces_backend_error_and_cleans_partial_output() {
        let dir = temp_dir("error");
        let req = request_in(&dir);
        let script = fake_executable(
            &dir.join("backend"),
            r#"read -r line
out=$(printf '%s' "$line" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
printf '\211PNG\r\n\032\npartial' > "$out"
printf '%s\n' '{"schema_version":1,"event":"error","error":"backend missing weights"}'"#,
        );
        let control = RetouchControl::new();
        let err = run_retouch_with_binary(Some(&script), &req, Duration::from_secs(5), &control)
            .unwrap_err();
        assert!(err.contains("backend missing weights"), "{err}");
        assert!(err.contains(RETOUCH_PACK_NAME), "{err}");
        assert!(!req.output.exists());
        assert_eq!(std::fs::read(&req.image).unwrap(), b"\x89PNG\r\n\x1a\nfake");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_retouch_honours_timeout_and_cancel_and_leaves_source_untouched() {
        let dir = temp_dir("cancel");
        let req = request_in(&dir);
        let script = fake_executable(&dir.join("backend"), "read -r line\nexec sleep 5");

        let control = RetouchControl::new();
        let started = Instant::now();
        let err =
            run_retouch_with_binary(Some(&script), &req, Duration::from_millis(200), &control)
                .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));

        let control = RetouchControl::new();
        control.cancel();
        let err = run_retouch_with_binary(Some(&script), &req, Duration::from_secs(5), &control)
            .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert_eq!(std::fs::read(&req.image).unwrap(), b"\x89PNG\r\n\x1a\nfake");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_retouch_rejects_non_png_and_wrong_output_path() {
        let dir = temp_dir("badout");
        let req = request_in(&dir);
        let script = fake_executable(
            &dir.join("backend"),
            r#"read -r line
out=$(printf '%s' "$line" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
printf 'not a png' > "$out"
printf '%s\n' "{\"schema_version\":1,\"event\":\"result\",\"output\":\"$out\"}""#,
        );
        let control = RetouchControl::new();
        let err = run_retouch_with_binary(Some(&script), &req, Duration::from_secs(5), &control)
            .unwrap_err();
        assert!(err.contains("not a valid PNG"), "{err}");
        assert!(!req.output.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
