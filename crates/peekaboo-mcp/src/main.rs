//! MCP stdio server: thin JSON-RPC 2.0 adapter over `peekaboo-core`.
//!
//! One request per line on stdin, one response per line on stdout, flushed immediately. No
//! threads, no background processes, no network; long operations fail fast.

use std::io::{self, BufRead, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod watch;

use peekaboo_mcp::ocr::Sidecars;
use peekaboo_mcp::protocol::{
    INVALID_PARAMS, INVALID_REQUEST, JSONRPC_VERSION, MCP_PROTOCOL_VERSION, METHOD_NOT_FOUND,
    PARSE_ERROR, Request, Response, ToolResult,
};
use peekaboo_mcp::tools::{ImageContentLimits, Permissions, call, tools_list_for_permissions};
use serde_json::{Value, json};

const SERVER_NAME: &str = "peekaboo-mcp";

/// Handle one parsed JSON-RPC request. Returns `None` for notifications (no `id`).
fn dispatch(
    request: Request,
    permissions: &Permissions,
    sidecars: &Sidecars,
    watch_manager: &mut watch::WatchManager,
) -> Option<Response> {
    let id = request.id.clone().unwrap_or(Value::Null);
    if request.jsonrpc != JSONRPC_VERSION {
        return Some(Response::err(
            id,
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }
    let is_notification = request.id.is_none();
    let params = request.params.unwrap_or(Value::Null);

    let response = match request.method.as_str() {
        "initialize" => {
            let client_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(MCP_PROTOCOL_VERSION);
            let version = if client_version == MCP_PROTOCOL_VERSION {
                client_version
            } else {
                MCP_PROTOCOL_VERSION
            };
            Response::ok(
                id.clone(),
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                }),
            )
        }
        "notifications/initialized" | "notifications/cancelled" => return None,
        "ping" => Response::ok(id.clone(), json!({})),
        "tools/list" => Response::ok(id.clone(), tools_list_for_permissions(permissions)),
        "resources/list" => Response::ok(id.clone(), watch::resources_list()),
        "resources/subscribe" => match params.get("uri").and_then(Value::as_str) {
            Some(uri) => match watch_manager.subscribe(uri) {
                Ok(payload) => Response::ok(id.clone(), payload),
                Err((code, message)) => Response::err(id.clone(), code, message),
            },
            None => Response::err(
                id.clone(),
                INVALID_PARAMS,
                "missing 'uri' in resources/subscribe",
            ),
        },
        "resources/unsubscribe" => match params.get("uri").and_then(Value::as_str) {
            Some(uri) => {
                let unsubscribed = watch_manager.unsubscribe(uri);
                Response::ok(
                    id.clone(),
                    json!({ "unsubscribed": unsubscribed, "uri": uri }),
                )
            }
            None => Response::err(
                id.clone(),
                INVALID_PARAMS,
                "missing 'uri' in resources/unsubscribe",
            ),
        },
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str);
            match name {
                Some(name) => {
                    let result: ToolResult =
                        call(name, params.get("arguments"), permissions, sidecars);
                    Response::ok(id.clone(), serde_json::to_value(result).unwrap())
                }
                None => Response::err(id.clone(), INVALID_PARAMS, "missing 'name' in tools/call"),
            }
        }
        _ => Response::err(
            id.clone(),
            METHOD_NOT_FOUND,
            format!("method not found: {}", request.method),
        ),
    };
    if is_notification {
        None
    } else {
        Some(response)
    }
}

/// Handle one raw line: parse, dispatch, serialize. Never panics on malformed input.
fn handle_line(
    line: &str,
    permissions: &Permissions,
    sidecars: &Sidecars,
    watch_manager: &mut watch::WatchManager,
) -> Option<String> {
    let parsed: Request = match serde_json::from_str(line) {
        Ok(req) => req,
        Err(e) => {
            return Some(
                serde_json::to_string(&Response::err(Value::Null, PARSE_ERROR, e.to_string()))
                    .unwrap(),
            );
        }
    };
    dispatch(parsed, permissions, sidecars, watch_manager)
        .map(|r| serde_json::to_string(&r).unwrap())
}

fn handle_line_to<W: Write>(
    line: &str,
    permissions: &Permissions,
    sidecars: &Sidecars,
    manager: &mut watch::WatchManager,
    out: &mut W,
) -> io::Result<()> {
    if line.trim().is_empty() {
        return Ok(());
    }
    if let Some(response) = handle_line(line, permissions, sidecars, manager) {
        writeln!(out, "{response}")?;
        out.flush()?;
    }
    Ok(())
}

