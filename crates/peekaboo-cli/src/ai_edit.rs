//! CLI subcommands over the four GUI AI edit sidecar protocols (AGENT-17).
//!
//! `peekaboo retouch` / `plan` / `upscale` / `bgremove` drive the same
//! user-supplied local line-JSON backends as the viewer (`docs/RETOUCH.md`,
//! `docs/AGENT-EDIT.md`, `docs/UPSCALE.md`, `docs/BG-REMOVE.md`) with the same
//! validation limits, timeouts and pack quarantine. Write commands require the
//! explicit `--allow-writes` opt-in and always produce a new PNG; the source
//! is never overwritten.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{CliError, emit};

fn write_denied() -> Box<dyn Error> {
    CliError::boxed(
        "write_denied",
        "this command writes a new file; rerun with --allow-writes to opt in",
    )
}

fn sidecar_err(err: peekaboo_sidecar::SidecarError) -> Box<dyn Error> {
    CliError::boxed(err.code, err.message)
}

fn timeout_arg(timeout_ms: Option<u64>, default: Duration) -> Duration {
    timeout_ms.map(Duration::from_millis).unwrap_or(default)
}

fn parse_rect_flag(raw: Option<String>) -> Result<Option<[u32; 4]>, Box<dyn Error>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(CliError::boxed(
            "invalid_argument",
            format!("--rect '{raw}' must be X,Y,W,H"),
        ));
    }
    let field = |text: &str| -> Result<u32, Box<dyn Error>> {
        text.parse::<u32>().map_err(|_| {
            CliError::boxed(
                "invalid_argument",
                format!("--rect '{raw}' must be four non-negative integers"),
            )
        })
    };
    Ok(Some([
        field(parts[0])?,
        field(parts[1])?,
        field(parts[2])?,
        field(parts[3])?,
    ]))
}

fn source_dimensions(path: &Path) -> Result<(u32, u32), Box<dyn Error>> {
    match peekaboo_core::image_info_v1(path) {
        Ok(info) => Ok((info.width(), info.height())),
        Err(err) => Err(CliError::boxed("decode_error", err.to_string())),
    }
}

fn with_optional(mut value: Value, key: &str, field: Option<u64>) -> Value {
    if let Some(field) = field {
        value[key] = json!(field);
    }
    value
}

fn resolved_out(path: &Path, out: Option<&Path>, suffix: &str) -> Result<PathBuf, Box<dyn Error>> {
    match out {
        Some(out) => Ok(out.to_path_buf()),
        None => peekaboo_sidecar::unique_output(path, suffix).map_err(sidecar_err),
    }
}

/// `peekaboo retouch <PATH> --mode ... --prompt ...` (docs/RETOUCH.md).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_retouch(
    path: &Path,
    mode: &str,
    prompt: &str,
    rect: Option<String>,
    mask: Option<PathBuf>,
    out: Option<PathBuf>,
    allow_writes: bool,
    timeout_ms: Option<u64>,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    if !allow_writes {
        return Err(write_denied());
    }
    let rect = parse_rect_flag(rect)?;
    let out = resolved_out(path, out.as_deref(), "-retouch")?;
    let (width, height) = source_dimensions(path)?;
    let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::RETOUCH);
    let outcome = peekaboo_sidecar::run_retouch(
        binary.as_deref(),
        mode,
        path,
        &out,
        rect,
        mask.as_deref(),
        prompt,
        width,
        height,
        timeout_arg(timeout_ms, peekaboo_sidecar::RETOUCH_TIMEOUT),
        peekaboo_sidecar::packs_root().as_deref(),
    )
    .map_err(sidecar_err)?;
    let mut payload = with_optional(
        json!({
            "output": outcome.output.display().to_string(),
            "mode": mode,
            "rect": rect,
            "schema_version": 1,
        }),
        "wall_ms",
        outcome.wall_ms,
    );
    peekaboo_sidecar::attach_envelope(
        &mut payload,
        &outcome,
        format!("retouch {mode} produced a new PNG; input untouched"),
    );
    emit(&payload, !compact);
    Ok(())
}

/// `peekaboo plan <PATH> --instruction ...` (docs/AGENT-EDIT.md).
pub(crate) fn run_plan(
    path: &Path,
    instruction: &str,
    selection: Option<String>,
    timeout_ms: Option<u64>,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let selection = parse_rect_flag(selection)?;
    let (width, height) = source_dimensions(path)?;
    let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::AGENT);
    let plan = peekaboo_sidecar::run_plan(
        binary.as_deref(),
        instruction,
        selection,
        path,
        width,
        height,
        timeout_arg(timeout_ms, peekaboo_sidecar::AGENT_TIMEOUT),
        peekaboo_sidecar::packs_root().as_deref(),
    )
    .map_err(sidecar_err)?;
    emit(
        &json!({
            "path": path.display().to_string(),
            "instruction": instruction,
            "explanation": plan.explanation,
            "ops": plan.ops,
            "width": width,
            "height": height,
            "schema_version": 1,
        }),
        !compact,
    );
    Ok(())
}

