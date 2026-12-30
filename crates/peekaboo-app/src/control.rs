//! stdio control channel for human–agent co-viewing (VIEW-05, docs/VIEWING.md §4).
//!
//! Transport decision (§4.3, option A): when launched with `--control stdio` the
//! GUI reads newline-delimited JSON requests from stdin and writes one
//! newline-delimited JSON response per request to stdout while the window runs
//! in the foreground. There is no daemon, no network listener and no background
//! process — one agent per window, matching the existing CLI/MCP patterns.
//!
//! Protocol:
//!
//! ```text
//! → {"id": 1, "method": "ping"}
//! ← {"id": 1, "result": {"pong": true}}
//! → {"id": 2, "method": "get_view_state"}
//! ← {"id": 2, "result": {…ViewState…}}
//! → {"id": 3, "method": "set_view_state", "params": {…ViewState…}}
//! ← {"id": 3, "error": {"code": "permission_denied", "message": "…"}, "is_error": true}
//! ```
//!
//! `get_view_state` and `ping` are read-only and always allowed.
//! `set_view_state` and `set_selection` move the window and selection — they
//! never write to the image file — but require an explicit `--allow-ui-control`
//! opt-in, in the same spirit as `--allow-writes`. Errors are structured with
//! stable codes (`invalid_request`, `unknown_method`, `permission_denied`,
//! `no_image_open`, `invalid_argument`) and never panic.

use serde::Deserialize;
use serde_json::Value;

use peekaboo_core::view_state::{ImageShape, apply_viewport_state};
use peekaboo_core::view_state::{
    SelectionRect, VIEW_STATE_SCHEMA_VERSION, ViewState, ViewStateError, ViewportState,
    validate_selection_bounds,
};
use peekaboo_core::viewport::ImageRect;

use crate::state::ShellState;

/// Control-channel permissions: reads are free, view changes are opt-in.
#[derive(Debug, Clone, Copy, Default)]
pub struct ControlOptions {
    /// `--allow-ui-control`: lets `set_view_state` / `set_selection` move the
    /// window and selection. Never grants any file write.
    pub allow_ui_control: bool,
}

/// Result of feeding one stdin line through the protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlOutcome {
    /// JSON response line to write to stdout.
    Reply(String),
    /// JSON response line to write to stdout, then quit the app (`shutdown`).
    ReplyAndQuit(String),
    /// Blank line; nothing to write.
    Silent,
}

struct ControlError {
    code: &'static str,
    message: String,
}

impl ControlError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<ViewStateError> for ControlError {
    fn from(err: ViewStateError) -> Self {
        Self {
            code: err.code,
            message: err.message,
        }
    }
}

impl From<serde_json::Error> for ControlError {
    fn from(err: serde_json::Error) -> Self {
        Self::new("invalid_request", err.to_string())
    }
}

