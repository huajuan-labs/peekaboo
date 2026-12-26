//! CLI wrapper for batch image plans; plan validation and execution live in
//! `peekaboo_core::batch` so the CLI and MCP `batch` tool share the same contract.
//!
//! Without `--allow-writes`/`--apply` the plan is validated and reported item by item
//! without touching the filesystem; with writes enabled each operation runs through core
//! with a per-op journal, `receipt.json` and `--resume` support (M2-16).

use std::path::Path;

use peekaboo_core::Profile;
use peekaboo_core::batch::{
    BatchOptions, journal_path_for, parse_plan, resume_batch_plan, run_batch_plan_journaled,
    run_batch_plan_with_options,
};

/// Runs a batch plan under `profile`. Returns `Ok(results_had_errors)`.
pub fn run_batch(
    plan_path: &Path,
    allow_writes: bool,
    force: bool,
    profile: Profile,
) -> Result<bool, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(plan_path)?;
    let plan = parse_plan(&text)?;
    let report = if allow_writes {
        let journal = journal_path_for(plan_path);
        run_batch_plan_journaled(
            &plan,
            Some(plan_path),
            &journal,
            profile,
            BatchOptions { force },
        )
        .map_err(|message| -> Box<dyn std::error::Error> { message.into() })?
    } else {
        run_batch_plan_with_options(&plan, false, profile, BatchOptions { force })
    };
    let had_errors = report.had_errors();
    crate::emit(&report, false);
    Ok(had_errors)
}

/// Resumes an interrupted journaled batch under `profile`. Returns `Ok(results_had_errors)`.
pub fn resume_batch(
    journal_path: &Path,
    profile: Profile,
    force: bool,
) -> Result<bool, Box<dyn std::error::Error>> {
    let report = resume_batch_plan(journal_path, profile, force)
        .map_err(|message| -> Box<dyn std::error::Error> { message.into() })?;
    let had_errors = report.had_errors();
    crate::emit(&report, false);
    Ok(had_errors)
}
