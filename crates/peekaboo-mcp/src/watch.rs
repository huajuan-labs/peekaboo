//! MCP streaming folder watch over stdio (AGENT-19).
//!
//! Uses the MCP `resources/list` (resource template) + `resources/subscribe` +
//! `notifications/resources/updated` surface. No daemon, no network listener,
//! no child processes: the stdio server multiplexes incoming JSON-RPC lines
//! with periodic watch ticks in one event loop, and all stdout writes happen on
//! the main thread so responses and notifications never interleave mid-line.
//!
//! Streaming is opt-in via `--allow-watch-stream`; non-streaming clients keep
//! working unchanged and get a clear structured error if they call subscribe.

#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const WATCH_URI_PREFIX: &str = "peekaboo://watch";
const MIN_INTERVAL_MS: u64 = 10;
const MAX_INTERVAL_MS: u64 = 60_000;
const MAX_EVENTS_CAP: u64 = 1000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const NOTIFICATION_METHOD: &str = "notifications/resources/updated";

/// `resources/list` advertises a single resource template for folder watches.
pub fn resources_list() -> Value {
    json!({
        "resources": [],
        "resourceTemplates": [{
            "uriTemplate": "peekaboo://watch?dir={dir}&interval_ms={interval_ms}&max_events={max_events}&timeout_ms={timeout_ms}",
            "name": "Folder watch event stream",
            "description": "Subscribe to header-only typed image events (created/modified/deleted) for a directory, matching `peekaboo watch`. Requires host --allow-watch-stream; use the read-only `watch_events` tool on non-streaming clients.",
            "mimeType": "application/json"
        }],
        "schema_version": 1
    })
}

struct Subscription {
    uri: String,
    dir: PathBuf,
    interval: Duration,
    max_events: u64,
    deadline: Option<Instant>,
    next_tick: Instant,
    state: peekaboo_core::watch::WatchState,
    emitted: u64,
    done: bool,
}

/// Manages active folder-watch subscriptions for one stdio MCP session.
pub struct WatchManager {
    enabled: bool,
    subscriptions: Vec<Subscription>,
}

impl WatchManager {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            subscriptions: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn active(&self) -> usize {
        self.subscriptions.iter().filter(|s| !s.done).count()
    }

    /// Registers a subscription and returns the acknowledgement payload.
    /// Fails with `streaming_disabled` when the host did not opt in.
    pub fn subscribe(&mut self, uri: &str) -> Result<Value, (i32, String)> {
        if !self.enabled {
            return Err((
                -32000,
                "streaming_disabled: MCP watch subscriptions require the host --allow-watch-stream flag; non-streaming clients should use the read-only watch_events tool".into(),
            ));
        }
        let params = parse_uri(uri).map_err(|msg| (-32602, msg))?;
        let state = peekaboo_core::watch::baseline(&params.dir).map_err(|e| {
            (
                -32602,
                format!("cannot watch '{}': {e}", params.dir.display()),
            )
        })?;
        let existing = state.existing();
        let dir_display = params.dir.display().to_string();
        let now = Instant::now();
        self.subscriptions.push(Subscription {
            uri: uri.to_string(),
            dir: params.dir,
            interval: params.interval,
            max_events: params.max_events,
            deadline: params.timeout_ms.map(|ms| now + Duration::from_millis(ms)),
            next_tick: now + params.interval,
            state,
            emitted: 0,
            done: false,
        });
        Ok(json!({
            "subscribed": true,
            "uri": uri,
            "dir": dir_display,
            "interval_ms": params.interval_ms,
            "max_events": params.max_events,
            "timeout_ms": params.timeout_ms,
            "existing": existing,
            "schema_version": 1,
        }))
    }

    pub fn unsubscribe(&mut self, uri: &str) -> bool {
        let before = self.subscriptions.len();
        self.subscriptions.retain(|sub| sub.uri != uri);
        before != self.subscriptions.len()
    }

