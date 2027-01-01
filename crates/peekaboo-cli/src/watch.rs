//! Read-only folder watcher for screenshot-to-agent pipelines.
//!
//! Polls a directory in the foreground, emits newline-delimited JSON events and
//! flushes stdout after every line. No background threads, child processes or
//! daemons: on SIGINT/SIGTERM (or `--max-events` / `--timeout`) the process exits
//! immediately with clean stdout.
//!
//! Typed events (AGENT-08): every `image` event additionally carries
//! `event_type` (`created` / `modified` / `deleted`), a stream-unique `event_id`
//! and `timestamp` / `timestamp_ms`, while keeping `event: "image"` and the
//! header-only `image` object so existing consumers remain compatible.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::{SCHEMA_VERSION, collect_images};

/// Per-path snapshot: `(size, mtime_ns, last known header-only ImageInfo)`.
type Snapshot = BTreeMap<PathBuf, (u64, u64, peekaboo_core::ImageInfo)>;

/// Emits a `ready` event with the baseline file count, then polls for typed
/// image events.
pub fn watch(
    dir: &Path,
    interval_ms: u64,
    once: bool,
    max_events: Option<u64>,
    timeout_ms: Option<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    watch_to(dir, interval_ms, once, max_events, timeout_ms, &mut out)
}

/// Testable core of [`watch`] writing events to `out`.
pub(crate) fn watch_to<W: Write>(
    dir: &Path,
    interval_ms: u64,
    once: bool,
    max_events: Option<u64>,
    timeout_ms: Option<u64>,
    out: &mut W,
) -> Result<(), Box<dyn std::error::Error>> {
    let interval = Duration::from_millis(interval_ms.max(10));
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut seq = 0_u64;

    let mut state: Snapshot = if once {
        Snapshot::new()
    } else {
        snapshot_from_infos(collect_images(dir)?)?
    };
    if !once {
        emit(
            out,
            &json!({
                "event": "ready",
                "dir": dir.display().to_string(),
                "existing": state.len(),
                "schema_version": SCHEMA_VERSION,
            }),
        )?;
    }

    let mut emitted = 0_u64;
    loop {
        let (events, next) = diff_snapshot(dir, &state, once);
        for (event_type, info) in events {
            seq += 1;
            emitted += 1;
            let ts_ms = unix_ms_now();
            emit(
                out,
                &json!({
                    "event": "image",
                    "event_type": event_type,
                    "event_id": event_id(&info.path, seq),
                    "timestamp": format_rfc3339_ms(ts_ms),
                    "timestamp_ms": ts_ms,
                    "image": info,
                    "schema_version": SCHEMA_VERSION,
                }),
            )?;
            if max_events.is_some_and(|n| emitted >= n) {
                return Ok(());
            }
        }
        state = next;
        if once || deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(());
        }
        // Sleep for the poll interval, but never past the remaining timeout
        // budget so --timeout stays tight and the loop never busy-spins.
        let sleep_for = match deadline {
            Some(d) => d.saturating_duration_since(Instant::now()).min(interval),
            None => interval,
        };
        if sleep_for.is_zero() {
            return Ok(());
        }
        thread::sleep(sleep_for);
    }
}

/// Builds the initial snapshot (reads headers once for baseline files).
fn snapshot_from_infos(
    infos: Vec<peekaboo_core::ImageInfo>,
) -> Result<Snapshot, Box<dyn std::error::Error>> {
    let mut map = Snapshot::new();
    for info in infos {
        let path = PathBuf::from(&info.path);
        if let Ok(meta) = std::fs::metadata(&path) {
            map.insert(path, (meta.len(), mtime_ns(&meta), info));
        }
    }
    Ok(map)
}

