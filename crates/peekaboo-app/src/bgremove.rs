//! On-demand local background removal pack (M4-03).
//!
//! Runs only after an explicit user click in a separate local process, shows
//! progress, can be cancelled, and writes a new PNG beside the source. The
//! viewer stays GPU-free and unaware of the backend implementation.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::plugins;
use crate::retouch::RetouchControl;

/// Pack name and binary used by the local background removal sidecar.
pub const BGREMOVE_PACK_NAME: &str = "bgremove";
pub const BGREMOVE_BINARY_NAME: &str = "peekaboo-bgremove";
/// Documentation pointer shown when no local backend is configured.
pub const BGREMOVE_INSTALL_HINT: &str = "docs/BG-REMOVE.md";
/// Upper bound on one output PNG (128 MiB).
pub const MAX_OUTPUT_BYTES: u64 = 128 * 1024 * 1024;
/// Default upper bound for one background removal run.
pub const BGREMOVE_TIMEOUT: Duration = Duration::from_secs(180);
/// Interval used to surface progress to the UI while a backend runs.
pub const PROGRESS_POLL_MS: u64 = 250;

/// What replaces the removed background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundFill {
    Transparent,
    White,
    Black,
}

impl BackgroundFill {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transparent => "transparent",
            Self::White => "white",
            Self::Black => "black",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Transparent => crate::i18n::tr("透明"),
            Self::White => crate::i18n::tr("白底"),
            Self::Black => crate::i18n::tr("黑底"),
        }
    }

    pub fn suffix(self) -> &'static str {
        match self {
            Self::Transparent => "nobg",
            Self::White => "nobg-white",
            Self::Black => "nobg-black",
        }
    }
}

/// One background removal request sent to a local backend as a single JSON line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgRemoveRequest {
    pub id: String,
    pub image: PathBuf,
    pub output: PathBuf,
    pub background: BackgroundFill,
    pub source_width: u32,
    pub source_height: u32,
}

impl BgRemoveRequest {
    pub fn new(
        image: PathBuf,
        output: PathBuf,
        background: BackgroundFill,
        source_width: u32,
        source_height: u32,
    ) -> Self {
        let id = format!(
            "bgremove-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        Self {
            id,
            image,
            output,
            background,
            source_width,
            source_height,
        }
    }

    pub fn to_json_line(&self) -> String {
        json!({
            "schema_version": 1,
            "id": self.id,
            "op": "remove_bg",
            "image": self.image,
            "output": self.output,
            "background": self.background.as_str(),
            "width": self.source_width,
            "height": self.source_height,
        })
        .to_string()
    }

    /// Picks a new, non-overwriting PNG path beside `image`.
    pub fn unique_output(image: &Path, background: BackgroundFill) -> Result<PathBuf, String> {
        let parent = image
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stem = image
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("image");
        let suffix = background.suffix();
        for index in 1..=9999_u32 {
            let name = if index == 1 {
                format!("{stem}-{suffix}.png")
            } else {
                format!("{stem}-{suffix}-{index}.png")
            };
            let target = parent.join(name);
            if !target.exists() {
                return Ok(target);
            }
        }
        Err(format!(
            "cannot choose a free background-removal output name beside '{}'",
            image.display()
        ))
    }
}

/// Progress event emitted by a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgRemoveProgressEvent {
    pub percent: u8,
    pub stage: String,
}

/// Structured run metrics returned by a successful backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgRemoveMetrics {
    pub wall_ms: u64,
    pub gpu: bool,
    pub input_bytes: u64,
    pub output_bytes: u64,
}

/// One parsed line-JSON event from a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BgRemoveEvent {
    Progress(BgRemoveProgressEvent),
    Result {
        output: PathBuf,
        metrics: BgRemoveMetrics,
    },
    Error(String),
}