#[derive(Deserialize)]
struct ControlRequest {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

fn request_id(id: &Option<Value>) -> Value {
    id.clone().unwrap_or(Value::Null)
}

fn reply(id: &Option<Value>, result: Value) -> String {
    serde_json::json!({ "id": request_id(id), "result": result }).to_string()
}

fn error_reply(id: &Option<Value>, err: &ControlError) -> String {
    serde_json::json!({
        "id": request_id(id),
        "error": { "code": err.code, "message": err.message },
        "is_error": true
    })
    .to_string()
}

/// Builds the shared view-state object from the live shell state. Every field
/// is in source-image pixels after EXIF orientation normalisation (§4.2).
pub fn view_state_json(state: &ShellState) -> Value {
    let viewport =
        ViewportState::from_viewport(&state.viewport, state.scale_factor, state.is_fit_view());
    let image = state.info.as_ref().map(|info| ImageShape {
        width: info.width,
        height: info.height,
        orientation: state
            .exif
            .as_ref()
            .map(|exif| exif.orientation_or_default())
            .unwrap_or(1),
    });
    let selection = state.view_selection().map(|rect| SelectionRect {
        x: i64::from(rect.x),
        y: i64::from(rect.y),
        w: i64::from(rect.w),
        h: i64::from(rect.h),
    });
    let (fb_w, fb_h) = (state.framebuffer.width(), state.framebuffer.height());
    let display = (fb_w > 0 && fb_h > 0).then_some(peekaboo_core::view_state::DisplayInfo {
        canvas_px: [fb_w, fb_h],
        device_pixel_ratio: state.scale_factor,
    });
    let path = state
        .info
        .as_ref()
        .map(|info| info.path.clone())
        .or_else(|| state.selected_path_display());
    let view = ViewState {
        schema_version: VIEW_STATE_SCHEMA_VERSION,
        path,
        image,
        viewport,
        selection,
        display,
    };
    serde_json::to_value(&view).unwrap_or(Value::Null)
}

/// Colour / rendering view settings exposed to CLI `--control stdio` agents.
pub fn view_settings_json(state: &ShellState) -> Value {
    serde_json::json!({
        "display_profile": state.display_profile.id(),
        "always_apply_color": state.always_apply_color,
        "hdr_tone_map": state.hdr_tone_map,
        "rendering_intent": state.rendering_intent.as_str(),
    })
}

fn set_view_settings(state: &mut ShellState, params: &Value) -> Result<Value, ControlError> {
    let Some(obj) = params.as_object() else {
        return Err(ControlError::new(
            "invalid_argument",
            "view settings must be a JSON object",
        ));
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "rendering_intent" | "always_apply_color" | "hdr_tone_map"
        ) {
            return Err(ControlError::new(
                "invalid_argument",
                format!("unknown view setting '{key}'"),
            ));
        }
    }
    let intent = match obj.get("rendering_intent") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(
            peekaboo_core::RenderingIntent::parse(s).ok_or_else(|| {
                ControlError::new(
                    "invalid_argument",
                    format!(
                        "unknown rendering_intent '{s}' (expected relative-colorimetric or perceptual)"
                    ),
                )
            })?,
        ),
        Some(_) => {
            return Err(ControlError::new(
                "invalid_argument",
                "rendering_intent must be a string",
            ));
        }
    };
    let always_apply = match obj.get("always_apply_color") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => {
            return Err(ControlError::new(
                "invalid_argument",
                "always_apply_color must be a boolean",
            ));
        }
    };
    let hdr_tone_map = match obj.get("hdr_tone_map") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => {
            return Err(ControlError::new(
                "invalid_argument",
                "hdr_tone_map must be a boolean",
            ));
        }
    };
    if always_apply.is_some() || hdr_tone_map.is_some() {
        state.refresh_display_color(always_apply, hdr_tone_map);
    }
    if let Some(intent) = intent {
        state.set_rendering_intent(intent);
    }
    Ok(view_settings_json(state))
}

fn image_size(state: &ShellState) -> Result<(u32, u32), ControlError> {
    state
        .info
        .as_ref()
        .map(|info| (info.width, info.height))
        .ok_or_else(|| {
            ControlError::new(
                "no_image_open",
                "no image is open: open one before setting the view",
            )
        })
}

fn set_view_state(state: &mut ShellState, params: &Value) -> Result<Value, ControlError> {
    let requested: ViewState = serde_json::from_value(params.clone())?;
    requested.validate()?;
    let (image_w, image_h) = image_size(state)?;
    // A carried `image` block must describe the actually open image so a stale
    // object cannot silently address a different picture.
    if let Some(image) = requested.image
        && (image.width, image.height) != (image_w, image_h)
    {
        return Err(ControlError::new(
            "invalid_argument",
            format!(
                "image block {}x{} does not match the open image {image_w}x{image_h}",
                image.width, image.height
            ),
        ));
    }
    requested.validate_selection(state.info.as_ref().map(|i| ImageShape {
        width: i.width,
        height: i.height,
        orientation: 1,
    }))?;
    let (zoom_min_pct, zoom_max_pct) = state.zoom_bounds_pct();
    let zoom_range = (zoom_min_pct as f32 / 100.0, zoom_max_pct as f32 / 100.0);
    apply_viewport_state(
        &requested.viewport,
        &mut state.viewport,
        (image_w, image_h),
        (state.framebuffer.width(), state.framebuffer.height()),
        state.scale_factor,
        zoom_range,
    )?;
    state.dirty = true;
    if let Some(sel) = requested.selection {
        let rect = ImageRect::new(sel.x as u32, sel.y as u32, sel.w as u32, sel.h as u32);
        state.set_view_selection(Some(rect));
    }
    Ok(view_state_json(state))
}

