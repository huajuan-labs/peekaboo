//! AGENT-15: rembg / U2-Net background-removal pack governance, local install,
//! offline cutout contract (via a stand-in local backend; no model download)
//! and M4-06 crash-loop quarantine.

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
        "peekaboo-rembg-{tag}-{}-{stamp}",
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
        .join("../../packs/bgremove-rembg/peekaboo-bgremove-rembg.py")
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
        name: "bgremove".into(),
        version: "0.2.0".into(),
        url: None,
        sha256: sha,
        binary: Some(binary.into()),
        platforms: vec!["linux".into(), "macos".into(), "windows".into()],
        args,
        idle_secs: Some(1),
        timeout_secs: Some(30),
        description: Some("Offline rembg / U2-Net CPU background-removal sidecar".into()),
        semantic: true,
        model_id: Some("u2net".into()),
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

/// Reads one RGBA pixel from an 8-bit RGBA PNG written by the pack's unsmoothed
/// (filter 0) encoder, using python3 stdlib so the test crate needs no codec dep.
fn png_pixel(path: &Path, x: u32, y: u32) -> [u8; 4] {
    let script = r#"
import struct, sys, zlib
data = open(sys.argv[1], 'rb').read()
pos = 8; idat = b''; w = h = 0
while pos + 8 <= len(data):
    ln = int.from_bytes(data[pos:pos+4], 'big')
    tag = data[pos+4:pos+8]
    payload = data[pos+8:pos+8+ln]
    pos += 12 + ln
    if tag == b'IHDR':
        w, h = struct.unpack('>II', payload[:8])
    elif tag == b'IDAT':
        idat += payload
raw = zlib.decompress(idat)
x = int(sys.argv[2]); y = int(sys.argv[3])
off = y * (w * 4 + 1) + 1 + x * 4
print(raw[off], raw[off+1], raw[off+2], raw[off+3])
"#;
    let out = std::process::Command::new("python3")
        .args([
            "-c",
            script,
            &path.display().to_string(),
            &x.to_string(),
            &y.to_string(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "png_pixel failed: {:?}", out.stderr);
    let nums: Vec<u8> = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(nums.len(), 4, "unexpected pixel output");
    [nums[0], nums[1], nums[2], nums[3]]
}

#[test]
fn manifest_records_weight_governance_and_install_local_verifies_sha256() {
    let dir = temp_dir("manifest");
    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let script = script_path();
    let sha = sha256_file(&script).unwrap();
    let spec = pack_spec("peekaboo-bgremove", sha.clone(), vec![]);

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
    assert_eq!(statuses[0].model_id.as_deref(), Some("u2net"));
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
fn installed_pack_runs_offline_cutout_and_backgrounds_and_shuts_down_when_idle() {
    if !python3_ok() {
        return;
    }
    let dir = temp_dir("run");
    let source = dir.join("source.png");
    std::fs::write(&source, hex_bytes(SRC_PNG_HEX)).unwrap();
    let source_sha = sha256_file(&source).unwrap();

    // Stand-in local inference backend: writes a valid 8x4 RGBA cutout PNG
    // (left half opaque red, right half transparent) and records how it was
    // invoked next to the source so the test can verify offline env + model.
    let backend_py = dir.join("fake-backend.py");
    write_executable(
        &backend_py,
        r#"#!/usr/bin/env python3
import json, os, pathlib, struct, sys, zlib
kind, src, mid, model = sys.argv[1:5]
w, h = 8, 4
def chunk(tag, payload):
    body = tag + payload
    return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body) & 0xffffffff)
scan = bytearray()
for y in range(h):
    scan.append(0)
    for x in range(w):
        scan.extend([200, 10, 20, 255] if x < 4 else [0, 0, 0, 0])
png = (b"\x89PNG\r\n\x1a\n"
       + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
       + chunk(b"IDAT", zlib.compress(bytes(scan), 6))
       + chunk(b"IEND", b""))
pathlib.Path(mid).write_bytes(png)
pathlib.Path(src + ".job.json").write_text(json.dumps({
    "kind": kind, "model": model,
    "offline": os.environ.get("HF_HUB_OFFLINE"),
    "u2net_home": os.environ.get("U2NET_HOME"),
}))
"#,
    );
    let backend_cmd = format!("python3 {}", backend_py.display());

    // Install via PackStore (what CLI `pack install --from-local` uses).
    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let tmp_bin = dir.join("stage-bin");
    std::fs::copy(script_path(), &tmp_bin).unwrap();
    let sha = sha256_file(&tmp_bin).unwrap();
    let spec = pack_spec(
        "peekaboo-bgremove",
        sha,
        vec!["--backend".into(), backend_cmd],
    );
    write_manifest(&store, spec.clone());
    store.install_local(&spec, &tmp_bin).unwrap();

    let supervisor = PackSupervisor::with_quarantine_root(store.root());
    let resolved = store.resolve("bgremove").unwrap();

    // 1) cutout via canonical AGENT-12 envelope with default transparent background.
    let r = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "params": {}}),
        )
        .unwrap();
    assert_eq!(r["schema_version"], 1);
    assert!(r.get("error").is_none(), "unexpected error: {r}");
    let out1 = PathBuf::from(r["output_path"].as_str().unwrap());
    assert_ne!(out1, source, "never overwrites input");
    assert_eq!(out1, dir.join("source-cutout.png"));
    assert!(r["diff_summary"].as_str().unwrap().contains("cutout"));
    assert!(r["confidence"].is_null());
    assert!(r["timing_ms"].is_u64());
    assert_eq!(r["model_id"], "u2net");
    assert_eq!(r["weight_license"], "Apache-2.0");
    assert_eq!(r["commercial_use"], "allowed");
    assert_eq!(r["width"], 8);
    assert_eq!(r["height"], 4);
    // Transparent keeps the alpha channel: opaque left half, transparent right half.
    assert_eq!(png_pixel(&out1, 0, 0), [200, 10, 20, 255]);
    assert_eq!(png_pixel(&out1, 6, 0)[3], 0);
    // Backend ran offline with U2NET_HOME set and its selected model forwarded.
    let job: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("source.png.job.json")).unwrap())
            .unwrap();
    assert_eq!(job["kind"], "cutout");
    assert_eq!(job["model"], "u2net");
    assert_eq!(job["offline"], "1");
    assert!(job["u2net_home"].is_string());

    // 2) white background composites the cutout onto opaque white.
    let r2 = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "params": {"background": "white"}, "out": dir.join("white.png")}),
        )
        .unwrap();
    assert!(r2.get("error").is_none(), "unexpected error: {r2}");
    let out2 = PathBuf::from(r2["output_path"].as_str().unwrap());
    assert_eq!(png_pixel(&out2, 0, 0), [200, 10, 20, 255]);
    assert_eq!(png_pixel(&out2, 6, 0), [255, 255, 255, 255]);

    // 3) hex background and an allowed non-default model (u2netp).
    let r3 = supervisor
        .call(
            &resolved,
            &json!({"op": "remove_bg", "path": source, "params": {"background": "#112233", "model": "u2netp"}, "out": dir.join("hex.png")}),
        )
        .unwrap();
    assert!(r3.get("error").is_none(), "unexpected error: {r3}");
    assert_eq!(r3["model_id"], "u2netp");
    let out3 = PathBuf::from(r3["output_path"].as_str().unwrap());
    assert_eq!(png_pixel(&out3, 6, 0), [17, 34, 51, 255]);
    let job3: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("source.png.job.json")).unwrap())
            .unwrap();
    assert_eq!(job3["model"], "u2netp");

    // 4) GUI wire protocol (M4-03): event=result with the exact output path.
    let wire_out = dir.join("wire.png");
    let wire = supervisor
        .call(
            &resolved,
            &json!({"schema_version": 1, "op": "remove_bg", "image": source, "output": wire_out, "background": "black"}),
        )
        .unwrap();
    assert_eq!(wire["event"], "result", "{wire}");
    assert_eq!(wire["output"], wire_out.display().to_string());
    assert_eq!(png_pixel(&wire_out, 6, 0), [0, 0, 0, 255]);

    // 5) Domain errors: forbidden model, unknown model, overwrite, bad background,
    //    missing source. Each returns a structured error without crashing or
    //    tripping quarantine.
    let bria = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "params": {"model": "bria-rmbg"}}),
        )
        .unwrap();
    assert_eq!(bria["error"]["code"], "invalid_argument");
    assert!(bria["error"]["message"].as_str().unwrap().contains("BRIA"));
    let cloud = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "params": {"model": "withoutbg"}}),
        )
        .unwrap();
    assert_eq!(cloud["error"]["code"], "invalid_argument");
    let overwrite = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "out": source}),
        )
        .unwrap();
    assert_eq!(overwrite["error"]["code"], "invalid_argument");
    let existing = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "out": out1}),
        )
        .unwrap();
    assert_eq!(existing["error"]["code"], "invalid_argument");
    let bad_bg = supervisor
        .call(
            &resolved,
            &json!({"op": "cutout", "path": source, "params": {"background": "magenta"}}),
        )
        .unwrap();
    assert_eq!(bad_bg["error"]["code"], "invalid_argument");
    assert_eq!(sha256_file(&source).unwrap(), source_sha);
    assert!(!store.list().unwrap()[0].quarantined);

    // 6) Idle shutdown: PackSupervisor reaps the idle sidecar within idle_secs (1s) + margin.
    assert!(supervisor.is_running("bgremove"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!supervisor.is_running("bgremove"));

    supervisor.shutdown_all();
    drop(supervisor);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(unix)]
