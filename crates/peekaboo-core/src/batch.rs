//! JSON-driven batch image plans (`convert`, `rename`, `resize`) with a dry-run default.
//!
//! Shared by the CLI (`peekaboo batch`) and MCP (`batch` write tool) so both enforce the
//! exact same preflight, overwrite policy and profile-aware execution. Without `allow_writes`
//! operations are validated and reported as `planned` without touching the filesystem.
//!
//! M2-15: plan fields deserialise into [`TypedOperation`] variants **before** any write.
//! With `allow_writes`, the whole plan is preflighted (including cross-op output conflicts)
//! before the first file is modified; `convert` and `resize` refuse to overwrite an
//! existing destination unless `force` is set, and write through a sibling temp file plus
//! atomic rename so a failed write never leaves a truncated output.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Profile;
use crate::ops::{convert_image_with_profile, rename_image};
use crate::thumb::write_thumbnail_with_profile;

/// A parsed batch plan (`{"operations": [...]}`).
#[derive(Debug, Deserialize)]
pub struct Plan {
    pub operations: Vec<Operation>,
}

/// One raw batch operation. Unused fields for a given `op` kind are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// A validated operation. Execute receives only typed, already-checked fields, so the
/// write path never re-parses optional strings or uses `unwrap()` / `unreachable!()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedOperation {
    Convert {
        path: PathBuf,
        out: PathBuf,
        format: image::ImageFormat,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    Resize {
        path: PathBuf,
        out: PathBuf,
        size: u32,
    },
}

impl TypedOperation {
    pub fn op_name(&self) -> &'static str {
        match self {
            Self::Convert { .. } => "convert",
            Self::Rename { .. } => "rename",
            Self::Resize { .. } => "resize",
        }
    }

    /// Destination path of this operation, if it writes a new file.
    fn output(&self) -> &Path {
        match self {
            Self::Convert { out, .. } | Self::Resize { out, .. } => out,
            Self::Rename { to, .. } => to,
        }
    }

    /// Input path of this operation (used for cross-op conflict detection).
    fn input(&self) -> &Path {
        match self {
            Self::Convert { path, .. } | Self::Resize { path, .. } => path,
            Self::Rename { from, .. } => from,
        }
    }

    fn plan_detail(&self) -> String {
        match self {
            Self::Convert { path, out, format } => {
                format!("{} -> {} ({format:?})", path.display(), out.display())
            }
            Self::Rename { from, to } => format!("{} -> {}", from.display(), to.display()),
            Self::Resize { path, out, size } => format!(
                "{} -> {} (longest edge {size})",
                path.display(),
                out.display()
            ),
        }
    }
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

/// Options for [`run_batch_plan_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BatchOptions {
    /// Allow writing to an already-existing output (never allows overwriting an input).
    pub force: bool,
}

/// Parses plan JSON, returning `"invalid batch plan JSON: …"` on malformed input.
pub fn parse_plan(text: &str) -> Result<Plan, String> {
    serde_json::from_str(text).map_err(|e| format!("invalid batch plan JSON: {e}"))
}

/// Validates one operation against the filesystem without writing and returns its typed form.
/// Paths in `produced_inputs` are outputs of earlier operations in the same plan and count
/// as available inputs even though they do not exist on disk yet.
pub fn validate_operation_typed(
    op: &Operation,
    force: bool,
    produced_inputs: &HashSet<PathBuf>,
) -> Result<TypedOperation, String> {
    let typed = match op.op.as_str() {
        "convert" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let format = image::ImageFormat::from_path(&out)
                .map_err(|e| format!("invalid output format: {e}"))?;
            if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
                return Err(format!(
                    "unsupported output format {format:?} (expected png or jpeg)"
                ));
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            TypedOperation::Convert { path, out, format }
        }
        "rename" => {
            let from = PathBuf::from(
                op.from
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| "missing 'from'".to_string())?,
            );
            let to = PathBuf::from(
                op.to
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| "missing 'to'".to_string())?,
            );
            if !input_available(&from, produced_inputs)? {
                return Err(format!("input not found: '{}'", from.display()));
            }
            if paths_same(&from, &to)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    from.display()
                ));
            }
            if !force && to.exists() {
                return Err(format!("destination already exists: '{}'", to.display()));
            }
            TypedOperation::Rename { from, to }
        }
        "resize" => {
            let path = PathBuf::from(required(&op.path, "path")?);
            let out = PathBuf::from(required(&op.out, "out")?);
            let size = op.size.ok_or_else(|| "missing 'size'".to_string())?;
            if size == 0 {
                return Err("'size' must be >= 1".to_string());
            }
            if !input_available(&path, produced_inputs)? {
                return Err(format!("input not found: '{}'", path.display()));
            }
            if paths_same(&path, &out)? {
                return Err(format!(
                    "refusing to overwrite the input file '{}'",
                    path.display()
                ));
            }
            if !force && out.exists() {
                return Err(format!("destination already exists: '{}'", out.display()));
            }
            TypedOperation::Resize { path, out, size }
        }
        other => return Err(format!("unknown operation '{other}'")),
    };
    Ok(typed)
}