fn set_selection(state: &mut ShellState, params: &Value) -> Result<Value, ControlError> {
    // `null` (or a `{"selection": null}` wrapper) clears the selection.
    let raw = match params {
        Value::Null => Value::Null,
        other => other
            .get("selection")
            .cloned()
            .unwrap_or_else(|| other.clone()),
    };
    let selection: Option<SelectionRect> = if raw.is_null() {
        None
    } else {
        Some(serde_json::from_value(raw)?)
    };
    let Some(sel) = selection else {
        state.set_view_selection(None);
        return Ok(view_state_json(state));
    };
    let (image_w, image_h) = image_size(state)?;
    validate_selection_bounds(sel, Some((image_w, image_h)))?;
    let rect = ImageRect::new(sel.x as u32, sel.y as u32, sel.w as u32, sel.h as u32);
    state.set_view_selection(Some(rect));
    Ok(view_state_json(state))
}

/// Handles one decoded request. `state` is the live shell state on the UI thread.
fn handle_request(
    state: &mut ShellState,
    opts: &ControlOptions,
    request: ControlRequest,
) -> Result<Value, ControlError> {
    match request.method.as_str() {
        "ping" => Ok(serde_json::json!({ "pong": true })),
        "get_view_state" => Ok(view_state_json(state)),
        "get_view_settings" => Ok(view_settings_json(state)),
        "set_view_settings" => {
            if !opts.allow_ui_control {
                return Err(ControlError::new(
                    "permission_denied",
                    "set_view_settings requires the --allow-ui-control opt-in (it only changes display settings, never writes the image)",
                ));
            }
            set_view_settings(state, &request.params)
        }
        "set_view_state" => {
            if !opts.allow_ui_control {
                return Err(ControlError::new(
                    "permission_denied",
                    "set_view_state requires the --allow-ui-control opt-in (it only moves the view, never writes the image)",
                ));
            }
            set_view_state(state, &request.params)
        }
        "set_selection" => {
            if !opts.allow_ui_control {
                return Err(ControlError::new(
                    "permission_denied",
                    "set_selection requires the --allow-ui-control opt-in (it only changes the viewer selection, never writes the image)",
                ));
            }
            set_selection(state, &request.params)
        }
        "shutdown" => Ok(serde_json::json!({ "quitting": true })),
        other => Err(ControlError::new(
            "unknown_method",
            format!(
                "unknown method: {other} (expected ping, get_view_state, set_view_state, get_view_settings, set_view_settings, set_selection or shutdown)"
            ),
        )),
    }
}

