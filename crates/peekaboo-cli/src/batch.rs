//! JSON-driven batch image operations with a dry-run default.
//!
//! A plan lists operations (`convert`, `rename`, `resize`). Without `--allow-writes` the plan is
//! validated and reported item by item without touching the filesystem; with `--allow-writes` each
//! operation is executed through `peekaboo-core` (which enforces `DecodeLimits` and refuses to
//! overwrite the input). No hidden background work.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::SCHEMA_VERSION;

#[derive(Debug, Deserialize)]
struct Plan {
    operations: Vec<Operation>,
}

#[derive(Debug, Deserialize)]
struct Operation {
    op: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    out: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    size: Option<u32>,
}

#[derive(Debug, Serialize)]
struct OpResult {
    op: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl OpResult {
    fn ok(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "ok",
            detail: Some(detail.into()),
        }
    }
    fn error(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "error",
            detail: Some(detail.into()),
        }
    }
}

/// Validates one operation against the filesystem without writing. Returns a description of the
/// planned change, or an error string.
fn validate(op: &Operation) -> Result<String, String> {
    match op.op.as_str() {
        "convert" => {
            let path = required(&op.path, "path")?;
            let out = required(&op.out, "out")?;
            if !Path::new(path).is_file() {
                return Err(format!("input not found: '{path}'"));
            }
            let fmt = image::ImageFormat::from_path(out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(fmt, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {fmt:?} (expected png or jpeg)"
                ));
            }
            if paths_same(path, out)? {
                return Err(format!("refusing to overwrite the input file '{path}'"));
            }
            Ok(format!("{path} -> {out} ({fmt:?})"))
        }
        "rename" => {
            let from = op
                .from
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| "missing 'from'".to_string())?;
            let to = op
                .to
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| "missing 'to'".to_string())?;
            if !Path::new(from).is_file() {
                return Err(format!("input not found: '{from}'"));
            }
            if paths_same(from, to)? {
                return Err(format!("refusing to overwrite the input file '{from}'"));
            }
            if Path::new(to).exists() {
                return Err(format!("destination already exists: '{to}'"));
            }
            Ok(format!("{from} -> {to}"))
        }
        "resize" => {
            let path = required(&op.path, "path")?;
            let out = required(&op.out, "out")?;
            let size = op.size.ok_or_else(|| "missing 'size'".to_string())?;
            if size == 0 {
                return Err("'size' must be >= 1".to_string());
            }
            if !Path::new(path).is_file() {
                return Err(format!("input not found: '{path}'"));
            }
            if paths_same(path, out)? {
                return Err(format!("refusing to overwrite the input file '{path}'"));
            }
            Ok(format!("{path} -> {out} (longest edge {size})"))
        }
        other => Err(format!("unknown operation '{other}'")),
    }
}

fn required<'a>(field: &'a Option<String>, name: &str) -> Result<&'a str, String> {
    field
        .as_deref()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("missing '{name}'"))
}

fn paths_same(a: &str, b: &str) -> Result<bool, String> {
    let a = std::fs::canonicalize(a).map_err(|e| e.to_string())?;
    let b = if Path::new(b).exists() {
        std::fs::canonicalize(b).map_err(|e| e.to_string())?
    } else {
        let p = Path::new(b);
        let parent = p.parent().unwrap_or_else(|| Path::new("."));
        std::fs::canonicalize(parent)
            .map_err(|e| e.to_string())?
            .join(p.file_name().unwrap_or_default())
    };
    Ok(a == b)
}

fn execute(op: &Operation, profile: peekaboo_core::Profile) -> Result<String, String> {
    validate(op)?;
    match op.op.as_str() {
        "convert" => {
            let fmt = peekaboo_core::convert_image_with_profile(
                Path::new(op.path.as_deref().unwrap()),
                Path::new(op.out.as_deref().unwrap()),
                profile,
            )
            .map_err(|e| e.to_string())?;
            Ok(format!("wrote {} ({fmt:?})", op.out.as_deref().unwrap()))
        }
        "rename" => {
            peekaboo_core::rename_image(
                Path::new(op.from.as_deref().unwrap()),
                Path::new(op.to.as_deref().unwrap()),
            )
            .map_err(|e| e.to_string())?;
            Ok(format!("renamed to {}", op.to.as_deref().unwrap()))
        }
        "resize" => {
            let out = peekaboo_core::write_thumbnail_with_profile(
                Path::new(op.path.as_deref().unwrap()),
                op.size.unwrap(),
                op.out.as_deref().map(Path::new),
                profile,
            )
            .map_err(|e| e.to_string())?;
            Ok(format!("wrote {}", out.display()))
        }
        _ => unreachable!("validated above"),
    }
}

/// Runs a batch plan under `profile`. Returns `Ok(results_had_errors)`.
pub fn run_batch(
    plan_path: &Path,
    allow_writes: bool,
    profile: peekaboo_core::Profile,
) -> Result<bool, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(plan_path)?;
    let plan: Plan =
        serde_json::from_str(&text).map_err(|e| format!("invalid batch plan JSON: {e}"))?;
    let mut results = Vec::with_capacity(plan.operations.len());
    let mut had_errors = false;
    for op in &plan.operations {
        let result = if !allow_writes {
            match validate(op) {
                Ok(detail) => OpResult {
                    op: op.op.clone(),
                    status: "planned",
                    detail: Some(detail),
                },
                Err(e) => {
                    had_errors = true;
                    OpResult::error(&op.op, e)
                }
            }
        } else {
            match execute(op, profile) {
                Ok(detail) => OpResult::ok(&op.op, detail),
                Err(e) => {
                    had_errors = true;
                    let detail = if e.contains("(profile '") {
                        e
                    } else {
                        format!("{e} (profile '{}')", profile.name())
                    };
                    OpResult::error(&op.op, detail)
                }
            }
        };
        results.push(result);
    }
    crate::emit(
        &json!({
            "dry_run": !allow_writes,
            "results": results,
            "schema_version": SCHEMA_VERSION,
        }),
        false,
    );
    Ok(had_errors)
}
