//! Shared offline line-JSON sidecar protocol driver (AGENT-17).
//!
//! The GUI ships four user-supplied local-backend AI protocols — [AGENT-EDIT.md]
//! (natural-language edit plan), [RETOUCH.md] (erase / inpaint / text_edit),
//! [UPSCALE.md] (upscale / denoise / deblur) and [BG-REMOVE.md] (cutout). This
//! crate exposes the same protocols to the CLI and MCP hosts with the same
//! validation limits, timeouts and pack lifecycle (explicit local discovery,
//! crash-loop quarantine, output written to a new PNG only).
//!
//! No network client, no model weights and no `peekaboo-packs` linkage lives
//! here (M4-04): discovery is purely local (`PEEKABOO_*_BIN` env, `PATH`, or the
//! newest installed `<pack>/<version>/peekaboo-<pack>` executable in the pack
//! store), and the quarantine record mirrors the shared
//! `<packs-root>/quarantine/<pack>.json` schema without linking the pack crate.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

pub mod packstore;

/// One local AI sidecar protocol (pack name, executable and discovery env var).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidecarSpec {
    /// Pack name used by quarantine records (`peekaboo pack reset <pack>`).
    pub pack: &'static str,
    /// Executable filename (without the Windows `.exe` suffix).
    pub binary: &'static str,
    /// Environment variable that overrides discovery with a local executable.
    pub env: &'static str,
    /// Documentation pointer shown when no local backend is configured.
    pub docs: &'static str,
    /// One-line local install hint surfaced by status reporting.
    pub hint: &'static str,
}

impl SidecarSpec {
    /// Windows needs the `.exe` extension on the executable filename.
    pub fn binary_filename(&self) -> String {
        #[cfg(target_os = "windows")]
        return format!("{}.exe", self.binary);
        #[cfg(not(target_os = "windows"))]
        return self.binary.to_string();
    }
}

/// `AI 对话改图` edit-plan backend (PLUG-04, docs/AGENT-EDIT.md).
pub const AGENT: SidecarSpec = SidecarSpec {
    pack: "agent",
    binary: "peekaboo-agent",
    env: "PEEKABOO_AGENT_BIN",
    docs: "docs/AGENT-EDIT.md",
    hint: "bash packs/agent/build.sh, or set PEEKABOO_AGENT_BIN (see docs/AGENT-EDIT.md)",
};
/// AI retouch backend (PLUG-03, docs/RETOUCH.md).
pub const RETOUCH: SidecarSpec = SidecarSpec {
    pack: "retouch",
    binary: "peekaboo-retouch",
    env: "PEEKABOO_RETOUCH_BIN",
    docs: "docs/RETOUCH.md",
    hint: "bash packs/retouch/build.sh or packs/iopaint/build.sh, or set PEEKABOO_RETOUCH_BIN (see docs/RETOUCH.md)",
};
/// Upscale / denoise / deblur backend (M4-02, docs/UPSCALE.md).
pub const UPSCALE: SidecarSpec = SidecarSpec {
    pack: "upscale",
    binary: "peekaboo-upscale",
    env: "PEEKABOO_UPSCALE_BIN",
    docs: "docs/UPSCALE.md",
    hint: "bash packs/upscale/build.sh, or set PEEKABOO_UPSCALE_BIN (see docs/UPSCALE.md)",
};
/// Background-removal backend (M4-03, docs/BG-REMOVE.md).
pub const BGREMOVE: SidecarSpec = SidecarSpec {
    pack: "bgremove",
    binary: "peekaboo-bgremove",
    env: "PEEKABOO_BGREMOVE_BIN",
    docs: "docs/BG-REMOVE.md",
    hint: "bash packs/bgremove/build.sh (macOS), packs/bgremove-windows/build.ps1 (Windows) or packs/bgremove-rembg/build.sh (rembg U2-Net, all platforms), or set PEEKABOO_BGREMOVE_BIN (see docs/BG-REMOVE.md)",
};

/// Default upper bound for one retouch run (GUI parity).
pub const RETOUCH_TIMEOUT: Duration = Duration::from_secs(180);
/// Default upper bound for one edit-plan run (GUI parity).
pub const AGENT_TIMEOUT: Duration = Duration::from_secs(120);
/// Default upper bound for one enhance / cutout run (GUI parity).
pub const SIDE_TIMEOUT: Duration = Duration::from_secs(180);
/// Upper bound on one retouch result PNG.
pub const MAX_RETOUCH_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Upper bound on one upscale / bgremove result PNG.
pub const MAX_SIDE_OUTPUT_BYTES: u64 = 128 * 1024 * 1024;
/// Upper bound on one retouch prompt (characters).
pub const MAX_PROMPT_LEN: usize = 200;
/// Upper bound on one edit instruction (characters).
pub const MAX_INSTRUCTION_LEN: usize = 500;
/// Upper bound on one plan explanation (characters; longer input is truncated).
pub const MAX_EXPLANATION_LEN: usize = 300;
/// Upper bound on the number of ops in one plan.
pub const MAX_PLAN_OPS: usize = 16;

/// Structured sidecar failure with a stable machine-readable code.
#[derive(Debug, Clone)]
pub struct SidecarError {
    pub code: &'static str,
    pub message: String,
}

impl SidecarError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SidecarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SidecarError {}

/// One parsed stdout line of any line-JSON sidecar protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidecarEvent {
    Progress {
        percent: u8,
        stage: String,
    },
    /// The terminal `result` event payload (always carries `output` for write ops).
    Result(Value),
    Error(String),
}