/// Feeds one stdin line through the protocol. Blank lines are silent; every
/// other line produces exactly one response line that echoes the request `id`.
pub fn handle_line(state: &mut ShellState, opts: &ControlOptions, line: &str) -> ControlOutcome {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return ControlOutcome::Silent;
    }
    match serde_json::from_str::<ControlRequest>(trimmed) {
        Ok(request) => {
            let id = request.id.clone();
            let quitting = request.method == "shutdown";
            match handle_request(state, opts, request) {
                Ok(result) => {
                    let line = reply(&id, result);
                    if quitting {
                        ControlOutcome::ReplyAndQuit(line)
                    } else {
                        ControlOutcome::Reply(line)
                    }
                }
                Err(err) => ControlOutcome::Reply(error_reply(&id, &err)),
            }
        }
        Err(err) => {
            let err = ControlError::from(err);
            ControlOutcome::Reply(error_reply(&None, &err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ShellState;
    use peekaboo_core::Profile;
    use std::path::{Path, PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        // Nanosecond stamp keeps parallel test bodies from sharing (and
        // deleting) each other's directories, matching the state.rs helper.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-control-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open_test_image(state: &mut ShellState, source: &Path) {
        let cache_root = temp_dir("cache");
        let cache = peekaboo_core::IngestCache::new(&cache_root);
        state.open_image_sync(source, &cache).unwrap();
        let _ = std::fs::remove_dir_all(&cache_root);
    }

    fn write_test_jpeg(path: &Path, width: u32, height: u32, color: image::Rgb<u8>) {
        image::RgbImage::from_pixel(width, height, color)
            .save(path)
            .unwrap();
    }

    fn opts(allow: bool) -> ControlOptions {
        ControlOptions {
            allow_ui_control: allow,
        }
    }

    fn one(state: &mut ShellState, opts: &ControlOptions, line: &str) -> String {
        match handle_line(state, opts, line) {
            ControlOutcome::Reply(line) | ControlOutcome::ReplyAndQuit(line) => line,
            ControlOutcome::Silent => panic!("expected a reply for {line}"),
        }
    }

    #[test]
    fn blank_lines_are_silent() {
        let mut state = ShellState::new(Profile::Default);
        assert_eq!(
            handle_line(&mut state, &opts(false), ""),
            ControlOutcome::Silent
        );
        assert_eq!(
            handle_line(&mut state, &opts(false), "   \n"),
            ControlOutcome::Silent
        );
    }

    #[test]
    fn malformed_json_is_a_structured_invalid_request() {
        let mut state = ShellState::new(Profile::Default);
        let line = one(&mut state, &opts(false), "not json");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "invalid_request");
        assert_eq!(value["is_error"], serde_json::json!(true));

        // Missing `method` is also an invalid request, not a panic.
        let line = one(&mut state, &opts(false), r#"{"id": 7}"#);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "invalid_request");
    }

    #[test]
    fn ping_pongs_without_permissions() {
        let mut state = ShellState::new(Profile::Default);
        let line = one(&mut state, &opts(false), r#"{"id": 1, "method": "ping"}"#);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["result"]["pong"], serde_json::json!(true));
    }

    #[test]
    fn unknown_methods_are_named_in_the_error() {
        let mut state = ShellState::new(Profile::Default);
        let line = one(
            &mut state,
            &opts(true),
            r#"{"id": 2, "method": "decode_all"}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "unknown_method");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("decode_all")
        );
    }

    #[test]
    fn get_view_state_works_without_an_open_image() {
        let mut state = ShellState::new(Profile::Default);
        let line = one(
            &mut state,
            &opts(false),
            r#"{"id": 3, "method": "get_view_state"}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["result"]["schema_version"], serde_json::json!(1));
        assert!(value["result"]["image"].is_null());
        assert!(value["result"]["selection"].is_null());
    }

    #[test]
    fn set_methods_require_the_explicit_opt_in() {
        let mut state = ShellState::new(Profile::Default);
        let line = one(
            &mut state,
            &opts(false),
            r#"{"id": 4, "method": "set_view_state", "params": {"schema_version": 1, "viewport": {"center_x": 1.0, "center_y": 1.0, "scale": 1.0, "rotation_deg": 0}}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "permission_denied");

        let line = one(
            &mut state,
            &opts(false),
            r#"{"id": 5, "method": "set_selection", "params": {"x": 0, "y": 0, "w": 1, "h": 1}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "permission_denied");

        // And without an image even the authorised path fails with a clear code.
        let line = one(
            &mut state,
            &opts(true),
            r#"{"id": 6, "method": "set_selection", "params": {"x": 0, "y": 0, "w": 1, "h": 1}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "no_image_open");
    }

    #[test]
    fn view_state_round_trip_is_stable_after_set_view_state() {
        let dir = temp_dir("roundtrip");
        let source = dir.join("photo.jpg");
        write_test_jpeg(&source, 640, 480, image::Rgb([90, 120, 30]));
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(800, 600, 2.0);
        open_test_image(&mut state, &source);

        // Zoom to a known device scale and off-centre point, then get → set → get.
        let requested = serde_json::json!({
            "schema_version": 1,
            "viewport": { "center_x": 320.0, "center_y": 240.0, "scale": 4.0, "rotation_deg": 90, "fit": false }
        });
        let line = one(
            &mut state,
            &opts(true),
            &format!(r#"{{"id": 10, "method": "set_view_state", "params": {requested}}}"#),
        );
        let after_set: Value = serde_json::from_str(&line).unwrap();
        let got = one(
            &mut state,
            &opts(false),
            r#"{"id": 11, "method": "get_view_state"}"#,
        );
        let after_get: Value = serde_json::from_str(&got).unwrap();

        // The response of the set IS the new get: identical frame inputs.
        assert_eq!(
            after_set["result"]["viewport"],
            after_get["result"]["viewport"]
        );
        assert_eq!(
            after_get["result"]["viewport"]["scale"],
            serde_json::json!(4.0)
        );
        assert_eq!(
            after_get["result"]["viewport"]["rotation_deg"],
            serde_json::json!(90)
        );
        assert_eq!(
            after_get["result"]["image"]["width"],
            serde_json::json!(640)
        );
        assert_eq!(
            after_get["result"]["image"]["height"],
            serde_json::json!(480)
        );
        assert_eq!(
            after_get["result"]["display"]["device_pixel_ratio"],
            serde_json::json!(2.0)
        );
        assert!(!after_get["result"]["viewport"]["fit"].as_bool().unwrap());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn out_of_bounds_selection_is_rejected_never_clamped() {
        let dir = temp_dir("sel-bounds");
        let source = dir.join("photo.jpg");
        write_test_jpeg(&source, 320, 240, image::Rgb([10, 10, 10]));
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(800, 600, 1.0);
        open_test_image(&mut state, &source);

        let line = one(
            &mut state,
            &opts(true),
            r#"{"id": 12, "method": "set_selection", "params": {"x": 315, "y": 10, "w": 10, "h": 10}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"]["code"], "invalid_argument");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("out of bounds")
        );
        assert!(state.view_selection().is_none());

        let line = one(
            &mut state,
            &opts(true),
            r#"{"id": 13, "method": "set_selection", "params": {"x": 10, "y": 10, "w": 100, "h": 50}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert!(!value["result"]["selection"].is_null());
        assert_eq!(state.view_selection().unwrap().w, 100);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn set_view_state_can_clear_and_carry_the_selection() {
        let dir = temp_dir("sel-clear");
        let source = dir.join("photo.jpg");
        write_test_jpeg(&source, 320, 240, image::Rgb([5, 5, 5]));
        let mut state = ShellState::new(Profile::Default);
        state.set_canvas(800, 600, 1.0);
        open_test_image(&mut state, &source);

        // Clearing with an explicit null works and reports the cleared state.
        let line = one(
            &mut state,
            &opts(true),
            r#"{"id": 20, "method": "set_selection", "params": {"selection": null}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert!(value["result"]["selection"].is_null());

        // A view-state object may carry a selection in the same request.
        let line = one(
            &mut state,
            &opts(true),
            r#"{"id": 21, "method": "set_view_state", "params": {"schema_version": 1, "viewport": {"center_x": 160.0, "center_y": 120.0, "scale": 1.0, "rotation_deg": 0}, "selection": {"x": 0, "y": 0, "w": 32, "h": 32}}}"#,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["result"]["selection"]["w"], serde_json::json!(32));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn view_settings_round_trip_rendering_intent_and_require_opt_in() {
        let mut state = ShellState::new(Profile::Default);
        let read = one(
            &mut state,
            &opts(false),
            r#"{"id": 40, "method": "get_view_settings"}"#,
        );
        let value: Value = serde_json::from_str(&read).unwrap();
        assert_eq!(value["result"]["rendering_intent"], "relative-colorimetric");

        let denied = one(
            &mut state,
            &opts(false),
            r#"{"id": 41, "method": "set_view_settings", "params": {"rendering_intent": "perceptual"}}"#,
        );
        let value: Value = serde_json::from_str(&denied).unwrap();
        assert_eq!(value["error"]["code"], "permission_denied");
        assert_eq!(
            state.rendering_intent,
            peekaboo_core::RenderingIntent::RelativeColorimetric
        );

        let set = one(
            &mut state,
            &opts(true),
            r#"{"id": 42, "method": "set_view_settings", "params": {"rendering_intent": "perceptual", "hdr_tone_map": true}}"#,
        );
        let value: Value = serde_json::from_str(&set).unwrap();
        assert_eq!(value["result"]["rendering_intent"], "perceptual");
        assert_eq!(value["result"]["hdr_tone_map"], serde_json::json!(true));
        assert_eq!(
            state.rendering_intent,
            peekaboo_core::RenderingIntent::Perceptual
        );
        assert!(state.hdr_tone_map);

        let bad = one(
            &mut state,
            &opts(true),
            r#"{"id": 43, "method": "set_view_settings", "params": {"rendering_intent": "magic"}}"#,
        );
        let value: Value = serde_json::from_str(&bad).unwrap();
        assert_eq!(value["error"]["code"], "invalid_argument");
        assert_eq!(
            state.rendering_intent,
            peekaboo_core::RenderingIntent::Perceptual
        );
    }

    #[test]
    fn shutdown_replies_and_quits() {
        let mut state = ShellState::new(Profile::Default);
        let outcome = handle_line(
            &mut state,
            &opts(false),
            r#"{"id": 30, "method": "shutdown"}"#,
        );
        match outcome {
            ControlOutcome::ReplyAndQuit(line) => {
                let value: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(value["result"]["quitting"], serde_json::json!(true));
            }
            other => panic!("expected ReplyAndQuit, got {other:?}"),
        }
    }
}
