//! Local AI chat-edit agent plugin (PLUG-04).
//!
//! The viewer sends one line-JSON instruction to a user-supplied local backend
//! and receives a structured edit plan. Plans are validated against the
//! `peekaboo_core` edit stack before preview or application; the default viewer
//! links no HTTP crate and opens no network connection.
//!
//! Request (viewer -> backend stdin):
//! ```json
//! {"schema_version":1,"id":"agent-...","op":"plan","instruction":"...",
//!  "image":"/abs/source","width":1000,"height":800,
//!  "selection":[x,y,w,h]|null,"current_ops":[...]}
//! ```
//! Response (backend -> viewer stdout, one JSON object per line):
//! ```json
//! {"schema_version":1,"event":"plan","explanation":"...","ops":[
//!   {"kind":"crop","x":0,"y":0,"width":500,"height":400},
//!   {"kind":"adjust","brightness":10,"contrast":0,"grayscale":false},
//!   {"kind":"mosaic","x":10,"y":20,"width":30,"height":40,"block":8},
//!   {"kind":"redact","x":10,"y":20,"width":30,"height":40,"color":"black"},
//!   {"kind":"retouch","mode":"erase","prompt":"remove the person"}
//! ]}
//! ```

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peekaboo_core::{EditOp, EditStack, RedactColor};
use serde_json::{Value, json};

use crate::plugins;
use crate::retouch::{MAX_PROMPT_LEN, RetouchMode};

/// Pack name and binary used by the local chat-edit agent.
pub const AGENT_PACK_NAME: &str = "agent";
pub const AGENT_BINARY_NAME: &str = "peekaboo-agent";
/// Documentation pointer shown when no local backend is configured.
pub const AGENT_INSTALL_HINT: &str = "docs/AGENT-EDIT.md";
/// Default upper bound for one local agent run.
pub const AGENT_TIMEOUT: Duration = Duration::from_secs(120);
/// Upper bound on one instruction (characters).
pub const MAX_INSTRUCTION_LEN: usize = 500;
/// Upper bound on one explanation (characters).
pub const MAX_EXPLANATION_LEN: usize = 300;
/// Maximum number of edit operations in one plan.
pub const MAX_PLAN_OPS: usize = 16;

/// One validated plan action: either a core edit-stack op or a retouch call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanAction {
    Core(EditOp),
    Retouch { mode: RetouchMode, prompt: String },
}

impl PlanAction {
    /// Short Chinese label for the sidebar preview.
    pub fn label(&self) -> String {
        match self {
            Self::Core(EditOp::Crop { .. }) => crate::i18n::tr("裁剪").to_string(),
            Self::Core(EditOp::Adjust {
                brightness,
                contrast,
                grayscale,
            }) => crate::fmt!(
                "调整（亮度 {brightness} / 对比 {contrast} / 灰度 {grayscale}）",
                brightness = brightness,
                contrast = contrast,
                grayscale = grayscale
            ),
            Self::Core(EditOp::Mosaic { block, .. }) => {
                crate::fmt!("马赛克（{block}px）", block = block)
            }
            Self::Core(EditOp::Redact { color, .. }) => crate::fmt!(
                "遮挡（{}）",
                match color {
                    RedactColor::Black => crate::i18n::tr("黑色"),
                    RedactColor::White => crate::i18n::tr("白色"),
                }
            ),
            Self::Core(EditOp::Rotate { degrees }) => {
                crate::fmt!("旋转 {degrees}°", degrees = degrees)
            }
            Self::Core(EditOp::Flip { axis }) => match axis {
                peekaboo_core::edit::FlipAxis::Horizontal => {
                    crate::i18n::tr("水平翻转").to_string()
                }
                peekaboo_core::edit::FlipAxis::Vertical => crate::i18n::tr("垂直翻转").to_string(),
            },
            Self::Retouch { mode, .. } => format!("AI {}", mode.label()),
        }
    }
}

/// A validated structured edit plan plus a short explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPlan {
    pub explanation: String,
    pub actions: Vec<PlanAction>,
}

/// One instruction sent to a local agent backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRequest {
    pub id: String,
    pub instruction: String,
    pub image: PathBuf,
    pub width: u32,
    pub height: u32,
    pub selection: Option<[u32; 4]>,
    pub current_ops: Vec<EditOp>,
}

impl AgentRequest {
    pub fn new(
        instruction: String,
        image: PathBuf,
        width: u32,
        height: u32,
        selection: Option<[u32; 4]>,
        current_ops: Vec<EditOp>,
    ) -> Self {
        let id = format!(
            "agent-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        Self {
            id,
            instruction,
            image,
            width,
            height,
            selection,
            current_ops,
        }
    }