/// Parses one stdout line shared by all four protocols.
pub fn parse_event_line(line: &str) -> Result<SidecarEvent, String> {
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
        return Ok(SidecarEvent::Error(message));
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
            Ok(SidecarEvent::Progress {
                percent: raw as u8,
                stage: object
                    .get("stage")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        }
        Some("result") => {
            if object.get("output").and_then(Value::as_str).is_none() {
                return Err("result requires a non-empty 'output' path".to_string());
            }
            Ok(SidecarEvent::Result(value))
        }
        // The agent protocol terminates with an `event: "plan"` line instead of
        // a `result` line; treat it as the terminal payload for that pack.
        Some("plan") => Ok(SidecarEvent::Result(value)),
        Some(other) => Err(format!("unknown event '{other}'")),
        None => Err("missing 'event' field".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Local discovery, pack store and quarantine (packs crate file formats only)
// ---------------------------------------------------------------------------

/// Platform pack store root (`PEEKABOO_PACKS_DIR` or the platform data directory).
pub fn packs_root() -> Option<PathBuf> {
    std::env::var_os("PEEKABOO_PACKS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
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
        })
}

const QUARANTINE_DIR: &str = "quarantine";
const CRASH_WINDOW_SECS: u64 = 300;
const CRASH_THRESHOLD: usize = 3;

fn quarantine_path(root: &Path, pack: &str) -> PathBuf {
    root.join(QUARANTINE_DIR).join(format!("{pack}.json"))
}

/// Reads `<root>/quarantine/<pack>.json` (same schema as `peekaboo_packs::quarantine`).
pub fn quarantine_reason_in(root: &Path, pack: &str) -> Option<String> {
    let text = std::fs::read_to_string(quarantine_path(root, pack)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.get("quarantined").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(
        value
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("sidecar '{pack}' crashed repeatedly")),
    )
}

/// Quarantine reason for `spec`, if its pack is currently quarantined.
pub fn quarantine_reason(spec: &SidecarSpec) -> Option<String> {
    let root = packs_root()?;
    quarantine_reason_in(&root, spec.pack)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Records one crash in the shared quarantine record (best effort). Three crashes
/// inside five minutes set `quarantined: true` (M4-06 parity).
pub fn record_crash_in(root: &Path, pack: &str) {
    record_crash_at(root, pack, now_secs());
}

fn record_crash_at(root: &Path, pack: &str, at_secs: u64) {
    let path = quarantine_path(root, pack);
    let previous: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| {
            json!({
                "schema_version": 1,
                "name": pack,
                "crashes": [],
                "quarantined": false,
                "updated_secs": 0
            })
        });
    let cutoff = at_secs.saturating_sub(CRASH_WINDOW_SECS);
    let mut crashes: Vec<u64> = previous
        .get("crashes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_u64)
                .filter(|stamp| *stamp > cutoff && *stamp <= at_secs)
                .collect()
        })
        .unwrap_or_default();
    crashes.push(at_secs);
    let already = previous
        .get("quarantined")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let quarantined = already || crashes.len() >= CRASH_THRESHOLD;
    let mut record = json!({
        "schema_version": 1,
        "name": pack,
        "crashes": crashes,
        "quarantined": quarantined,
        "updated_secs": at_secs
    });
    if quarantined {
        let crashes = crashes.len();
        let reason = previous
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "sidecar '{pack}' crashed {crashes} times within {CRASH_WINDOW_SECS} seconds; run `peekaboo pack reset {pack}` to allow launching it again"
                )
            });
        record["reason"] = json!(reason);
    }
    let dir = root.join(QUARANTINE_DIR);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".{pack}.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, record.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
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

fn find_in_path(name: &str, path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// Returns the newest installed `<pack>/<version>/<binary>` executable in `root`.
pub fn installed_pack_in(root: &Path, spec: &SidecarSpec) -> Option<PathBuf> {
    let filename = spec.binary_filename();
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(root.join(spec.pack))
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path().join(&filename))
        .filter(|candidate| is_executable(candidate))
        .collect();
    candidates.sort();
    candidates.pop()
}

/// Discovers the sidecar executable for `spec`: `PEEKABOO_*_BIN`, then the newest
/// installed pack, then `PATH`. Purely local; never downloads anything.
pub fn find_spec_binary(spec: &SidecarSpec) -> Option<PathBuf> {
    find_spec_binary_in(spec, packs_root().as_deref())
}

/// Same as [`find_spec_binary`] with an explicit pack-store root (used by tests).
pub fn find_spec_binary_in(spec: &SidecarSpec, root: Option<&Path>) -> Option<PathBuf> {
    if let Some(bin) = std::env::var_os(spec.env).filter(|value| !value.is_empty()) {
        let bin = PathBuf::from(bin);
        if is_executable(&bin) {
            return Some(bin);
        }
    }
    if let Some(root) = root
        && let Some(bin) = installed_pack_in(root, spec)
    {
        return Some(bin);
    }
    std::env::var_os("PATH").and_then(|var| find_in_path(&spec.binary_filename(), &var))
}

/// Reports local availability, quarantine state and install hint for one
/// sidecar spec as JSON. Shared by MCP `sidecar_status` and available to any
/// host that wants the same view as `peekaboo pack status` (AGENT-15).
pub fn status_json(spec: &SidecarSpec) -> Value {
    status_json_in(spec, packs_root().as_deref())
}

/// Same as [`status_json`] with an explicit pack-store root (used by tests).
pub fn status_json_in(spec: &SidecarSpec, root: Option<&Path>) -> Value {
    let binary = find_spec_binary_in(spec, root);
    let quarantine = root.and_then(|root| quarantine_reason_in(root, spec.pack));
    json!({
        "pack": spec.pack,
        "binary": spec.binary,
        "env": spec.env,
        "installed": binary.is_some(),
        "binary_path": binary.map(|path| path.display().to_string()),
        "quarantined": quarantine.is_some(),
        "quarantine_reason": quarantine,
        "install_hint": spec.hint,
        "docs": spec.docs,
        "schema_version": 1,
    })
}

fn missing_error(spec: &SidecarSpec) -> SidecarError {
    SidecarError::new(
        "pack_missing",
        format!(
            "local '{spec_pack}' sidecar is not installed; set {env} to a local executable or run the pack's build script (see {docs}; no download)",
            spec_pack = spec.pack,
            env = spec.env,
            docs = spec.docs,
        ),
    )
}

// ---------------------------------------------------------------------------
// Process driver: one request line in, progress/result/error lines out
// ---------------------------------------------------------------------------

/// Result of one write-sidecar run (retouch / upscale / bgremove).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputOutcome {
    /// New PNG written beside the source; never the source itself.
    pub output: PathBuf,
    pub wall_ms: Option<u64>,
    pub gpu: Option<bool>,
    pub input_bytes: Option<u64>,
    pub output_bytes: Option<u64>,
}

/// Validated edit plan returned by the agent protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPlan {
    pub explanation: String,
    /// Backend ops, validated against the GUI limits and the core edit stack.
    pub ops: Vec<Value>,
}

/// Progress observed while a run was in flight (for diagnostics only).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RunTrace {
    pub percent: Option<u8>,
    pub stage: Option<String>,
}

struct ChildRun {
    child: std::process::Child,
    stdout: Option<JoinHandle<Vec<u8>>>,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

fn spawn_child(binary: &Path) -> Result<ChildRun, String> {
    let mut command = Command::new(binary);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // ETXTBSY can occur transiently right after a script binary is replaced
    // on disk (another process briefly holds a forked reference to the inode).
    let mut attempts = 0_u8;
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            Err(err) if err.raw_os_error() == Some(26) && attempts < 10 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err) => {
                return Err(format!(
                    "failed to start sidecar '{}': {err}",
                    binary.display()
                ));
            }
        }
    };
    let stdout = child.stdout.take().map(spawn_reader);
    let stderr = child.stderr.take().map(spawn_reader);
    Ok(ChildRun {
        child,
        stdout,
        stderr,
    })
}

fn spawn_reader<R: std::io::Read + Send + 'static>(mut stream: R) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stream, &mut buf);
        buf
    })
}

