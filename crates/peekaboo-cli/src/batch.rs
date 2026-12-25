//! CLI wrapper for batch image plans; plan validation and execution live in
//! `peekaboo_core::batch` so the CLI and MCP `batch` tool share the same contract.
//!
//! Without `--allow-writes` the plan is validated and reported item by item without
//! touching the filesystem; with `--allow-writes` each operation runs through core.

use std::path::Path;

use peekaboo_core::Profile;
use peekaboo_core::batch::{parse_plan, run_batch_plan_with_options};

/// Runs a batch plan under `profile`. Returns `Ok(results_had_errors)`.
pub fn run_batch(
    plan_path: &Path,
    allow_writes: bool,
    force: bool,
    profile: Profile,
) -> Result<bool, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(plan_path)?;
    let plan = parse_plan(&text)?;
    let report = run_batch_plan_with_options(
        &plan,
        allow_writes,
        profile,
        peekaboo_core::batch::BatchOptions { force },
    );
    let had_errors = report.had_errors();
    crate::emit(&report, false);
    Ok(had_errors)
}
