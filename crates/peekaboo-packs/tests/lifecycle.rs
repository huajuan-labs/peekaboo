//! End-to-end pack lifecycle test with a real child process.
//!
//! The test binary doubles as the fake sidecar (`--fake-sidecar`) so the test is
//! cross-platform and needs no shell script or extra compiled fixture.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peekaboo_packs::{
    Fetcher, OfflineFetcher, PackManifest, PackSpec, PackStore, PackSupervisor, sha256_file,
};
use serde_json::{Value, json};

fn run_fake_sidecar() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in BufReader::new(stdin.lock()).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            let _ = writeln!(out, "{{\"error\":\"invalid request\"}}");
            let _ = out.flush();
            continue;
        };
        let reply = json!({ "echo": value, "pid": std::process::id() });
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
}

struct LocalFetcher {
    payload: PathBuf,
}

impl Fetcher for LocalFetcher {
    fn fetch(&self, _url: &str, dest: &Path) -> Result<(), String> {
        std::fs::copy(&self.payload, dest).map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn temp_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-pack-lifecycle-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn binary_name(base: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn test_download_on_demand_and_idle_shutdown() {
    let dir = temp_dir();
    let exe = std::env::current_exe().unwrap();
    let digest = sha256_file(&exe).unwrap();
    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let spec = PackSpec {
        name: "echo".into(),
        version: "0.1.0".into(),
        url: Some("https://example.invalid/peekaboo-pack-echo".into()),
        sha256: digest,
        binary: Some(binary_name("peekaboo-pack-echo")),
        platforms: vec![],
        args: vec!["--fake-sidecar".into()],
        idle_secs: Some(1),
        timeout_secs: Some(5),
        description: Some("fake sidecar".into()),
        semantic: false,
        model_id: None,
        weight_license: None,
        commercial_use: None,
    };
    let manifest = PackManifest {
        schema_version: 1,
        packs: vec![spec],
    };
    std::fs::write(
        store.manifest_path(),
        serde_json::to_string(&manifest).unwrap(),
    )
    .unwrap();
    let fetcher = LocalFetcher { payload: exe };

    assert!(!store.list().unwrap()[0].installed);
    assert!(store.ensure("echo", &OfflineFetcher).is_err());
    let installed = store.ensure("echo", &fetcher).unwrap();
    assert!(installed.downloaded);
    assert!(store.list().unwrap()[0].installed);
    assert!(!store.ensure("echo", &OfflineFetcher).unwrap().downloaded);

    let resolved = store.resolve("echo").unwrap();
    assert_eq!(resolved.args, vec!["--fake-sidecar"]);
    let supervisor = PackSupervisor::new();
    assert!(!supervisor.is_running("echo"));

    let req = json!({ "op": "ping", "n": 1 });
    let first = supervisor.call(&resolved, &req).unwrap();
    assert_eq!(first["echo"], req);
    let pid = first["pid"].as_u64().unwrap();
    assert!(supervisor.is_running("echo"));

    let second = supervisor
        .call(&resolved, &json!({ "op": "ping", "n": 2 }))
        .unwrap();
    assert_eq!(second["echo"]["n"], 2);
    assert_eq!(second["pid"], pid, "idle sidecar should be reused");

    // Idle reaper kills the child after 1 s + 100 ms tick.
    std::thread::sleep(Duration::from_millis(1400));
    assert!(
        !supervisor.is_running("echo"),
        "sidecar must exit after idle"
    );

    let third = supervisor.call(&resolved, &req).unwrap();
    assert_eq!(third["echo"], req);
    assert_ne!(third["pid"], pid, "a new sidecar should be spawned");
    assert!(supervisor.is_running("echo"));

    supervisor.shutdown_all();
    assert!(!supervisor.is_running("echo"));
    drop(supervisor);
    assert!(store.remove("echo").unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
}

fn test_supervisor_rejects_non_object_request() {
    let supervisor = PackSupervisor::new();
    let resolved = peekaboo_packs::ResolvedPack {
        name: "unused".into(),
        version: "0.1.0".into(),
        path: PathBuf::from("/nonexistent"),
        args: vec![],
        idle_secs: 1,
        timeout: Duration::from_secs(5),
    };
    let err = supervisor.call(&resolved, &json!([1, 2, 3])).unwrap_err();
    assert!(err.contains("JSON object"), "{err}");
    assert!(!supervisor.is_running("unused"));
    drop(supervisor);
}

fn test_crash_loop_quarantines_until_reset() {
    let dir = temp_dir();
    let exe = std::env::current_exe().unwrap();
    let digest = sha256_file(&exe).unwrap();
    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let spec = PackSpec {
        name: "crash".into(),
        version: "0.1.0".into(),
        url: None,
        sha256: digest,
        binary: Some(binary_name("peekaboo-pack-crash")),
        platforms: vec![],
        args: vec!["--crash-sidecar".into()],
        idle_secs: Some(1),
        timeout_secs: Some(5),
        description: Some("crashing sidecar".into()),
        semantic: false,
        model_id: None,
        weight_license: None,
        commercial_use: None,
    };
    let manifest = PackManifest {
        schema_version: 1,
        packs: vec![spec.clone()],
    };
    std::fs::write(
        store.manifest_path(),
        serde_json::to_string(&manifest).unwrap(),
    )
    .unwrap();
    store.install_local(&spec, &exe).unwrap();
    assert!(store.list().unwrap()[0].available);

    let supervisor = PackSupervisor::with_quarantine_root(store.root());
    let resolved = store.resolve("crash").unwrap();
    let request = json!({ "op": "ping" });
    for attempt in 1..=3 {
        let err = supervisor.call(&resolved, &request).unwrap_err();
        assert!(
            err.contains("exited before replying") || err.contains("cannot write"),
            "attempt {attempt}: {err}"
        );
        let status = &store.list().unwrap()[0];
        assert_eq!(status.platform, std::env::consts::OS);
        if attempt < 3 {
            assert!(!status.quarantined, "attempt {attempt}");
            assert!(status.available, "attempt {attempt}");
            assert!(status.reason.is_none(), "attempt {attempt}");
        } else {
            assert!(status.quarantined, "attempt {attempt}");
            assert!(!status.available, "attempt {attempt}");
            let reason = status.reason.as_deref().unwrap();
            assert!(reason.contains("3 times"), "{reason}");
            assert!(reason.contains("peekaboo pack reset crash"), "{reason}");
        }
    }

    // Quarantined: neither resolve nor the supervisor will launch it again.
    let err = store.resolve("crash").unwrap_err();
    assert!(err.contains("quarantined"), "{err}");
    let err = supervisor.call(&resolved, &request).unwrap_err();
    assert!(err.contains("quarantined"), "{err}");
    assert!(!supervisor.is_running("crash"));

    // Explicit reset clears the quarantine; the next call launches (and crashes) again.
    assert!(store.reset_quarantine("crash").unwrap());
    assert!(!store.reset_quarantine("crash").unwrap());
    assert!(store.resolve("crash").is_ok());
    let status = &store.list().unwrap()[0];
    assert!(status.available);
    assert!(!status.quarantined);
    let err = supervisor.call(&resolved, &request).unwrap_err();
    assert!(!err.contains("quarantined"), "{err}");
    let status = &store.list().unwrap()[0];
    assert!(!status.quarantined, "one crash after reset is not a loop");

    supervisor.shutdown_all();
    drop(supervisor);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn main() {
    if std::env::args().any(|arg| arg == "--fake-sidecar") {
        run_fake_sidecar();
        return;
    }
    if std::env::args().any(|arg| arg == "--crash-sidecar") {
        std::process::exit(1);
    }
    let cases: [(&str, fn()); 3] = [
        (
            "download_on_demand_and_idle_shutdown",
            test_download_on_demand_and_idle_shutdown,
        ),
        (
            "supervisor_rejects_non_object_request",
            test_supervisor_rejects_non_object_request,
        ),
        (
            "crash_loop_quarantines_until_reset",
            test_crash_loop_quarantines_until_reset,
        ),
    ];
    let mut failed = 0;
    for (name, case) in cases {
        let result = std::panic::catch_unwind(case);
        match result {
            Ok(()) => println!("ok  {name}"),
            Err(_) => {
                failed += 1;
                println!("FAIL {name}");
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
}