/// Backward-compatible validation returning a human-readable description.
pub fn validate_operation(op: &Operation) -> Result<String, String> {
    Ok(validate_operation_typed(op, false, &HashSet::new())?.plan_detail())
}

fn required<'a>(field: &'a Option<String>, name: &str) -> Result<&'a str, String> {
    field
        .as_deref()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("missing '{name}'"))
}

fn canonical_path(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return std::fs::canonicalize(path).map_err(|e| e.to_string());
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    Ok(std::fs::canonicalize(parent)
        .map_err(|e| e.to_string())?
        .join(path.file_name().unwrap_or_default()))
}

fn input_available(path: &Path, produced_inputs: &HashSet<PathBuf>) -> Result<bool, String> {
    if path.is_file() {
        return Ok(true);
    }
    Ok(produced_inputs.contains(&canonical_path(path)?))
}

fn paths_same(a: &Path, b: &Path) -> Result<bool, String> {
    Ok(canonical_path(a)? == canonical_path(b)?)
}

/// Preflight the whole plan before any write: validate each operation's typed fields and
/// reject cross-op conflicts (two operations writing the same destination, an output
/// clobbering an earlier operation's input, or an input produced by a later operation).
/// Sequential chaining (op A writes X, op B later reads X) is allowed.
fn preflight(plan: &Plan, force: bool) -> Vec<Result<TypedOperation, String>> {
    let mut produced: HashSet<PathBuf> = HashSet::new();
    let mut consumed: HashSet<PathBuf> = HashSet::new();
    let mut results = Vec::with_capacity(plan.operations.len());
    for op in &plan.operations {
        let validated = validate_operation_typed(op, force, &produced).and_then(|typed| {
            let out = canonical_path(typed.output())?;
            let input = canonical_path(typed.input())?;
            if produced.contains(&out) {
                return Err(format!(
                    "output '{}' conflicts with another operation in this plan",
                    typed.output().display()
                ));
            }
            if consumed.contains(&out) {
                return Err(format!(
                    "output '{}' is an input of an earlier operation",
                    typed.output().display()
                ));
            }
            produced.insert(out);
            consumed.insert(input);
            Ok(typed)
        });
        results.push(validated);
    }
    results
}

/// Sibling temp path with the same extension so core format detection still works.
fn atomic_temp_path(out: &Path, index: usize) -> PathBuf {
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".into());
    let ext = out
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    out.with_file_name(format!(
        ".{stem}.peekaboo-batch-{}-{index}.tmp{ext}",
        std::process::id()
    ))
}

/// Executes one preflighted operation. `convert` and `resize` write to a sibling temp file
/// and rename into place; `rename_image` is itself an atomic `fs::rename`.
fn execute_typed(op: &TypedOperation, profile: Profile, index: usize) -> Result<String, String> {
    match op {
        TypedOperation::Convert { path, out, .. } => {
            let tmp = atomic_temp_path(out, index);
            let result = convert_image_with_profile(path, &tmp, profile)
                .map_err(|e| e.to_string())
                .and_then(|fmt| {
                    std::fs::rename(&tmp, out).map_err(|e| e.to_string())?;
                    Ok(format!("wrote {} ({fmt:?})", out.display()))
                });
            if result.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            result
        }
        TypedOperation::Rename { from, to } => {
            rename_image(from, to).map_err(|e| e.to_string())?;
            Ok(format!("renamed to {}", to.display()))
        }
        TypedOperation::Resize { path, out, size } => {
            let tmp = atomic_temp_path(out, index);
            let result = write_thumbnail_with_profile(path, *size, Some(&tmp), profile)
                .map_err(|e| e.to_string())
                .and_then(|_| {
                    std::fs::rename(&tmp, out).map_err(|e| e.to_string())?;
                    Ok(format!("wrote {}", out.display()))
                });
            if result.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            result
        }
    }
}

/// Runs `plan` under `profile` and [`BatchOptions`].
///
/// When `allow_writes` is false, every operation is only validated (`status: "planned"`,
/// `dry_run: true`). When true, the whole plan is preflighted before the first write;
/// each item then executes independently, so a runtime failure never aborts the rest.
pub fn run_batch_plan_with_options(
    plan: &Plan,
    allow_writes: bool,
    profile: Profile,
    options: BatchOptions,
) -> BatchReport {
    let mut results = Vec::with_capacity(plan.operations.len());
    if !allow_writes {
        for op in preflight(plan, options.force) {
            results.push(match op {
                Ok(typed) => OpResult::planned(typed.op_name(), typed.plan_detail()),
                Err(e) => OpResult::error("planned", e),
            });
        }
        return BatchReport {
            dry_run: true,
            results,
        };
    }

    let preflighted = preflight(plan, options.force);
    for (index, item) in preflighted.into_iter().enumerate() {
        let result = match item {
            Ok(typed) => match execute_typed(&typed, profile, index) {
                Ok(detail) => OpResult::ok(typed.op_name(), detail),
                Err(e) => {
                    let detail = if e.contains("(profile '") {
                        e
                    } else {
                        format!("{e} (profile '{}')", profile.name())
                    };
                    OpResult::error(typed.op_name(), detail)
                }
            },
            Err(e) => {
                let detail = if e.contains("(profile '") {
                    e
                } else {
                    format!("{e} (profile '{}')", profile.name())
                };
                OpResult::error(
                    plan.operations
                        .get(index)
                        .map(|op| op.op.as_str())
                        .unwrap_or("unknown"),
                    detail,
                )
            }
        };
        results.push(result);
    }
    BatchReport {
        dry_run: false,
        results,
    }
}