    pub fn to_json_line(&self) -> String {
        json!({
            "schema_version": 1,
            "id": self.id,
            "op": "plan",
            "instruction": self.instruction,
            "image": self.image,
            "width": self.width,
            "height": self.height,
            "selection": self.selection,
            "current_ops": self.current_ops,
        })
        .to_string()
    }
}

/// Locates the local agent backend: `PEEKABOO_AGENT_BIN` when set and
/// executable, otherwise the newest installed `agent/<version>/peekaboo-agent`,
/// otherwise `peekaboo-agent` on `PATH`. Purely local; never downloads anything.
pub fn find_agent_binary() -> Option<PathBuf> {
    let env_bin = std::env::var_os("PEEKABOO_AGENT_BIN");
    let root = plugins::packs_root();
    let path_var = std::env::var_os("PATH");
    find_agent_binary_in(env_bin.as_deref(), root.as_deref(), path_var.as_deref())
}

/// Same as [`find_agent_binary`] with explicit inputs (used by tests).
pub fn find_agent_binary_in(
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
        && let Some(bin) = plugins::newest_pack_binary(root, AGENT_PACK_NAME, AGENT_BINARY_NAME)
    {
        return Some(bin);
    }
    path_var.and_then(|var| plugins::find_in_path(AGENT_BINARY_NAME, var))
}

/// Quarantine reason for the agent sidecar, if it is currently quarantined (M4-06).
pub fn agent_quarantine_reason() -> Option<String> {
    let root = plugins::packs_root()?;
    plugins::quarantine_reason_in(&root, AGENT_PACK_NAME)
}

fn missing_agent_error() -> String {
    format!(
        "local agent backend '{AGENT_PACK_NAME}' is not installed; set PEEKABOO_AGENT_BIN to a local executable (see {AGENT_INSTALL_HINT}; no download)"
    )
}

fn parse_rect(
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

/// Parses one line-JSON response and validates every op against the edit stack.
pub fn parse_agent_line(line: &str, width: u32, height: u32) -> Result<EditPlan, String> {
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
    let mut actions = Vec::with_capacity(entries.len());
    let mut core_ops = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let op = entry
            .as_object()
            .ok_or_else(|| format!("ops[{index}] must be an object"))?;
        let kind = op
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("ops[{index}].kind must be a string"))?;
        let action = match kind {
            "crop" => {
                let [x, y, w, h] = parse_rect(op, width, height)
                    .map_err(|err| format!("ops[{index}] crop: {err}"))?;
                PlanAction::Core(EditOp::Crop {
                    x,
                    y,
                    width: w,
                    height: h,
                })
            }
            "adjust" => {
                let int_field = |key: &str| -> Result<i16, String> {
                    op.get(key)
                        .and_then(Value::as_i64)
                        .and_then(|value| i16::try_from(value).ok())
                        .filter(|value| (-100..=100).contains(value))
                        .ok_or_else(|| format!("{key} must be an integer in -100..=100"))
                };
                let brightness =
                    int_field("brightness").map_err(|err| format!("ops[{index}] adjust: {err}"))?;
                let contrast =
                    int_field("contrast").map_err(|err| format!("ops[{index}] adjust: {err}"))?;
                let grayscale = op
                    .get("grayscale")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| format!("ops[{index}] adjust: grayscale must be a bool"))?;
                PlanAction::Core(EditOp::Adjust {
                    brightness,
                    contrast,
                    grayscale,
                })
            }
            "mosaic" => {
                let [x, y, w, h] = parse_rect(op, width, height)
                    .map_err(|err| format!("ops[{index}] mosaic: {err}"))?;
                let block = op
                    .get("block")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .filter(|value| (2..=128).contains(value))
                    .ok_or_else(|| format!("ops[{index}] mosaic: block must be 2..=128"))?;
                PlanAction::Core(EditOp::Mosaic {
                    x,
                    y,
                    width: w,
                    height: h,
                    block,
                })
            }
            "redact" => {
                let [x, y, w, h] = parse_rect(op, width, height)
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
                PlanAction::Core(EditOp::Redact {
                    x,
                    y,
                    width: w,
                    height: h,
                    color,
                })
            }
            "rotate" => {
                let degrees = op
                    .get("degrees")
                    .and_then(Value::as_u64)
                    .and_then(|value| u16::try_from(value).ok())
                    .filter(|value| matches!(value, 90 | 180 | 270))
                    .ok_or_else(|| {
                        format!("ops[{index}] rotate: degrees must be 90, 180 or 270")
                    })?;
                PlanAction::Core(EditOp::Rotate { degrees })
            }
            "flip" => {
                let axis = match op.get("axis").and_then(Value::as_str) {
                    Some("h" | "horizontal") => peekaboo_core::edit::FlipAxis::Horizontal,
                    Some("v" | "vertical") => peekaboo_core::edit::FlipAxis::Vertical,
                    _ => {
                        return Err(format!(
                            "ops[{index}] flip: axis must be h, horizontal, v or vertical"
                        ));
                    }
                };
                PlanAction::Core(EditOp::Flip { axis })
            }
            "retouch" => {
                let mode = match op.get("mode").and_then(Value::as_str) {
                    Some("erase") => RetouchMode::Erase,
                    Some("inpaint") => RetouchMode::Inpaint,
                    Some("text_edit") => RetouchMode::TextEdit,
                    _ => {
                        return Err(format!(
                            "ops[{index}] retouch: mode must be erase, inpaint or text_edit"
                        ));
                    }
                };
                let prompt = op
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if prompt.chars().count() > MAX_PROMPT_LEN {
                    return Err(format!(
                        "ops[{index}] retouch: prompt exceeds {MAX_PROMPT_LEN} characters"
                    ));
                }
                PlanAction::Retouch { mode, prompt }
            }
            other => return Err(format!("ops[{index}] has unsupported kind '{other}'")),
        };
        if let PlanAction::Core(core) = &action {
            core_ops.push(*core);
        }
        actions.push(action);
    }
    // Validate the full core edit sequence against the real edit stack before preview.
    let mut stack = EditStack::new();
    for op in core_ops {
        stack.push(op);
    }
    stack
        .validate(width, height)
        .map_err(|err| format!("invalid edit plan: {err}"))?;
    Ok(EditPlan {
        explanation,
        actions,
    })
}

