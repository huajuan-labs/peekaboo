//! `peekaboo index refresh` / `stats` — explicit foreground index maintenance (IDX-02).
//!
//! The index is a rebuildable cache in the platform cache directory. No watcher, no
//! daemon, no network, no user file is ever modified, moved or renamed.

use std::error::Error;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::emit;

/// Raw flags for `peekaboo index refresh`.
pub(crate) struct RefreshRequest {
    pub roots: Vec<PathBuf>,
    pub index: Option<PathBuf>,
    pub layers: String,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub no_default_excludes: bool,
    pub no_recursive: bool,
    pub threads: Option<usize>,
    pub queue_capacity: Option<usize>,
    pub profile: Option<String>,
    pub compact: bool,
    pub pretty: bool,
}

pub(crate) fn index_path(explicit: Option<PathBuf>) -> Result<PathBuf, Box<dyn Error>> {
    match explicit {
        Some(path) => Ok(path),
        None => Ok(peekaboo_core::default_cache_root()?.join(peekaboo_core::DEFAULT_INDEX_FILE)),
    }
}

pub(crate) fn run_refresh(request: RefreshRequest, compact: bool) -> Result<(), Box<dyn Error>> {
    let path = index_path(request.index)?;
    let layers = peekaboo_core::parse_layers(&request.layers)?;
    let profile = crate::resolve_profile(request.profile)?;
    let mut options = peekaboo_core::ScanOptions {
        roots: request.roots,
        layers,
        include: request.include,
        exclude: request.exclude,
        skip_default_excludes: !request.no_default_excludes,
        recursive: !request.no_recursive,
        profile,
        ..peekaboo_core::ScanOptions::default()
    };
    if let Some(threads) = request.threads {
        options.threads = threads;
    }
    if let Some(capacity) = request.queue_capacity {
        options.queue_capacity = capacity;
    }
    let mut index = peekaboo_core::Index::open(&path)?;
    if request.compact {
        index.compact();
    }
    let refresh = index.refresh(&options)?;
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        schema_version: u32,
        live: usize,
        tombstones: usize,
        #[serde(flatten)]
        refresh: &'a peekaboo_core::IndexRefresh,
    }
    emit(
        &Output {
            index: &path,
            schema_version: peekaboo_core::INDEX_SCHEMA_VERSION,
            live: index.live().count(),
            tombstones: index.tombstones().count(),
            refresh: &refresh,
        },
        request.pretty && !compact,
    );
    Ok(())
}

/// Raw flags for `peekaboo index hashes`.
pub(crate) struct HashesRequest {
    /// Optional roots: when given, an incremental refresh runs first so new
    /// files enter the index before hashing.
    pub roots: Vec<PathBuf>,
    pub index: Option<PathBuf>,
    pub layers: String,
    pub profile: Option<String>,
    pub pretty: bool,
}

/// Fills in bounded dHashes for every live record that lacks one (AGENT-06).
///
/// Hashes are computed one file at a time through the bounded thumbnail
/// pipeline, so peak memory stays inside the profile budget; unreadable files
/// are skipped. Unchanged fingerprints keep their hash across runs.
pub(crate) fn run_hashes(request: HashesRequest, compact: bool) -> Result<(), Box<dyn Error>> {
    let path = index_path(request.index)?;
    let mut index = peekaboo_core::Index::open(&path)?;
    let profile = crate::resolve_profile(request.profile)?;
    let mut refreshed = false;
    if !request.roots.is_empty() {
        let options = peekaboo_core::ScanOptions {
            roots: request.roots,
            layers: peekaboo_core::parse_layers(&request.layers)?,
            profile,
            ..peekaboo_core::ScanOptions::default()
        };
        index.refresh(&options)?;
        refreshed = true;
    }
    if compact {
        index.compact();
    }
    let computed = index.compute_perceptual_hashes(profile);
    let bytes_written = index.save()?;
    let hashed = index.live().filter(|record| record.phash.is_some()).count();
    let live = index.live().count();
    #[derive(Serialize)]
    struct Output {
        index: PathBuf,
        schema_version: u32,
        computed: usize,
        hashed: usize,
        live: usize,
        refreshed: bool,
        bytes_written: usize,
    }
    emit(
        &Output {
            index: path,
            schema_version: peekaboo_core::INDEX_SCHEMA_VERSION,
            computed,
            hashed,
            live,
            refreshed,
            bytes_written,
        },
        request.pretty && !compact,
    );
    Ok(())
}

