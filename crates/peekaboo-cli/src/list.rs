//! `peekaboo list <DIR> [--sort ...]` — header-only enumeration with shared sorting (BRW-03).

use std::error::Error;
use std::path::Path;

use serde::Serialize;

use crate::CliError;

#[derive(Serialize)]
struct ListOutput {
    schema_version: u32,
    images: Vec<peekaboo_core::ImageInfo>,
    sort: &'static str,
    order_id: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    sort_fallback: Option<&'static str>,
}

pub(crate) fn run_list(
    dir: &Path,
    sort: &str,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let mode = peekaboo_core::SortMode::parse(sort).ok_or_else(|| {
        CliError::boxed(
            "invalid_argument",
            format!(
                "invalid --sort '{sort}' (expected natural, name-bytes, mtime, captured, size or pixels)"
            ),
        )
    })?;
    let entries = std::fs::read_dir(dir)?;
    let mut paths: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            !p.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(peekaboo_core::batch::is_staging_name)
        })
        .collect();
    paths.sort_by(|a, b| peekaboo_core::natural_path_compare(a, b));
    let mut sortable = Vec::with_capacity(paths.len());
    for path in paths {
        let info = match peekaboo_core::inspect(&path) {
            Ok(info) => info,
            Err(_) => continue,
        };
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mtime_ns = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let captured_ns = if mode == peekaboo_core::SortMode::Captured {
            peekaboo_core::exif::read_exif(&path)
                .ok()
                .flatten()
                .and_then(|exif| exif.captured_ns())
        } else {
            None
        };
        sortable.push((
            peekaboo_core::SortEntry {
                path: path.clone(),
                size,
                mtime_ns,
                captured_ns,
                width: info.width,
                height: info.height,
            },
            info,
        ));
    }
    let mut entries: Vec<peekaboo_core::SortEntry> =
        sortable.iter().map(|(entry, _)| entry.clone()).collect();
    let outcome = peekaboo_core::sort_entries(&mut entries, mode);
    let by_path: std::collections::HashMap<_, _> = sortable
        .into_iter()
        .map(|(entry, info)| (entry.path, info))
        .collect();
    let images = entries
        .into_iter()
        .filter_map(|entry| by_path.get(&entry.path).cloned())
        .collect();
    crate::emit(
        &ListOutput {
            schema_version: crate::SCHEMA_VERSION,
            images,
            sort: outcome.sort.token(),
            order_id: outcome.order_id,
            sort_fallback: outcome.sort_fallback,
        },
        pretty && !compact,
    );
    Ok(())
}
