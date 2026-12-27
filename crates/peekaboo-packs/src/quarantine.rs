//! Persistent crash-loop quarantine for optional sidecar packs (M4-06).
//!
//! A sidecar that crashes [`CRASH_THRESHOLD`] times within [`CRASH_WINDOW_SECS`]
//! (five minutes) is quarantined: [`crate::PackStore::resolve`] and
//! [`crate::PackSupervisor::call`] refuse to launch it until an explicit
//! `peekaboo pack reset <name>` clears the record. State lives in
//! `<pack store root>/quarantine/<name>.json` so the CLI, the GUI and the MCP server
//! (which never links this crate) can all read the same state. Nothing here downloads,
//! installs or deletes pack files.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::manifest::validate_name;

/// Directory under the pack store root that holds per-pack quarantine records.
pub const QUARANTINE_DIR: &str = "quarantine";
/// Crashes older than this many seconds are ignored when counting a crash loop.
pub const CRASH_WINDOW_SECS: u64 = 300;
/// Number of crashes inside [`CRASH_WINDOW_SECS`] that quarantines a pack.
pub const CRASH_THRESHOLD: usize = 3;
/// Schema version of a quarantine record file.
pub const QUARANTINE_SCHEMA_VERSION: u32 = 1;

fn schema_version_one() -> u32 {
    QUARANTINE_SCHEMA_VERSION
}

/// Persisted crash history / quarantine flag for one pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineRecord {
    #[serde(default = "schema_version_one")]
    pub schema_version: u32,
    pub name: String,
    /// Unix seconds of crashes inside the current window (pruned on every write).
    #[serde(default)]
    pub crashes: Vec<u64>,
    #[serde(default)]
    pub quarantined: bool,
    /// Human-readable reason shown by `pack status` and launch errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub updated_secs: u64,
}

/// Result of recording one crash for a pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CrashOutcome {
    pub name: String,
    /// Crashes inside the five-minute window including the one just recorded.
    pub crashes_in_window: usize,
    pub quarantined: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Per-pack quarantine records under `<store root>/quarantine/`.
#[derive(Debug, Clone)]
pub struct QuarantineStore {
    dir: PathBuf,
}

impl QuarantineStore {
    /// Creates a handle for `store_root` without touching the filesystem.
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(QUARANTINE_DIR),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of the quarantine record for `name` (validated pack name).
    pub fn path(&self, name: &str) -> Result<PathBuf, String> {
        validate_name(name)?;
        Ok(self.dir.join(format!("{name}.json")))
    }

    /// Reads the record for `name`; `None` when the pack has never crashed.
    pub fn record(&self, name: &str) -> Result<Option<QuarantineRecord>, String> {
        let path = self.path(name)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|err| format!("invalid quarantine record '{}': {err}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!(
                "cannot read quarantine record '{}': {err}",
                path.display()
            )),
        }
    }

    /// Reason string when `name` is currently quarantined, otherwise `None`.
    pub fn quarantine_reason(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self
            .record(name)?
            .filter(|record| record.quarantined)
            .map(|record| {
                record
                    .reason
                    .unwrap_or_else(|| default_reason(&record.name, record.crashes.len()))
            }))
    }

    /// Records one crash at `now_secs` (Unix seconds). Crashes older than the
    /// five-minute window are pruned first; reaching [`CRASH_THRESHOLD`] sets the
    /// quarantine flag. Writes the record atomically.
    pub fn record_crash(&self, name: &str, now_secs: u64) -> Result<CrashOutcome, String> {
        validate_name(name)?;
        let mut record = self.record(name)?.unwrap_or_else(|| QuarantineRecord {
            schema_version: QUARANTINE_SCHEMA_VERSION,
            name: name.to_string(),
            crashes: Vec::new(),
            quarantined: false,
            reason: None,
            updated_secs: 0,
        });
        let cutoff = now_secs.saturating_sub(CRASH_WINDOW_SECS);
        record
            .crashes
            .retain(|stamp| *stamp > cutoff && *stamp <= now_secs);
        record.crashes.push(now_secs);
        let crashes_in_window = record.crashes.len();
        if crashes_in_window >= CRASH_THRESHOLD {
            record.quarantined = true;
            record.reason = Some(default_reason(name, crashes_in_window));
        }
        record.updated_secs = now_secs;
        self.write(&record)?;
        Ok(CrashOutcome {
            name: name.to_string(),
            crashes_in_window,
            quarantined: record.quarantined,
            reason: record.reason,
        })
    }

    /// Clears the crash history and quarantine flag for `name`. Returns whether a
    /// record existed. Never touches installed pack files or the manifest.
    pub fn reset(&self, name: &str) -> Result<bool, String> {
        let path = self.path(name)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!(
                "cannot reset quarantine record '{}': {err}",
                path.display()
            )),
        }
    }

    /// All existing quarantine records keyed by pack name (for status output).
    pub fn all(&self) -> Result<Vec<QuarantineRecord>, String> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(format!(
                    "cannot read quarantine directory '{}': {err}",
                    self.dir.display()
                ));
            }
        };
        let mut records = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(_) => continue,
            };
            if let Ok(record) = serde_json::from_str::<QuarantineRecord>(&text) {
                records.push(record);
            }
        }
        records.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(records)
    }

    fn write(&self, record: &QuarantineRecord) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|err| {
            format!(
                "cannot create quarantine directory '{}': {err}",
                self.dir.display()
            )
        })?;
        let path = self.path(&record.name)?;
        let tmp = self
            .dir
            .join(format!(".{}.{}.tmp", record.name, std::process::id()));
        let json = serde_json::to_string_pretty(record)
            .map_err(|err| format!("cannot encode quarantine record: {err}"))?;
        std::fs::write(&tmp, json)
            .map_err(|err| format!("cannot write quarantine record '{}': {err}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            format!(
                "cannot install quarantine record '{}': {err}",
                path.display()
            )
        })
    }
}