/// Runs `plan` under `profile` with the default (no-force) policy.
pub fn run_batch_plan(plan: &Plan, allow_writes: bool, profile: Profile) -> BatchReport {
    run_batch_plan_with_options(plan, allow_writes, profile, BatchOptions::default())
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

    fn write_png(path: &Path) {
        image::RgbImage::from_pixel(8, 8, image::Rgb([20, 40, 60]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn dry_run_validates_without_writing_and_allow_writes_executes() {
        let dir = temp_dir("dry");
        let src = dir.join("in.png");
        write_png(&src);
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
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("tmp"))
                .count(),
            0,
            "no temp files left behind"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_operations_report_errors_without_panicking_or_stopping_plan() {
        let dir = temp_dir("invalid");
        let src = dir.join("in.png");
        write_png(&src);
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

    #[test]
    fn preflight_rejects_existing_destinations_and_cross_op_conflicts_before_any_write() {
        let dir = temp_dir("preflight");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        let existing = dir.join("existing.png");
        write_png(&a);
        write_png(&b);
        write_png(&existing);
        let existing_bytes = std::fs::read(&existing).unwrap();

        let op = |kind: &str, path: &Path, out: &Path| Operation {
            op: kind.into(),
            path: Some(path.display().to_string()),
            out: Some(out.display().to_string()),
            from: None,
            to: None,
            size: Some(4),
        };
        let dup = dir.join("dup.jpg");
        let plan = Plan {
            operations: vec![
                op("convert", &a, &dup),
                op("convert", &b, &dup),
                op("resize", &a, &existing),
            ],
        };
        // Dry run sees every conflict too.
        let dry = run_batch_plan(&plan, false, Profile::Default);
        assert_eq!(dry.results[0].status, "planned");
        assert!(
            dry.results[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("conflicts")
        );
        assert!(
            dry.results[2]
                .detail
                .as_deref()
                .unwrap()
                .contains("already exists")
        );

        let applied = run_batch_plan(&plan, true, Profile::Default);
        assert_eq!(applied.results[0].status, "ok");
        assert_eq!(applied.results[1].status, "error");
        assert_eq!(applied.results[2].status, "error");
        assert_eq!(std::fs::read(&existing).unwrap(), existing_bytes);

        // Force allows overwriting an existing output but never an input or cross-op conflict.
        let forced = run_batch_plan_with_options(
            &plan,
            true,
            Profile::Default,
            BatchOptions { force: true },
        );
        assert_eq!(forced.results[0].status, "ok");
        assert_eq!(
            forced.results[1].status, "error",
            "cross-op conflict still refused"
        );
        assert_eq!(
            forced.results[2].status, "ok",
            "existing destination overwritten with force"
        );
        assert_ne!(std::fs::read(&existing).unwrap(), existing_bytes);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn convert_and_resize_are_typed_before_execution_and_leave_no_temp_on_error() {
        let dir = temp_dir("typed");
        let src = dir.join("in.png");
        let missing = dir.join("missing.png");
        let out = dir.join("out.png");
        write_png(&src);
        let plan = Plan {
            operations: vec![
                Operation {
                    op: "convert".into(),
                    path: Some(src.display().to_string()),
                    out: Some(out.display().to_string()),
                    from: None,
                    to: None,
                    size: None,
                },
                Operation {
                    op: "resize".into(),
                    path: Some(missing.display().to_string()),
                    out: Some(dir.join("never.png").display().to_string()),
                    from: None,
                    to: None,
                    size: Some(4),
                },
            ],
        };
        let typed = preflight(&plan, false);
        assert_eq!(typed.len(), 2);
        assert!(matches!(
            typed[0],
            Ok(TypedOperation::Convert {
                format: image::ImageFormat::Png,
                ..
            })
        ));
        assert!(typed[1].is_err());
        let report = run_batch_plan(&plan, true, Profile::Default);
        assert_eq!(report.results[0].status, "ok");
        assert!(out.exists());
        assert_eq!(report.results[1].status, "error");
        assert!(!dir.join("never.png").exists());
        assert_eq!(
            std::fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("tmp"))
                .count(),
            0,
            "failed operation leaves no truncated temp file"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