/// Scans directory entries and compares `(size, mtime_ns)` fingerprints against
/// `state`.
///
/// Unchanged files only cost one directory-entry `stat`: their header is never
/// reopened. Files whose header cannot be read (e.g. still being written) are
/// skipped this tick; previously known entries are retained so an in-place
/// atomic replace never produces a spurious `deleted` event.
fn diff_snapshot(
    dir: &Path,
    state: &Snapshot,
    emit_created_for_all: bool,
) -> (Vec<(&'static str, peekaboo_core::ImageInfo)>, Snapshot) {
    let mut candidates: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|e| (e.path(), e)))
            .filter(|(p, _)| {
                p.is_file()
                    && !p
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(peekaboo_core::batch::is_staging_name)
            })
            .map(|(p, _)| p)
            .collect(),
        Err(_) => return (Vec::new(), state.clone()),
    };
    candidates.sort_by(|a, b| peekaboo_core::natural_path_compare(a, b));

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
        match peekaboo_core::inspect(&key_path) {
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

fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Stream-unique, deterministic event id: `<fnv1a(path)>-<sequence>`.
fn event_id(path: &str, seq: u64) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}-{seq:06}")
}

/// Formats Unix epoch milliseconds as an RFC 3339 UTC timestamp (no time crate
/// dependency; Howard Hinnant's civil-from-days algorithm).
pub(crate) fn format_rfc3339_ms(ms: u64) -> String {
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

fn emit(out: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    writeln!(out, "{value}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-watch-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path, w: u32, h: u32) {
        image::RgbImage::from_fn(w, h, |_, _| image::Rgb([1, 2, 3]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn rfc3339_and_event_id_are_deterministic() {
        assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_ms(1_704_067_200_000),
            "2024-01-01T00:00:00.000Z"
        );
        assert_eq!(event_id("/a.png", 1), event_id("/a.png", 1));
        assert_ne!(event_id("/a.png", 1), event_id("/a.png", 2));
        assert_ne!(event_id("/a.png", 1), event_id("/b.png", 1));
    }

    #[test]
    fn diff_snapshot_emits_created_modified_deleted_in_order() {
        let dir = temp_dir("diff");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        write_png(&a, 16, 12);
        let baseline = snapshot_from_infos(collect_images(&dir).unwrap()).unwrap();

        // Modify a (larger bytes -> different fingerprint) and add b.
        write_png(&a, 32, 24);
        write_png(&b, 8, 8);
        let (events, state1) = diff_snapshot(&dir, &baseline, false);
        assert_eq!(events.len(), 2);
        // Events within one tick follow natural path order (a.png then b.png).
        assert_eq!(events[0].0, "modified");
        assert_eq!(events[0].1.path, a.display().to_string());
        assert_eq!(events[0].1.width, 32);
        assert_eq!(events[1].0, "created");
        assert_eq!(events[1].1.path, b.display().to_string());

        // Second poll with no changes emits nothing (no polling storm).
        let (none, state2) = diff_snapshot(&dir, &state1, false);
        assert!(none.is_empty());
        assert_eq!(state2.len(), 2);

        // Delete a: emits deleted carrying the last known header-only info.
        std::fs::remove_file(&a).unwrap();
        let (deleted, _) = diff_snapshot(&dir, &state2, false);
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].0, "deleted");
        assert_eq!(deleted[0].1.path, a.display().to_string());
        assert_eq!(deleted[0].1.width, 32);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn once_emits_created_events_with_typed_fields_and_respects_max_events() {
        let dir = temp_dir("once");
        write_png(&dir.join("a.png"), 16, 12);
        write_png(&dir.join("b.png"), 10, 10);
        let mut buf = Vec::new();
        watch_to(&dir, 10, true, Some(1), Some(1000), &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["event"], "image");
        assert_eq!(lines[0]["event_type"], "created");
        assert_eq!(lines[0]["schema_version"], 1);
        assert!(lines[0]["event_id"].is_string());
        assert!(lines[0]["timestamp"].is_string());
        assert_eq!(lines[0]["image"]["width"], 16);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
