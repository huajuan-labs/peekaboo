//! AGENT-14: IOPaint / LaMa semantic pack governance, local install, offline
//! inference contract (via a stand-in local backend; no model download) and
//! M4-06 crash-loop quarantine.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peekaboo_packs::{PackManifest, PackSpec, PackStore, PackSupervisor, sha256_file};
use serde_json::json;

/// 16x16 RGB PNG (`RGB(10,200,30)`), 79 bytes.
const SRC_PNG_HEX: &str = "89504e470d0a1a0a0000000d4948445200000010000000100802000000909168360000001649444154789c63e03a2147126218d530aa61f86a00008491f001c4397c8e0000000049454e44ae426082";

fn temp_dir(tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-iopaint-{tag}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn script_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/iopaint/peekaboo-iopaint.py")
        .canonicalize()
        .unwrap()
}

fn python3_ok() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn pack_spec(binary: &str, sha: String, args: Vec<String>) -> PackSpec {
    PackSpec {
        name: "iopaint-lama".into(),
        version: "0.1.0".into(),
        url: None,
        sha256: sha,
        binary: Some(binary.into()),
        platforms: vec!["linux".into(), "macos".into()],
        args,
        idle_secs: Some(1),
        timeout_secs: Some(30),
        description: Some("IOPaint LaMa erase/inpaint/outpaint sidecar".into()),
        semantic: true,
        model_id: Some("lama".into()),
        weight_license: Some("Apache-2.0".into()),
        commercial_use: Some("allowed".into()),
    }
}

fn write_manifest(store: &PackStore, spec: PackSpec) {
    let manifest = PackManifest {
        schema_version: 1,
        packs: vec![spec],
    };
    std::fs::write(
        store.manifest_path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    // Reload via PackManifest::load to run full validation.
    PackManifest::load(store.manifest_path()).unwrap();
}

#[test]
fn manifest_records_weight_governance_and_install_local_verifies_sha256() {
    let dir = temp_dir("manifest");
    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let script = script_path();
    let sha = sha256_file(&script).unwrap();
    let spec = pack_spec("peekaboo-iopaint", sha.clone(), vec![]);

    // A semantic pack missing any governance field is rejected by manifest validation.
    for field in ["weight_license", "commercial_use", "model_id"] {
        let mut v = serde_json::to_value(&spec).unwrap();
        v.as_object_mut().unwrap().remove(field);
        let text = json!({"schema_version": 1, "packs": [v]}).to_string();
        assert!(
            PackManifest::from_json(&text).is_err(),
            "must require {field}"
        );
    }

    write_manifest(&store, spec.clone());
    let installed = store.install_local(&spec, &script).unwrap();
    assert!(installed.is_file());
    assert_eq!(sha256_file(&installed).unwrap(), sha);

    // A wrong sha256 digest is refused on local install.
    let mut bad = spec.clone();
    bad.sha256 = "0".repeat(64);
    assert!(store.install_local(&bad, &script).is_err());

    // pack list / status carries weight governance and offline availability.
    let statuses = store.list().unwrap();
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].available);
    assert_eq!(statuses[0].model_id.as_deref(), Some("lama"));
    assert_eq!(statuses[0].weight_license.as_deref(), Some("Apache-2.0"));
    assert_eq!(statuses[0].commercial_use.as_deref(), Some("allowed"));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