fn join_reader(reader: Option<JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

fn stop_child(run: &mut ChildRun) {
    let _ = run.child.kill();
    let _ = run.child.wait();
}

/// Runs one line-JSON sidecar request: quarantine gate, spawn, one request line
/// on stdin, deadline-bounded wait, event parsing. Spawn failures, non-zero
/// exits and timeouts record a crash in the shared quarantine record (M4-06).
/// Returns the terminal `result` event payload plus the observed progress trace.
pub fn run_line_json(
    spec: &SidecarSpec,
    binary: Option<&Path>,
    request: &Value,
    timeout: Duration,
    quarantine_root: Option<&Path>,
) -> Result<(Value, RunTrace), SidecarError> {
    if let Some(root) = quarantine_root
        && let Some(reason) = quarantine_reason_in(root, spec.pack)
    {
        return Err(SidecarError::new(
            "pack_quarantined",
            format!("sidecar '{}' is quarantined: {reason}", spec.pack),
        ));
    }
    let binary = binary.ok_or_else(|| missing_error(spec))?;
    if !is_executable(binary) {
        return Err(SidecarError::new(
            "pack_missing",
            format!(
                "sidecar '{}' was not found or is not executable",
                binary.display()
            ),
        ));
    }
    let mut run = match spawn_child(binary) {
        Ok(run) => run,
        Err(err) => {
            if let Some(root) = quarantine_root {
                record_crash_in(root, spec.pack);
            }
            return Err(SidecarError::new("pack_error", err));
        }
    };
    if let Some(mut stdin) = run.child.stdin.take() {
        match writeln!(stdin, "{request}") {
            Ok(()) => {}
            // A fast-failing backend can emit its `error` event and exit before
            // reading stdin; keep reading stdout so its real message wins
            // instead of reporting a spurious Broken pipe failure.
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => drop(stdin),
            Err(err) => {
                stop_child(&mut run);
                return Err(SidecarError::new(
                    "pack_error",
                    format!("failed to write sidecar request: {err}"),
                ));
            }
        }
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        if Instant::now() >= deadline {
            stop_child(&mut run);
            if let Some(root) = quarantine_root {
                record_crash_in(root, spec.pack);
            }
            return Err(SidecarError::new(
                "timeout",
                format!(
                    "sidecar '{}' timed out after {} ms",
                    spec.pack,
                    timeout.as_millis()
                ),
            ));
        }
        match run.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(err) => {
                stop_child(&mut run);
                if let Some(root) = quarantine_root {
                    record_crash_in(root, spec.pack);
                }
                return Err(SidecarError::new(
                    "pack_error",
                    format!("failed to wait for sidecar '{}': {err}", spec.pack),
                ));
            }
        }
    };
    let stdout = join_reader(run.stdout);
    let stderr = join_reader(run.stderr);
    let stdout_text = String::from_utf8_lossy(&stdout);
    let mut trace = RunTrace::default();
    let mut result: Option<Value> = None;
    let mut backend_error: Option<String> = None;
    for line in stdout_text.lines() {
        let Ok(event) = parse_event_line(line) else {
            continue;
        };
        match event {
            SidecarEvent::Progress { percent, stage } => {
                trace.percent = Some(percent);
                trace.stage = Some(stage.chars().take(80).collect());
            }
            SidecarEvent::Result(value) => result = Some(value),
            SidecarEvent::Error(message) => backend_error = Some(message),
        }
    }
    if !status.success() {
        if let Some(root) = quarantine_root {
            record_crash_in(root, spec.pack);
        }
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim();
        let message = match &backend_error {
            Some(message) => {
                format!("sidecar '{}' failed: {message}", spec.pack)
            }
            None => format!(
                "sidecar '{}' exited with {status}: {}",
                spec.pack,
                if detail.is_empty() {
                    "no error output"
                } else {
                    detail
                }
            ),
        };
        return Err(SidecarError::new("pack_error", message));
    }
    if let Some(message) = backend_error {
        return Err(SidecarError::new(
            "pack_error",
            format!("sidecar '{}' failed: {message}", spec.pack),
        ));
    }
    let result = result.ok_or_else(|| {
        SidecarError::new(
            "pack_error",
            format!("sidecar '{}' returned no result event", spec.pack),
        )
    })?;
    Ok((result, trace))
}

// ---------------------------------------------------------------------------
// Shared validation helpers
// ---------------------------------------------------------------------------

fn same_path(a: &Path, b: &Path) -> bool {
    let canon_a = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let canon_b = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    canon_a == canon_b
}

/// Validates a selection `[x, y, w, h]` against the source dimensions (GUI parity).
pub fn validate_rect(rect: [u32; 4], width: u32, height: u32) -> Result<(), SidecarError> {
    let [x, y, w, h] = rect;
    if w == 0 || h == 0 {
        return Err(SidecarError::new(
            "invalid_argument",
            "selection must have positive width and height",
        ));
    }
    if u64::from(x) + u64::from(w) > u64::from(width)
        || u64::from(y) + u64::from(h) > u64::from(height)
    {
        return Err(SidecarError::new(
            "invalid_argument",
            format!("selection ({x}, {y}, {w}, {h}) is outside the {width}x{height} image"),
        ));
    }
    Ok(())
}

/// Picks a new, non-overwriting PNG path beside `image` using a suffix such as
/// `-retouch` (GUI parity: `<stem><suffix>.png`, then `<stem><suffix>-2.png`, ...).
pub fn unique_output(image: &Path, suffix: &str) -> Result<PathBuf, SidecarError> {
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
            format!("{stem}{suffix}.png")
        } else {
            format!("{stem}{suffix}-{index}.png")
        };
        let target = parent.join(name);
        if !target.exists() {
            return Ok(target);
        }
    }
    Err(SidecarError::new(
        "invalid_argument",
        format!(
            "cannot choose a free '{suffix}' output name beside '{}'",
            image.display()
        ),
    ))
}

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// Validates the sidecar output: exact requested path, PNG signature, bounded size
/// and never the source image (GUI parity).
fn validate_png_output(
    spec: &SidecarSpec,
    requested: &Path,
    returned: &str,
    max_bytes: u64,
    source: &Path,
) -> Result<(), SidecarError> {
    let output = PathBuf::from(returned);
    if same_path(&output, source) {
        return Err(SidecarError::new(
            "invalid_output",
            format!(
                "sidecar '{}' must never overwrite the source image",
                spec.pack
            ),
        ));
    }
    if !same_path(&output, requested) {
        return Err(SidecarError::new(
            "invalid_output",
            format!(
                "sidecar '{}' result path '{}' does not match the requested output '{}'",
                spec.pack,
                returned,
                requested.display()
            ),
        ));
    }
    let meta = std::fs::metadata(&output).map_err(|err| {
        SidecarError::new(
            "invalid_output",
            format!(
                "sidecar '{}' did not write '{}': {err}",
                spec.pack,
                requested.display()
            ),
        )
    })?;
    if meta.len() > max_bytes {
        return Err(SidecarError::new(
            "invalid_output",
            format!("sidecar '{}' output exceeds {} bytes", spec.pack, max_bytes),
        ));
    }
    let mut file = std::fs::File::open(&output).map_err(|err| {
        SidecarError::new(
            "invalid_output",
            format!("sidecar '{}' output is unreadable: {err}", spec.pack),
        )
    })?;
    let mut signature = [0_u8; 8];
    use std::io::Read as _;
    let read = file.read(&mut signature).unwrap_or(0);
    if read != 8 || signature != PNG_SIGNATURE {
        return Err(SidecarError::new(
            "invalid_output",
            format!("sidecar '{}' output is not a PNG file", spec.pack),
        ));
    }
    Ok(())
}