/// Runs a local agent backend on `request` with timeout and cooperative cancel.
pub fn run_agent(
    request: &AgentRequest,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<EditPlan, String> {
    let binary = find_agent_binary();
    run_agent_in(
        binary.as_deref(),
        request,
        timeout,
        cancel,
        plugins::packs_root().as_deref(),
    )
}

/// Same as [`run_agent`] with an explicit binary (used by tests; no quarantine writes).
#[cfg(test)]
pub fn run_agent_with_binary(
    binary: Option<&Path>,
    request: &AgentRequest,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<EditPlan, String> {
    run_agent_in(binary, request, timeout, cancel, None)
}

fn run_agent_in(
    binary: Option<&Path>,
    request: &AgentRequest,
    timeout: Duration,
    cancel: &AtomicBool,
    quarantine_root: Option<&Path>,
) -> Result<EditPlan, String> {
    if request.instruction.trim().is_empty() {
        return Err("instruction must not be empty".to_string());
    }
    if request.instruction.chars().count() > MAX_INSTRUCTION_LEN {
        return Err(format!(
            "instruction exceeds {MAX_INSTRUCTION_LEN} characters"
        ));
    }
    if let Some(root) = quarantine_root
        && let Some(reason) = plugins::quarantine_reason_in(root, AGENT_PACK_NAME)
    {
        return Err(format!(
            "agent pack '{AGENT_PACK_NAME}' is quarantined: {reason}"
        ));
    }
    let Some(binary) = binary else {
        return Err(missing_agent_error());
    };
    if !plugins::is_executable(binary) {
        return Err(format!(
            "agent backend '{}' is missing or not executable; set PEEKABOO_AGENT_BIN to a local executable (see {AGENT_INSTALL_HINT})",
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
                plugins::record_crash_in(root, AGENT_PACK_NAME);
            }
            return Err(format!(
                "failed to start agent pack '{AGENT_PACK_NAME}' ('{}'): {err}",
                binary.display()
            ));
        }
    };
    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = writeln!(stdin, "{}", request.to_json_line())
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("failed to write agent request: {err}"));
    }
    let stdout_reader = child.stdout.take().map(plugins::spawn_reader);
    let stderr_reader = child.stderr.take().map(plugins::spawn_reader);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            stop_child(&mut child, stdout_reader, stderr_reader);
            return Err("agent cancelled".to_string());
        }
        if Instant::now() >= deadline {
            stop_child(&mut child, stdout_reader, stderr_reader);
            return Err(format!("agent timed out after {} ms", timeout.as_millis()));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(err) => {
                stop_child(&mut child, stdout_reader, stderr_reader);
                return Err(format!(
                    "failed to wait for agent pack '{AGENT_PACK_NAME}': {err}"
                ));
            }
        }
    };
    let stdout = join_reader(stdout_reader);
    let stderr = join_reader(stderr_reader);
    let stdout_text = String::from_utf8_lossy(&stdout);
    let stderr_text = String::from_utf8_lossy(&stderr);
    let line = stdout_text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    if !status.success() {
        if let Some(root) = quarantine_root {
            plugins::record_crash_in(root, AGENT_PACK_NAME);
        }
        if let Ok(error) = serde_json::from_str::<Value>(line)
            && let Some(message) = error.get("error")
        {
            let message = message
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| message.to_string());
            return Err(format!("agent pack '{AGENT_PACK_NAME}' failed: {message}"));
        }
        let detail = stderr_text.trim();
        return Err(format!(
            "agent pack '{AGENT_PACK_NAME}' exited with {status}: {}",
            if detail.is_empty() {
                "no error output"
            } else {
                detail
            }
        ));
    }
    parse_agent_line(line, request.width, request.height)
        .map_err(|err| format!("agent pack '{AGENT_PACK_NAME}' returned invalid plan: {err}"))
}