fn serve(permissions: &Permissions, sidecars: &Sidecars, watch_enabled: bool) -> io::Result<()> {
    // A single stdin reader thread feeds the main loop; all stdout writes
    // (JSON-RPC responses and watch notifications) happen on the main thread,
    // so lines never interleave. No daemon, no network listener, no children.
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let mut manager = watch::WatchManager::new(watch_enabled);
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    loop {
        let wait = match manager.next_tick(Instant::now()) {
            Some(when) => when.saturating_duration_since(Instant::now()),
            None => Duration::from_secs(3600),
        };
        match rx.recv_timeout(wait) {
            Ok(line) => {
                handle_line_to(&line, permissions, sidecars, &mut manager, &mut out)?;
                while let Ok(line) = rx.try_recv() {
                    handle_line_to(&line, permissions, sidecars, &mut manager, &mut out)?;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        for note in manager.poll_due(Instant::now()) {
            writeln!(out, "{}", serde_json::to_string(&note).unwrap())?;
            out.flush()?;
        }
        if matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
            break;
        }
    }
    let _ = reader.join();
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut allow_writes = false;
    let mut allow_download = false;
    let mut allow_watch_stream = false;
    let mut max_download_bytes = peekaboo_url::DEFAULT_MAX_DOWNLOAD_BYTES;
    let mut limits = ImageContentLimits::default();
    let mut allowed_tools: Vec<String> = Vec::new();
    let mut scopes: Vec<std::path::PathBuf> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--allow-tool" => {
                let value = args.next().ok_or("--allow-tool requires a tool name")?;
                allowed_tools.push(value);
            }
            "--scope" => {
                let value = args.next().ok_or("--scope requires a directory")?;
                let path = std::path::PathBuf::from(&value);
                if !path.is_dir() {
                    return Err(format!("--scope '{value}' is not an existing directory").into());
                }
                scopes.push(path);
            }
            "--version" | "-V" => {
                println!("{SERVER_NAME} {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--allow-writes" => allow_writes = true,
            "--allow-download" => allow_download = true,
            "--allow-watch-stream" => allow_watch_stream = true,
            "--max-download-bytes" => {
                let value = args.next().ok_or("--max-download-bytes requires a value")?;
                max_download_bytes = value.parse::<u64>().map_err(|_| {
                    format!("invalid --max-download-bytes '{value}' (expected a positive integer)")
                })?;
                if max_download_bytes == 0 {
                    return Err("--max-download-bytes must be >= 1".into());
                }
            }
            "--image-max-edge" => {
                let value = args.next().ok_or("--image-max-edge requires a value")?;
                limits.max_edge = value.parse::<u32>().map_err(|_| {
                    format!("invalid --image-max-edge '{value}' (expected 1..=4294967295)")
                })?;
                if limits.max_edge == 0 {
                    return Err("--image-max-edge must be >= 1".into());
                }
            }
            "--image-max-bytes" => {
                let value = args.next().ok_or("--image-max-bytes requires a value")?;
                limits.max_bytes = value.parse::<u64>().map_err(|_| {
                    format!("invalid --image-max-bytes '{value}' (expected a positive integer)")
                })?;
                if limits.max_bytes == 0 {
                    return Err("--image-max-bytes must be >= 1".into());
                }
            }
            other => {
                eprintln!(
                    "peekaboo-mcp: unknown argument '{other}' (expected --allow-writes, --allow-tool, --scope, --allow-download, --allow-watch-stream, --max-download-bytes, --image-max-edge, --image-max-bytes)"
                );
                std::process::exit(2);
            }
        }
    }
    let mut permissions = Permissions::with_limits(allow_writes, limits);
    if !allowed_tools.is_empty() {
        permissions = permissions.with_write_tools(allowed_tools);
    }
    if !scopes.is_empty() {
        permissions = permissions.with_scopes(scopes);
    }
    if allow_download {
        permissions = permissions.with_download_policy(peekaboo_url::DownloadPolicy::opt_in(
            max_download_bytes,
            peekaboo_url::DEFAULT_TIMEOUT,
        ));
    }
    serve(&permissions, &Sidecars::from_env(), allow_watch_stream)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Serialises the two tests that point `PEEKABOO_PACKS_DIR` at a temp store.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn perms() -> Permissions {
        Permissions::new(false)
    }

    fn with_temp_packs<T>(tag: &str, body: impl FnOnce(&Path) -> T) -> T {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-mcp-packs-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: ENV_LOCK serialises every test that reads or writes this variable.
        unsafe {
            std::env::set_var("PEEKABOO_PACKS_DIR", &dir);
        }
        let out = body(&dir);
        unsafe {
            std::env::remove_var("PEEKABOO_PACKS_DIR");
        }
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn initialize_handshake_and_notifications() {
        let req: Request = serde_json::from_str(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        )
        .unwrap();
        let resp = dispatch(
            req,
            &perms(),
            &Sidecars::default(),
            &mut watch::WatchManager::new(false),
        )
        .unwrap();
        assert_eq!(resp.id, json!(1));
        assert_eq!(
            resp.result.as_ref().unwrap()["protocolVersion"],
            MCP_PROTOCOL_VERSION
        );
        assert_eq!(
            resp.result.as_ref().unwrap()["serverInfo"]["name"],
            SERVER_NAME
        );
        assert!(resp.result.as_ref().unwrap()["capabilities"]["tools"].is_object());

        let note: Request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .unwrap();
        assert!(
            dispatch(
                note,
                &perms(),
                &Sidecars::default(),
                &mut watch::WatchManager::new(false)
            )
            .is_none()
        );
    }

    #[test]
    fn tools_list_and_call_over_stdio_lines() {
        with_temp_packs("list", |_| {
            let list = handle_line(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                &perms(),
                &Sidecars::default(),
                &mut watch::WatchManager::new(false),
            )
            .unwrap();
            let v: Value = serde_json::from_str(&list).unwrap();
            assert_eq!(v["result"]["tools"].as_array().unwrap().len(), 24);

            let call = handle_line(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"budget","arguments":{"profile":"roomy"}}}"#,
                &perms(),
                &Sidecars::default(),
                &mut watch::WatchManager::new(false),
            )
            .unwrap();
            let v: Value = serde_json::from_str(&call).unwrap();
            let text = &v["result"]["content"][0]["text"];
            assert_eq!(
                serde_json::from_str::<Value>(text.as_str().unwrap()).unwrap()["total_mb"],
                256
            );
            assert_eq!(v["result"]["is_error"], false);
        });
    }

    #[test]
    fn quarantined_ocr_tool_is_omitted_and_refused_over_stdio() {
        with_temp_packs("quarantine", |root| {
            let quarantine = root.join("quarantine");
            std::fs::create_dir_all(&quarantine).unwrap();
            std::fs::write(
                quarantine.join("ocr.json"),
                r#"{"schema_version":1,"name":"ocr","crashes":[1,2,3],"quarantined":true,"reason":"sidecar 'ocr' crashed 3 times within 300 seconds; run `peekaboo pack reset ocr` to allow launching it again","updated_secs":3}"#,
            )
            .unwrap();

            let list = handle_line(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                &perms(),
                &Sidecars::default(),
                &mut watch::WatchManager::new(false),
            )
            .unwrap();
            let v: Value = serde_json::from_str(&list).unwrap();
            let tools = v["result"]["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 23);
            assert!(tools.iter().all(|tool| tool["name"] != "ocr"), "{v}");

            let call = handle_line(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ocr","arguments":{"path":"photo.png"}}}"#,
                &perms(),
                &Sidecars::default(),
                &mut watch::WatchManager::new(false),
            )
            .unwrap();
            let v: Value = serde_json::from_str(&call).unwrap();
            assert_eq!(v["result"]["is_error"], true);
            let payload: Value =
                serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(payload["error"]["code"], "pack_quarantined");
            assert!(
                payload["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("peekaboo pack reset ocr")
            );
        });
    }

    #[test]
    fn malformed_and_unknown_requests_return_json_rpc_errors() {
        let bad = handle_line(
            "not json",
            &perms(),
            &Sidecars::default(),
            &mut watch::WatchManager::new(false),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&bad).unwrap();
        assert_eq!(v["error"]["code"], PARSE_ERROR);

        let unknown = handle_line(
            r#"{"jsonrpc":"2.0","id":9,"method":"nope"}"#,
            &perms(),
            &Sidecars::default(),
            &mut watch::WatchManager::new(false),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&unknown).unwrap();
        assert_eq!(v["error"]["code"], METHOD_NOT_FOUND);

        let bad_version = handle_line(
            r#"{"jsonrpc":"1.0","id":9,"method":"ping"}"#,
            &perms(),
            &Sidecars::default(),
            &mut watch::WatchManager::new(false),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&bad_version).unwrap();
        assert_eq!(v["error"]["code"], INVALID_REQUEST);

        let missing_name = handle_line(
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call"}"#,
            &perms(),
            &Sidecars::default(),
            &mut watch::WatchManager::new(false),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&missing_name).unwrap();
        assert_eq!(v["error"]["code"], INVALID_PARAMS);
    }
}
