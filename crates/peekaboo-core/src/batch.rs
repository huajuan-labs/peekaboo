//! JSON-driven batch image plans (`convert`, `rename`, `resize`) with a dry-run default.
//!
//! Shared by the CLI (`peekaboo batch`) and MCP (`batch` write tool) so both enforce the
//! exact same per-item validation and profile-aware execution. Without `allow_writes`
//! operations are validated and reported as `planned` without touching the filesystem.
//! Errors are returned as data (`OpResult`) or `Err(String)` rather than panicking.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Profile;
use crate::ops::{convert_image_with_profile, rename_image};
use crate::thumb::write_thumbnail_with_profile;

/// A parsed batch plan (`{"operations": [...]}`).
#[derive(Debug, Deserialize)]
pub struct Plan {
    pub operations: Vec<Operation>,
}

/// One batch operation. Unused fields for a given `op` kind are ignored.
#[derive(Debug, Deserialize)]
pub struct Operation {
    pub op: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub size: Option<u32>,
}

/// Per-operation outcome. `status` is `"ok"`, `"planned"`, or `"error"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpResult {
    pub op: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl OpResult {
    fn ok(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "ok",
            detail: Some(detail.into()),
        }
    }

    fn planned(op: &str, detail: impl Into<String>) -> Self {
        Self {
            op: op.to_string(),
            status: "planned",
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

/// Result of running a batch plan. `dry_run` is `!allow_writes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchReport {
    pub dry_run: bool,
    pub results: Vec<OpResult>,
}

impl BatchReport {
    /// True when at least one operation failed validation or execution.
    pub fn had_errors(&self) -> bool {
        self.results.iter().any(|r| r.status == "error")
    }
}

/// Parses plan JSON, returning `"invalid batch plan JSON: …"` on malformed input.
pub fn parse_plan(text: &str) -> Result<Plan, String> {
    serde_json::from_str(text).map_err(|e| format!("invalid batch plan JSON: {e}"))
}

/// Validates one operation against the filesystem without writing. Returns a
/// human-readable description of the planned change or an error message.
pub fn validate_operation(op: &Operation) -> Result<String, String> {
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

fn execute(op: &Operation, profile: Profile) -> Result<String, String> {
    validate_operation(op)?;
    match op.op.as_str() {
        "convert" => {
            let (Some(path), Some(out)) = (op.path.as_deref(), op.out.as_deref()) else {
                return Err("missing 'path' or 'out'".to_string());
            };
            let fmt = convert_image_with_profile(Path::new(path), Path::new(out), profile)
                .map_err(|e| e.to_string())?;
            Ok(format!("wrote {out} ({fmt:?})"))
        }
        "rename" => {
            let (Some(from), Some(to)) = (op.from.as_deref(), op.to.as_deref()) else {
                return Err("missing 'from' or 'to'".to_string());
            };
            rename_image(Path::new(from), Path::new(to)).map_err(|e| e.to_string())?;
            Ok(format!("renamed to {to}"))
        }
        "resize" => {
            let (Some(path), Some(out), Some(size)) =
                (op.path.as_deref(), op.out.as_deref(), op.size)
            else {
                return Err("missing 'path', 'out' or 'size'".to_string());
            };
            let written =
                write_thumbnail_with_profile(Path::new(path), size, Some(Path::new(out)), profile)
                    .map_err(|e| e.to_string())?;
            Ok(format!("wrote {}", written.display()))
        }
        other => Err(format!("unknown operation '{other}'")),
    }
}

/// Runs `plan` under `profile`. When `allow_writes` is false, every operation is only
/// validated (`status: "planned"`, `dry_run: true`). Each item runs independently; one
/// item's failure never aborts the rest of the plan.
pub fn run_batch_plan(plan: &Plan, allow_writes: bool, profile: Profile) -> BatchReport {
    let mut results = Vec::with_capacity(plan.operations.len());
    for op in &plan.operations {
        let result = if !allow_writes {
            match validate_operation(op) {
                Ok(detail) => OpResult::planned(&op.op, detail),
                Err(e) => OpResult::error(&op.op, e),
            }
        } else {
            match execute(op, profile) {
                Ok(detail) => OpResult::ok(&op.op, detail),
                Err(e) => {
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
    BatchReport {
        dry_run: !allow_writes,
        results,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-batch-core-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dry_run_validates_without_writing_and_allow_writes_executes() {
        let dir = temp_dir("dry");
        let src = dir.join("in.png");
        image::RgbImage::from_pixel(12, 10, image::Rgb([20, 40, 60]))
            .save(&src)
            .unwrap();
        let dst = dir.join("out.jpg");
        let plan_text = serde_json::json!({
            "operations": [{
                "op": "convert",
                "path": src.display().to_string(),
                "out": dst.display().to_string(),
            }]
        })
        .to_string();
        let plan = parse_plan(&plan_text).unwrap();

        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert!(dry.dry_run);
        assert!(!dry.had_errors());
        assert_eq!(dry.results[0].status, "planned");
        assert!(!dst.exists(), "dry run must not write files");

        let applied = run_batch_plan(&plan, true, Profile::Default);
        assert!(!applied.dry_run);
        assert!(!applied.had_errors(), "{:?}", applied.results);
        assert!(dst.exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_operations_report_errors_without_panicking_or_stopping_plan() {
        let dir = temp_dir("invalid");
        let src = dir.join("in.png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
            .save(&src)
            .unwrap();
        let good_out = dir.join("ok.png");
        let plan = Plan {
            operations: vec![
                Operation {
                    op: "bogus".into(),
                    path: None,
                    out: None,
                    from: None,
                    to: None,
                    size: None,
                },
                Operation {
                    op: "resize".into(),
                    path: Some(src.display().to_string()),
                    out: Some(src.display().to_string()),
                    from: None,
                    to: None,
                    size: Some(4),
                },
                Operation {
                    op: "resize".into(),
                    path: Some(src.display().to_string()),
                    out: Some(good_out.display().to_string()),
                    from: None,
                    to: None,
                    size: Some(4),
                },
            ],
        };
        let report = run_batch_plan(&plan, true, Profile::Lean);
        assert!(report.had_errors());
        assert_eq!(report.results[0].status, "error");
        assert!(
            report.results[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("refusing to overwrite the input file")
        );
        assert!(
            report.results[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("(profile 'lean')")
        );
        assert_eq!(report.results[2].status, "ok");
        assert!(good_out.exists());
        assert!(parse_plan("{not json").is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
