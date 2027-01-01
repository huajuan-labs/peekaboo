//! AGENT-19: MCP streaming folder watch over stdio.
//!
//! Verifies `resources/list` + `resources/subscribe` +
//! `notifications/resources/updated` with bounded `--max-events` / `--timeout`
//! semantics and header-only event metadata, while non-streaming clients keep
//! working unchanged and receive a clear structured error on subscribe.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-mcp-watch-{tag}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_png(path: &std::path::Path, w: u32, h: u32) {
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
    let out = Command::new("python3")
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

fn watch_uri(dir: &std::path::Path, interval_ms: u64, max_events: u64, timeout_ms: u64) -> String {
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
        "peekaboo://watch?dir={encoded}&interval_ms={interval_ms}&max_events={max_events}&timeout_ms={timeout_ms}"
    )
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn start(streaming: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_peekaboo-mcp"));
        if streaming {
            command.arg("--allow-watch-stream");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send(&mut self, value: &Value) {
        serde_json::to_writer(&mut self.stdin, value).unwrap();
        self.stdin.write_all(b"\n").unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert!(
            self.stdout.read_line(&mut line).unwrap() > 0,
            "mcp server closed stdout unexpectedly"
        );
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad JSON '{line}': {e}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        loop {
            let v = self.read();
            if v["id"] == id {
                return v;
            }
        }
    }

    fn finish(mut self) {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "mcp server exited with {status}");
    }
}

#[test]
fn non_streaming_clients_get_structured_error_and_watch_events_tool() {
    let dir = temp_dir("nostream");
    let mut client = Client::start(false);
    let list = client.request("resources/list", json!({}));
    assert!(list["error"].is_null(), "{list}");
    let templates = list["result"]["resourceTemplates"].as_array().unwrap();
    assert_eq!(templates.len(), 1);
    assert!(
        templates[0]["uriTemplate"]
            .as_str()
            .unwrap()
            .contains("peekaboo://watch")
    );

    let uri = watch_uri(&dir, 20, 2, 1000);
    let sub = client.request("resources/subscribe", json!({ "uri": uri }));
    assert_eq!(sub["error"]["code"], -32000, "{sub}");
    assert!(
        sub["error"]["message"]
            .as_str()
            .unwrap()
            .contains("streaming_disabled"),
        "{sub}"
    );

    // Non-streaming fallback returns the same typed events, bounded by max_events.
    write_png(&dir.join("a.png"), 16, 12);
    write_png(&dir.join("b.png"), 10, 10);
    let r = client.request(
        "tools/call",
        json!({
            "name": "watch_events",
            "arguments": { "dir": dir, "once": true, "max_events": 2 }
        }),
    );
    assert!(r["error"].is_null(), "{r}");
    assert_eq!(r["result"]["is_error"], false, "{r}");
    let payload: Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["events"].as_array().unwrap().len(), 2);
    assert_eq!(payload["events"][0]["event_type"], "created");
    assert_eq!(payload["events"][0]["schema_version"], 1);
    assert_eq!(payload["events"][0]["image"]["width"], 16);
    assert!(payload["events"][0]["event_id"].is_string());
    assert!(
        payload["events"][0]["timestamp"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );

    // Standard request/response clients still work unchanged.
    let ping = client.request("ping", json!({}));
    assert!(ping["error"].is_null(), "{ping}");
    client.finish();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn streaming_subscribe_pushes_typed_notifications_and_respects_stdio_requests() {
    let dir = temp_dir("stream");
    let mut client = Client::start(true);
    let uri = watch_uri(&dir, 20, 2, 5000);
    let ack = client.request("resources/subscribe", json!({ "uri": uri }));
    assert!(ack["error"].is_null(), "{ack}");
    assert_eq!(ack["result"]["subscribed"], true);
    assert_eq!(ack["result"]["existing"], 0);

    write_png(&dir.join("a.png"), 16, 12);
    let first = client.read();
    assert_eq!(
        first["method"], "notifications/resources/updated",
        "{first}"
    );
    assert_eq!(first["params"]["uri"], uri);
    assert_eq!(first["params"]["event"]["event_type"], "created");
    assert_eq!(first["params"]["event"]["image"]["width"], 16);
    assert_eq!(first["params"]["event"]["image"]["height"], 12);
    assert!(
        first.get("id").is_none(),
        "notifications must not carry an id"
    );

    // Delete the file: second event plus a bounded completion notification.
    std::fs::remove_file(dir.join("a.png")).unwrap();
    let second = client.read();
    assert_eq!(
        second["params"]["event"]["event_type"], "deleted",
        "{second}"
    );
    assert_eq!(second["params"]["event"]["image"]["width"], 16);
    let done = client.read();
    assert_eq!(done["params"]["done"], true, "{done}");
    assert_eq!(done["params"]["reason"], "max_events");
    assert_eq!(done["params"]["emitted"], 2);

    // An ordinary request still receives its own response after streaming.
    let ping = client.request("ping", json!({}));
    assert!(ping["error"].is_null(), "{ping}");
    let unsub = client.request("resources/unsubscribe", json!({ "uri": uri }));
    assert_eq!(unsub["result"]["unsubscribed"], false, "already finished");
    client.finish();
    std::fs::remove_dir_all(&dir).unwrap();
}
