//! Persistent offline index (IDX-02): an atomic JSONL snapshot with tombstones.
//!
//! Design choice (see [VIEWING.md](../../docs/VIEWING.md) §9.2):
//!
//! - **No SQLite.** `peekaboo-core` already depends on `serde` / `serde_json`; a sharded
//!   or single-stream JSONL snapshot adds zero crates, keeps the binary under the ≤ 4.0 MiB
//!   GUI gate and passes the MIT / Apache-2.0 dependency audit.
//! - **Rebuildable cache, never source of truth.** The file holds `(path, size, mtime_ns)`
//!   fingerprints plus the L1 header result for each file. Deleting it loses no user data
//!   and no user file is ever modified, moved or renamed.
//! - **Atomic writes.** [`Index::save`] streams the header and records into a sibling temp
//!   file and atomically renames it over the target, so a partially written index is never
//!   read as valid. [`Index::open`] validates the header and every line and returns
//!   [`IndexError::Corrupt`] on damage.
//! - **Incremental refresh.** [`Index::refresh`] hands live records to
//!   [`LayeredScan::resume`], so unchanged fingerprints reuse L1 without reopening the
//!   file. Paths that disappeared become tombstones; a path that reappears is revived.
//!   Full-content hashes are never computed (the optional bounded dHash is computed
//!   separately via [`Index::compute_perceptual_hashes`]).
//! - **Explicit foreground command only.** No watcher, no daemon, no network.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::batch::{Operation, Plan};
use crate::decode::DecodeLimits;
use crate::scan::{L1Entry, LayeredScan, ScanEntry, ScanError, ScanOptions, ScanReport, ScanStats};

/// Schema version of the on-disk JSONL index.
pub const INDEX_SCHEMA_VERSION: u32 = 2;

/// Stable format token written in the first line of the index file.
pub const INDEX_FORMAT: &str = "peekaboo-index-jsonl-v1";

/// Default index file name inside the platform cache directory.
pub const DEFAULT_INDEX_FILE: &str = "index.jsonl";

fn is_false(value: &bool) -> bool {
    !*value
}

/// Header line of an index file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IndexHeader {
    schema_version: u32,
    format: String,
    #[serde(default)]
    roots: Vec<PathBuf>,
    /// Virtual collections stored alongside the records (IDX-04). Omitted while empty so
    /// index files written before collections existed stay byte-identical.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    collections: BTreeMap<String, Collection>,
}

/// A virtual collection of indexed paths (IDX-04).
///
/// Collections live in the index header and only ever reference paths — creating, editing
/// or deleting a collection never copies, moves, renames or rewrites any user file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub name: String,
    /// Live indexed paths belonging to the collection, sorted by path.
    #[serde(default)]
    pub paths: BTreeSet<PathBuf>,
    /// Creation / last-edit timestamps in Unix nanoseconds (0 when unknown).
    #[serde(default)]
    pub created_ns: u64,
    #[serde(default)]
    pub updated_ns: u64,
}

/// Axis used to group indexed images for browsing (IDX-04).
///
/// The default is [`GroupAxis::Directory`]: the directory an image already lives in.
/// The remaining axes are overlays that never move a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GroupAxis {
    Directory,
    CaptureDate,
    Format,
    Resolution,
    Camera,
    Tags,
}

impl GroupAxis {
    /// Every supported axis in presentation order (directory first, as the default).
    pub const ALL: [GroupAxis; 6] = [
        GroupAxis::Directory,
        GroupAxis::CaptureDate,
        GroupAxis::Format,
        GroupAxis::Resolution,
        GroupAxis::Camera,
        GroupAxis::Tags,
    ];

    /// Parses a CLI / JSON axis token.
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "directory" | "dir" | "folder" => Some(Self::Directory),
            "capture-date" | "capture_date" | "date" | "timeline" => Some(Self::CaptureDate),
            "format" => Some(Self::Format),
            "resolution" => Some(Self::Resolution),
            "camera" => Some(Self::Camera),
            "tags" | "tag" | "collections" => Some(Self::Tags),
            _ => None,
        }
    }

    /// Stable token used in JSON output and CLI flags.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Directory => "directory",
            Self::CaptureDate => "capture-date",
            Self::Format => "format",
            Self::Resolution => "resolution",
            Self::Camera => "camera",
            Self::Tags => "tags",
        }
    }
}

/// Counts and ranges for the overlay axes inside one group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GroupOverlays {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_date_min: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_date_max: Option<String>,
    pub formats: BTreeMap<String, usize>,
    pub resolutions: BTreeMap<String, usize>,
    pub cameras: BTreeMap<String, usize>,
    pub tags: BTreeMap<String, usize>,
}

/// One group of indexed images (for example one directory) plus its overlays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub key: String,
    pub count: usize,
    pub bytes: u64,
    pub overlays: GroupOverlays,
}

/// Result of grouping live index records by one axis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupReport {
    pub by: GroupAxis,
    pub total: usize,
    pub total_bytes: u64,
    pub groups: Vec<Group>,
}

/// Group key used for images without a value for the chosen axis.
pub const GROUP_UNKNOWN: &str = "unknown";
/// Group key for images that belong to no collection (the `tags` axis).
pub const GROUP_UNTAGGED: &str = "untagged";

/// One indexed path: fingerprint, optional L1 metadata and tombstone flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRecord {
    #[serde(
        serialize_with = "serialize_path",
        deserialize_with = "deserialize_path"
    )]
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l1: Option<L1Entry>,
    /// Bounded dHash of the image pixels (16 hex chars) when computed; absent
    /// until `compute_perceptual_hashes` runs and reset on change or deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phash: Option<String>,
    /// True when the path was present in an earlier refresh but is now gone.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tombstone: bool,
}

impl IndexRecord {
    /// `(size, mtime_ns)` fingerprint used to detect changed files.
    pub fn fingerprint(&self) -> (u64, u64) {
        (self.size, self.mtime_ns)
    }
}

fn serialize_path<S>(path: &Path, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&path.to_string_lossy())
}

fn deserialize_path<'de, D>(deserializer: D) -> Result<PathBuf, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    if text.is_empty() {
        return Err(serde::de::Error::custom("empty index path"));
    }
    Ok(PathBuf::from(text))
}

/// Failure to open, parse or write an index.
#[derive(Debug)]
pub enum IndexError {
    /// Reading or writing the index file failed.
    Io { path: PathBuf, message: String },
    /// The file exists but is not a valid complete index (for example truncated).
    Corrupt { path: PathBuf, message: String },
    /// The underlying layered scan failed.
    Scan(ScanError),
    /// A collection operation was rejected (invalid name, duplicate, unknown path or name).
    Collection { message: String },
}