fn output_from_result(
    spec: &SidecarSpec,
    requested: &Path,
    result: &Value,
    max_bytes: u64,
    source: &Path,
) -> Result<OutputOutcome, SidecarError> {
    let returned = result
        .get("output")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            SidecarError::new(
                "invalid_output",
                format!("sidecar '{}' result requires an 'output' path", spec.pack),
            )
        })?;
    validate_png_output(spec, requested, returned, max_bytes, source)?;
    Ok(OutputOutcome {
        output: PathBuf::from(returned),
        wall_ms: result.get("wall_ms").and_then(Value::as_u64),
        gpu: result.get("gpu").and_then(Value::as_bool),
        input_bytes: result.get("input_bytes").and_then(Value::as_u64),
        output_bytes: result.get("output_bytes").and_then(Value::as_u64),
    })
}

fn require_png_output(path: &Path, key: &str) -> Result<PathBuf, SidecarError> {
    if path.extension().and_then(std::ffi::OsStr::to_str) != Some("png") {
        return Err(SidecarError::new(
            "invalid_argument",
            format!("'{key}' must be a .png file (sidecars always write PNG output)"),
        ));
    }
    Ok(path.to_path_buf())
}

/// Validates an explicit output path: never the source, never an existing file.
fn validate_explicit_output(source: &Path, output: &Path) -> Result<(), SidecarError> {
    if same_path(source, output) {
        return Err(SidecarError::new(
            "invalid_argument",
            "output must never be the source image",
        ));
    }
    if output.exists() {
        return Err(SidecarError::new(
            "invalid_argument",
            format!(
                "output '{}' already exists; refusing to overwrite",
                output.display()
            ),
        ));
    }
    Ok(())
}

fn absolute_source(image: &Path) -> Result<PathBuf, SidecarError> {
    if !image.is_file() {
        return Err(SidecarError::new(
            "invalid_argument",
            format!("source '{}' does not exist", image.display()),
        ));
    }
    Ok(std::fs::canonicalize(image).unwrap_or_else(|_| image.to_path_buf()))
}

// ---------------------------------------------------------------------------
// Retouch protocol (PLUG-03): erase / inpaint / text_edit
// ---------------------------------------------------------------------------

/// Runs the retouch sidecar and returns the validated new output PNG.
#[allow(clippy::too_many_arguments)]
pub fn run_retouch(
    binary: Option<&Path>,
    mode: &str,
    image: &Path,
    output: &Path,
    rect: Option<[u32; 4]>,
    mask: Option<&Path>,
    prompt: &str,
    width: u32,
    height: u32,
    timeout: Duration,
    quarantine_root: Option<&Path>,
) -> Result<OutputOutcome, SidecarError> {
    if !matches!(mode, "erase" | "inpaint" | "text_edit") {
        return Err(SidecarError::new(
            "invalid_argument",
            "mode must be erase, inpaint or text_edit",
        ));
    }
    if prompt.chars().count() > MAX_PROMPT_LEN {
        return Err(SidecarError::new(
            "invalid_argument",
            format!("prompt exceeds {MAX_PROMPT_LEN} characters"),
        ));
    }
    let source = absolute_source(image)?;
    let requested = require_png_output(output, "out")?;
    validate_explicit_output(&source, &requested)?;
    if let Some(rect) = rect {
        validate_rect(rect, width, height)?;
    }
    if let Some(mask) = mask
        && !mask.is_file()
    {
        return Err(SidecarError::new(
            "invalid_argument",
            format!("mask '{}' does not exist", mask.display()),
        ));
    }
    let id = format!(
        "retouch-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let request = json!({
        "schema_version": 1,
        "id": id,
        "op": "retouch",
        "mode": mode,
        "image": source,
        "output": requested,
        "rect": rect,
        "mask": mask,
        "prompt": prompt,
        "width": width,
        "height": height,
    });
    let (result, _) = run_line_json(&RETOUCH, binary, &request, timeout, quarantine_root)?;
    output_from_result(
        &RETOUCH,
        &requested,
        &result,
        MAX_RETOUCH_OUTPUT_BYTES,
        &source,
    )
}

// ---------------------------------------------------------------------------
// Agent plan protocol (PLUG-04): instruction -> validated ops
// ---------------------------------------------------------------------------

/// Runs the agent edit-plan backend and validates every op (GUI parity: 1-16 ops,
/// bounded rects, adjust -100..=100, mosaic block 2..=128, redact black/white,
/// retouch modes with bounded prompts, plus the full core edit-stack check).
#[allow(clippy::too_many_arguments)]
pub fn run_plan(
    binary: Option<&Path>,
    instruction: &str,
    selection: Option<[u32; 4]>,
    image: &Path,
    width: u32,
    height: u32,
    timeout: Duration,
    quarantine_root: Option<&Path>,
) -> Result<EditPlan, SidecarError> {
    if instruction.trim().is_empty() {
        return Err(SidecarError::new(
            "invalid_argument",
            "instruction must not be empty",
        ));
    }
    if instruction.chars().count() > MAX_INSTRUCTION_LEN {
        return Err(SidecarError::new(
            "invalid_argument",
            format!("instruction exceeds {MAX_INSTRUCTION_LEN} characters"),
        ));
    }
    if let Some(selection) = selection {
        validate_rect(selection, width, height)?;
    }
    let source = absolute_source(image)?;
    let id = format!(
        "agent-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let request = json!({
        "schema_version": 1,
        "id": id,
        "op": "plan",
        "instruction": instruction,
        "image": source,
        "width": width,
        "height": height,
        "selection": selection,
        "current_ops": [],
    });
    let (result, _) = run_line_json(&AGENT, binary, &request, timeout, quarantine_root)?;
    parse_plan_result(&result, width, height).map_err(|err| {
        SidecarError::new(
            "invalid_plan",
            format!("sidecar '{}' returned invalid plan: {err}", AGENT.pack),
        )
    })
}

fn plan_rect(
    object: &serde_json::Map<String, Value>,
    width: u32,
    height: u32,
) -> Result<[u32; 4], String> {
    let field = |key: &str| -> Result<u32, String> {
        object
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| format!("{key} must be a non-negative integer"))
    };
    let x = field("x")?;
    let y = field("y")?;
    let w = field("width")?;
    let h = field("height")?;
    if w == 0 || h == 0 {
        return Err("rect must have positive width and height".to_string());
    }
    if u64::from(x) + u64::from(w) > u64::from(width)
        || u64::from(y) + u64::from(h) > u64::from(height)
    {
        return Err(format!(
            "rect ({x}, {y}, {w}, {h}) is outside the {width}x{height} image"
        ));
    }
    Ok([x, y, w, h])
}

