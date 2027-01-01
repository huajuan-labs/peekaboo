//! AGENT-18: MCP pack lifecycle tools over a real stdio server process.
//!
//! Covers the self-service quarantine loop: pack_quarantined -> pack_status
//! (reason) -> pack_reset -> retry, plus tools/list reflecting quarantine state,
//! SHA-256 verification and the explicit --allow-download host gate.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

fn temp_root(tag: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-mcp-pack-{tag}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sha256(path: &std::path::Path) -> String {
    let output = Command::new("sha256sum").arg(path).output().unwrap();
    assert!(output.status.success(), "sha256sum failed");
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

fn write_executable(path: &std::path::Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, content).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn start(root: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_peekaboo-mcp"))
            .arg("--allow-writes")
            .env("PEEKABOO_PACKS_DIR", root)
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

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        serde_json::to_writer(&mut self.stdin, &line).unwrap();
        self.stdin.write_all(b"\n").unwrap();
        self.stdin.flush().unwrap();
        let mut response = String::new();
        assert!(
            self.stdout.read_line(&mut response).unwrap() > 0,
            "mcp server closed stdout unexpectedly"
        );
        let v: Value = serde_json::from_str(response.trim()).unwrap();
        assert_eq!(v["id"], id, "{v}");
        assert!(v.get("error").is_none(), "JSON-RPC error: {v}");
        v["result"].clone()
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({ "name": name, "arguments": args }))
    }

    fn tool_names(&mut self) -> Vec<String> {
        let list = self.rpc("tools/list", json!({}));
        list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn finish(mut self) {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "mcp server exited with {status}");
    }
}

