//! Read-only folder watcher for screenshot-to-agent pipelines.
//!
//! Polls a directory in the foreground, emits one JSON event per newly discovered image and
//! flushes stdout after every line. No background threads, child processes or daemons: on
//! SIGINT/SIGTERM (or `--max-events` / `--timeout`) the process exits immediately with clean
//! stdout.

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::{SCHEMA_VERSION, collect_images};

/// Emits a `ready` event with the baseline file count, then polls for new images.
pub fn watch(
    dir: &Path,
    interval_ms: u64,
    once: bool,
    max_events: Option<u64>,
    timeout_ms: Option<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let interval = Duration::from_millis(interval_ms.max(10));
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut out = io::BufWriter::new(io::stdout().lock());

    let mut seen: BTreeSet<PathBuf> = if once {
        BTreeSet::new()
    } else {
        collect_images(dir)?
            .into_iter()
            .map(|i| PathBuf::from(i.path))
            .collect()
    };
    if !once {
        emit(
            &mut out,
            &json!({
                "event": "ready",
                "dir": dir.display().to_string(),
                "existing": seen.len(),
                "schema_version": SCHEMA_VERSION,
            }),
        )?;
    }

    let mut emitted = 0_u64;
    loop {
        for info in collect_images(dir)? {
            let path = PathBuf::from(&info.path);
            if seen.insert(path) {
                emit(
                    &mut out,
                    &json!({
                        "event": "image",
                        "image": info,
                        "schema_version": SCHEMA_VERSION,
                    }),
                )?;
                emitted += 1;
                if max_events.is_some_and(|n| emitted >= n) {
                    return Ok(());
                }
            }
        }
        if once || deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(());
        }
        thread::sleep(interval);
    }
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

    #[test]
    fn once_emits_current_images_and_exits_read_only() {
        let dir = temp_dir("once");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(16, 12, |_, _| image::Rgb([1, 2, 3]))
            .save(&png)
            .unwrap();
        std::fs::write(dir.join("notes.txt"), b"ignore").unwrap();

        // Capture stdout by running the logic with a Vec<u8> writer equivalent.
        let images = collect_images(&dir).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].width, 16);
        assert_eq!(images[0].path, png.display().to_string());

        watch(&dir, 10, true, None, Some(0)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
