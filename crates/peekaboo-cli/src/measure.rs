//! CLI surface for VIEW-06 measurement and sampling tools.

use clap::Subcommand;
use serde::Serialize;
use serde_json::json;
use std::error::Error;
use std::path::PathBuf;

use crate::{CliError, emit, parse_region_flag, resolve_profile};

#[derive(Subcommand, Debug)]
pub(crate) enum MeasureCommand {
    /// Report pixel distance and angle between two source-pixel points.
    Ruler {
        path: PathBuf,
        /// First point in display-oriented source pixels, X,Y (0-based)
        #[arg(long)]
        from: String,
        /// Second point in display-oriented source pixels, X,Y (0-based)
        #[arg(long)]
        to: String,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
    },
    /// Extract the top-N quantised colours of a region as JSON.
    Palette {
        path: PathBuf,
        /// Region of interest X,Y,W,H in display-oriented source pixels
        #[arg(long)]
        region: Option<String>,
        /// Number of colours to return (1..=64; default 8)
        #[arg(long, default_value_t = 8)]
        top: usize,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Report luma mean/median/min/max and clipping percentage for a region as JSON.
    Stats {
        path: PathBuf,
        /// Region of interest X,Y,W,H in display-oriented source pixels
        #[arg(long)]
        region: Option<String>,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Report differing-pixel count and bounding box; optionally export a diff-highlight PNG.
    Diff {
        a: PathBuf,
        b: PathBuf,
        /// Region of interest X,Y,W,H in display-oriented source pixels
        #[arg(long)]
        region: Option<String>,
        /// Optional diff-highlight PNG destination (requires --allow-writes)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Explicit opt-in: permit writing the diff-highlight PNG
        #[arg(long)]
        allow_writes: bool,
        /// Allow overwriting an existing destination (never allows overwriting an input)
        #[arg(long)]
        force: bool,
        /// Memory profile: lean, default or roomy (overrides PEEKABOO_PROFILE)
        #[arg(long)]
        profile: Option<String>,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
}

#[derive(Serialize)]
struct DiffExportOutput {
    path: String,
    region: peekaboo_core::Region,
    highlight: peekaboo_core::DiffHighlight,
    schema_version: u32,
}

pub(crate) fn run_measure(action: MeasureCommand, compact: bool) -> Result<(), Box<dyn Error>> {
    match action {
        MeasureCommand::Ruler {
            path,
            from,
            to,
            profile,
        } => {
            let from = peekaboo_core::Point::parse(&from)
                .map_err(|e| CliError::boxed(e.code(), e.to_string()))?;
            let to = peekaboo_core::Point::parse(&to)
                .map_err(|e| CliError::boxed(e.code(), e.to_string()))?;
            let profile = resolve_profile(profile)?;
            let result = peekaboo_core::measure_ruler_with_profile(&path, from, to, profile)?;
            emit(
                &json!({ "result": result, "schema_version": crate::SCHEMA_VERSION }),
                !compact,
            );
        }
        MeasureCommand::Palette {
            path,
            region,
            top,
            profile,
            pretty,
        } => {
            if top == 0 || top > peekaboo_core::PALETTE_MAX_TOP_N {
                return Err(CliError::boxed(
                    "invalid_argument",
                    format!(
                        "--top must be between 1 and {}",
                        peekaboo_core::PALETTE_MAX_TOP_N
                    ),
                ));
            }
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let result = peekaboo_core::palette_region_with_profile(&path, region, top, profile)?;
            emit(
                &json!({ "result": result, "schema_version": crate::SCHEMA_VERSION }),
                pretty && !compact,
            );
        }
        MeasureCommand::Stats {
            path,
            region,
            profile,
            pretty,
        } => {
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            let result = peekaboo_core::region_stats_with_profile(&path, region, profile)?;
            emit(
                &json!({ "result": result, "schema_version": crate::SCHEMA_VERSION }),
                pretty && !compact,
            );
        }
        MeasureCommand::Diff {
            a,
            b,
            region,
            out,
            allow_writes,
            force,
            profile,
            pretty,
        } => {
            let region = parse_region_flag(region)?;
            let profile = resolve_profile(profile)?;
            match out {
                None => {
                    if allow_writes || force {
                        return Err(CliError::boxed(
                            "invalid_argument",
                            "--allow-writes/--force require --out",
                        ));
                    }
                    let highlight =
                        peekaboo_core::diff_highlight_with_profile(&a, &b, region, profile)?;
                    emit(
                        &json!({ "highlight": highlight, "schema_version": crate::SCHEMA_VERSION }),
                        pretty && !compact,
                    );
                }
                Some(out) => {
                    if !allow_writes {
                        return Err(CliError::boxed(
                            "write_denied",
                            "write operations require --allow-writes",
                        ));
                    }
                    let exported = peekaboo_core::export_diff_highlight_with_profile(
                        &a, &b, &out, region, profile, force,
                    )?;
                    emit(
                        &DiffExportOutput {
                            path: exported.path.display().to_string(),
                            region: exported.region,
                            highlight: exported.highlight,
                            schema_version: crate::SCHEMA_VERSION,
                        },
                        pretty && !compact,
                    );
                }
            }
        }
    }
    Ok(())
}