/// Current Unix time in seconds (0 when the clock is before the epoch).
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Default quarantine reason; includes the reset command an operator must run.
pub fn default_reason(name: &str, crashes: usize) -> String {
    format!(
        "sidecar '{name}' crashed {crashes} times within {CRASH_WINDOW_SECS} seconds; run `peekaboo pack reset {name}` to allow launching it again"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-quarantine-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn three_crashes_within_five_minutes_quarantine_until_reset() {
        let root = temp_root("loop");
        let store = QuarantineStore::new(&root);
        assert_eq!(store.quarantine_reason("ocr").unwrap(), None);
        assert!(!store.reset("ocr").unwrap());

        let first = store.record_crash("ocr", 1_000).unwrap();
        assert_eq!(first.crashes_in_window, 1);
        assert!(!first.quarantined);
        let second = store.record_crash("ocr", 1_060).unwrap();
        assert_eq!(second.crashes_in_window, 2);
        assert!(!second.quarantined);
        assert_eq!(store.quarantine_reason("ocr").unwrap(), None);

        let third = store.record_crash("ocr", 1_299).unwrap();
        assert_eq!(third.crashes_in_window, 3);
        assert!(third.quarantined);
        let reason = store.quarantine_reason("ocr").unwrap().unwrap();
        assert!(reason.contains("3 times") && reason.contains("peekaboo pack reset ocr"));

        // Persisted on disk in the shared JSON format.
        let path = store.path("ocr").unwrap();
        assert_eq!(path, root.join("quarantine").join("ocr.json"));
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["schema_version"], 1);
        assert_eq!(raw["quarantined"], true);
        assert_eq!(raw["crashes"].as_array().unwrap().len(), 3);

        let records = store.all().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "ocr");

        assert!(store.reset("ocr").unwrap());
        assert!(!store.reset("ocr").unwrap());
        assert_eq!(store.quarantine_reason("ocr").unwrap(), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn crashes_outside_the_window_do_not_accumulate() {
        let root = temp_root("window");
        let store = QuarantineStore::new(&root);
        store.record_crash("ocr", 1_000).unwrap();
        store.record_crash("ocr", 1_100).unwrap();
        // 1_301 drops the crash at 1_000 (cutoff 1_001), leaving two inside the window.
        let outcome = store.record_crash("ocr", 1_301).unwrap();
        assert_eq!(outcome.crashes_in_window, 2);
        assert!(!outcome.quarantined);
        assert_eq!(store.quarantine_reason("ocr").unwrap(), None);

        // Separate packs keep separate records.
        store.record_crash("codec", 1_301).unwrap();
        assert!(store.record("codec").unwrap().is_some());
        assert!(store.record("ocr").unwrap().is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn invalid_names_are_rejected_and_corrupt_records_surface() {
        let root = temp_root("invalid");
        let store = QuarantineStore::new(&root);
        assert!(store.record_crash("../evil", 1).is_err());
        assert!(store.path("OCR").is_err());
        std::fs::create_dir_all(store.dir()).unwrap();
        std::fs::write(store.dir().join("ocr.json"), "{not json").unwrap();
        assert!(store.record("ocr").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