fn content_json(result: &Value) -> Value {
    let text = result["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|_| panic!("non-JSON content: {text}"))
}

#[test]
fn mcp_pack_lifecycle_self_service_quarantine_and_tools_list() {
    let root = temp_root("lifecycle");
    let src = root.join("pack-source");
    // The pack answers one JSON line per stdin line. `crash: true` simulates a
    // backend crash so M4-06 quarantine can be driven entirely over MCP.
    write_executable(
        &src,
        "#!/bin/sh\nread -r line\ncase \"$line\" in\n  *'\"crash\":true'*) exit 1 ;;\nesac\necho '{\"ok\":true}'\n",
    );
    let sha = sha256(&src);
    std::fs::write(
        root.join("packs.json"),
        json!({
            "schema_version": 1,
            "packs": [{
                "name": "bgremove",
                "version": "0.1.0",
                "sha256": sha,
                "binary": "peekaboo-bgremove",
                "platforms": ["linux", "macos", "windows"],
                "idle_secs": 5,
                "timeout_secs": 5,
                "semantic": true,
                "model_id": "u2net",
                "weight_license": "Apache-2.0",
                "commercial_use": "allowed"
            }]
        })
        .to_string(),
    )
    .unwrap();

    let mut client = McpClient::start(&root);
    let names = client.tool_names();
    for tool in [
        "pack_list",
        "pack_status",
        "pack_install",
        "pack_run",
        "pack_reset",
        "remove_background",
    ] {
        assert!(
            names.contains(&tool.to_string()),
            "missing {tool} in {names:?}"
        );
    }

    // Neither install path is implicit.
    let r = client.call("pack_install", json!({ "name": "bgremove" }));
    assert_eq!(r["is_error"], true);
    assert_eq!(content_json(&r)["error"]["code"], "invalid_argument");
    let r = client.call(
        "pack_install",
        json!({ "name": "bgremove", "allow_download": true }),
    );
    assert_eq!(r["is_error"], true);
    assert_eq!(content_json(&r)["error"]["code"], "write_denied", "{r}");

    // SHA-256 pin is enforced on local installs.
    let r = client.call(
        "pack_install",
        json!({ "name": "bgremove", "from_local": "/bin/true" }),
    );
    assert_eq!(r["is_error"], true);
    assert_eq!(content_json(&r)["error"]["code"], "pack_digest_mismatch");

    let r = client.call(
        "pack_install",
        json!({ "name": "bgremove", "from_local": src.display().to_string() }),
    );
    assert_ne!(r["is_error"], true, "{r}");
    let installed = content_json(&r);
    assert_eq!(installed["name"], "bgremove");
    assert_eq!(installed["sha256"], sha);
    assert_eq!(installed["downloaded"], false);

    let listed = content_json(&client.call("pack_list", json!({})));
    assert_eq!(listed["packs"].as_array().unwrap().len(), 1);
    assert_eq!(listed["packs"][0]["available"], true);
    assert_eq!(listed["packs"][0]["weight_license"], "Apache-2.0");
    let status = content_json(&client.call("pack_status", json!({ "name": "bgremove" })));
    assert_eq!(status["quarantined"], false);
    assert!(status["quarantine_reason"].is_null());

    // A healthy pack run replies inside pack_run.
    let r = client.call(
        "pack_run",
        json!({ "name": "bgremove", "request": { "op": "cutout" } }),
    );
    assert_ne!(r["is_error"], true, "{r}");
    let reply = content_json(&r);
    assert_eq!(reply["pack"], "bgremove");
    assert_eq!(reply["reply"]["ok"], true);

    // Three crashes quarantine the pack; the fourth call is refused with
    // pack_quarantined and tools/list omits the corresponding AI tool.
    for attempt in 1..=3 {
        let r = client.call(
            "pack_run",
            json!({ "name": "bgremove", "request": { "op": "cutout", "crash": true } }),
        );
        assert_eq!(r["is_error"], true, "attempt {attempt}");
        assert_eq!(
            content_json(&r)["error"]["code"],
            "pack_error",
            "attempt {attempt}"
        );
    }
    let r = client.call(
        "pack_run",
        json!({ "name": "bgremove", "request": { "op": "cutout" } }),
    );
    assert_eq!(r["is_error"], true);
    assert_eq!(content_json(&r)["error"]["code"], "pack_quarantined", "{r}");

    let names = client.tool_names();
    assert!(!names.contains(&"remove_background".to_string()));
    assert!(names.contains(&"pack_status".to_string()));
    assert!(names.contains(&"pack_reset".to_string()));

    let status = content_json(&client.call("pack_status", json!({ "name": "bgremove" })));
    assert_eq!(status["quarantined"], true);
    assert!(
        status["quarantine_reason"]
            .as_str()
            .is_some_and(|s| s.contains("crashed 3 times")),
        "{status}"
    );

    // Self-service recovery: reset via MCP, tools/list updates, retry succeeds.
    let r = client.call("pack_reset", json!({ "name": "bgremove" }));
    assert_ne!(r["is_error"], true, "{r}");
    let reset = content_json(&r);
    assert_eq!(reset["quarantine_reset"], true);
    assert_eq!(reset["status"]["quarantined"], false);
    assert!(
        client
            .tool_names()
            .contains(&"remove_background".to_string())
    );

    let r = client.call(
        "pack_run",
        json!({ "name": "bgremove", "request": { "op": "cutout" } }),
    );
    assert_ne!(r["is_error"], true, "{r}");
    assert_eq!(content_json(&r)["reply"]["ok"], true);

    client.finish();
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn write_tools_are_hidden_without_allow_writes() {
    let root = temp_root("readonly");
    let mut child = Command::new(env!("CARGO_BIN_EXE_peekaboo-mcp"))
        .env("PEEKABOO_PACKS_DIR", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let line = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    serde_json::to_writer(&mut stdin, &line).unwrap();
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    let mut response = String::new();
    stdout.read_line(&mut response).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let v: Value = serde_json::from_str(response.trim()).unwrap();
    let names: Vec<&str> = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"pack_list"));
    assert!(names.contains(&"pack_status"));
    for tool in ["pack_install", "pack_run", "pack_reset"] {
        assert!(!names.contains(&tool), "write tool {tool} leaked");
    }
    std::fs::remove_dir_all(&root).unwrap();
}