pub(crate) fn run_stats(
    index: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let path = index_path(index)?;
    let index = peekaboo_core::Index::open(&path)?;
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        schema_version: u32,
        format: &'a str,
        roots: &'a [PathBuf],
        live: usize,
        tombstones: usize,
        bytes: u64,
    }
    emit(
        &Output {
            index: &path,
            schema_version: peekaboo_core::INDEX_SCHEMA_VERSION,
            format: peekaboo_core::INDEX_FORMAT,
            roots: index.roots(),
            live: index.live().count(),
            tombstones: index.tombstones().count(),
            bytes: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
        },
        pretty && !compact,
    );
    Ok(())
}

/// `peekaboo index groups --by <axis>` — group live index records (IDX-04).
pub(crate) fn run_groups(
    index: Option<PathBuf>,
    by: &str,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let axis = peekaboo_core::GroupAxis::parse(by).ok_or_else(|| {
        crate::CliError::boxed(
            "invalid_argument",
            format!(
                "unknown grouping axis '{by}' (expected directory, capture-date, format, resolution, camera or tags)"
            ),
        )
    })?;
    let path = index_path(index)?;
    let index = peekaboo_core::Index::open(&path)?;
    let report = index.group(axis);
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        #[serde(flatten)]
        report: &'a peekaboo_core::GroupReport,
    }
    emit(
        &Output {
            index: &path,
            report: &report,
        },
        pretty && !compact,
    );
    Ok(())
}

/// `peekaboo index collections list` — virtual collections stored in the index (IDX-04).
pub(crate) fn run_collections_list(
    index: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let path = index_path(index)?;
    let index = peekaboo_core::Index::open(&path)?;
    #[derive(Serialize)]
    struct Entry {
        name: String,
        count: usize,
        bytes: u64,
        created_ns: u64,
        updated_ns: u64,
    }
    let collections: Vec<Entry> = index
        .collections()
        .values()
        .map(|collection| {
            let live: Vec<&peekaboo_core::IndexRecord> = collection
                .paths
                .iter()
                .filter_map(|member| index.get(member))
                .filter(|record| !record.tombstone)
                .collect();
            Entry {
                name: collection.name.clone(),
                count: live.len(),
                bytes: live.iter().map(|record| record.size).sum(),
                created_ns: collection.created_ns,
                updated_ns: collection.updated_ns,
            }
        })
        .collect();
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        collections: &'a [Entry],
    }
    emit(
        &Output {
            index: &path,
            collections: &collections,
        },
        pretty && !compact,
    );
    Ok(())
}

/// `peekaboo index collections show <NAME>` — members of one collection.
pub(crate) fn run_collections_show(
    name: &str,
    index: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let path = index_path(index)?;
    let index = peekaboo_core::Index::open(&path)?;
    let collection =
        index
            .collection(name)
            .ok_or_else(|| peekaboo_core::IndexError::Collection {
                message: format!("unknown collection '{name}'"),
            })?;
    let paths = index.collection_live_paths(name)?;
    let bytes: u64 = paths
        .iter()
        .filter_map(|member| index.get(member))
        .map(|record| record.size)
        .sum();
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        name: &'a str,
        count: usize,
        bytes: u64,
        created_ns: u64,
        updated_ns: u64,
        paths: Vec<String>,
    }
    let paths: Vec<String> = paths
        .iter()
        .map(|member| member.to_string_lossy().into_owned())
        .collect();
    emit(
        &Output {
            index: &path,
            name: &collection.name,
            count: paths.len(),
            bytes,
            created_ns: collection.created_ns,
            updated_ns: collection.updated_ns,
            paths,
        },
        pretty && !compact,
    );
    Ok(())
}

/// Mutating collection command: create / add / remove / delete.
pub(crate) enum CollectionEdit {
    Create { name: String, paths: Vec<PathBuf> },
    Add { name: String, paths: Vec<PathBuf> },
    Remove { name: String, paths: Vec<PathBuf> },
    Delete { name: String },
}