fn three_crashes_quarantine_the_semantic_pack_via_m4_06_until_reset() {
    let dir = temp_dir("quarantine");
    let crash_bin = dir.join("crasher");
    write_executable(&crash_bin, "#!/bin/sh\nexit 1\n");
    let sha = sha256_file(&crash_bin).unwrap();

    let store = PackStore::new(dir.join("packs"), dir.join("packs.json"));
    let spec = pack_spec("peekaboo-bgremove", sha, vec![]);
    write_manifest(&store, spec.clone());
    store.install_local(&spec, &crash_bin).unwrap();

    let supervisor = PackSupervisor::with_quarantine_root(store.root());
    let resolved = store.resolve("bgremove").unwrap();
    for attempt in 1..=3 {
        let err = supervisor
            .call(
                &resolved,
                &json!({"op": "cutout", "path": "/nonexistent", "params": {}}),
            )
            .unwrap_err();
        assert!(
            err.contains("exited before replying") || err.contains("cannot write"),
            "attempt {attempt}: {err}"
        );
    }

    let status = &store.list().unwrap()[0];
    assert!(status.quarantined);
    assert!(!status.available);
    assert!(
        store
            .resolve("bgremove")
            .unwrap_err()
            .contains("quarantined")
    );
    let err = supervisor
        .call(&resolved, &json!({"op": "cutout", "path": "/nonexistent"}))
        .unwrap_err();
    assert!(err.contains("quarantined"), "{err}");
    assert!(!supervisor.is_running("bgremove"));

    assert!(store.reset_quarantine("bgremove").unwrap());
    assert!(store.resolve("bgremove").is_ok());

    supervisor.shutdown_all();
    drop(supervisor);
    std::fs::remove_dir_all(&dir).unwrap();
}