/// Parses one stdout line of the line-JSON protocol.
pub fn parse_bgremove_line(line: &str) -> Result<BgRemoveEvent, String> {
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
        return Ok(BgRemoveEvent::Error(message));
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
            Ok(BgRemoveEvent::Progress(BgRemoveProgressEvent {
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
            let metrics = BgRemoveMetrics {
                wall_ms: object.get("wall_ms").and_then(Value::as_u64).unwrap_or(0),
                gpu: object.get("gpu").and_then(Value::as_bool).unwrap_or(false),
                input_bytes: object
                    .get("input_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                output_bytes: object
                    .get("output_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            };
            Ok(BgRemoveEvent::Result {
                output: PathBuf::from(output),
                metrics,
            })
        }
        Some(other) => Err(format!("unknown event '{other}'")),
        None => Err("missing 'event' field".to_string()),
    }
}

/// Locates the local background removal backend: `PEEKABOO_BGREMOVE_BIN` when
/// set and executable, otherwise the newest installed
/// `bgremove/<version>/peekaboo-bgremove`, otherwise `peekaboo-bgremove` on
/// `PATH`. Purely local; never downloads anything.
pub fn find_bgremove_binary() -> Option<PathBuf> {
    let env_bin = std::env::var_os("PEEKABOO_BGREMOVE_BIN");
    let root = plugins::packs_root();
    let path_var = std::env::var_os("PATH");
    find_bgremove_binary_in(env_bin.as_deref(), root.as_deref(), path_var.as_deref())
}

/// Same as [`find_bgremove_binary`] with explicit inputs (used by tests).
pub fn find_bgremove_binary_in(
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
        && let Some(bin) =
            plugins::newest_pack_binary(root, BGREMOVE_PACK_NAME, BGREMOVE_BINARY_NAME)
    {
        return Some(bin);
    }
    path_var.and_then(|var| plugins::find_in_path(BGREMOVE_BINARY_NAME, var))
}

/// Quarantine reason for the background removal sidecar, if quarantined.
pub fn bgremove_quarantine_reason() -> Option<String> {
    let root = plugins::packs_root()?;
    plugins::quarantine_reason_in(&root, BGREMOVE_PACK_NAME)
}

fn missing_bgremove_error() -> String {
    format!(
        "local background removal backend '{BGREMOVE_PACK_NAME}' is not installed; set PEEKABOO_BGREMOVE_BIN to a local executable (see {BGREMOVE_INSTALL_HINT}; no download)"
    )
}

/// Validates a request before launching any process.
pub fn validate_request(request: &BgRemoveRequest) -> Result<(), String> {
    if !request.image.is_absolute() || !request.output.is_absolute() {
        return Err("background removal image and output paths must be absolute".to_string());
    }
    if !request.image.is_file() {
        return Err(format!(
            "background removal source '{}' does not exist",
            request.image.display()
        ));
    }
    if same_path(&request.image, &request.output) {
        return Err("background removal output must never be the source image".to_string());
    }
    if request.output.exists() {
        return Err(format!(
            "background removal output '{}' already exists; refusing to overwrite",
            request.output.display()
        ));
    }
    if request.output.extension().and_then(OsStr::to_str) != Some("png") {
        return Err("background removal output must be a .png file".to_string());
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
pub fn validate_output(request: &BgRemoveRequest) -> Result<u64, String> {
    let output = &request.output;
    if same_path(&request.image, output) {
        return Err("background removal output must never be the source image".to_string());
    }
    let meta = std::fs::metadata(output).map_err(|err| {
        format!(
            "background removal backend did not write '{}': {err}",
            output.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "background removal output '{}' is not a file",
            output.display()
        ));
    }
    if meta.len() > MAX_OUTPUT_BYTES {
        return Err(format!(
            "background removal output {} bytes exceeds the {MAX_OUTPUT_BYTES} byte cap",
            meta.len()
        ));
    }
    let mut header = [0_u8; 8];
    use std::io::Read;
    let mut file = std::fs::File::open(output).map_err(|err| {
        format!(
            "cannot read background removal output '{}': {err}",
            output.display()
        )
    })?;
    if file.read_exact(&mut header).is_err() || header != *b"\x89PNG\r\n\x1a\n" {
        return Err(format!(
            "background removal output '{}' is not a valid PNG",
            output.display()
        ));
    }
    Ok(meta.len())
}

/// Runs the local background removal backend on `request` with timeout,
/// cooperative cancel and streaming progress. The source is passed by path only.
pub fn run_bgremove(
    request: &BgRemoveRequest,
    timeout: Duration,
    control: &RetouchControl,
) -> Result<(PathBuf, BgRemoveMetrics), String> {
    let binary = find_bgremove_binary();
    run_bgremove_in(
        binary.as_deref(),
        request,
        timeout,
        control,
        plugins::packs_root().as_deref(),
    )
}

/// Same as [`run_bgremove`] with an explicit binary (used by tests; no quarantine writes).
#[cfg(test)]
pub fn run_bgremove_with_binary(
    binary: Option<&Path>,
    request: &BgRemoveRequest,
    timeout: Duration,
    control: &RetouchControl,
) -> Result<(PathBuf, BgRemoveMetrics), String> {
    run_bgremove_in(binary, request, timeout, control, None)
}

fn run_bgremove_in(
    binary: Option<&Path>,
    request: &BgRemoveRequest,
    timeout: Duration,
    control: &RetouchControl,
    quarantine_root: Option<&Path>,
) -> Result<(PathBuf, BgRemoveMetrics), String> {
    validate_request(request)?;
    if let Some(root) = quarantine_root
        && let Some(reason) = plugins::quarantine_reason_in(root, BGREMOVE_PACK_NAME)
    {
        return Err(format!(
            "background removal pack '{BGREMOVE_PACK_NAME}' is quarantined: {reason}"
        ));
    }
    let Some(binary) = binary else {
        return Err(missing_bgremove_error());
    };
    if !plugins::is_executable(binary) {
        return Err(format!(
            "background removal backend '{}' is missing or not executable; set PEEKABOO_BGREMOVE_BIN to a local executable (see {BGREMOVE_INSTALL_HINT})",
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
                plugins::record_crash_in(root, BGREMOVE_PACK_NAME);
            }
            return Err(format!(
                "failed to start background removal pack '{BGREMOVE_PACK_NAME}' ('{}'): {err}",
                binary.display()
            ));
        }
    };
    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = writeln!(stdin, "{}", request.to_json_line())
    {
        stop_child::<(), ()>(&mut child, None, None);
        return Err(format!("failed to write background removal request: {err}"));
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

    let mut outcome: Option<Result<(PathBuf, BgRemoveMetrics), String>> = None;
    let status;
    loop {
        if control.is_cancelled() {
            stop_child(&mut child, stdout_reader, stderr_reader);
            let _ = std::fs::remove_file(&request.output);
            return Err("background removal cancelled".to_string());
        }
        if Instant::now() >= deadline {
            stop_child(&mut child, stdout_reader, stderr_reader);
            let _ = std::fs::remove_file(&request.output);
            return Err(format!(
                "background removal timed out after {} ms",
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
                    "background removal pack '{BGREMOVE_PACK_NAME}' produced invalid output: {err}"
                ));
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {}
        }
        match child.try_wait() {
            Ok(Some(exit)) => {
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
                    "failed to wait for background removal pack '{BGREMOVE_PACK_NAME}': {err}"
                ));
            }
        }
    }
    join_reader(stdout_reader);
    let stderr = join_reader(stderr_reader);
    let stderr_text = String::from_utf8_lossy(&stderr);

    match outcome {
        Some(Ok((output, metrics))) => {
            if let Err(err) = validate_output(request) {
                let _ = std::fs::remove_file(&request.output);
                if let Some(root) = quarantine_root {
                    plugins::record_crash_in(root, BGREMOVE_PACK_NAME);
                }
                return Err(format!(
                    "background removal pack '{BGREMOVE_PACK_NAME}' returned an invalid result: {err}"
                ));
            }
            Ok((output, metrics))
        }
        Some(Err(message)) => {
            let _ = std::fs::remove_file(&request.output);
            if status.is_some_and(|s| !s.success())
                && let Some(root) = quarantine_root
            {
                plugins::record_crash_in(root, BGREMOVE_PACK_NAME);
            }
            Err(message)
        }
        None => {
            let _ = std::fs::remove_file(&request.output);
            if status.is_some_and(|s| !s.success())
                && let Some(root) = quarantine_root
            {
                plugins::record_crash_in(root, BGREMOVE_PACK_NAME);
            }
            let detail = stderr_text.trim();
            let status_text = status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "unknown status".to_string());
            Err(format!(
                "background removal pack '{BGREMOVE_PACK_NAME}' exited with {status_text} without a result: {}",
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
    request: &BgRemoveRequest,
    control: &RetouchControl,
    outcome: &mut Option<Result<(PathBuf, BgRemoveMetrics), String>>,
) -> Result<(), String> {
    if line.trim().is_empty() {
        return Ok(());
    }
    match parse_bgremove_line(line) {
        Ok(BgRemoveEvent::Progress(progress)) => {
            control.update(progress.percent, &progress.stage);
            Ok(())
        }
        Ok(BgRemoveEvent::Result { output, metrics }) => {
            if output != request.output {
                *outcome = Some(Err(format!(
                    "background removal pack '{BGREMOVE_PACK_NAME}' reported unexpected output '{}' (expected '{}')",
                    output.display(),
                    request.output.display()
                )));
            } else {
                *outcome = Some(Ok((output, metrics)));
            }
            Ok(())
        }
        Ok(BgRemoveEvent::Error(message)) => {
            *outcome = Some(Err(format!(
                "background removal pack '{BGREMOVE_PACK_NAME}' failed: {message}"
            )));
            Ok(())
        }
        Err(err) => Err(format!(
            "background removal pack '{BGREMOVE_PACK_NAME}' returned invalid output: {err} (line: {})",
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
        let dir = std::env::temp_dir().join(format!("peekaboo-bgremove-{tag}-{stamp}"));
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

    fn request_in(dir: &Path, background: BackgroundFill) -> BgRemoveRequest {
        let source = dir.join("photo.png");
        std::fs::write(&source, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let output = BgRemoveRequest::unique_output(&source, background).unwrap();
        BgRemoveRequest::new(source, output, background, 100, 80)
    }

    #[test]
    fn request_serialises_one_line_with_background() {
        let dir = temp_dir("line");
        let req = request_in(&dir, BackgroundFill::White);
        let line = req.to_json_line();
        assert!(!line.contains('\n'));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["op"], "remove_bg");
        assert_eq!(value["background"], "white");
        assert_eq!(value["output"].as_str(), req.output.to_str());
        assert_eq!(value["width"], 100);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_line_json_events_and_metrics() {
        assert_eq!(
            parse_bgremove_line(
                r#"{"schema_version":1,"event":"progress","progress":40,"stage":"segment"}"#
            ),
            Ok(BgRemoveEvent::Progress(BgRemoveProgressEvent {
                percent: 40,
                stage: "segment".to_string(),
            }))
        );
        assert_eq!(
            parse_bgremove_line(
                r#"{"schema_version":1,"event":"result","output":"/tmp/o.png","wall_ms":321,"gpu":false,"input_bytes":10,"output_bytes":20}"#
            ),
            Ok(BgRemoveEvent::Result {
                output: PathBuf::from("/tmp/o.png"),
                metrics: BgRemoveMetrics {
                    wall_ms: 321,
                    gpu: false,
                    input_bytes: 10,
                    output_bytes: 20,
                }
            })
        );
        assert!(
            parse_bgremove_line(r#"{"event":"error","error":"no model"}"#)
                .is_ok_and(|event| matches!(event, BgRemoveEvent::Error(_)))
        );
        for bad in [
            "not json",
            "{}",
            r#"{"event":"progress","progress":101}"#,
            r#"{"event":"result"}"#,
            r#"{"event":"unknown"}"#,
        ] {
            assert!(parse_bgremove_line(bad).is_err(), "bad line {bad}");
        }
    }

    #[test]
    fn validation_protects_source_and_output() {
        let dir = temp_dir("validate");
        let req = request_in(&dir, BackgroundFill::Transparent);
        assert_eq!(validate_request(&req), Ok(()));
        let overwrite = BgRemoveRequest {
            output: req.image.clone(),
            ..req.clone()
        };
        assert!(
            validate_request(&overwrite)
                .unwrap_err()
                .contains("never be the source")
        );
        std::fs::write(&req.output, b"not a png").unwrap();
        assert!(
            validate_request(&req)
                .unwrap_err()
                .contains("already exists")
        );
        assert!(
            validate_output(&req)
                .unwrap_err()
                .contains("not a valid PNG")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn find_binary_prefers_env_then_newest_pack_then_path() {
        let dir = temp_dir("find");
        let old = fake_executable(&dir.join("bgremove/0.9.0/peekaboo-bgremove"), "exit 0");
        let new = fake_executable(&dir.join("bgremove/0.10.0/peekaboo-bgremove"), "exit 0");
        assert_eq!(
            find_bgremove_binary_in(None, Some(&dir), None),
            Some(new.clone())
        );
        let env_bin = fake_executable(&dir.join("custom-bgremove"), "exit 0");
        assert_eq!(
            find_bgremove_binary_in(Some(env_bin.as_os_str()), Some(&dir), None),
            Some(env_bin)
        );
        std::fs::remove_file(&new).unwrap();
        assert_eq!(find_bgremove_binary_in(None, Some(&dir), None), Some(old));
        let bin_dir = dir.join("bin");
        let on_path = fake_executable(&bin_dir.join(BGREMOVE_BINARY_NAME), "exit 0");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            find_bgremove_binary_in(None, Some(&empty), Some(bin_dir.as_os_str())),
            Some(on_path)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_binary_error_names_pack_and_docs() {
        let dir = temp_dir("missing");
        let req = request_in(&dir, BackgroundFill::Transparent);
        let err =
            run_bgremove_with_binary(None, &req, Duration::from_secs(5), &RetouchControl::new())
                .unwrap_err();
        assert!(err.contains(BGREMOVE_PACK_NAME), "{err}");
        assert!(err.contains(BGREMOVE_INSTALL_HINT), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_bgremove_streams_progress_and_reports_metrics() {
        let dir = temp_dir("success");
        let req = request_in(&dir, BackgroundFill::Transparent);
        let script = fake_executable(
            &dir.join("backend"),
            r#"read -r line
case "$line" in *'"background":"transparent"'*) ;; *) echo "bad request" >&2; exit 3 ;; esac
out=$(printf '%s' "$line" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
printf '%s\n' '{"schema_version":1,"event":"progress","progress":40,"stage":"segment"}'
printf '\211PNG\r\n\032\ncutout' > "$out"
printf '%s\n' "{\"schema_version\":1,\"event\":\"result\",\"output\":\"$out\",\"wall_ms\":210,\"gpu\":false,\"input_bytes\":10,\"output_bytes\":14}""#,
        );
        let control = RetouchControl::new();
        let (output, metrics) =
            run_bgremove_with_binary(Some(&script), &req, Duration::from_secs(5), &control)
                .unwrap();
        assert_eq!(output, req.output);
        assert_eq!(metrics.wall_ms, 210);
        assert!(!metrics.gpu);
        assert_eq!(control.snapshot(), (40, "segment".to_string()));
        assert_eq!(std::fs::read(&req.image).unwrap(), b"\x89PNG\r\n\x1a\nfake");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_bgremove_surfaces_error_timeout_and_cancel() {
        let dir = temp_dir("failure");
        let req = request_in(&dir, BackgroundFill::Black);
        let failing = fake_executable(
            &dir.join("failing"),
            r#"read -r line
out=$(printf '%s' "$line" | sed -n 's/.*"output":"\([^"]*\)".*/\1/p')
printf '\211PNG\r\n\032\npartial' > "$out"
printf '%s\n' '{"schema_version":1,"event":"error","error":"no person detected"}'"#,
        );
        let err = run_bgremove_with_binary(
            Some(&failing),
            &req,
            Duration::from_secs(5),
            &RetouchControl::new(),
        )
        .unwrap_err();
        assert!(err.contains("no person detected"), "{err}");
        assert!(!req.output.exists());

        let slow = fake_executable(&dir.join("slow"), "read -r line\nexec sleep 5");
        let started = Instant::now();
        let err = run_bgremove_with_binary(
            Some(&slow),
            &req,
            Duration::from_millis(200),
            &RetouchControl::new(),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));

        let control = RetouchControl::new();
        control.cancel();
        let err = run_bgremove_with_binary(Some(&slow), &req, Duration::from_secs(5), &control)
            .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert_eq!(std::fs::read(&req.image).unwrap(), b"\x89PNG\r\n\x1a\nfake");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