    /// Earliest instant the event loop should wake to poll subscriptions.
    pub fn next_tick(&self, now: Instant) -> Option<Instant> {
        self.subscriptions
            .iter()
            .filter(|sub| !sub.done)
            .map(|sub| sub.next_tick.max(now))
            .min()
    }

    /// Polls all due subscriptions and returns zero or more JSON-RPC
    /// notification objects (`notifications/resources/updated`, no `id`).
    pub fn poll_due(&mut self, now: Instant) -> Vec<Value> {
        let mut notifications = Vec::new();
        for sub in &mut self.subscriptions {
            if sub.done || now < sub.next_tick {
                continue;
            }
            sub.next_tick = now + sub.interval;
            for event in peekaboo_core::watch::poll(&sub.dir, &mut sub.state, false) {
                sub.emitted += 1;
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": NOTIFICATION_METHOD,
                    "params": {
                        "uri": sub.uri,
                        "event": event,
                        "schema_version": 1,
                    },
                }));
                if sub.emitted >= sub.max_events {
                    sub.done = true;
                    notifications.push(finished(sub, "max_events"));
                    break;
                }
            }
            if !sub.done && sub.deadline.is_some_and(|deadline| now >= deadline) {
                sub.done = true;
                notifications.push(finished(sub, "timeout"));
            }
        }
        self.subscriptions.retain(|sub| !sub.done);
        notifications
    }
}

fn finished(sub: &Subscription, reason: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": NOTIFICATION_METHOD,
        "params": {
            "uri": sub.uri,
            "done": true,
            "reason": reason,
            "emitted": sub.emitted,
            "schema_version": 1,
        },
    })
}

struct WatchParams {
    dir: PathBuf,
    interval_ms: u64,
    interval: Duration,
    max_events: u64,
    timeout_ms: Option<u64>,
}

fn parse_uri(uri: &str) -> Result<WatchParams, String> {
    let rest = uri
        .strip_prefix(WATCH_URI_PREFIX)
        .ok_or_else(|| format!("watch subscription uri must start with '{WATCH_URI_PREFIX}'"))?;
    let query = rest.strip_prefix('?').unwrap_or("");
    let mut dir: Option<String> = None;
    let mut interval_ms = 200_u64;
    let mut max_events = 100_u64;
    let mut timeout_ms: Option<u64> = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("invalid watch query parameter '{pair}'"))?;
        match key {
            "dir" => dir = Some(percent_decode(value)),
            "interval_ms" => interval_ms = parse_u64(value, "interval_ms")?,
            "max_events" => max_events = parse_u64(value, "max_events")?,
            "timeout_ms" => timeout_ms = Some(parse_u64(value, "timeout_ms")?),
            other => return Err(format!("unknown watch query parameter '{other}'")),
        }
    }
    let dir_str = dir.ok_or("watch subscription uri requires 'dir'")?;
    let dir = PathBuf::from(&dir_str);
    if !dir.is_dir() {
        return Err(format!(
            "watch directory '{}' does not exist",
            dir.display()
        ));
    }
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms) {
        return Err(format!(
            "interval_ms must be {MIN_INTERVAL_MS}..={MAX_INTERVAL_MS}"
        ));
    }
    if !(1..=MAX_EVENTS_CAP).contains(&max_events) {
        return Err(format!("max_events must be 1..={MAX_EVENTS_CAP}"));
    }
    if let Some(ms) = timeout_ms
        && (ms == 0 || ms > MAX_TIMEOUT_MS)
    {
        return Err(format!("timeout_ms must be 1..={MAX_TIMEOUT_MS}"));
    }
    Ok(WatchParams {
        dir,
        interval_ms,
        interval: Duration::from_millis(interval_ms),
        max_events,
        timeout_ms,
    })
}

fn parse_u64(value: &str, key: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("invalid integer for '{key}': '{value}'"))
}