fn stop_child<S: Send + 'static, E: Send + 'static>(
    child: &mut std::process::Child,
    stdout_reader: Option<std::thread::JoinHandle<S>>,
    stderr_reader: Option<std::thread::JoinHandle<E>>,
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

fn join_reader<R: Send + Default + 'static>(reader: Option<std::thread::JoinHandle<R>>) -> R {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::time::UNIX_EPOCH;

    #[cfg(unix)]
    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-agent-{tag}-{stamp}"));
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

    #[test]
    fn request_serialises_one_line_with_instruction_and_selection() {
        let req = AgentRequest::new(
            "blur the faces".to_string(),
            PathBuf::from("/tmp/a.png"),
            1000,
            800,
            Some([10, 20, 30, 40]),
            vec![EditOp::Adjust {
                brightness: 5,
                contrast: 0,
                grayscale: false,
            }],
        );
        let line = req.to_json_line();
        assert!(!line.contains('\n'));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["op"], "plan");
        assert_eq!(value["instruction"], "blur the faces");
        assert_eq!(value["selection"], json!([10, 20, 30, 40]));
        assert_eq!(value["current_ops"][0]["brightness"], 5);
    }

    #[test]
    fn parse_valid_plan_and_reject_invalid_ops_before_preview() {
        let line = r#"{"schema_version":1,"event":"plan","explanation":"crop then blur","ops":[
            {"kind":"crop","x":10,"y":10,"width":80,"height":80},
            {"kind":"adjust","brightness":10,"contrast":-5,"grayscale":true},
            {"kind":"mosaic","x":0,"y":0,"width":20,"height":20,"block":8},
            {"kind":"redact","x":0,"y":0,"width":10,"height":10,"color":"black"},
            {"kind":"retouch","mode":"erase","prompt":"remove the person"}
        ]}"#;
        let plan = parse_agent_line(line, 100, 100).unwrap();
        assert_eq!(plan.explanation, "crop then blur");
        assert_eq!(plan.actions.len(), 5);
        assert_eq!(plan.actions[0].label(), crate::i18n::tr("裁剪"));
        assert_eq!(
            plan.actions[4],
            PlanAction::Retouch {
                mode: RetouchMode::Erase,
                prompt: "remove the person".to_string()
            }
        );

        for bad in [
            "not json",
            r#"{"event":"error","error":"no model"}"#,
            r#"{"event":"plan","ops":[]}"#,
            r#"{"event":"plan","ops":[{"kind":"crop","x":90,"y":0,"width":20,"height":10}]}"#,
            r#"{"event":"plan","ops":[{"kind":"adjust","brightness":200,"contrast":0,"grayscale":false}]}"#,
            r#"{"event":"plan","ops":[{"kind":"mosaic","x":0,"y":0,"width":10,"height":10,"block":1}]}"#,
            r#"{"event":"plan","ops":[{"kind":"redact","x":0,"y":0,"width":10,"height":10,"color":"pink"}]}"#,
            r#"{"event":"plan","ops":[{"kind":"retouch","mode":"magic","prompt":"x"}]}"#,
            r#"{"event":"plan","ops":[{"kind":"unknown"}]}"#,
        ] {
            assert!(parse_agent_line(bad, 100, 100).is_err(), "bad plan {bad}");
        }
    }

    #[test]
    fn parse_rotate_and_flip_plan_kinds() {
        let line = r#"{"schema_version":1,"event":"plan","explanation":"rotate and mirror","ops":[
            {"kind":"rotate","degrees":90},
            {"kind":"flip","axis":"h"}
        ]}"#;
        let plan = parse_agent_line(line, 100, 100).unwrap();
        assert_eq!(plan.actions.len(), 2);
        assert_eq!(
            plan.actions[0].label(),
            crate::fmt!("旋转 {degrees}°", degrees = 90)
        );
        assert_eq!(plan.actions[1].label(), crate::i18n::tr("水平翻转"));
        assert_eq!(
            plan.actions[0],
            PlanAction::Core(EditOp::Rotate { degrees: 90 })
        );
        assert_eq!(
            plan.actions[1],
            PlanAction::Core(EditOp::Flip {
                axis: peekaboo_core::edit::FlipAxis::Horizontal
            })
        );
        for bad in [
            r#"{"event":"plan","ops":[{"kind":"rotate","degrees":45}]}"#,
            r#"{"event":"plan","ops":[{"kind":"flip","axis":"diagonal"}]}"#,
        ] {
            assert!(parse_agent_line(bad, 100, 100).is_err(), "bad plan {bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn find_binary_prefers_env_then_newest_pack_then_path() {
        let dir = temp_dir("find");
        let old = fake_executable(&dir.join("agent/0.9.0/peekaboo-agent"), "exit 0");
        let new = fake_executable(&dir.join("agent/0.10.0/peekaboo-agent"), "exit 0");
        assert_eq!(
            find_agent_binary_in(None, Some(&dir), None),
            Some(new.clone())
        );
        let env_bin = fake_executable(&dir.join("custom-agent"), "exit 0");
        assert_eq!(
            find_agent_binary_in(Some(env_bin.as_os_str()), Some(&dir), None),
            Some(env_bin)
        );
        std::fs::remove_file(&new).unwrap();
        assert_eq!(find_agent_binary_in(None, Some(&dir), None), Some(old));
        let bin_dir = dir.join("bin");
        let on_path = fake_executable(&bin_dir.join(AGENT_BINARY_NAME), "exit 0");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            find_agent_binary_in(None, Some(&empty), Some(bin_dir.as_os_str())),
            Some(on_path)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_backend_error_names_pack_and_docs() {
        let req = AgentRequest::new(
            "make it brighter".to_string(),
            PathBuf::from("/tmp/a.png"),
            100,
            100,
            None,
            Vec::new(),
        );
        let err =
            run_agent_with_binary(None, &req, Duration::from_secs(5), &AtomicBool::new(false))
                .unwrap_err();
        assert!(err.contains(AGENT_PACK_NAME), "{err}");
        assert!(err.contains(AGENT_INSTALL_HINT), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn run_agent_returns_validated_plan_and_surfaces_errors() {
        let dir = temp_dir("run");
        let req = AgentRequest::new(
            "blur the corner".to_string(),
            dir.join("photo.png"),
            100,
            100,
            None,
            Vec::new(),
        );
        let ok = fake_executable(
            &dir.join("ok"),
            r#"read -r line
case "$line" in *"blur the corner"*) ;; *) echo "bad request" >&2; exit 3 ;; esac
printf '%s\n' '{"schema_version":1,"event":"plan","explanation":"pixelate corner","ops":[{"kind":"mosaic","x":0,"y":0,"width":20,"height":20,"block":8}]}'"#,
        );
        let plan = run_agent_with_binary(
            Some(&ok),
            &req,
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(plan.explanation, "pixelate corner");
        assert_eq!(plan.actions.len(), 1);

        let bad = fake_executable(
            &dir.join("bad"),
            r#"read -r line
printf '%s\n' '{"schema_version":1,"event":"plan","ops":[{"kind":"crop","x":90,"y":90,"width":50,"height":50}]}'"#,
        );
        let err = run_agent_with_binary(
            Some(&bad),
            &req,
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(err.contains("outside"), "{err}");

        let failing = fake_executable(&dir.join("failing"), "echo no-local-model >&2; exit 2");
        let err = run_agent_with_binary(
            Some(&failing),
            &req,
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(err.contains("no-local-model"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_agent_honours_timeout_and_cancel() {
        let dir = temp_dir("cancel");
        let req = AgentRequest::new(
            "do something".to_string(),
            dir.join("photo.png"),
            100,
            100,
            None,
            Vec::new(),
        );
        let script = fake_executable(&dir.join("slow"), "read -r line\nexec sleep 5");
        let started = Instant::now();
        let err = run_agent_with_binary(
            Some(&script),
            &req,
            Duration::from_millis(200),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
        let err = run_agent_with_binary(
            Some(&script),
            &req,
            Duration::from_secs(5),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
