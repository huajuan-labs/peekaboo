//! Read-only folder watcher for screenshot-to-agent pipelines.
//!
//! Polls a directory in the foreground, emits newline-delimited JSON events and
//! flushes stdout after every line. No background threads, child processes or
//! daemons: on SIGINT/SIGTERM (or `--max-events` / `--timeout`) the process exits
//! immediately with clean stdout. The shared state machine lives in
//! `peekaboo_core::watch` so MCP streaming watch has identical semantics.

use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::SCHEMA_VERSION;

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
    let mut state = if once {
        peekaboo_core::watch::WatchState::new()
    } else {
        peekaboo_core::watch::baseline(dir)?
    };
    if !once {
        emit(
            out,
            &json!({
                "event": "ready",
                "dir": dir.display().to_string(),
                "existing": state.existing(),
                "schema_version": SCHEMA_VERSION,
            }),
        )?;
    }

    let mut emitted = 0_u64;
    loop {
        for event in peekaboo_core::watch::poll(dir, &mut state, once) {
            emitted += 1;
            emit(out, &event)?;
            if max_events.is_some_and(|n| emitted >= n) {
                return Ok(());
            }
        }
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

fn emit(out: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    writeln!(out, "{value}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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
    fn poll_emits_created_modified_deleted_in_order() {
        let dir = temp_dir("diff");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        write_png(&a, 16, 12);
        let mut state = peekaboo_core::watch::baseline(&dir).unwrap();

        // Modify a (larger bytes -> different fingerprint) and add b.
        write_png(&a, 32, 24);
        write_png(&b, 8, 8);
        let events = peekaboo_core::watch::poll(&dir, &mut state, false);
        assert_eq!(events.len(), 2);
        // Events within one tick follow natural path order (a.png then b.png).
        assert_eq!(events[0]["event_type"], "modified");
        assert_eq!(events[0]["image"]["path"], a.display().to_string());
        assert_eq!(events[0]["image"]["width"], 32);
        assert_eq!(events[1]["event_type"], "created");
        assert_eq!(events[1]["image"]["path"], b.display().to_string());

        // Second poll with no changes emits nothing (no polling storm).
        assert!(peekaboo_core::watch::poll(&dir, &mut state, false).is_empty());

        // Delete a: emits deleted carrying the last known header-only info.
        std::fs::remove_file(&a).unwrap();
        let deleted = peekaboo_core::watch::poll(&dir, &mut state, false);
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0]["event_type"], "deleted");
        assert_eq!(deleted[0]["image"]["path"], a.display().to_string());
        assert_eq!(deleted[0]["image"]["width"], 32);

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
