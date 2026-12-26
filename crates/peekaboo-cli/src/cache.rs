//! `peekaboo cache stats` / `purge` — bounded cache visibility and cleanup (IDX-03).

use std::error::Error;
use std::path::PathBuf;

use serde::Serialize;

use crate::emit;

#[derive(Serialize)]
struct StatsOutput {
    schema_version: u32,
    #[serde(flatten)]
    stats: peekaboo_core::CacheStats,
}

#[derive(Serialize)]
struct PurgeOutput {
    schema_version: u32,
    #[serde(flatten)]
    purge: peekaboo_core::CachePurge,
    after: peekaboo_core::CacheStats,
}

pub(crate) fn run_stats(
    cache_dir: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let root = match cache_dir {
        Some(path) => path,
        None => peekaboo_core::cache_root()?,
    };
    let budgets = peekaboo_core::CacheBudgets::from_env();
    let stats = peekaboo_core::cache_stats(&root, &budgets)?;
    emit(
        &StatsOutput {
            schema_version: peekaboo_core::CACHE_BUDGET_SCHEMA,
            stats,
        },
        pretty && !compact,
    );
    Ok(())
}

pub(crate) fn run_purge(
    what: &str,
    cache_dir: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let kind = peekaboo_core::CacheKind::parse(what).ok_or_else(|| {
        crate::CliError::boxed(
            "invalid_argument",
            format!("invalid --what '{what}' (expected index, thumbs, tiles or all)"),
        )
    })?;
    let root = match cache_dir {
        Some(path) => path,
        None => peekaboo_core::cache_root()?,
    };
    let budgets = peekaboo_core::CacheBudgets::from_env();
    let purge = peekaboo_core::purge_cache(&root, kind)?;
    let after = peekaboo_core::cache_stats(&root, &budgets)?;
    emit(
        &PurgeOutput {
            schema_version: peekaboo_core::CACHE_BUDGET_SCHEMA,
            purge,
            after,
        },
        pretty && !compact,
    );
    Ok(())
}