fn write_executable(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, content).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[test]
#[cfg(unix)]
fn installed_pack_runs_offline_erase_inpaint_outpaint_and_shuts_down_when_idle() {
    if !python3_ok() {
        return;
    }
    let dir = temp_dir("run");
    let source = dir.join("source.png");
    std::fs::write(&source, hex_bytes(SRC_PNG_HEX)).unwrap();
    let source_sha = sha256_file(&source).unwrap();

    // Stand-in local inference backend: writes a valid PNG (source image for
    // erase/inpaint; checks expanded canvas dimensions for outpaint) and records
    // mask dimensions so the test verifies canvas + mask preparation.
    let backend_py = dir.join("fake-backend.py");
    write_executable(
        &backend_py,
        r#"#!/usr/bin/env python3
import sys, pathlib, struct
mode, img, mask, out, params = sys.argv[1:6]
mw, mh = struct.unpack(">II", pathlib.Path(mask).read_bytes()[16:24])
cw, ch = struct.unpack(">II", pathlib.Path(img).read_bytes()[16:24])
assert mw == cw and mh == ch, (mw, mh, cw, ch)
pathlib.Path(out).write_bytes(pathlib.Path(img).read_bytes())
pathlib.Path(out + ".dims").write_text(f"{cw}x{ch}:{mode}")
"#,
    );
    let backend_cmd = format!("python3 {}", backend_py.display());

    // Install via PackStore (what CLI `pack install --from-local` uses).
    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let tmp_bin = dir.join("stage-bin");
    std::fs::copy(script_path(), &tmp_bin).unwrap();
    let sha = sha256_file(&tmp_bin).unwrap();
    let spec = pack_spec(
        "peekaboo-iopaint",
        sha,
        vec!["--backend".into(), backend_cmd],
    );
    write_manifest(&store, spec.clone());
    store.install_local(&spec, &tmp_bin).unwrap();

    let supervisor = PackSupervisor::with_quarantine_root(store.root());
    let resolved = store.resolve("iopaint-lama").unwrap();

    // 1) erase via canonical envelope.
    let r = supervisor
        .call(
            &resolved,
            &json!({
                "op": "erase", "path": source, "region": {"x": 2, "y": 2, "w": 4, "h": 4},
                "params": {}, "profile": "default"
            }),
        )
        .unwrap();
    assert_eq!(r["schema_version"], 1);
    assert!(r.get("error").is_none(), "unexpected error: {r}");
    let out1 = PathBuf::from(r["output_path"].as_str().unwrap());
    assert_ne!(out1, source, "never overwrites input");
    assert!(r["diff_summary"].as_str().unwrap().contains("erase"));
    assert!(r["confidence"].is_null());
    assert!(r["timing_ms"].is_u64());
    assert_eq!(r["weight_license"], "Apache-2.0");
    assert_eq!(r["commercial_use"], "allowed");
    assert_eq!(
        std::fs::read_to_string(format!("{}.dims", out1.display())).unwrap(),
        "16x16:erase"
    );

    // 2) outpaint via params.expand: 16x16 expanded by left 4, right 6, top 2, bottom 3 -> 26x21.
    let r2 = supervisor
        .call(
            &resolved,
            &json!({
                "op": "outpaint", "path": source,
                "params": {"expand": {"left": 4, "top": 2, "right": 6, "bottom": 3}}
            }),
        )
        .unwrap();
    let out2 = PathBuf::from(r2["output_path"].as_str().unwrap());
    let dims2_path = PathBuf::from(format!("{}.dims", out2.display()));
    assert_eq!(
        std::fs::read_to_string(&dims2_path).unwrap(),
        "26x21:outpaint"
    );

    // 3) Domain errors (out-of-bounds region, overwrite attempt) return error JSON
    //    without crashing or counting towards quarantine.
    let bad = supervisor
        .call(
            &resolved,
            &json!({"op": "erase", "path": source, "region": {"x": 14, "y": 14, "w": 8, "h": 8}}),
        )
        .unwrap();
    assert_eq!(bad["error"]["code"], "invalid_argument");
    let overwrite = supervisor
        .call(
            &resolved,
            &json!({"op": "erase", "src": "x", "path": source, "region": {"x":0,"y":0,"w":2,"h":2}, "out": source}),
        )
        .unwrap();
    assert_eq!(overwrite["error"]["code"], "invalid_argument");
    assert_eq!(sha256_file(&source).unwrap(), source_sha);
    assert!(!store.list().unwrap()[0].quarantined);

    // 4) Idle shutdown: PackSupervisor reaps the idle sidecar within idle_secs (1s) + margin.
    assert!(supervisor.is_running("iopaint-lama"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!supervisor.is_running("iopaint-lama"));

    supervisor.shutdown_all();
    drop(supervisor);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(unix)]
fn three_crashes_quarantine_the_semantic_pack_via_m4_06_until_reset() {
    let dir = temp_dir("quarantine");
    // A failing local sidecar executable (exits immediately with non-zero status).
    let crash_bin = dir.join("crasher");
    write_executable(&crash_bin, "#!/bin/sh\nexit 1\n");
    let sha = sha256_file(&crash_bin).unwrap();

    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let spec = pack_spec("peekaboo-iopaint", sha, vec![]);
    write_manifest(&store, spec.clone());
    store.install_local(&spec, &crash_bin).unwrap();

    let supervisor = PackSupervisor::with_quarantine_root(store.root());
    let resolved = store.resolve("iopaint-lama").unwrap();
    for attempt in 1..=3 {
        let err = supervisor
            .call(
                &resolved,
                &json!({"op": "erase", "path": "/nonexistent", "params": {}}),
            )
            .unwrap_err();
        assert!(
            err.contains("exited before replying") || err.contains("cannot write"),
            "attempt {attempt}: {err}"
        );
    }

    // Three crashes inside the window quarantine the pack (M4-06): resolve and
    // subsequent supervisor calls refuse it.
    let status = &store.list().unwrap()[0];
    assert!(status.quarantined);
    assert!(!status.available);
    assert!(
        store
            .resolve("iopaint-lama")
            .unwrap_err()
            .contains("quarantined")
    );
    let err = supervisor
        .call(&resolved, &json!({"op": "erase", "path": "/nonexistent"}))
        .unwrap_err();
    assert!(err.contains("quarantined"), "{err}");
    assert!(!supervisor.is_running("iopaint-lama"));

    assert!(store.reset_quarantine("iopaint-lama").unwrap());
    assert!(store.resolve("iopaint-lama").is_ok());

    supervisor.shutdown_all();
    drop(supervisor);
    std::fs::remove_dir_all(&dir).unwrap();
}