/// Applies one collection edit to the index file and prints the resulting summary.
pub(crate) fn run_collections_edit(
    edit: CollectionEdit,
    index: Option<PathBuf>,
    pretty: bool,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let path = index_path(index)?;
    let mut index = peekaboo_core::Index::open(&path)?;
    let (action, name, count, created_ns, updated_ns, changed) =
        match edit {
            CollectionEdit::Create { name, paths } => {
                let count = index.create_collection(&name, paths)?;
                index.save()?;
                let collection = index.collection(&name).ok_or_else(|| {
                    peekaboo_core::IndexError::Collection {
                        message: format!("unknown collection '{name}'"),
                    }
                })?;
                (
                    "create",
                    name,
                    count,
                    collection.created_ns,
                    collection.updated_ns,
                    count,
                )
            }
            CollectionEdit::Add { name, paths } => {
                let added = index.add_to_collection(&name, paths)?;
                index.save()?;
                let collection = index.collection(&name).ok_or_else(|| {
                    peekaboo_core::IndexError::Collection {
                        message: format!("unknown collection '{name}'"),
                    }
                })?;
                (
                    "add",
                    name,
                    collection.paths.len(),
                    collection.created_ns,
                    collection.updated_ns,
                    added,
                )
            }
            CollectionEdit::Remove { name, paths } => {
                let removed = index.remove_from_collection(&name, paths)?;
                index.save()?;
                let collection = index.collection(&name).ok_or_else(|| {
                    peekaboo_core::IndexError::Collection {
                        message: format!("unknown collection '{name}'"),
                    }
                })?;
                (
                    "remove",
                    name,
                    collection.paths.len(),
                    collection.created_ns,
                    collection.updated_ns,
                    removed,
                )
            }
            CollectionEdit::Delete { name } => {
                let removed = index.delete_collection(&name)?;
                index.save()?;
                ("delete", name, 0, 0, 0, removed)
            }
        };
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        action: &'a str,
        name: &'a str,
        /// Paths added / removed by this call (0 for `create` failure-free no-ops).
        changed: usize,
        /// Members remaining after the edit.
        count: usize,
        created_ns: u64,
        updated_ns: u64,
    }
    emit(
        &Output {
            index: &path,
            action,
            name: &name,
            changed,
            count,
            created_ns,
            updated_ns,
        },
        pretty && !compact,
    );
    Ok(())
}

/// Raw flags for `peekaboo index collections export`.
pub(crate) struct ExportRequest {
    pub name: String,
    pub to: PathBuf,
    pub index: Option<PathBuf>,
    pub allow_writes: bool,
    pub force: bool,
    pub profile: Option<String>,
    pub pretty: bool,
}

/// `peekaboo index collections export <NAME> --to <DIR>` — copies collection members
/// through the batch write path: dry-run unless `--allow-writes`, never overwrites
/// unless `--force`, never modifies or moves sources (IDX-04).
pub(crate) fn run_collections_export(
    request: ExportRequest,
    compact: bool,
) -> Result<(), Box<dyn Error>> {
    let path = index_path(request.index)?;
    let index = peekaboo_core::Index::open(&path)?;
    let plan = index.collection_export_plan(&request.name, &request.to)?;
    // Dry-run never creates anything; the destination folder is only created on opt-in write.
    if request.allow_writes && !plan.operations.is_empty() {
        std::fs::create_dir_all(&request.to)?;
    }
    let profile = crate::resolve_profile(request.profile)?;
    let report = peekaboo_core::batch::run_batch_plan_with_options(
        &plan,
        request.allow_writes,
        profile,
        peekaboo_core::batch::BatchOptions {
            force: request.force,
        },
    );
    let had_errors = report.had_errors();
    #[derive(Serialize)]
    struct Output<'a> {
        index: &'a PathBuf,
        collection: &'a str,
        to: &'a Path,
        allow_writes: bool,
        force: bool,
        #[serde(flatten)]
        report: &'a peekaboo_core::batch::BatchReport,
    }
    emit(
        &Output {
            index: &path,
            collection: &request.name,
            to: &request.to,
            allow_writes: request.allow_writes,
            force: request.force,
            report: &report,
        },
        request.pretty && !compact,
    );
    if had_errors {
        return Err(format!(
            "collection export completed with errors (profile '{}')",
            profile.name()
        )
        .into());
    }
    Ok(())
}