/// Parses and validates a `plan` event payload (GUI parity with `parse_agent_line`).
pub fn parse_plan_result(result: &Value, width: u32, height: u32) -> Result<EditPlan, String> {
    let object = result
        .as_object()
        .ok_or_else(|| "expected a JSON object".to_string())?;
    if let Some(version) = object.get("schema_version")
        && version.as_u64() != Some(1)
    {
        return Err(format!("unsupported schema_version {version}"));
    }
    if let Some(error) = object.get("error")
        && (object.get("event").and_then(Value::as_str).is_none()
            || object.get("event").and_then(Value::as_str) == Some("error"))
    {
        let message = error
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        return Err(format!("agent failed: {message}"));
    }
    if object.get("event").and_then(Value::as_str) != Some("plan") {
        return Err("missing 'event': \"plan\"".to_string());
    }
    let explanation = object
        .get("explanation")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(MAX_EXPLANATION_LEN)
        .collect::<String>();
    let entries = object
        .get("ops")
        .and_then(Value::as_array)
        .ok_or_else(|| "plan requires an 'ops' array".to_string())?;
    if entries.is_empty() {
        return Err("plan has no operations".to_string());
    }
    if entries.len() > MAX_PLAN_OPS {
        return Err(format!("plan exceeds {MAX_PLAN_OPS} operations"));
    }
    use peekaboo_core::{EditOp, EditStack, RedactColor};
    let mut core_ops: Vec<EditOp> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let op = entry
            .as_object()
            .ok_or_else(|| format!("ops[{index}] must be an object"))?;
        let kind = op
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("ops[{index}].kind must be a string"))?;
        let core = match kind {
            "crop" => {
                let [x, y, w, h] = plan_rect(op, width, height)
                    .map_err(|err| format!("ops[{index}] crop: {err}"))?;
                EditOp::Crop {
                    x,
                    y,
                    width: w,
                    height: h,
                }
            }
            "adjust" => {
                let int_field = |key: &str| -> Result<i16, String> {
                    op.get(key)
                        .and_then(Value::as_i64)
                        .and_then(|value| i16::try_from(value).ok())
                        .filter(|value| (-100..=100).contains(value))
                        .ok_or_else(|| format!("{key} must be an integer in -100..=100"))
                };
                EditOp::Adjust {
                    brightness: int_field("brightness")
                        .map_err(|err| format!("ops[{index}] adjust: {err}"))?,
                    contrast: int_field("contrast")
                        .map_err(|err| format!("ops[{index}] adjust: {err}"))?,
                    grayscale: op
                        .get("grayscale")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| format!("ops[{index}] adjust: grayscale must be a bool"))?,
                }
            }
            "mosaic" => {
                let [x, y, w, h] = plan_rect(op, width, height)
                    .map_err(|err| format!("ops[{index}] mosaic: {err}"))?;
                let block = op
                    .get("block")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .filter(|value| (2..=128).contains(value))
                    .ok_or_else(|| format!("ops[{index}] mosaic: block must be 2..=128"))?;
                EditOp::Mosaic {
                    x,
                    y,
                    width: w,
                    height: h,
                    block,
                }
            }
            "redact" => {
                let [x, y, w, h] = plan_rect(op, width, height)
                    .map_err(|err| format!("ops[{index}] redact: {err}"))?;
                let color = match op.get("color").and_then(Value::as_str) {
                    Some("black") => RedactColor::Black,
                    Some("white") => RedactColor::White,
                    _ => {
                        return Err(format!(
                            "ops[{index}] redact: color must be \"black\" or \"white\""
                        ));
                    }
                };
                EditOp::Redact {
                    x,
                    y,
                    width: w,
                    height: h,
                    color,
                }
            }
            "retouch" => {
                if !matches!(
                    op.get("mode").and_then(Value::as_str),
                    Some("erase") | Some("inpaint") | Some("text_edit")
                ) {
                    return Err(format!(
                        "ops[{index}] retouch: mode must be erase, inpaint or text_edit"
                    ));
                }
                let prompt = op.get("prompt").and_then(Value::as_str).unwrap_or_default();
                if prompt.chars().count() > MAX_PROMPT_LEN {
                    return Err(format!(
                        "ops[{index}] retouch: prompt exceeds {MAX_PROMPT_LEN} characters"
                    ));
                }
                continue;
            }
            other => return Err(format!("ops[{index}] has unsupported kind '{other}'")),
        };
        core_ops.push(core);
    }
    // Validate the full core edit sequence against the real edit stack (GUI parity).
    let mut stack = EditStack::new();
    for op in core_ops {
        stack.push(op);
    }
    stack
        .validate(width, height)
        .map_err(|err| format!("invalid edit plan: {err}"))?;
    Ok(EditPlan {
        explanation,
        ops: entries.clone(),
    })
}

// ---------------------------------------------------------------------------
// Upscale / denoise / deblur (M4-02)
// ---------------------------------------------------------------------------

/// Runs the upscale sidecar (mode: denoise | upscale | deblur, scale 1..=4 for
/// upscale and 1 otherwise) and returns the validated new output PNG.
#[allow(clippy::too_many_arguments)]
pub fn run_upscale(
    binary: Option<&Path>,
    mode: &str,
    scale: u32,
    image: &Path,
    output: &Path,
    width: u32,
    height: u32,
    timeout: Duration,
    quarantine_root: Option<&Path>,
) -> Result<OutputOutcome, SidecarError> {
    match mode {
        "upscale" => {
            if !(1..=4).contains(&scale) {
                return Err(SidecarError::new(
                    "invalid_argument",
                    "scale must be 1..=4 for upscale",
                ));
            }
        }
        "denoise" | "deblur" => {
            if scale != 1 {
                return Err(SidecarError::new(
                    "invalid_argument",
                    "scale must be 1 for denoise and deblur",
                ));
            }
        }
        _ => {
            return Err(SidecarError::new(
                "invalid_argument",
                "mode must be denoise, upscale or deblur",
            ));
        }
    }
    let source = absolute_source(image)?;
    let requested = require_png_output(output, "out")?;
    validate_explicit_output(&source, &requested)?;
    let id = format!(
        "upscale-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let request = json!({
        "schema_version": 1,
        "id": id,
        "op": "enhance",
        "mode": mode,
        "scale": scale,
        "image": source,
        "output": requested,
        "width": width,
        "height": height,
    });
    let (result, _) = run_line_json(&UPSCALE, binary, &request, timeout, quarantine_root)?;
    output_from_result(
        &UPSCALE,
        &requested,
        &result,
        MAX_SIDE_OUTPUT_BYTES,
        &source,
    )
}

// ---------------------------------------------------------------------------
// Background removal (M4-03)
// ---------------------------------------------------------------------------

