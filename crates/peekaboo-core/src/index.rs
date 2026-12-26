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
//!   Content hashes are never computed.
//! - **Explicit foreground command only.** No watcher, no daemon, no network.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scan::{L1Entry, LayeredScan, ScanEntry, ScanError, ScanOptions, ScanReport, ScanStats};

/// Schema version of the on-disk JSONL index.
pub const INDEX_SCHEMA_VERSION: u32 = 1;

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
}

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
}

impl IndexError {
    /// Stable machine-readable code for the CLI error contract.
    pub fn code(&self) -> &'static str {
        match self {
            IndexError::Io { .. } => "io_error",
            IndexError::Corrupt { .. } => "invalid_argument",
            IndexError::Scan(err) => err.code(),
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
}

impl Index {
    /// Creates an empty index bound to `path` without touching the filesystem.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            roots: Vec::new(),
            records: BTreeMap::new(),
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
                    tombstone: false,
                },
            );
        }
        for record in self.records.values_mut() {
            if !seen.contains(&record.path) && !record.tombstone {
                record.tombstone = true;
                record.l1 = None;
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
}