/// Minimal percent-decoding for URI query values (UTF-8 paths).
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes a directory path for a `peekaboo://watch` URI.
#[cfg(test)]
pub fn watch_uri(dir: &Path, interval_ms: u64, max_events: u64, timeout_ms: u64) -> String {
    let encoded: String = dir
        .display()
        .to_string()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!(
        "{WATCH_URI_PREFIX}?dir={encoded}&interval_ms={interval_ms}&max_events={max_events}&timeout_ms={timeout_ms}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-mcp-watch-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn subscribe_requires_opt_in_and_uri_encodes_paths() {
        let dir = temp_dir("uri");
        let spaced = dir.join("with space+plus");
        std::fs::create_dir_all(&spaced).unwrap();
        let uri = watch_uri(&spaced, 20, 3, 1000);
        assert!(uri.contains("with%20space%2Bplus"));
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.dir, spaced);
        assert_eq!(parsed.interval_ms, 20);
        assert_eq!(parsed.max_events, 3);

        let mut manager = WatchManager::new(false);
        let (code, msg) = manager.subscribe(&uri).unwrap_err();
        assert_eq!(code, -32000);
        assert!(msg.contains("streaming_disabled"));
        assert!(msg.contains("--allow-watch-stream"));

        assert!(parse_uri("peekaboo://watch?interval_ms=50").is_err());
        assert!(parse_uri(&watch_uri(&dir.join("definitely-missing-dir"), 20, 3, 1000)).is_err());
        assert!(parse_uri(&watch_uri(&dir, 1, 3, 1000)).is_err());
        assert!(parse_uri(&watch_uri(&dir, 20, 0, 1000)).is_err());
        assert!(parse_uri(&watch_uri(&dir, 20, 3, 0)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn poll_due_emits_typed_events_and_finishes_at_max_events() {
        let dir = temp_dir("poll");
        let uri = watch_uri(&dir, 10, 2, 5000);
        let mut manager = WatchManager::new(true);
        let ack = manager.subscribe(&uri).unwrap();
        assert_eq!(ack["subscribed"], true);
        assert_eq!(ack["existing"], 0);
        assert_eq!(manager.active(), 1);

        write_png(&dir.join("a.png"), 16, 12);
        let now = Instant::now() + Duration::from_millis(20);
        let notes = manager.poll_due(now);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0]["method"], NOTIFICATION_METHOD);
        assert_eq!(notes[0]["params"]["event"]["event_type"], "created");
        assert_eq!(notes[0]["params"]["event"]["image"]["width"], 16);

        write_png(&dir.join("b.png"), 10, 10);
        let notes = manager.poll_due(now + Duration::from_millis(20));
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0]["params"]["event"]["event_type"], "created");
        assert_eq!(notes[1]["params"]["done"], true);
        assert_eq!(notes[1]["params"]["reason"], "max_events");
        assert_eq!(notes[1]["params"]["emitted"], 2);
        assert_eq!(manager.active(), 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn write_png(path: &Path, w: u32, h: u32) {
        // Minimal valid RGB PNG via python3 stdlib (no image dev-dep needed).
        let script = r#"
import struct, sys, zlib
w, h = int(sys.argv[2]), int(sys.argv[3])
def chunk(tag, data):
    body = tag + data
    return struct.pack('>I', len(data)) + body + struct.pack('>I', zlib.crc32(body) & 0xffffffff)
raw = b''.join(b'\x00' + bytes([1,2,3]) * w for _ in range(h))
png = (b'\x89PNG\r\n\x1a\n'
       + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0))
       + chunk(b'IDAT', zlib.compress(raw))
       + chunk(b'IEND', b''))
open(sys.argv[1], 'wb').write(png)
"#;
        let out = std::process::Command::new("python3")
            .args([
                "-c",
                script,
                &path.display().to_string(),
                &w.to_string(),
                &h.to_string(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
