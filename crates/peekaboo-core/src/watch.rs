//! Shared header-only folder watch state machine (AGENT-08 / AGENT-19).
//!
//! Polls a directory comparing `(size, mtime_ns)` fingerprints against the
//! previous snapshot. Unchanged files cost one `stat` and never reopen their
//! headers. Files whose header cannot be read (still being written) are retried
//! on the next tick instead of producing a false `deleted` event.
//!
//! Events are header-only JSON objects with typed `event_type`
//! (`created` / `modified` / `deleted`), a deterministic stream-unique
//! `event_id`, RFC 3339 `timestamp` and `timestamp_ms`, while keeping
//! `event: "image"` and `schema_version: 1` for backward compatibility.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

pub const SCHEMA_VERSION: u32 = 1;

/// `(size, mtime_ns, last known header-only ImageInfo)` per path.
type Snapshot = BTreeMap<PathBuf, (u64, u64, crate::ImageInfo)>;

/// Watch cursor shared by the CLI `watch` command and MCP streaming watch.
#[derive(Debug, Clone)]
pub struct WatchState {
    snapshot: Snapshot,
    seq: u64,
}

impl WatchState {
    /// Creates a state that establishes a baseline on the first poll unless
    /// `emit_created_for_all` is true (`peekaboo watch --once`).
    pub fn new() -> Self {
        Self {
            snapshot: Snapshot::new(),
            seq: 0,
        }
    }

    pub fn existing(&self) -> usize {
        self.snapshot.len()
    }
}

impl Default for WatchState {
    fn default() -> Self {
        Self::new()
    }
}

/// Lists decodable image files in a directory in natural path order using
/// header-only inspection (never a full pixel decode).
pub fn collect_images(dir: &Path) -> Result<Vec<crate::ImageInfo>, Box<dyn Error>> {
    let entries = std::fs::read_dir(dir)?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            !p.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(crate::batch::is_staging_name)
        })
        .collect();
    paths.sort_by(|a, b| crate::natural_path_compare(a, b));
    Ok(paths
        .iter()
        .filter_map(|p| crate::inspect(p).ok())
        .collect())
}

/// Establishes the baseline snapshot from [`collect_images`] for a directory.
pub fn baseline(dir: &Path) -> Result<WatchState, Box<dyn Error>> {
    let mut state = WatchState::new();
    state.snapshot = snapshot_from_infos(collect_images(dir)?)?;
    Ok(state)
}

fn snapshot_from_infos(infos: Vec<crate::ImageInfo>) -> Result<Snapshot, Box<dyn Error>> {
    let mut map = Snapshot::new();
    for info in infos {
        let path = PathBuf::from(&info.path);
        if let Ok(meta) = std::fs::metadata(&path) {
            map.insert(path, (meta.len(), mtime_ns(&meta), info));
        }
    }
    Ok(map)
}

/// Polls `dir` once and returns the typed image events in natural path order,
/// advancing `state`. Returns an empty vector when nothing changed.
pub fn poll(dir: &Path, state: &mut WatchState, emit_created_for_all: bool) -> Vec<Value> {
    let (events, next) = diff_snapshot(dir, &state.snapshot, emit_created_for_all);
    state.snapshot = next;
    events
        .into_iter()
        .map(|(event_type, info)| {
            state.seq += 1;
            event_value(event_type, &info, state.seq)
        })
        .collect()
}

fn diff_snapshot(
    dir: &Path,
    state: &Snapshot,
    emit_created_for_all: bool,
) -> (Vec<(&'static str, crate::ImageInfo)>, Snapshot) {
    let mut candidates: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && !p
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(crate::batch::is_staging_name)
            })
            .collect(),
        Err(_) => return (Vec::new(), state.clone()),
    };
    candidates.sort_by(|a, b| crate::natural_path_compare(a, b));

    let mut events = Vec::new();
    let mut next = Snapshot::new();
    for path in candidates {
        let key_path = path.clone();
        let meta = match std::fs::metadata(&key_path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let fingerprint = (meta.len(), mtime_ns(&meta));
        if !emit_created_for_all
            && let Some((size, mtime, cached)) = state.get(&key_path)
            && *size == fingerprint.0
            && *mtime == fingerprint.1
        {
            next.insert(key_path, (fingerprint.0, fingerprint.1, cached.clone()));
            continue;
        }
        match crate::inspect(&key_path) {
            Ok(info) => {
                let event_type = if state.contains_key(&key_path) {
                    "modified"
                } else {
                    "created"
                };
                next.insert(key_path, (fingerprint.0, fingerprint.1, info.clone()));
                events.push((event_type, info));
            }
            Err(_) => {
                // Unreadable / partially written header: keep previous state so
                // we retry next tick without emitting a false deletion.
                if let Some(prev) = state.get(&key_path) {
                    next.insert(key_path, prev.clone());
                }
            }
        }
    }

    for (path, (_, _, cached)) in state {
        if !next.contains_key(path) {
            events.push(("deleted", cached.clone()));
        }
    }
    (events, next)
}

/// Builds the wire JSON event for one typed change.
pub fn event_value(event_type: &str, info: &crate::ImageInfo, seq: u64) -> Value {
    let ts_ms = unix_ms_now();
    json!({
        "event": "image",
        "event_type": event_type,
        "event_id": event_id(&info.path, seq),
        "timestamp": format_rfc3339_ms(ts_ms),
        "timestamp_ms": ts_ms,
        "image": info,
        "schema_version": SCHEMA_VERSION,
    })
}

/// Stream-unique, deterministic event id: `<fnv1a(path)>-<sequence>`.
pub fn event_id(path: &str, seq: u64) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}-{seq:06}")
}

fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Formats Unix epoch milliseconds as an RFC 3339 UTC timestamp (no time crate
/// dependency; Howard Hinnant's civil-from-days algorithm).
pub fn format_rfc3339_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = (secs / 86_400) as i64;
    let day_secs = secs % 86_400;
    let hh = day_secs / 3600;
    let mm = (day_secs % 3600) / 60;
    let ss = day_secs % 60;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{millis:03}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_and_event_id_are_stable() {
        assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_ms(1_798_770_600_123),
            "2027-01-01T02:30:00.123Z"
        );
        assert_eq!(event_id("/a/b.png", 1), event_id("/a/b.png", 1));
        assert_ne!(event_id("/a/b.png", 1), event_id("/a/b.png", 2));
        assert_ne!(event_id("/a/b.png", 1), event_id("/a/c.png", 1));
    }
}