/// Runs the bgremove sidecar (background: transparent | white | black) and
/// returns the validated new output PNG.
#[allow(clippy::too_many_arguments)]
pub fn run_bgremove(
    binary: Option<&Path>,
    background: &str,
    image: &Path,
    output: &Path,
    width: u32,
    height: u32,
    timeout: Duration,
    quarantine_root: Option<&Path>,
) -> Result<OutputOutcome, SidecarError> {
    if !matches!(background, "transparent" | "white" | "black") {
        return Err(SidecarError::new(
            "invalid_argument",
            "background must be transparent, white or black",
        ));
    }
    let source = absolute_source(image)?;
    let requested = require_png_output(output, "out")?;
    validate_explicit_output(&source, &requested)?;
    let id = format!(
        "bgremove-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let request = json!({
        "schema_version": 1,
        "id": id,
        "op": "remove_bg",
        "image": source,
        "output": requested,
        "background": background,
        "width": width,
        "height": height,
    });
    let (result, _) = run_line_json(&BGREMOVE, binary, &request, timeout, quarantine_root)?;
    output_from_result(
        &BGREMOVE,
        &requested,
        &result,
        MAX_SIDE_OUTPUT_BYTES,
        &source,
    )
}

/// Adds the canonical AGENT-12 host-facing envelope fields to a sidecar result
/// payload: `output_path`, `schema_version`, `diff_summary`, `confidence` and
/// `timing_ms`. Legacy keys (`output`, `wall_ms`, …) are left untouched so
/// existing callers stay compatible. `confidence` is `null` unless a backend
/// explicitly reports one — Peekaboo never fabricates a model confidence.
pub fn attach_envelope(
    payload: &mut serde_json::Value,
    outcome: &OutputOutcome,
    diff_summary: impl Into<String>,
) {
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("output_path".to_string())
            .or_insert_with(|| serde_json::json!(outcome.output.display().to_string()));
        obj.insert("schema_version".to_string(), serde_json::json!(1));
        obj.insert(
            "diff_summary".to_string(),
            serde_json::json!(diff_summary.into()),
        );
        obj.entry("confidence".to_string())
            .or_insert(serde_json::Value::Null);
        obj.insert("timing_ms".to_string(), serde_json::json!(outcome.wall_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-sidecar-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal valid 1x1 PNG.
    const PNG_1PX: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[cfg(unix)]
    fn fake_sidecar(dir: &Path, spec: &SidecarSpec, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(spec.binary_filename());
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let tmp = dir.join(format!(
            ".fake-{}.tmp",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&tmp, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(&tmp).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&tmp, perms).unwrap();
        // Atomic rename: never truncate a script an earlier child may still run.
        std::fs::rename(&tmp, &path).unwrap();
        path
    }

    #[test]
    fn event_lines_parse_progress_result_and_error() {
        assert_eq!(
            parse_event_line(
                r#"{"schema_version":1,"event":"progress","progress":42,"stage":"denoise"}"#
            )
            .unwrap(),
            SidecarEvent::Progress {
                percent: 42,
                stage: "denoise".into()
            }
        );
        let result = parse_event_line(
            r#"{"schema_version":1,"event":"result","output":"/tmp/out.png","gpu":false,"wall_ms":10}"#,
        )
        .unwrap();
        match result {
            SidecarEvent::Result(value) => {
                assert_eq!(value["output"], "/tmp/out.png");
                assert_eq!(value["gpu"], false);
            }
            other => panic!("unexpected {other:?}"),
        }
        let plan = parse_event_line(
            r#"{"schema_version":1,"event":"plan","explanation":"ok","ops":[{"kind":"crop","x":0,"y":0,"width":1,"height":1}]}"#,
        )
        .unwrap();
        assert!(matches!(plan, SidecarEvent::Result(_)));
        assert_eq!(
            parse_event_line(r#"{"schema_version":1,"event":"error","error":"no weights"}"#)
                .unwrap(),
            SidecarEvent::Error("no weights".into())
        );
        assert!(parse_event_line("").is_err());
        assert!(parse_event_line("not json").is_err());
        assert!(parse_event_line(r#"{"schema_version":2,"event":"result","output":"x"}"#).is_err());
        assert!(
            parse_event_line(r#"{"schema_version":1,"event":"progress","progress":101}"#).is_err()
        );
        assert!(
            parse_event_line(r#"{"schema_version":1,"event":"result"}"#)
                .unwrap_err()
                .contains("output")
        );
        assert!(parse_event_line(r#"{"schema_version":1,"event":"wat"}"#).is_err());
    }

    #[test]
    fn absent_sidecar_fails_clearly_with_pack_missing() {
        let dir = temp_dir("missing");
        let source = dir.join("src.png");
        std::fs::write(&source, b"source bytes").unwrap();
        let err = run_retouch(
            None,
            "erase",
            &source,
            &dir.join("out.png"),
            None,
            None,
            "remove it",
            10,
            10,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "pack_missing", "{err}");
        assert!(err.message.contains("PEEKABOO_RETOUCH_BIN"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes a minimal valid PNG that fake sidecars can copy as their output.
    fn png_template(dir: &Path) -> PathBuf {
        let path = dir.join("template.png");
        std::fs::write(&path, PNG_1PX).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn retouch_runs_the_protocol_and_validates_the_output_png() {
        let dir = temp_dir("retouch");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"source bytes").unwrap();
        let output = dir.join("photo-retouch.png");
        let template = png_template(&dir);
        let body = format!(
            r#"cat > /dev/null; cp '{tpl}' '{out}'; printf '{{"schema_version":1,"event":"progress","progress":50,"stage":"mask"}}\n{{"schema_version":1,"event":"result","output":"{out}","wall_ms":5}}\n'"#,
            tpl = template.display(),
            out = output.display()
        );
        let backend = fake_sidecar(&dir, &RETOUCH, &body);
        let outcome = run_retouch(
            Some(&backend),
            "erase",
            &source,
            &output,
            Some([1, 1, 4, 4]),
            None,
            "remove the person",
            16,
            12,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap();
        assert_eq!(outcome.output, output);
        assert_eq!(outcome.wall_ms, Some(5));

        // A result path that differs from the requested output is rejected.
        std::fs::remove_file(&output).unwrap();
        let wrong = dir.join("elsewhere.png");
        let body = format!(
            r#"printf '{{"schema_version":1,"event":"result","output":"{}"}}\n'"#,
            wrong.display()
        );
        let backend = fake_sidecar(&dir, &RETOUCH, &body);
        let err = run_retouch(
            Some(&backend),
            "erase",
            &source,
            &output,
            None,
            None,
            "x",
            16,
            12,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_output", "{err}");

        // A non-PNG output is rejected.
        let _ = std::fs::remove_file(&output);
        let body = format!(
            r#"printf 'junk' > '{out}'; printf '{{"schema_version":1,"event":"result","output":"{out}"}}\n'"#,
            out = output.display()
        );
        let backend = fake_sidecar(&dir, &RETOUCH, &body);
        let err = run_retouch(
            Some(&backend),
            "erase",
            &source,
            &output,
            None,
            None,
            "x",
            16,
            12,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_output", "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn retouch_argument_validation_matches_the_gui_limits() {
        let dir = temp_dir("retouch-args");
        let source = dir.join("src.png");
        std::fs::write(&source, b"x").unwrap();
        let out = dir.join("out.png");
        let long_prompt = "a".repeat(201);
        type RetouchCase<'a> = (&'a str, &'a str, Option<[u32; 4]>, &'a str, &'a str);
        let cases: Vec<RetouchCase> = vec![
            ("mode", "blur", None, "p", "mode must be"),
            ("prompt", "erase", None, &long_prompt, "prompt exceeds"),
            ("rect", "erase", Some([0, 0, 0, 4]), "p", "positive width"),
            (
                "oob",
                "erase",
                Some([10, 10, 8, 8]),
                "p",
                "outside the 16x12",
            ),
        ];
        for (label, mode, rect, prompt, needle) in cases {
            let err = run_retouch(
                Some(Path::new("/bin/true")),
                mode,
                &source,
                &out,
                rect,
                None,
                prompt,
                16,
                12,
                RETOUCH_TIMEOUT,
                None,
            )
            .unwrap_err();
            assert_eq!(err.code, "invalid_argument", "{label}: {err}");
            assert!(err.message.contains(needle), "{label}: {err}");
        }
        // Missing source, non-png output and existing output are all rejected.
        let err = run_retouch(
            Some(Path::new("/bin/true")),
            "erase",
            &dir.join("missing.png"),
            &out,
            None,
            None,
            "p",
            16,
            12,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        let err = run_retouch(
            Some(Path::new("/bin/true")),
            "erase",
            &source,
            &dir.join("out.jpg"),
            None,
            None,
            "p",
            16,
            12,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains(".png"), "{err}");
        std::fs::write(&out, b"exists").unwrap();
        let err = run_retouch(
            Some(Path::new("/bin/true")),
            "erase",
            &source,
            &out,
            None,
            None,
            "p",
            16,
            12,
            RETOUCH_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("already exists"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn plan_backend_is_validated_against_gui_limits_and_core_stack() {
        let dir = temp_dir("plan");
        let source = dir.join("src.png");
        std::fs::write(&source, b"x").unwrap();
        let plan_json = r#"{"schema_version":1,"event":"plan","explanation":"blur it","ops":[{"kind":"mosaic","x":0,"y":0,"width":8,"height":8,"block":8},{"kind":"retouch","mode":"erase","prompt":"remove"}]}"#;
        let body = format!(r#"cat > /dev/null; printf '{plan_json}\n'"#);
        let backend = fake_sidecar(&dir, &AGENT, &body);
        let plan = run_plan(
            Some(&backend),
            "blur the corner",
            Some([0, 0, 8, 8]),
            &source,
            64,
            64,
            AGENT_TIMEOUT,
            None,
        )
        .unwrap();
        assert_eq!(plan.explanation, "blur it");
        assert_eq!(plan.ops.len(), 2);

        // Out-of-bounds rect, bad adjust range and too many ops are rejected.
        let bad_rect = r#"{"schema_version":1,"event":"plan","explanation":"x","ops":[{"kind":"crop","x":0,"y":0,"width":100,"height":10}]}"#;
        let body = format!(r#"printf '{bad_rect}\n'"#);
        let backend = fake_sidecar(&dir, &AGENT, &body);
        let err = run_plan(
            Some(&backend),
            "crop",
            None,
            &source,
            64,
            64,
            AGENT_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_plan", "{err}");
        assert!(err.message.contains("outside the 64x64"), "{err}");

        let bad_adjust = r#"{"schema_version":1,"event":"plan","explanation":"x","ops":[{"kind":"adjust","brightness":200,"contrast":0,"grayscale":false}]}"#;
        let body = format!(r#"printf '{bad_adjust}\n'"#);
        let backend = fake_sidecar(&dir, &AGENT, &body);
        let err = run_plan(
            Some(&backend),
            "x",
            None,
            &source,
            64,
            64,
            AGENT_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("-100..=100"), "{err}");

        let many = (0..17)
            .map(|_| r#"{"kind":"mosaic","x":0,"y":0,"width":4,"height":4,"block":4}"#)
            .collect::<Vec<_>>()
            .join(",");
        let too_many =
            format!(r#"{{"schema_version":1,"event":"plan","explanation":"x","ops":[{many}]}}"#);
        let body = format!(r#"printf '{too_many}\n'"#);
        let backend = fake_sidecar(&dir, &AGENT, &body);
        let err = run_plan(
            Some(&backend),
            "x",
            None,
            &source,
            64,
            64,
            AGENT_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("16 operations"), "{err}");

        // Empty instruction and oversize instruction are rejected before spawn.
        let err = run_plan(
            Some(&backend),
            "  ",
            None,
            &source,
            64,
            64,
            AGENT_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        let err = run_plan(
            Some(&backend),
            &"a".repeat(501),
            None,
            &source,
            64,
            64,
            AGENT_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("500 characters"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn upscale_and_bgremove_run_their_protocols() {
        let dir = temp_dir("sides");
        let source = dir.join("img.png");
        std::fs::write(&source, b"x").unwrap();
        let out = dir.join("img-upscale.png");
        let template = png_template(&dir);
        let body = format!(
            r#"cat > /dev/null; cp '{tpl}' '{out}'; printf '{{"schema_version":1,"event":"result","output":"{out}","wall_ms":9,"gpu":false,"input_bytes":10,"output_bytes":40}}\n'"#,
            tpl = template.display(),
            out = out.display()
        );
        let backend = fake_sidecar(&dir, &UPSCALE, &body);
        let outcome = run_upscale(
            Some(&backend),
            "upscale",
            2,
            &source,
            &out,
            16,
            12,
            SIDE_TIMEOUT,
            None,
        )
        .unwrap();
        assert_eq!(outcome.output, out);
        assert_eq!(outcome.gpu, Some(false));
        assert_eq!(outcome.output_bytes, Some(40));

        let err = run_upscale(
            Some(&backend),
            "upscale",
            5,
            &source,
            &out,
            16,
            12,
            SIDE_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_argument", "{err}");
        let err = run_upscale(
            Some(&backend),
            "denoise",
            2,
            &source,
            &out,
            16,
            12,
            SIDE_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("scale must be 1"), "{err}");

        let out = dir.join("img-nobg.png");
        let body = format!(
            r#"cat > /dev/null; cp '{tpl}' '{out}'; printf '{{"schema_version":1,"event":"result","output":"{out}"}}\n'"#,
            tpl = template.display(),
            out = out.display()
        );
        let backend = fake_sidecar(&dir, &BGREMOVE, &body);
        let outcome = run_bgremove(
            Some(&backend),
            "transparent",
            &source,
            &out,
            16,
            12,
            SIDE_TIMEOUT,
            None,
        )
        .unwrap();
        assert_eq!(outcome.output, out);
        let err = run_bgremove(
            Some(&backend),
            "blue",
            &source,
            &out,
            16,
            12,
            SIDE_TIMEOUT,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn crash_loop_quarantines_and_refuses_launch() {
        let dir = temp_dir("quarantine");
        let root = dir.join("packs");
        let source = dir.join("src.png");
        std::fs::write(&source, b"x").unwrap();
        let output = dir.join("src-retouch.png");
        let failing = fake_sidecar(&dir, &RETOUCH, "echo boom >&2; exit 3");
        for attempt in 1..=3 {
            let err = run_retouch(
                Some(&failing),
                "erase",
                &source,
                &output,
                None,
                None,
                "p",
                16,
                12,
                RETOUCH_TIMEOUT,
                Some(&root),
            )
            .unwrap_err();
            assert_eq!(err.code, "pack_error", "attempt {attempt}: {err}");
        }
        let reason = quarantine_reason_in(&root, "retouch").expect("quarantined");
        assert!(reason.contains("3 times"), "{reason}");
        assert!(reason.contains("peekaboo pack reset retouch"), "{reason}");
        let record: Value = serde_json::from_str(
            &std::fs::read_to_string(quarantine_path(&root, "retouch")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["schema_version"], 1);
        assert_eq!(record["name"], "retouch");
        assert_eq!(record["quarantined"], true);

        // Quarantined: the sidecar is not launched at all, even a healthy one.
        let healthy = fake_sidecar(&dir, &RETOUCH, "exit 0");
        let err = run_retouch(
            Some(&healthy),
            "erase",
            &source,
            &output,
            None,
            None,
            "p",
            16,
            12,
            RETOUCH_TIMEOUT,
            Some(&root),
        )
        .unwrap_err();
        assert_eq!(err.code, "pack_quarantined", "{err}");

        std::fs::remove_file(quarantine_path(&root, "retouch")).unwrap();
        let outcome = run_retouch(
            Some(&healthy),
            "erase",
            &source,
            &output,
            None,
            None,
            "p",
            16,
            12,
            RETOUCH_TIMEOUT,
            Some(&root),
        );
        // A healthy sidecar that returns no result is still an error, but not quarantine.
        let err = outcome.unwrap_err();
        assert_eq!(err.code, "pack_error", "{err}");
        assert!(!err.message.contains("quarantined"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_the_backend_and_returns_a_structured_timeout() {
        let dir = temp_dir("timeout");
        let source = dir.join("src.png");
        std::fs::write(&source, b"x").unwrap();
        let output = dir.join("src-retouch.png");
        let backend = fake_sidecar(&dir, &RETOUCH, "sleep 30");
        let err = run_retouch(
            Some(&backend),
            "erase",
            &source,
            &output,
            None,
            None,
            "p",
            16,
            12,
            Duration::from_millis(300),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "timeout", "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn backend_error_events_surface_without_a_crash_record() {
        let dir = temp_dir("backend-error");
        let root = dir.join("packs");
        let source = dir.join("src.png");
        std::fs::write(&source, b"x").unwrap();
        let output = dir.join("src-retouch.png");
        let backend = fake_sidecar(
            &dir,
            &RETOUCH,
            r#"printf '{"schema_version":1,"event":"error","error":"model missing"}\n'"#,
        );
        let err = run_retouch(
            Some(&backend),
            "erase",
            &source,
            &output,
            None,
            None,
            "p",
            16,
            12,
            RETOUCH_TIMEOUT,
            Some(&root),
        )
        .unwrap_err();
        assert_eq!(err.code, "pack_error");
        assert!(err.message.contains("model missing"), "{err}");
        assert_eq!(quarantine_reason_in(&root, "retouch"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn discovery_prefers_env_then_pack_store_then_path() {
        let spec = SidecarSpec {
            pack: "ocr",
            binary: "peekaboo-ocr",
            env: "PEEKABOO_TEST_DISCOVERY_BIN",
            docs: "docs/X.md",
            hint: "test hint",
        };
        let root = temp_dir("discover");
        let pack_dir = root.join("ocr/0.2.0");
        std::fs::create_dir_all(&pack_dir).unwrap();
        let pack_bin = pack_dir.join(spec.binary_filename());
        std::fs::write(&pack_bin, b"fake").unwrap();
        let found = find_spec_binary_in(&spec, Some(&root));
        // Without an executable pack binary and no env var this falls back to PATH.
        assert!(found.is_none() || found.as_deref() != Some(pack_bin.as_path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&pack_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&pack_bin, perms).unwrap();
            assert_eq!(
                find_spec_binary_in(&spec, Some(&root)),
                Some(pack_bin.clone())
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unique_output_never_collides_with_existing_files() {
        let dir = temp_dir("unique");
        let image = dir.join("shot.png");
        let first = unique_output(&image, "-retouch").unwrap();
        assert_eq!(first, dir.join("shot-retouch.png"));
        std::fs::write(&first, b"x").unwrap();
        let second = unique_output(&image, "-retouch").unwrap();
        assert_eq!(second, dir.join("shot-retouch-2.png"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn validate_rect_rejects_zero_and_out_of_bounds() {
        assert!(validate_rect([0, 0, 4, 4], 8, 8).is_ok());
        assert!(validate_rect([0, 0, 0, 4], 8, 8).is_err());
        assert!(validate_rect([4, 4, 8, 8], 8, 8).is_err());
        assert!(validate_rect([0, 0, 8, 8], 8, 8).is_ok());
    }

    #[test]
    fn status_json_reports_install_quarantine_and_hints() {
        let root = temp_dir("status");
        // Not installed: installed=false, no path, hint points at the build script.
        let missing = status_json_in(&BGREMOVE, Some(&root));
        assert_eq!(missing["pack"], "bgremove");
        assert_eq!(missing["installed"], false);
        assert!(missing["binary_path"].is_null());
        assert!(
            missing["install_hint"]
                .as_str()
                .unwrap()
                .contains("bgremove-rembg")
        );
        assert_eq!(missing["docs"], "docs/BG-REMOVE.md");
        assert_eq!(missing["quarantined"], false);

        // Installing the newest pack version flips installed + binary_path.
        let bin_dir = root.join("bgremove/0.2.0");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join(BGREMOVE.binary_filename());
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bin, perms).unwrap();
        }
        let installed = status_json_in(&BGREMOVE, Some(&root));
        #[cfg(unix)]
        {
            assert_eq!(installed["installed"], true);
            assert_eq!(
                installed["binary_path"].as_str().unwrap(),
                bin.display().to_string()
            );
        }

        // A quarantine record is surfaced with its reason.
        record_crash_in(&root, "bgremove");
        record_crash_in(&root, "bgremove");
        record_crash_in(&root, "bgremove");
        let quarantined = status_json_in(&BGREMOVE, Some(&root));
        assert_eq!(quarantined["quarantined"], true);
        assert!(quarantined["quarantine_reason"].as_str().is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