impl IndexError {
    /// Stable machine-readable code for the CLI error contract.
    pub fn code(&self) -> &'static str {
        match self {
            IndexError::Io { .. } => "io_error",
            IndexError::Corrupt { .. } => "invalid_argument",
            IndexError::Scan(err) => err.code(),
            IndexError::Collection { .. } => "invalid_argument",
        }
    }
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::Io { path, message } => {
                write!(f, "index I/O error on {}: {message}", path.display())
            }
            IndexError::Corrupt { path, message } => {
                write!(f, "index at {} is not valid: {message}", path.display())
            }
            IndexError::Scan(err) => write!(f, "{err}"),
            IndexError::Collection { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for IndexError {}

/// Summary of one [`Index::refresh`] call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IndexRefresh {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    /// Live paths that disappeared and became tombstones.
    pub deleted: usize,
    /// Tombstoned paths that reappeared and were revived.
    pub revived: usize,
    pub bytes_written: usize,
    pub stats: ScanStats,
}

/// A persistent, rebuildable offline index.
#[derive(Debug, Clone)]
pub struct Index {
    path: PathBuf,
    roots: Vec<PathBuf>,
    records: BTreeMap<PathBuf, IndexRecord>,
    collections: BTreeMap<String, Collection>,
}

impl Index {
    /// Creates an empty index bound to `path` without touching the filesystem.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            roots: Vec::new(),
            records: BTreeMap::new(),
            collections: BTreeMap::new(),
        }
    }

    /// Path of the index file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Roots named in the last refresh.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Opens an existing index. A missing file yields an empty index; a partial or
    /// malformed file is reported as [`IndexError::Corrupt`] instead of being read.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, IndexError> {
        let path = path.into();
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new(path)),
            Err(err) => {
                return Err(IndexError::Io {
                    path,
                    message: err.to_string(),
                });
            }
        };
        let mut lines = BufReader::new(file).lines();
        let header_line = match lines.next() {
            Some(Ok(line)) => line,
            Some(Err(err)) => {
                return Err(IndexError::Io {
                    path,
                    message: err.to_string(),
                });
            }
            None => {
                return Err(IndexError::Corrupt {
                    path,
                    message: "empty file (missing header line)".into(),
                });
            }
        };
        let header: IndexHeader =
            serde_json::from_str(&header_line).map_err(|err| IndexError::Corrupt {
                path: path.clone(),
                message: format!("invalid header: {err}"),
            })?;
        if header.schema_version != INDEX_SCHEMA_VERSION || header.format != INDEX_FORMAT {
            return Err(IndexError::Corrupt {
                path,
                message: format!(
                    "unsupported schema {} / format '{}'",
                    header.schema_version, header.format
                ),
            });
        }
        let mut records = BTreeMap::new();
        for (line_no, line) in lines.enumerate() {
            let line = line.map_err(|err| IndexError::Io {
                path: path.clone(),
                message: err.to_string(),
            })?;
            if line.trim().is_empty() {
                return Err(IndexError::Corrupt {
                    path,
                    message: format!("blank line at {}", line_no + 2),
                });
            }
            let record: IndexRecord =
                serde_json::from_str(&line).map_err(|err| IndexError::Corrupt {
                    path: path.clone(),
                    message: format!("invalid record at line {}: {err}", line_no + 2),
                })?;
            if records.insert(record.path.clone(), record).is_some() {
                return Err(IndexError::Corrupt {
                    path,
                    message: format!("duplicate path at line {}", line_no + 2),
                });
            }
        }
        Ok(Self {
            path,
            roots: header.roots,
            records,
            collections: header.collections,
        })
    }

    /// Atomically writes the whole index as a JSONL snapshot and returns the byte count.
    pub fn save(&self) -> Result<usize, IndexError> {
        let parent = self.path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            fs::create_dir_all(parent).map_err(|err| IndexError::Io {
                path: parent.to_path_buf(),
                message: err.to_string(),
            })?;
        }
        let file_name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "index.jsonl".into());
        let tmp = self
            .path
            .with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
        let result = (|| -> Result<usize, IndexError> {
            let file = File::create(&tmp).map_err(|err| IndexError::Io {
                path: tmp.clone(),
                message: err.to_string(),
            })?;
            let mut writer = BufWriter::new(file);
            let header = IndexHeader {
                schema_version: INDEX_SCHEMA_VERSION,
                format: INDEX_FORMAT.into(),
                roots: self.roots.clone(),
                collections: self.collections.clone(),
            };
            let mut bytes = 0;
            let header_json = serde_json::to_string(&header).map_err(|err| IndexError::Io {
                path: tmp.clone(),
                message: err.to_string(),
            })?;
            writer
                .write_all(header_json.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .map_err(|err| IndexError::Io {
                    path: tmp.clone(),
                    message: err.to_string(),
                })?;
            bytes += header_json.len() + 1;
            for record in self.records.values() {
                let line = serde_json::to_string(record).map_err(|err| IndexError::Io {
                    path: tmp.clone(),
                    message: err.to_string(),
                })?;
                writer
                    .write_all(line.as_bytes())
                    .and_then(|()| writer.write_all(b"\n"))
                    .map_err(|err| IndexError::Io {
                        path: tmp.clone(),
                        message: err.to_string(),
                    })?;
                bytes += line.len() + 1;
            }
            writer.flush().map_err(|err| IndexError::Io {
                path: tmp.clone(),
                message: err.to_string(),
            })?;
            fs::rename(&tmp, &self.path).map_err(|err| IndexError::Io {
                path: self.path.clone(),
                message: err.to_string(),
            })?;
            Ok(bytes)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        if let Some(parent) = parent {
            // Keep the cache directory inside the configured caps (IDX-03).
            let _ = crate::cache_policy::enforce_budgets(
                parent,
                &crate::cache_policy::CacheBudgets::from_env(),
                std::time::SystemTime::now(),
            );
        }
        result
    }

    /// Number of records including tombstones.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Looks up one path, including tombstones.
    pub fn get(&self, path: &Path) -> Option<&IndexRecord> {
        self.records.get(path)
    }

    /// Live (non-tombstone) records in path order.
    pub fn live(&self) -> impl Iterator<Item = &IndexRecord> {
        self.records.values().filter(|record| !record.tombstone)
    }

    /// Tombstoned records in path order.
    pub fn tombstones(&self) -> impl Iterator<Item = &IndexRecord> {
        self.records.values().filter(|record| record.tombstone)
    }

    /// Removes all tombstones (explicit compaction; never touches user files).
    pub fn compact(&mut self) -> usize {
        let before = self.records.len();
        self.records.retain(|_, record| !record.tombstone);
        before - self.records.len()
    }

    /// Replaces all live records with an explicit list (no filesystem access).
    /// Returns the number of records installed.
    pub fn replace_records(&mut self, records: impl IntoIterator<Item = IndexRecord>) -> usize {
        let mut seen = std::collections::BTreeSet::new();
        let mut count = 0;
        for record in records {
            seen.insert(record.path.clone());
            self.records.insert(record.path.clone(), record);
            count += 1;
        }
        for existing in self.records.values_mut() {
            if !seen.contains(&existing.path) {
                existing.tombstone = true;
                existing.l1 = None;
            }
        }
        count
    }

    // ---- Virtual collections (IDX-04) ----

    /// All collections keyed by name, in name order.
    pub fn collections(&self) -> &BTreeMap<String, Collection> {
        &self.collections
    }

    /// One collection by name.
    pub fn collection(&self, name: &str) -> Option<&Collection> {
        self.collections.get(name)
    }

    /// Validates a collection name: 1–64 characters, no surrounding whitespace, no control
    /// characters.
    fn validate_collection_name(name: &str) -> Result<(), IndexError> {
        if name.is_empty()
            || name.len() > 64
            || name.trim() != name
            || name.chars().any(char::is_control)
        {
            return Err(IndexError::Collection {
                message: format!(
                    "invalid collection name {name:?} (expected 1-64 characters, no control characters or surrounding whitespace)"
                ),
            });
        }
        Ok(())
    }

    fn now_ns() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    }

    /// Ensures every path is a live (non-tombstone) record of this index.
    fn ensure_live_paths<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(), IndexError> {
        for path in paths {
            let live = self
                .records
                .get(path)
                .is_some_and(|record| !record.tombstone);
            if !live {
                return Err(IndexError::Collection {
                    message: format!(
                        "path is not in the live index: '{}' (run `peekaboo index refresh` first)",
                        path.display()
                    ),
                });
            }
        }
        Ok(())
    }

    /// Creates a new virtual collection containing `paths` (each must be a live index
    /// record). Returns the number of paths stored. Never touches user files.
    pub fn create_collection(
        &mut self,
        name: &str,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<usize, IndexError> {
        Self::validate_collection_name(name)?;
        if self.collections.contains_key(name) {
            return Err(IndexError::Collection {
                message: format!("collection '{name}' already exists"),
            });
        }
        let paths: BTreeSet<PathBuf> = paths.into_iter().collect();
        self.ensure_live_paths(paths.iter().map(PathBuf::as_path))?;
        let now = Self::now_ns();
        let count = paths.len();
        self.collections.insert(
            name.to_string(),
            Collection {
                name: name.to_string(),
                paths,
                created_ns: now,
                updated_ns: now,
            },
        );
        Ok(count)
    }

    /// Adds paths to a collection, creating it when missing. Returns how many paths were
    /// newly added (0 when they were already members).
    pub fn add_to_collection(
        &mut self,
        name: &str,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<usize, IndexError> {
        Self::validate_collection_name(name)?;
        let paths: BTreeSet<PathBuf> = paths.into_iter().collect();
        self.ensure_live_paths(paths.iter().map(PathBuf::as_path))?;
        let now = Self::now_ns();
        let collection = self
            .collections
            .entry(name.to_string())
            .or_insert_with(|| Collection {
                name: name.to_string(),
                paths: BTreeSet::new(),
                created_ns: now,
                updated_ns: now,
            });
        let before = collection.paths.len();
        collection.paths.extend(paths);
        let added = collection.paths.len() - before;
        if added > 0 {
            collection.updated_ns = now;
        }
        Ok(added)
    }

    /// Removes paths from a collection. Returns how many members were removed. An emptied
    /// collection stays until it is deleted explicitly.
    pub fn remove_from_collection(
        &mut self,
        name: &str,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<usize, IndexError> {
        let collection = self
            .collections
            .get_mut(name)
            .ok_or_else(|| IndexError::Collection {
                message: format!("unknown collection '{name}'"),
            })?;
        let mut removed = 0;
        for path in paths {
            if collection.paths.remove(&path) {
                removed += 1;
            }
        }
        if removed > 0 {
            collection.updated_ns = Self::now_ns();
        }
        Ok(removed)
    }

    /// Deletes a collection and returns how many member paths it held. Indexed records and
    /// user files are untouched.
    pub fn delete_collection(&mut self, name: &str) -> Result<usize, IndexError> {
        self.collections
            .remove(name)
            .map(|collection| collection.paths.len())
            .ok_or_else(|| IndexError::Collection {
                message: format!("unknown collection '{name}'"),
            })
    }

    /// Paths of a collection that are still live in the index, in path order.
    pub fn collection_live_paths(&self, name: &str) -> Result<Vec<PathBuf>, IndexError> {
        let collection = self
            .collections
            .get(name)
            .ok_or_else(|| IndexError::Collection {
                message: format!("unknown collection '{name}'"),
            })?;
        Ok(collection
            .paths
            .iter()
            .filter(|path| {
                self.records
                    .get(*path)
                    .is_some_and(|record| !record.tombstone)
            })
            .cloned()
            .collect())
    }

    /// Builds a batch plan of `copy` operations that exports a collection into `dest`.
    ///
    /// Copying is byte-identical and never modifies sources; the caller executes the plan
    /// through the batch write path (dry-run unless writes are enabled, no overwrite unless
    /// forced). Duplicate file names from different directories get a deterministic `-2`,
    /// `-3` suffix before the extension.
    pub fn collection_export_plan(&self, name: &str, dest: &Path) -> Result<Plan, IndexError> {
        let paths = self.collection_live_paths(name)?;
        let mut used: BTreeSet<String> = BTreeSet::new();
        let mut operations = Vec::with_capacity(paths.len());
        for path in paths {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "image".to_string());
            let unique = unique_destination_name(&file_name, &mut used);
            operations.push(Operation {
                op: "copy".to_string(),
                path: Some(path.to_string_lossy().into_owned()),
                out: Some(dest.join(unique).to_string_lossy().into_owned()),
                from: None,
                to: None,
                size: None,
                watermark: None,
                region: None,
                degrees: None,
                flip: None,
                annotate: None,
                strip_metadata: None,
                keep_icc: None,
            });
        }
        Ok(Plan { operations })
    }

    // ---- Grouping / overlays (IDX-04) ----

    /// Groups live index records by `axis` (the directory an image lives in by default) and
    /// collects overlay facets (capture date range, formats, resolutions, cameras, tags) per
    /// group. Pure read: never touches user files.
    pub fn group(&self, axis: GroupAxis) -> GroupReport {
        struct Acc {
            count: usize,
            bytes: u64,
            overlays: GroupOverlays,
        }
        let mut groups: BTreeMap<String, Acc> = BTreeMap::new();
        let mut total = 0;
        let mut total_bytes = 0;
        for record in self.live() {
            total += 1;
            total_bytes += record.size;
            let facets = RecordFacets::from_record(record, &self.collections);
            let keys: Vec<String> = match axis {
                GroupAxis::Directory => vec![directory_key(&record.path)],
                GroupAxis::CaptureDate => vec![facets.capture_date.clone()],
                GroupAxis::Format => vec![facets.format.clone()],
                GroupAxis::Resolution => vec![facets.resolution.clone()],
                GroupAxis::Camera => vec![facets.camera.clone()],
                GroupAxis::Tags => {
                    if facets.tags.is_empty() {
                        vec![GROUP_UNTAGGED.to_string()]
                    } else {
                        facets.tags.clone()
                    }
                }
            };
            for key in keys {
                let acc = groups.entry(key).or_insert_with(|| Acc {
                    count: 0,
                    bytes: 0,
                    overlays: GroupOverlays::default(),
                });
                acc.count += 1;
                acc.bytes += record.size;
                if facets.capture_date != GROUP_UNKNOWN {
                    if acc
                        .overlays
                        .capture_date_min
                        .as_deref()
                        .is_none_or(|min| facets.capture_date.as_str() < min)
                    {
                        acc.overlays.capture_date_min = Some(facets.capture_date.clone());
                    }
                    if acc
                        .overlays
                        .capture_date_max
                        .as_deref()
                        .is_none_or(|max| facets.capture_date.as_str() > max)
                    {
                        acc.overlays.capture_date_max = Some(facets.capture_date.clone());
                    }
                }
                *acc.overlays
                    .formats
                    .entry(facets.format.clone())
                    .or_insert(0) += 1;
                *acc.overlays
                    .resolutions
                    .entry(facets.resolution.clone())
                    .or_insert(0) += 1;
                *acc.overlays
                    .cameras
                    .entry(facets.camera.clone())
                    .or_insert(0) += 1;
                for tag in &facets.tags {
                    *acc.overlays.tags.entry(tag.clone()).or_insert(0) += 1;
                }
            }
        }
        GroupReport {
            by: axis,
            total,
            total_bytes,
            groups: groups
                .into_iter()
                .map(|(key, acc)| Group {
                    key,
                    count: acc.count,
                    bytes: acc.bytes,
                    overlays: acc.overlays,
                })
                .collect(),
        }
    }

    /// Rebuilds from a scan report without touching the filesystem.
    pub fn replace_with_report(
        &mut self,
        report: &ScanReport,
        roots: Vec<PathBuf>,
    ) -> IndexRefresh {
        self.roots = roots;
        let mut seen = BTreeSet::new();
        let mut refresh = IndexRefresh::default();
        for entry in &report.entries {
            seen.insert(entry.path.clone());
            let previous = self.records.get(&entry.path);
            let was_tombstone = previous.is_some_and(|rec| rec.tombstone);
            let fingerprint = (entry.size, entry.mtime_ns);
            let changed = previous.is_none()
                || was_tombstone
                || previous.is_some_and(|rec| rec.fingerprint() != fingerprint);
            let l1 = if changed || previous.and_then(|rec| rec.l1.as_ref()).is_none() {
                entry.l1.clone()
            } else {
                previous.and_then(|rec| rec.l1.clone())
            };
            // A changed or revived fingerprint invalidates the stored hash.
            let phash = if changed {
                None
            } else {
                previous.and_then(|rec| rec.phash.clone())
            };
            if previous.is_none() {
                refresh.inserted += 1;
            } else if was_tombstone {
                refresh.revived += 1;
            } else if changed {
                refresh.updated += 1;
            } else {
                refresh.unchanged += 1;
            }
            self.records.insert(
                entry.path.clone(),
                IndexRecord {
                    path: entry.path.clone(),
                    size: entry.size,
                    mtime_ns: entry.mtime_ns,
                    l1,
                    phash,
                    tombstone: false,
                },
            );
        }
        for record in self.records.values_mut() {
            if !seen.contains(&record.path) && !record.tombstone {
                record.tombstone = true;
                record.l1 = None;
                record.phash = None;
                refresh.deleted += 1;
            }
        }
        refresh.stats = report.stats.clone();
        refresh
    }

    /// Runs an incremental foreground refresh and atomically saves the index.
    ///
    /// Unchanged `(path, size, mtime_ns)` fingerprints reuse their L1 result via
    /// [`LayeredScan::resume`]; removed paths become tombstones. The `roots` in `options`
    /// are authoritative: pass all roots you want indexed on every refresh.
    pub fn refresh(&mut self, options: &ScanOptions) -> Result<IndexRefresh, IndexError> {
        let previous = ScanReport {
            entries: self
                .live()
                .map(|record| ScanEntry {
                    path: record.path.clone(),
                    size: record.size,
                    mtime_ns: record.mtime_ns,
                    l1: record.l1.clone(),
                    l2: None,
                })
                .collect(),
            stats: ScanStats::default(),
        };
        let report = LayeredScan::resume(options.clone(), &previous)
            .map_err(IndexError::Scan)?
            .collect_report();
        let mut refresh = self.replace_with_report(&report, options.roots.clone());
        refresh.bytes_written = self.save()?;
        Ok(refresh)
    }

    /// Fills in the bounded dHash for every live record that lacks one.
    ///
    /// Hashes are computed one at a time through the bounded thumbnail pipeline
    /// ([`crate::phash::dhash_hex`]), so peak memory stays inside the profile's
    /// decode budget; no full-resolution decode happens. Files that cannot be
    /// decoded are skipped, not fatal. Unchanged fingerprints keep their hash
    /// across refreshes, so repeated runs only pay for new or changed files.
    /// Returns the number of hashes computed. Callers still need to `save()`.
    pub fn compute_perceptual_hashes(&mut self, profile: crate::Profile) -> usize {
        let limits = DecodeLimits::for_profile(profile);
        let targets: Vec<PathBuf> = self
            .live()
            .filter(|record| record.phash.is_none())
            .map(|record| record.path.clone())
            .collect();
        let mut computed = 0_usize;
        for path in targets {
            let Ok(hash) = crate::phash::dhash_hex(&path, limits) else {
                continue;
            };
            if let Some(record) = self.records.get_mut(&path) {
                record.phash = Some(hash);
                computed += 1;
            }
        }
        computed
    }

    /// Hamming distance between the stored dHashes of two live records;
    /// `None` when either record lacks a hash (or the path is not indexed).
    pub fn hash_distance(&self, a: &Path, b: &Path) -> Option<u32> {
        let ha = self.get(a)?.phash.as_deref()?;
        let hb = self.get(b)?.phash.as_deref()?;
        crate::phash::hamming_distance_hex(ha, hb)
    }

    /// Live records that carry a stored dHash, closest to `path` first, capped
    /// at `limit` results. The reference record itself is excluded.
    pub fn find_similar(&self, path: &Path, limit: usize) -> Vec<(PathBuf, String, u32)> {
        let Some(reference) = self.get(path).and_then(|record| record.phash.as_deref()) else {
            return Vec::new();
        };
        let mut ranked: Vec<(PathBuf, String, u32)> = self
            .live()
            .filter(|record| record.path != path)
            .filter_map(|record| {
                let hash = record.phash.as_deref()?;
                let distance = crate::phash::hamming_distance_hex(reference, hash)?;
                Some((record.path.clone(), hash.to_string(), distance))
            })
            .collect();
        ranked.sort_by_key(|(_, _, distance)| *distance);
        ranked.truncate(limit);
        ranked
    }

    /// Groups live records with a stored dHash into duplicate clusters:
    /// hashes within `max_distance` bits of each other land in the same
    /// group. Groups are returned largest first, members closest-first.
    pub fn find_duplicates(&self, max_distance: u32) -> Vec<Vec<(PathBuf, String, u32)>> {
        // Union-find over hashed records; distances are symmetric.
        let hashed: Vec<(PathBuf, String, u64)> = self
            .live()
            .filter_map(|record| {
                let hash = record.phash.as_deref()?;
                let value = crate::phash::parse_hex(hash)?;
                Some((record.path.clone(), hash.to_string(), value))
            })
            .collect();
        let mut parent: Vec<usize> = (0..hashed.len()).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        for i in 0..hashed.len() {
            for j in (i + 1)..hashed.len() {
                if crate::phash::hamming_distance(hashed[i].2, hashed[j].2) <= max_distance {
                    let (ri, rj) = (root(&mut parent, i), root(&mut parent, j));
                    if ri != rj {
                        parent[rj] = ri;
                    }
                }
            }
        }
        let mut groups: BTreeMap<usize, Vec<(PathBuf, String, u32)>> = BTreeMap::new();
        for (index, entry) in hashed.iter().enumerate() {
            groups.entry(root(&mut parent, index)).or_default().push((
                entry.0.clone(),
                entry.1.clone(),
                0,
            ));
        }
        let mut out: Vec<Vec<(PathBuf, String, u32)>> = groups
            .into_values()
            .filter(|group| group.len() > 1)
            .collect();
        out.sort_by_key(|group| std::cmp::Reverse(group.len()));
        out
    }
}

/// Facets extracted from one index record for grouping and overlays.
struct RecordFacets {
    capture_date: String,
    format: String,
    resolution: String,
    camera: String,
    tags: Vec<String>,
}

impl RecordFacets {
    fn from_record(record: &IndexRecord, collections: &BTreeMap<String, Collection>) -> Self {
        let l1 = record.l1.as_ref();
        let exif = l1.and_then(|entry| entry.exif.as_ref());
        let capture_date = exif
            .and_then(|exif| exif.capture_time.as_deref())
            .and_then(parse_capture_date)
            .unwrap_or_else(|| mtime_date(record.mtime_ns));
        let format = l1
            .map(|entry| entry.format.trim())
            .filter(|format| !format.is_empty())
            .map(str::to_string)
            .or_else(|| {
                record
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .filter(|ext| !ext.is_empty())
                    .map(|ext| ext.to_ascii_lowercase())
            })
            .unwrap_or_else(|| GROUP_UNKNOWN.to_string());
        let resolution = match l1.and_then(|entry| entry.width.zip(entry.height)) {
            Some((width, height)) => format!("{width}x{height}"),
            None => GROUP_UNKNOWN.to_string(),
        };
        let camera = {
            let make = exif
                .and_then(|exif| exif.make.as_deref())
                .unwrap_or("")
                .trim();
            let model = exif
                .and_then(|exif| exif.model.as_deref())
                .unwrap_or("")
                .trim();
            let joined = match (make.is_empty(), model.is_empty()) {
                (false, false) if make.eq_ignore_ascii_case(model) => make.to_string(),
                (false, false) => format!("{make} {model}"),
                (false, true) => make.to_string(),
                (true, false) => model.to_string(),
                (true, true) => String::new(),
            };
            if joined.is_empty() {
                GROUP_UNKNOWN.to_string()
            } else {
                joined
            }
        };
        let tags = collections
            .values()
            .filter(|collection| collection.paths.contains(&record.path))
            .map(|collection| collection.name.clone())
            .collect();
        Self {
            capture_date,
            format,
            resolution,
            camera,
            tags,
        }
    }
}

/// Group key for the directory an image already lives in.
fn directory_key(path: &Path) -> String {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        _ => ".".to_string(),
    }
}

/// Parses an EXIF `YYYY:MM:DD HH:MM:SS` (or ISO `YYYY-MM-DD…`) timestamp into `YYYY-MM-DD`.
fn parse_capture_date(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let sep = bytes[4];
    if !(sep == b':' || sep == b'-') || bytes[7] != sep {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<u32> {
        std::str::from_utf8(&bytes[range]).ok()?.parse::<u32>().ok()
    };
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// UTC calendar date of a Unix-nanosecond mtime, or [`GROUP_UNKNOWN`] when absent.
fn mtime_date(mtime_ns: u64) -> String {
    if mtime_ns == 0 {
        return GROUP_UNKNOWN.to_string();
    }
    let days = (mtime_ns / 1_000_000_000) as i64 / 86_400;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant's civil-from-days inverse (proleptic Gregorian, UTC).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day)
}

/// Returns a destination file name that does not collide with earlier names
/// (case-insensitively, so macOS/Windows file systems never clash).
fn unique_destination_name(file_name: &str, used: &mut BTreeSet<String>) -> String {
    let candidate = |n: usize| -> String {
        if n == 1 {
            return file_name.to_string();
        }
        let path = Path::new(file_name);
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        match path.extension() {
            Some(ext) if !stem.is_empty() => format!("{stem}-{n}.{}", ext.to_string_lossy()),
            _ => format!("{file_name}-{n}"),
        }
    };
    let mut n = 1;
    loop {
        let name = candidate(n);
        if used.insert(name.to_lowercase()) {
            return name;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    use image::codecs::png::PngEncoder;
    use image::{ImageEncoder, Rgb, RgbImage};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-index-{tag}-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path, w: u32, h: u32) {
        let image = RgbImage::from_pixel(w, h, Rgb([12, 34, 56]));
        let file = File::create(path).unwrap();
        PngEncoder::new(file)
            .write_image(image.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
    }

    fn scan_options(root: &Path) -> ScanOptions {
        ScanOptions {
            roots: vec![root.to_path_buf()],
            layers: vec![crate::ScanLayer::L0, crate::ScanLayer::L1],
            ..ScanOptions::default()
        }
    }

    #[test]
    fn first_build_then_incremental_update_deletion_and_tombstone() {
        let root = temp_dir("incremental");
        let index_path = root.join("index.jsonl");
        let photos = root.join("photos");
        fs::create_dir_all(&photos).unwrap();
        write_png(&photos.join("a.png"), 12, 8);
        write_png(&photos.join("b.png"), 9, 7);

        let mut index = Index::open(&index_path).unwrap();
        assert!(index.is_empty());
        let first = index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(first.inserted, 2);
        assert_eq!(first.updated, 0);
        assert_eq!(first.deleted, 0);
        assert_eq!(first.stats.resumed_l1, 0);
        assert_eq!(index.live().count(), 2);
        assert_eq!(index.tombstones().count(), 0);
        assert!(first.bytes_written > 0);

        // Reopen from disk: every record and L1 header survives the round trip.
        let mut index = Index::open(&index_path).unwrap();
        assert_eq!(index.live().count(), 2);
        let a = index.get(&photos.join("a.png")).unwrap();
        assert_eq!(a.l1.as_ref().unwrap().width, Some(12));
        assert_eq!(a.fingerprint(), (a.size, a.mtime_ns));

        // A no-op refresh reuses L1 for both unchanged fingerprints.
        let noop = index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(noop.unchanged, 2);
        assert_eq!(noop.stats.resumed_l1, 2);
        assert_eq!(noop.inserted, 0);

        // Change one file's size and delete the other.
        write_png(&photos.join("a.png"), 24, 18);
        fs::remove_file(photos.join("b.png")).unwrap();
        let mut index = Index::open(&index_path).unwrap();
        let changed = index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(changed.updated, 1);
        assert_eq!(changed.deleted, 1);
        assert_eq!(
            changed.stats.resumed_l1, 0,
            "only the changed file is re-read"
        );
        assert_eq!(
            index
                .get(&photos.join("a.png"))
                .unwrap()
                .l1
                .as_ref()
                .unwrap()
                .width,
            Some(24)
        );
        let tomb = index.get(&photos.join("b.png")).unwrap();
        assert!(tomb.tombstone);
        assert!(tomb.l1.is_none());
        assert_eq!(index.live().count(), 1);
        assert_eq!(index.tombstones().count(), 1);

        // Re-adding the deleted path revives it instead of duplicating it.
        write_png(&photos.join("b.png"), 5, 5);
        let mut index = Index::open(&index_path).unwrap();
        let revived = index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(revived.revived, 1);
        assert_eq!(index.live().count(), 2);
        assert_eq!(index.tombstones().count(), 0);

        // Compaction removes remaining tombstones on demand.
        fs::remove_file(photos.join("b.png")).unwrap();
        index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(index.tombstones().count(), 1);
        assert_eq!(index.compact(), 1);
        assert_eq!(index.tombstones().count(), 0);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn truncated_and_invalid_index_is_never_read_as_valid() {
        let root = temp_dir("corrupt");
        let path = root.join("index.jsonl");
        fs::write(
            &path,
            "{\"schema_version\":1,\"format\":\"peekaboo-index-jsonl-v1\"",
        )
        .unwrap();
        let err = Index::open(&path).unwrap_err();
        assert!(matches!(err, IndexError::Corrupt { .. }), "{err:?}");
        assert_eq!(err.code(), "invalid_argument");

        let header = format!(
            "{{\"schema_version\":{INDEX_SCHEMA_VERSION},\"format\":\"{INDEX_FORMAT}\",\"roots\":[]}}\n"
        );
        fs::write(
            &path,
            format!("{header}{{\"path\":\"/tmp/a.png\",\"size\":10"),
        )
        .unwrap();
        assert!(matches!(
            Index::open(&path),
            Err(IndexError::Corrupt { .. })
        ));

        fs::write(&path, format!("{header}\n")).unwrap();
        assert!(matches!(
            Index::open(&path),
            Err(IndexError::Corrupt { .. })
        ));

        fs::write(&path, format!("{header}{header}")).unwrap();
        assert!(matches!(
            Index::open(&path),
            Err(IndexError::Corrupt { .. })
        ));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn path_that_changed_size_updates_l1_and_save_is_atomic() {
        let root = temp_dir("size-change");
        let photos = root.join("photos");
        fs::create_dir_all(&photos).unwrap();
        let image = photos.join("a.png");
        write_png(&image, 10, 6);
        let index_path = root.join("nested").join("index.jsonl");

        let mut index = Index::new(&index_path);
        index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(
            index.get(&image).unwrap().l1.as_ref().unwrap().width,
            Some(10)
        );

        write_png(&image, 30, 20);
        let mut index = Index::open(&index_path).unwrap();
        let changed = index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(changed.updated, 1);
        assert_eq!(
            index.get(&image).unwrap().l1.as_ref().unwrap().width,
            Some(30)
        );

        // Only the final index file remains: no temp files after a successful save.
        let entries: Vec<_> = fs::read_dir(index_path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["index.jsonl"]);

        fs::remove_dir_all(&root).unwrap();
    }

    fn snapshot_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, &mut out);
        out
    }

    #[test]
    fn collections_round_trip_survive_refresh_and_never_touch_files() {
        let root = temp_dir("collections");
        let index_path = root.join("cache").join("index.jsonl");
        let photos = root.join("photos");
        let sub = photos.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let a = photos.join("a.png");
        let b = photos.join("b.png");
        let c = sub.join("c.png");
        write_png(&a, 12, 8);
        write_png(&b, 9, 7);
        write_png(&c, 5, 5);
        let before = snapshot_bytes(&photos);

        let mut index = Index::new(&index_path);
        index.refresh(&scan_options(&photos)).unwrap();

        // Unknown paths, duplicate names and invalid names are rejected.
        let missing = photos.join("missing.png");
        assert!(matches!(
            index.create_collection("bad", [missing.clone()]),
            Err(IndexError::Collection { .. })
        ));
        assert!(matches!(
            index.create_collection(" ", [a.clone()]),
            Err(IndexError::Collection { .. })
        ));
        let err = index
            .create_collection("fav\nname", [a.clone()])
            .unwrap_err();
        assert_eq!(err.code(), "invalid_argument");

        assert_eq!(
            index
                .create_collection("fav", [a.clone(), b.clone()])
                .unwrap(),
            2
        );
        assert!(matches!(
            index.create_collection("fav", [a.clone()]),
            Err(IndexError::Collection { .. })
        ));
        assert_eq!(index.add_to_collection("fav", [c.clone()]).unwrap(), 1);
        assert_eq!(index.add_to_collection("fav", [c.clone()]).unwrap(), 0);
        assert_eq!(index.add_to_collection("new", [c.clone()]).unwrap(), 1);
        assert_eq!(
            index
                .remove_from_collection("fav", [b.clone(), a.clone()])
                .unwrap(),
            2
        );
        assert!(matches!(
            index.remove_from_collection("ghost", [a.clone()]),
            Err(IndexError::Collection { .. })
        ));
        assert_eq!(index.collection("fav").unwrap().paths.len(), 1);

        // Collections persist in the index header and survive a refresh.
        index.save().unwrap();
        let mut index = Index::open(&index_path).unwrap();
        assert_eq!(
            index.collection("fav").unwrap().paths,
            BTreeSet::from([c.clone()])
        );
        assert_eq!(index.collections().len(), 2);
        assert!(index.collection("fav").unwrap().created_ns > 0);
        index.refresh(&scan_options(&photos)).unwrap();
        assert_eq!(index.collection_live_paths("fav").unwrap(), vec![c.clone()]);
        assert_eq!(index.collection_live_paths("new").unwrap(), vec![c.clone()]);

        // Deleting a collection removes only the virtual entry.
        assert_eq!(index.delete_collection("new").unwrap(), 1);
        assert!(matches!(
            index.delete_collection("new"),
            Err(IndexError::Collection { .. })
        ));
        index.save().unwrap();
        let reopened = Index::open(&index_path).unwrap();
        assert!(reopened.collection("new").is_none());
        assert!(reopened.collection("fav").is_some());

        // Every source file is byte-identical and in place.
        assert_eq!(snapshot_bytes(&photos), before);

        // An index with no collections omits the field, keeping old files compatible.
        let plain = root.join("plain.jsonl");
        Index::new(&plain).save().unwrap();
        let header = fs::read_to_string(&plain).unwrap();
        assert!(!header.contains("collections"), "{header}");
        assert!(Index::open(&plain).unwrap().collections().is_empty());

        fs::remove_dir_all(&root).unwrap();
    }

    fn entry(path: &Path, size: u64, mtime_ns: u64, l1: Option<L1Entry>) -> ScanEntry {
        ScanEntry {
            path: path.to_path_buf(),
            size,
            mtime_ns,
            l1,
            l2: None,
        }
    }

    fn l1_entry(width: u32, height: u32, exif: Option<crate::scan::ExifSummary>) -> L1Entry {
        L1Entry {
            format: "Png".into(),
            width: Some(width),
            height: Some(height),
            color_type: Some("Rgb8".into()),
            exif,
            optional: false,
            error: None,
            info_v1: None,
        }
    }

    #[test]
    fn grouping_defaults_to_directory_and_reports_overlay_axes() {
        let root = temp_dir("grouping");
        let index_path = root.join("index.jsonl");
        let dir_a = root.join("photos").join("a");
        let dir_b = root.join("photos").join("b");
        let x = dir_a.join("x.png");
        let y = dir_a.join("y.png");
        let z = dir_b.join("z.png");
        // 2024-05-02T00:00:00Z in Unix nanoseconds.
        let may_second = 1_714_608_000u64 * 1_000_000_000;
        let report = ScanReport {
            entries: vec![
                entry(
                    &x,
                    100,
                    may_second,
                    Some(l1_entry(
                        12,
                        8,
                        Some(crate::scan::ExifSummary {
                            capture_time: Some("2024:05:06 07:08:09".into()),
                            make: Some("Acme".into()),
                            model: Some("Cam1".into()),
                            orientation: Some(1),
                        }),
                    )),
                ),
                entry(&y, 50, may_second, Some(l1_entry(12, 8, None))),
                entry(
                    &z,
                    200,
                    1,
                    Some(l1_entry(
                        30,
                        20,
                        Some(crate::scan::ExifSummary {
                            capture_time: Some("2024-05-01T10:00:00".into()),
                            make: Some("Acme".into()),
                            model: Some("Cam1".into()),
                            orientation: None,
                        }),
                    )),
                ),
            ],
            stats: ScanStats::default(),
        };
        let mut index = Index::new(&index_path);
        index.replace_with_report(&report, vec![root.join("photos")]);
        let _ = index.save();

        // Default axis: the directory an image already lives in.
        let by_dir = index.group(GroupAxis::Directory);
        assert_eq!(by_dir.by, GroupAxis::Directory);
        assert_eq!(by_dir.total, 3);
        assert_eq!(by_dir.total_bytes, 350);
        assert_eq!(by_dir.groups.len(), 2);
        let group_a = &by_dir.groups[0];
        assert_eq!(group_a.key, dir_a.to_string_lossy());
        assert_eq!(group_a.count, 2);
        assert_eq!(group_a.bytes, 150);
        assert_eq!(group_a.overlays.formats.get("Png"), Some(&2));
        assert_eq!(group_a.overlays.resolutions.get("12x8"), Some(&2));
        assert_eq!(group_a.overlays.cameras.get("Acme Cam1"), Some(&1));
        assert_eq!(group_a.overlays.cameras.get("unknown"), Some(&1));
        assert_eq!(
            group_a.overlays.capture_date_min.as_deref(),
            Some("2024-05-02")
        );
        assert_eq!(
            group_a.overlays.capture_date_max.as_deref(),
            Some("2024-05-06")
        );

        // Overlay axes can be used as groupings on their own.
        let by_format = index.group(GroupAxis::Format);
        assert_eq!(by_format.groups.len(), 1);
        assert_eq!(by_format.groups[0].key, "Png");
        assert_eq!(by_format.groups[0].count, 3);

        let by_res = index.group(GroupAxis::Resolution);
        let res: BTreeMap<_, _> = by_res
            .groups
            .iter()
            .map(|g| (g.key.as_str(), g.count))
            .collect();
        assert_eq!(res, BTreeMap::from([("12x8", 2), ("30x20", 1)]));

        let by_camera = index.group(GroupAxis::Camera);
        let cameras: BTreeMap<_, _> = by_camera
            .groups
            .iter()
            .map(|g| (g.key.as_str(), g.count))
            .collect();
        assert_eq!(
            cameras,
            BTreeMap::from([("Acme Cam1", 2), (GROUP_UNKNOWN, 1)])
        );

        let by_date = index.group(GroupAxis::CaptureDate);
        let dates: BTreeMap<_, _> = by_date
            .groups
            .iter()
            .map(|g| (g.key.as_str(), g.count))
            .collect();
        assert_eq!(
            dates,
            BTreeMap::from([("2024-05-01", 1), ("2024-05-02", 1), ("2024-05-06", 1)])
        );

        // Collections act as virtual tags without touching any file.
        index
            .create_collection("fav", [x.clone(), z.clone()])
            .unwrap();
        let by_tags = index.group(GroupAxis::Tags);
        let tags: BTreeMap<_, _> = by_tags
            .groups
            .iter()
            .map(|g| (g.key.as_str(), g.count))
            .collect();
        assert_eq!(tags, BTreeMap::from([("fav", 2), (GROUP_UNTAGGED, 1)]));
        let by_dir = index.group(GroupAxis::Directory);
        assert_eq!(
            by_dir.groups[0].overlays.tags.get("fav"),
            Some(&1),
            "directory overlay counts tagged members"
        );

        let json = serde_json::to_value(&by_dir).unwrap();
        assert_eq!(json["by"], "directory");
        assert_eq!(json["groups"][0]["key"], dir_a.to_string_lossy().as_ref());

        assert_eq!(GroupAxis::parse("directory"), Some(GroupAxis::Directory));
        assert_eq!(GroupAxis::parse("DATE"), Some(GroupAxis::CaptureDate));
        assert_eq!(GroupAxis::parse("tags"), Some(GroupAxis::Tags));
        assert_eq!(GroupAxis::parse("bogus"), None);
        assert_eq!(GroupAxis::CaptureDate.as_str(), "capture-date");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn collection_export_plan_copies_and_deduplicates_names() {
        let root = temp_dir("export-plan");
        let index_path = root.join("index.jsonl");
        let one = root.join("one");
        let two = root.join("two");
        fs::create_dir_all(&one).unwrap();
        fs::create_dir_all(&two).unwrap();
        let a1 = one.join("a.png");
        let a2 = two.join("a.png");
        let b = two.join("b.png");
        for path in [&a1, &a2, &b] {
            write_png(path, 4, 4);
        }
        let mut index = Index::new(&index_path);
        index.refresh(&scan_options(&root)).unwrap();
        index
            .create_collection("all", [b.clone(), a2.clone(), a1.clone()])
            .unwrap();
        let dest = root.join("export");
        let plan = index.collection_export_plan("all", &dest).unwrap();
        assert_eq!(plan.operations.len(), 3);
        let outs: Vec<String> = plan
            .operations
            .iter()
            .map(|op| {
                assert_eq!(op.op, "copy");
                op.out.clone().unwrap()
            })
            .collect();
        assert_eq!(
            outs,
            vec![
                dest.join("a.png").to_string_lossy().into_owned(),
                dest.join("a-2.png").to_string_lossy().into_owned(),
                dest.join("b.png").to_string_lossy().into_owned(),
            ]
        );
        assert_eq!(
            plan.operations[0].path.as_deref(),
            Some(a1.to_string_lossy().as_ref())
        );
        assert!(matches!(
            index.collection_export_plan("ghost", &dest),
            Err(IndexError::Collection { .. })
        ));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn perceptual_hashes_fill_only_missing_and_support_similar_duplicate_queries() {
        let root = temp_dir("phash");
        let index_path = root.join("index.jsonl");
        // a is a horizontal gradient: a different dHash from the flat images.
        let gradient = image::RgbaImage::from_fn(16, 12, |x, _| {
            let v = (255 - x * 255 / 15) as u8;
            image::Rgba([v, v, v, 255])
        });
        let file = File::create(root.join("a.png")).unwrap();
        PngEncoder::new(file)
            .write_image(gradient.as_raw(), 16, 12, image::ExtendedColorType::Rgba8)
            .unwrap();
        write_png(&root.join("b.png"), 11, 9);
        // c is a byte-identical copy of b: same fingerprint, same hash.
        fs::copy(root.join("b.png"), root.join("c.png")).unwrap();
        // d is unreadable garbage: skipped, not fatal.
        fs::write(root.join("d.png"), b"not a png").unwrap();

        let mut index = Index::new(&index_path);
        index.refresh(&scan_options(&root)).unwrap();
        index.refresh(&scan_options(&root)).unwrap();
        let computed = index.compute_perceptual_hashes(crate::Profile::Default);
        assert_eq!(computed, 3, "only decodable files hash: {computed}");
        index.save().unwrap();

        let b_hash = index
            .get(&root.join("b.png"))
            .unwrap()
            .phash
            .clone()
            .unwrap();
        let c_hash = index
            .get(&root.join("c.png"))
            .unwrap()
            .phash
            .clone()
            .unwrap();
        assert_eq!(b_hash, c_hash, "byte-identical files share the hash");

        // Refresh with unchanged fingerprints keeps stored hashes.
        let mut index = Index::open(&index_path).unwrap();
        index.refresh(&scan_options(&root)).unwrap();
        assert_eq!(
            index.get(&root.join("b.png")).unwrap().phash.as_deref(),
            Some(b_hash.as_str()),
            "unchanged fingerprint must keep its stored hash"
        );
        assert_eq!(index.compute_perceptual_hashes(crate::Profile::Default), 0);

        // find_similar ranks c first (distance 0) and excludes the reference.
        let similar = index.find_similar(&root.join("b.png"), 10);
        assert_eq!(similar[0].0, root.join("c.png"));
        assert_eq!(similar[0].2, 0);
        assert!(
            similar
                .iter()
                .all(|(path, _, _)| path != &root.join("b.png"))
        );
        assert!(
            similar
                .iter()
                .all(|(path, _, _)| path != &root.join("d.png"))
        );

        // find_duplicates clusters the identical pair only.
        let groups = index.find_duplicates(4);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 2);

        // Without hashes for the reference the query is empty, not an error.
        assert!(index.find_similar(&root.join("missing.png"), 5).is_empty());

        // A changed fingerprint invalidates the stored hash.
        write_png(&root.join("b.png"), 20, 14);
        index.refresh(&scan_options(&root)).unwrap();
        assert!(index.get(&root.join("b.png")).unwrap().phash.is_none());
        fs::remove_dir_all(&root).unwrap();
    }
}