/// `peekaboo upscale <PATH> --mode ...` (docs/UPSCALE.md).
pub(crate) fn run_upscale(
    path: &Path,
    mode: &str,
    scale: u32,
    out: Option<PathBuf>,
    allow_writes: bool,
    timeout_ms: Option<u64>,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    if !allow_writes {
        return Err(write_denied());
    }
    let suffix = match mode {
        "denoise" => "-denoise",
        "upscale" => "-upscale",
        "deblur" => "-deblur",
        other => {
            return Err(CliError::boxed(
                "invalid_argument",
                format!("--mode '{other}' must be denoise, upscale or deblur"),
            ));
        }
    };
    let out = resolved_out(path, out.as_deref(), suffix)?;
    let (width, height) = source_dimensions(path)?;
    let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::UPSCALE);
    let outcome = peekaboo_sidecar::run_upscale(
        binary.as_deref(),
        mode,
        scale,
        path,
        &out,
        width,
        height,
        timeout_arg(timeout_ms, peekaboo_sidecar::SIDE_TIMEOUT),
        peekaboo_sidecar::packs_root().as_deref(),
    )
    .map_err(sidecar_err)?;
    let mut payload = with_optional(
        with_optional(
            with_optional(
                json!({
                    "output": outcome.output.display().to_string(),
                    "mode": mode,
                    "scale": scale,
                    "schema_version": 1,
                }),
                "wall_ms",
                outcome.wall_ms,
            ),
            "input_bytes",
            outcome.input_bytes,
        ),
        "output_bytes",
        outcome.output_bytes,
    );
    if let Some(gpu) = outcome.gpu {
        payload["gpu"] = json!(gpu);
    }
    peekaboo_sidecar::attach_envelope(
        &mut payload,
        &outcome,
        format!("{mode} at scale {scale}x produced a new PNG; input untouched"),
    );
    emit(&payload, !compact);
    Ok(())
}

/// `peekaboo bgremove <PATH> [--background ...]` (docs/BG-REMOVE.md).
pub(crate) fn run_bgremove(
    path: &Path,
    background: &str,
    out: Option<PathBuf>,
    allow_writes: bool,
    timeout_ms: Option<u64>,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    if !allow_writes {
        return Err(write_denied());
    }
    let suffix = match background {
        "transparent" => "-nobg",
        "white" => "-nobg-white",
        "black" => "-nobg-black",
        other => {
            return Err(CliError::boxed(
                "invalid_argument",
                format!("--background '{other}' must be transparent, white or black"),
            ));
        }
    };
    let out = resolved_out(path, out.as_deref(), suffix)?;
    let (width, height) = source_dimensions(path)?;
    let binary = peekaboo_sidecar::find_spec_binary(&peekaboo_sidecar::BGREMOVE);
    let outcome = peekaboo_sidecar::run_bgremove(
        binary.as_deref(),
        background,
        path,
        &out,
        width,
        height,
        timeout_arg(timeout_ms, peekaboo_sidecar::SIDE_TIMEOUT),
        peekaboo_sidecar::packs_root().as_deref(),
    )
    .map_err(sidecar_err)?;
    let mut payload = with_optional(
        with_optional(
            with_optional(
                json!({
                    "output": outcome.output.display().to_string(),
                    "background": background,
                    "schema_version": 1,
                }),
                "wall_ms",
                outcome.wall_ms,
            ),
            "input_bytes",
            outcome.input_bytes,
        ),
        "output_bytes",
        outcome.output_bytes,
    );
    if let Some(gpu) = outcome.gpu {
        payload["gpu"] = json!(gpu);
    }
    peekaboo_sidecar::attach_envelope(
        &mut payload,
        &outcome,
        format!("background {background} cutout produced a new PNG; input untouched"),
    );
    emit(&payload, !compact);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-cli-ai-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_commands_refuse_without_allow_writes() {
        let dir = temp_dir("gate");
        let png = dir.join("src.png");
        std::fs::write(&png, b"x").unwrap();
        let err = run_retouch(&png, "erase", "p", None, None, None, false, None, true).unwrap_err();
        assert_eq!(err.downcast_ref::<CliError>().unwrap().code, "write_denied");
        let err = run_upscale(&png, "denoise", 1, None, false, None, true).unwrap_err();
        assert_eq!(err.downcast_ref::<CliError>().unwrap().code, "write_denied");
        let err = run_bgremove(&png, "transparent", None, false, None, true).unwrap_err();
        assert_eq!(err.downcast_ref::<CliError>().unwrap().code, "write_denied");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rect_flag_validates_four_integers() {
        assert!(parse_rect_flag(None).unwrap().is_none());
        assert_eq!(
            parse_rect_flag(Some("1,2,3,4".into())).unwrap(),
            Some([1, 2, 3, 4])
        );
        assert!(parse_rect_flag(Some("1,2,3".into())).is_err());
        assert!(parse_rect_flag(Some("a,b,c,d".into())).is_err());
    }
}
