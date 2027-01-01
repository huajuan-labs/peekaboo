use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

/// Native sidecar filename for pack fixtures; Windows validates `.exe` suffixes.
fn pack_binary_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

fn assert_error_json(out: &std::process::Output, expected_code: &str) -> Value {
    assert_eq!(out.status.code(), Some(1), "stderr: {:?}", out.stderr);
    assert!(out.stdout.is_empty(), "diagnostics must stay on stderr");
    let v: Value = serde_json::from_slice(&out.stderr)
        .unwrap_or_else(|e| panic!("stderr must be structured error JSON: {e}"));
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["error"]["code"], expected_code);
    assert!(!v["error"]["message"].as_str().unwrap().is_empty());
    v
}

/// 64x48 JPEG with solid quadrants and an EXIF Orientation tag (45-degree-free lossy fixture).
fn write_oriented_jpeg(path: &Path, orientation: u8) {
    let mut rgb = image::RgbImage::new(64, 48);
    for (x, y, px) in rgb.enumerate_pixels_mut() {
        *px = match (x < 32, y < 24) {
            (true, true) => image::Rgb([220, 30, 30]),
            (false, true) => image::Rgb([30, 200, 30]),
            (true, false) => image::Rgb([30, 30, 220]),
            (false, false) => image::Rgb([230, 210, 30]),
        };
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
        .encode_image(&rgb)
        .unwrap();
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&(u16::from(orientation)).to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    app1.extend_from_slice(&payload);
    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    std::fs::write(path, out).unwrap();
}

#[test]
fn cli_contract_info_thumb_budget_and_missing_file() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("sample.png");
    image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    })
    .save(&png)
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let info = Command::new(bin)
        .args(["info", png.to_str().unwrap(), "--pretty"])
        .output()
        .unwrap();
    assert!(info.status.success());
    let info_json: Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(info_json["schema_version"], 1);
    assert_eq!(info_json["dimensions"]["display"]["width"], 64);
    assert_eq!(info_json["dimensions"]["display"]["height"], 48);
    assert_eq!(info_json["format"], "Png");
    assert_eq!(info_json["color"]["bits_per_channel"], 8);
    assert_eq!(info_json["alpha"], false);

    let budget = Command::new(bin).arg("budget").output().unwrap();
    assert!(budget.status.success());
    let budget_json: Value = serde_json::from_slice(&budget.stdout).unwrap();
    assert_eq!(budget_json["schema_version"], 1);
    assert_eq!(budget_json["profile"], "default");
    assert_eq!(budget_json["total_mb"], 140);
    assert_eq!(budget_json["prefetch_bucket_mb"], 12);
    assert!(
        budget_json["note"]
            .as_str()
            .unwrap()
            .contains("Enforced by peekaboo_core::QuotaManager"),
        "budget must report enforced values, not design targets"
    );

    let lean = Command::new(bin)
        .args(["budget", "--profile", "lean"])
        .output()
        .unwrap();
    assert!(lean.status.success());
    let lean_json: Value = serde_json::from_slice(&lean.stdout).unwrap();
    assert_eq!(lean_json["profile"], "lean");
    assert_eq!(lean_json["total_mb"], 96);
    assert_eq!(lean_json["prefetch_bucket_mb"], 4);

    let roomy = Command::new(bin)
        .args(["budget", "--profile", "roomy"])
        .output()
        .unwrap();
    assert!(roomy.status.success());
    let roomy_json: Value = serde_json::from_slice(&roomy.stdout).unwrap();
    assert_eq!(roomy_json["profile"], "roomy");
    assert_eq!(roomy_json["total_mb"], 256);
    assert_eq!(roomy_json["prefetch_bucket_mb"], 24);

    assert_error_json(
        &Command::new(bin)
            .args(["budget", "--profile", "huge"])
            .output()
            .unwrap(),
        "invalid_argument",
    );

    let thumb = Command::new(bin)
        .args([
            "thumb",
            png.to_str().unwrap(),
            "--size",
            "32",
            "--allow-writes",
        ])
        .output()
        .unwrap();
    assert!(thumb.status.success());
    let thumb_json: Value = serde_json::from_slice(&thumb.stdout).unwrap();
    assert_eq!(thumb_json["schema_version"], 1);
    let thumb_path = thumb_json["path"].as_str().unwrap().to_string();
    assert!(Path::new(&thumb_path).exists());

    let jpeg = dir.join("sample.jpg");
    image::RgbImage::from_fn(512, 384, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 96])
    })
    .save(&jpeg)
    .unwrap();
    let jpeg_out = dir.join("sample_jpeg_thumb.png");
    let jpeg_thumb = Command::new(bin)
        .args([
            "thumb",
            jpeg.to_str().unwrap(),
            "--size",
            "32",
            "--out",
            jpeg_out.to_str().unwrap(),
            "--allow-writes",
        ])
        .output()
        .unwrap();
    assert!(jpeg_thumb.status.success());
    let jpeg_thumb_json: Value = serde_json::from_slice(&jpeg_thumb.stdout).unwrap();
    assert_eq!(jpeg_thumb_json["path"], jpeg_out.to_str().unwrap());
    let decoded = image::open(&jpeg_out).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 24));

    assert_error_json(
        &Command::new(bin)
            .args(["info", dir.join("missing.png").to_str().unwrap()])
            .output()
            .unwrap(),
        "io_error",
    );

    // --json is accepted on every subcommand and always yields compact JSON on stdout.
    for args in [
        vec!["--json", "info", png.to_str().unwrap()],
        vec!["info", "--json", png.to_str().unwrap()],
        vec!["--json", "budget"],
        vec!["budget", "--json", "--profile", "lean"],
        vec![
            "--json",
            "thumb",
            png.to_str().unwrap(),
            "--size",
            "24",
            "--allow-writes",
        ],
        vec![
            "thumb",
            "--json",
            png.to_str().unwrap(),
            "--size",
            "24",
            "--allow-writes",
        ],
    ] {
        let out = Command::new(bin).args(&args).output().unwrap();
        assert!(out.status.success(), "args {args:?}: {:?}", out.stderr);
        let value: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("args {args:?} must emit JSON: {e}"));
        assert!(value.is_object());
        assert_eq!(value["schema_version"], 1);
        assert!(
            !String::from_utf8_lossy(&out.stdout)
                .trim_end()
                .contains('\n')
        );
    }

    // Write commands are opt-in: without --allow-writes no file is written.
    let denied = Command::new(bin)
        .args(["thumb", png.to_str().unwrap()])
        .output()
        .unwrap();
    assert_error_json(&denied, "write_denied");

    // Never overwrite the input file, even with --allow-writes and --out pointing at it.
    let before = std::fs::read(&png).unwrap();
    assert_error_json(
        &Command::new(bin)
            .args([
                "thumb",
                png.to_str().unwrap(),
                "--out",
                png.to_str().unwrap(),
                "--allow-writes",
            ])
            .output()
            .unwrap(),
        "error",
    );
    assert_eq!(std::fs::read(&png).unwrap(), before);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_list_compare_and_pick_color() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-analysis-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    image::RgbImage::from_fn(32, 24, |_, _| image::Rgb([10, 20, 30]))
        .save(&a)
        .unwrap();
    image::RgbImage::from_fn(32, 24, |x, _| {
        image::Rgb([if x < 16 { 10 } else { 200 }, 20, 30])
    })
    .save(&b)
    .unwrap();
    std::fs::write(dir.join("notes.txt"), b"ignore").unwrap();

    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // list: header-only enumeration, JSON array of image metadata, unreadable entries skipped.
    let list = Command::new(bin)
        .args(["list", dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(list.status.success(), "{:?}", list.stderr);
    let list_json: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list_json["schema_version"], 1);
    let images = list_json["images"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    assert_eq!(images[0]["width"], 32);
    assert_eq!(images[0]["format"], "Png");

    // compare of identical images.
    let same = Command::new(bin)
        .args(["compare", a.to_str().unwrap(), a.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(same.status.success(), "{:?}", same.stderr);
    let same_json: Value = serde_json::from_slice(&same.stdout).unwrap();
    assert_eq!(same_json["schema_version"], 1);
    assert_eq!(same_json["identical"], true);
    assert_eq!(same_json["pixels"]["changed_pixels"], 0);

    // compare of differing images reports a structural diff.
    let diff = Command::new(bin)
        .args(["compare", a.to_str().unwrap(), b.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(diff.status.success(), "{:?}", diff.stderr);
    let diff_json: Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(diff_json["identical"], false);
    assert_eq!(diff_json["pixels"]["changed_pixels"], 16 * 24);

    // pick-color samples one pixel through the tile pipeline.
    let color = Command::new(bin)
        .args(["pick-color", a.to_str().unwrap(), "--at", "5,7"])
        .output()
        .unwrap();
    assert!(color.status.success(), "{:?}", color.stderr);
    let color_json: Value = serde_json::from_slice(&color.stdout).unwrap();
    assert_eq!(color_json["schema_version"], 1);
    assert_eq!(color_json["x"], 5);
    assert_eq!(color_json["y"], 7);
    assert_eq!(color_json["r"], 10);
    assert_eq!(color_json["g"], 20);
    assert_eq!(color_json["b"], 30);
    assert_eq!(color_json["hex"], "#0a141e");

    assert_error_json(
        &Command::new(bin)
            .args(["pick-color", a.to_str().unwrap(), "--at", "999,0"])
            .output()
            .unwrap(),
        "error",
    );
    assert_error_json(
        &Command::new(bin)
            .args(["pick-color", a.to_str().unwrap(), "--at", "nope"])
            .output()
            .unwrap(),
        "invalid_argument",
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_watch_emits_json_events_and_exits_cleanly() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // --once: emit current images as events and exit (read-only).
    let a = dir.join("a.png");
    image::RgbImage::from_fn(16, 12, |_, _| image::Rgb([1, 2, 3]))
        .save(&a)
        .unwrap();
    let once = Command::new(bin)
        .args(["watch", dir.to_str().unwrap(), "--once"])
        .output()
        .unwrap();
    assert!(once.status.success(), "{:?}", once.stderr);
    let once_text = String::from_utf8_lossy(&once.stdout).into_owned();
    let lines: Vec<&str> = once_text.lines().collect();
    assert_eq!(lines.len(), 1);
    let ev: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(ev["event"], "image");
    assert_eq!(ev["schema_version"], 1);
    assert_eq!(ev["image"]["width"], 16);
    assert_eq!(ev["image"]["height"], 12);

    // Poll mode: wait for the `ready` line, then add a new image; exit on --max-events.
    use std::io::{BufRead, BufReader};
    let mut child = Command::new(bin)
        .args([
            "watch",
            dir.to_str().unwrap(),
            "--interval",
            "20",
            "--max-events",
            "1",
            "--timeout",
            "5000",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready_line = String::new();
    stdout.read_line(&mut ready_line).unwrap();
    let ready: Value = serde_json::from_str(ready_line.trim()).unwrap();
    assert_eq!(ready["event"], "ready");
    assert_eq!(ready["existing"], 1);

    let b = dir.join("b.png");
    image::RgbImage::from_fn(8, 8, |_, _| image::Rgb([9, 9, 9]))
        .save(&b)
        .unwrap();
    let mut image_line = String::new();
    stdout.read_line(&mut image_line).unwrap();
    let image_ev: Value = serde_json::from_str(image_line.trim()).unwrap();
    assert_eq!(image_ev["event"], "image");
    assert_eq!(image_ev["image"]["path"], b.display().to_string());
    drop(stdout);
    assert!(child.wait().unwrap().success());

    // --timeout exits cleanly with no new images and no daemon left behind.
    let timed = Command::new(bin)
        .args(["watch", dir.to_str().unwrap(), "--timeout", "50"])
        .output()
        .unwrap();
    assert!(timed.status.success(), "{:?}", timed.stderr);
    let timed_text = String::from_utf8_lossy(&timed.stdout).into_owned();
    let lines: Vec<&str> = timed_text.lines().collect();
    assert_eq!(lines.len(), 1);
    let ready: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(ready["event"], "ready");
    assert_eq!(ready["existing"], 2);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_watch_emits_typed_created_modified_deleted_events_compatibly() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-watch-typed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    use std::io::{BufRead, BufReader};
    let mut child = Command::new(bin)
        .args([
            "watch",
            dir.to_str().unwrap(),
            "--interval",
            "30",
            "--max-events",
            "3",
            "--timeout",
            "15000",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let read_image_ev = |reader: &mut BufReader<std::process::ChildStdout>| {
        loop {
            let mut l = String::new();
            let n = reader.read_line(&mut l).unwrap();
            assert!(n > 0, "watch exited early");
            let v: Value = serde_json::from_str(l.trim()).unwrap();
            if v["event"] == "image" {
                break v;
            }
        }
    };

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ready["event"], "ready");
    assert_eq!(ready["existing"], 0);

    // 1) created
    let watched = dir.join("live.png");
    image::RgbImage::from_pixel(16, 12, image::Rgb([1, 2, 3]))
        .save(&watched)
        .unwrap();
    let created = read_image_ev(&mut reader);
    // 2) modified (different dimensions -> different size + mtime)
    image::RgbImage::from_pixel(40, 30, image::Rgb([5, 6, 7]))
        .save(&watched)
        .unwrap();
    let modified = read_image_ev(&mut reader);
    // 3) deleted
    std::fs::remove_file(&watched).unwrap();
    let deleted = read_image_ev(&mut reader);

    drop(reader);
    assert!(child.wait().unwrap().success());

    for (ev, expected_type) in [
        (&created, "created"),
        (&modified, "modified"),
        (&deleted, "deleted"),
    ] {
        assert_eq!(ev["event"], "image", "legacy consumers key off event=image");
        assert_eq!(ev["event_type"], expected_type);
        assert_eq!(ev["schema_version"], 1);
        assert_eq!(ev["image"]["path"], watched.display().to_string());
        assert!(ev["timestamp"].as_str().is_some_and(|s| s.ends_with('Z')));
        assert!(ev["timestamp_ms"].as_u64().unwrap() > 0);
        let id = ev["event_id"].as_str().unwrap();
        assert!(id.split('-').count() == 2, "stable formatted id: {id}");
    }
    assert_eq!(created["image"]["width"], 16);
    assert_eq!(modified["image"]["width"], 40);
    // Deleted event still carries last known header-only metadata.
    assert_eq!(deleted["image"]["width"], 40);
    assert_ne!(created["event_id"], modified["event_id"]);
    assert_ne!(modified["event_id"], deleted["event_id"]);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_batch_dry_run_and_opt_in_execution() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let src = dir.join("a.png");
    image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8, y as u8, 128]))
        .save(&src)
        .unwrap();
    let converted = dir.join("a.jpg");
    let renamed = dir.join("b.png");
    let resized = dir.join("small.png");
    let bad_out = dir.join("a.gif");

    let plan = json!({ "operations": [
        { "op": "convert", "path": src, "out": converted },
        { "op": "rename", "from": src, "to": renamed },
        { "op": "resize", "path": renamed, "out": resized, "size": 16 },
        { "op": "convert", "path": renamed, "out": bad_out },
        { "op": "nope" }
    ] });
    let plan_path = dir.join("plan.json");
    std::fs::write(&plan_path, plan.to_string()).unwrap();

    // Dry-run (no --allow-writes): reports planned/error, writes nothing.
    let dry = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(1), "{:?}", dry.stderr); // plan has 2 invalid ops
    let dry_text = String::from_utf8_lossy(&dry.stdout).into_owned();
    let dry_json: Value = serde_json::from_str(&dry_text).unwrap();
    assert_eq!(dry_json["schema_version"], 1);
    assert_eq!(dry_json["dry_run"], true);
    let results = dry_json["results"].as_array().unwrap();
    assert_eq!(results.len(), 5);
    assert_eq!(results[0]["status"], "planned");
    assert_eq!(results[3]["status"], "error");
    assert_eq!(results[4]["status"], "error");
    assert!(!converted.exists() && !renamed.exists() && !resized.exists());

    // A valid plan with --allow-writes executes all three operations.
    let valid = json!({ "operations": [
        { "op": "convert", "path": src, "out": converted },
        { "op": "rename", "from": src, "to": renamed },
        { "op": "resize", "path": renamed, "out": resized, "size": 16 }
    ] });
    std::fs::write(&plan_path, valid.to_string()).unwrap();
    let applied = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap(), "--allow-writes"])
        .output()
        .unwrap();
    assert!(applied.status.success(), "{:?}", applied.stderr);
    let applied_text = String::from_utf8_lossy(&applied.stdout).into_owned();
    let applied_json: Value = serde_json::from_str(&applied_text).unwrap();
    assert_eq!(applied_json["dry_run"], false);
    assert!(
        applied_json["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "ok")
    );
    assert!(converted.exists() && renamed.exists() && resized.exists());
    assert_eq!(image::open(&resized).unwrap().width(), 16);
    assert!(!src.exists());

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_batch_watermark_dry_run_success_and_validation_failure() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-watermark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let src = dir.join("src.png");
    image::RgbImage::from_pixel(64, 48, image::Rgb([20, 40, 60]))
        .save(&src)
        .unwrap();
    let overlay = dir.join("logo.png");
    image::RgbaImage::from_pixel(6, 6, image::Rgba([240, 20, 20, 255]))
        .save(&overlay)
        .unwrap();
    let out = dir.join("marked.png");
    let bad_out = dir.join("bad.png");
    let plan_path = dir.join("plan.json");

    // Mixed plan: one valid watermark and one invalid (opacity out of range).
    let mixed = json!({ "operations": [
        { "op": "watermark", "path": src, "out": out,
          "watermark": { "text": "Peekaboo", "anchor": "bottom-right", "opacity": 0.75, "scale": 1 } },
        { "op": "watermark", "path": src, "out": bad_out,
          "watermark": { "text": "x", "opacity": 2.0 } }
    ] });
    std::fs::write(&plan_path, mixed.to_string()).unwrap();

    // Dry-run validates both without writing; one error makes exit code 1.
    let dry = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(1), "{:?}", dry.stderr);
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["schema_version"], 1);
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["results"][0]["status"], "planned");
    assert_eq!(dry_json["results"][0]["op"], "watermark");
    assert_eq!(dry_json["results"][1]["status"], "error");
    assert!(
        dry_json["results"][1]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("opacity")
    );
    assert!(!out.exists() && !bad_out.exists());

    // Valid plan with --allow-writes produces the watermarked image.
    let valid = json!({ "operations": [
        { "op": "watermark", "path": src, "out": out,
          "watermark": { "text": "Peekaboo", "anchor": "bottom-right", "opacity": 0.75, "scale": 1 } },
        { "op": "watermark", "path": src, "out": dir.join("logo_out.png"),
          "watermark": { "image": overlay, "anchor": "top-left", "opacity": 1.0, "margin": 4 } }
    ] });
    std::fs::write(&plan_path, valid.to_string()).unwrap();
    let applied = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap(), "--allow-writes"])
        .output()
        .unwrap();
    assert!(applied.status.success(), "{:?}", applied.stderr);
    let applied_json: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied_json["dry_run"], false);
    assert!(
        applied_json["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "ok")
    );
    let marked = image::open(&out).unwrap().to_rgb8();
    assert_eq!((marked.width(), marked.height()), (64, 48));
    assert!(
        marked.pixels().any(|p| p[0] > 80 || p[1] > 80 || p[2] > 80),
        "watermark text must be visible in the output"
    );
    let logo = image::open(dir.join("logo_out.png")).unwrap().to_rgb8();
    assert_eq!(logo.get_pixel(4, 4), &image::Rgb([240, 20, 20]));
    assert_eq!(logo.get_pixel(0, 0), &image::Rgb([20, 40, 60]));

    // Validation failure alone: exit 1 and no output file.
    let invalid = json!({ "operations": [
        { "op": "watermark", "path": src, "out": bad_out,
          "watermark": { "text": "x", "anchor": "nowhere" } }
    ] });
    std::fs::write(&plan_path, invalid.to_string()).unwrap();
    let failed = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap(), "--allow-writes"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    let failed_json: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(failed_json["results"][0]["status"], "error");
    assert!(
        failed_json["results"][0]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("anchor")
    );
    assert!(!bad_out.exists());

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_batch_normalises_exif_orientation_for_convert_and_resize() {
    let dir =
        std::env::temp_dir().join(format!("peekaboo-cli-batch-orient-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let src = dir.join("oriented.jpg");
    write_oriented_jpeg(&src, 6);

    let info = Command::new(bin)
        .args(["info", src.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(info.status.success(), "{:?}", info.stderr);
    let info_json: Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(
        (
            info_json["dimensions"]["display"]["width"].as_u64(),
            info_json["dimensions"]["display"]["height"].as_u64()
        ),
        (Some(48), Some(64))
    );

    let converted_png = dir.join("converted.png");
    let converted_jpg = dir.join("converted.jpg");
    let resized = dir.join("resized.png");
    let plan = json!({ "operations": [
        { "op": "convert", "path": src, "out": converted_png },
        { "op": "convert", "path": src, "out": converted_jpg },
        { "op": "resize", "path": src, "out": resized, "size": 32 }
    ] });
    let plan_path = dir.join("plan.json");
    std::fs::write(&plan_path, plan.to_string()).unwrap();
    let out = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap(), "--allow-writes"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);

    let png = image::open(&converted_png).unwrap();
    assert_eq!((png.width(), png.height()), (48, 64));
    let jpg = image::open(&converted_jpg).unwrap();
    assert_eq!((jpg.width(), jpg.height()), (48, 64));
    let thumb = image::open(&resized).unwrap().to_rgb8();
    assert_eq!((thumb.width(), thumb.height()), (24, 32));
    // Orientation 6 rotates the raw top-left red quadrant into display top-right; the
    // display top-left corner comes from the raw bottom-left blue quadrant.
    let top_left = thumb.get_pixel(6, 8);
    assert!(
        top_left[2] > 150 && top_left[0] < 90,
        "display top-left should be blue, got {top_left:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn view_rejects_missing_path_bad_profile_and_missing_gui() {
    let dir = std::env::temp_dir().join(format!("peekaboo-view-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("sample.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
        .save(&png)
        .unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    assert_error_json(
        &Command::new(bin)
            .args(["view", dir.join("nope.png").to_str().unwrap()])
            .output()
            .unwrap(),
        "io_error",
    );
    assert_error_json(
        &Command::new(bin)
            .args(["view", png.to_str().unwrap(), "--profile", "huge"])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .env("PEEKABOO_GUI", dir.join("missing-gui"))
            .args(["view", png.to_str().unwrap()])
            .output()
            .unwrap(),
        "io_error",
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn view_launches_gui_with_path_and_profile() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("peekaboo-view-ok-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("sample.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
        .save(&png)
        .unwrap();
    let args_file = dir.join("args.txt");
    let script = dir.join("fake-gui.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
            args_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let out = Command::new(bin)
        .env("PEEKABOO_GUI", &script)
        .args(["view", png.to_str().unwrap(), "--profile", "lean"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["exit_code"], 0);
    assert_eq!(v["path"], png.to_string_lossy().as_ref());
    assert_eq!(v["gui"], script.to_string_lossy().as_ref());

    let received = std::fs::read_to_string(&args_file).unwrap();
    let args: Vec<&str> = received.lines().collect();
    assert_eq!(args, vec![png.to_str().unwrap(), "--profile", "lean"]);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn exif_emits_metadata_json_and_handles_missing_or_absent_exif() {
    let dir = std::env::temp_dir().join(format!("peekaboo-exif-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // Minimal JPEG with a little-endian EXIF APP1 (Make + ISO 400).
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    let mut tiff: Vec<u8> = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD0 entry
    tiff.extend_from_slice(&0x010Fu16.to_le_bytes()); // Make
    tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
    tiff.extend_from_slice(&4u32.to_le_bytes()); // "Cam\0"
    tiff.extend_from_slice(b"Cam\0"); // inline value (<= 4 bytes)
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    jpeg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    jpeg.extend_from_slice(&payload);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    let jpg = dir.join("exif.jpg");
    std::fs::write(&jpg, jpeg).unwrap();

    let out = Command::new(bin)
        .args(["exif", jpg.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["tag"], 0x010F);
    assert_eq!(entries[0]["name"], "Make");
    assert_eq!(entries[0]["value"], "Cam");

    let png = dir.join("plain.png");
    image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
        .save(&png)
        .unwrap();
    let plain = Command::new(bin)
        .args(["exif", png.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(plain.status.success(), "stderr: {:?}", plain.stderr);
    let plain_v: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(plain_v["schema_version"], 1);
    assert_eq!(plain_v["entries"], json!([]));

    assert_error_json(
        &Command::new(bin)
            .args(["exif", dir.join("missing.jpg").to_str().unwrap()])
            .output()
            .unwrap(),
        "io_error",
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn histogram_emits_channels_buckets_stride_and_structured_errors() {
    let dir = std::env::temp_dir().join(format!("peekaboo-hist-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("two.png");
    let mut img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 30, 255]));
    img.put_pixel(0, 0, image::Rgba([250, 0, 100, 255]));
    img.save(&png).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let out = Command::new(bin)
        .args(["histogram", png.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["bins"], 256);
    assert_eq!(v["sampled_pixels"], 64);
    assert_eq!(v["approximate"], false);
    assert_eq!(v["red"].as_array().unwrap().len(), 256);
    assert_eq!(v["red"][10], 63);
    assert_eq!(v["red"][250], 1);
    assert_eq!(v["green"][200], 63);
    assert_eq!(v["blue"][100], 1);
    assert_eq!(
        v["luma"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_u64())
            .sum::<u64>(),
        64
    );
    assert!(v["peak_bytes"].as_u64().unwrap() <= 512 * 512 * 4);

    let buckets = Command::new(bin)
        .args(["histogram", png.to_str().unwrap(), "--buckets", "4"])
        .output()
        .unwrap();
    assert!(buckets.status.success(), "stderr: {:?}", buckets.stderr);
    let b: Value = serde_json::from_slice(&buckets.stdout).unwrap();
    assert_eq!(b["bins"], 4);
    assert_eq!(b["red"].as_array().unwrap().len(), 4);
    // Red 10 falls in bucket 0, red 250 in bucket 3; sums conserve sampled_pixels.
    assert_eq!(b["red"][0], 63);
    assert_eq!(b["red"][3], 1);
    assert_eq!(
        b["green"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_u64())
            .sum::<u64>(),
        64
    );
    assert_eq!(
        b["luma"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_u64())
            .sum::<u64>(),
        64
    );

    let sub = Command::new(bin)
        .args(["histogram", png.to_str().unwrap(), "--stride", "2"])
        .output()
        .unwrap();
    assert!(sub.status.success(), "stderr: {:?}", sub.stderr);
    let s: Value = serde_json::from_slice(&sub.stdout).unwrap();
    assert_eq!(s["sampled_pixels"], 16);
    assert_eq!(s["approximate"], true);

    assert_error_json(
        &Command::new(bin)
            .args(["histogram", png.to_str().unwrap(), "--stride", "0"])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .args(["histogram", png.to_str().unwrap(), "--buckets", "257"])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .args(["histogram", dir.join("missing.png").to_str().unwrap()])
            .output()
            .unwrap(),
        "io_error",
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn inspect_emits_magnifier_grid_channel_isolation_and_structured_errors() {
    let dir = std::env::temp_dir().join(format!("peekaboo-inspect-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("grid.png");
    let mut img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
    img.put_pixel(3, 4, image::Rgba([100, 150, 200, 128]));
    img.save(&png).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // Default: 15 px grid clipped to the 8x8 image (whole image), centre pixel reported with hex.
    let out = Command::new(bin)
        .args(["inspect", png.to_str().unwrap(), "--at", "3,4"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["image"]["width"], 8);
    assert_eq!(v["image"]["height"], 8);
    assert_eq!(v["channel"], "rgb");
    assert_eq!(v["at"]["x"], 3);
    assert_eq!(v["at"]["y"], 4);
    assert_eq!(v["grid"]["width"], 8);
    assert_eq!(v["grid"]["height"], 8);
    assert_eq!(v["pixel"]["rgba"], json!([100, 150, 200, 128]));
    assert_eq!(v["pixel"]["hex"], "#6496c8");
    assert_eq!(v["pixel"]["isolated"], json!([100, 150, 200, 128]));
    assert_eq!(v["pixels"].as_array().unwrap().len(), 64);
    assert_eq!(v["pixels"][4 * 8 + 3], json!([100, 150, 200, 128]));

    // Channel isolation: r shows the red channel as grey in pixels and pixel.isolated.
    let red = Command::new(bin)
        .args([
            "inspect",
            png.to_str().unwrap(),
            "--at",
            "3,4",
            "--size",
            "3",
            "--channel",
            "r",
        ])
        .output()
        .unwrap();
    assert!(red.status.success(), "stderr: {:?}", red.stderr);
    let r: Value = serde_json::from_slice(&red.stdout).unwrap();
    assert_eq!(r["channel"], "r");
    assert_eq!(r["grid"]["width"], 3);
    assert_eq!(r["grid"]["height"], 3);
    assert_eq!(r["pixel"]["rgba"], json!([100, 150, 200, 128]));
    assert_eq!(r["pixel"]["isolated"], json!([100, 100, 100, 255]));
    assert_eq!(r["pixels"].as_array().unwrap().len(), 9);
    assert_eq!(r["pixels"][4], json!([100, 100, 100, 255]));
    assert_eq!(r["pixels"][0], json!([10, 10, 10, 255]));

    // Luma uses the histogram's integer Rec.601 formula.
    let luma = Command::new(bin)
        .args([
            "inspect",
            png.to_str().unwrap(),
            "--at",
            "3,4",
            "--size",
            "1",
            "--channel",
            "luma",
        ])
        .output()
        .unwrap();
    assert!(luma.status.success(), "stderr: {:?}", luma.stderr);
    let l: Value = serde_json::from_slice(&luma.stdout).unwrap();
    let y = (299 * 100 + 587 * 150 + 114 * 200) / 1000;
    assert_eq!(l["pixel"]["isolated"], json!([y, y, y, 255]));

    // ROI clipping keeps the grid inside the region; out-of-region points fail.
    let roi = Command::new(bin)
        .args([
            "inspect",
            png.to_str().unwrap(),
            "--at",
            "1,1",
            "--size",
            "7",
            "--region",
            "0,0,4,4",
        ])
        .output()
        .unwrap();
    assert!(roi.status.success(), "stderr: {:?}", roi.stderr);
    let rv: Value = serde_json::from_slice(&roi.stdout).unwrap();
    assert_eq!(rv["grid"]["width"], 4);
    assert_eq!(rv["grid"]["height"], 4);

    assert_error_json(
        &Command::new(bin)
            .args([
                "inspect",
                png.to_str().unwrap(),
                "--at",
                "6,6",
                "--region",
                "0,0,4,4",
            ])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .args(["inspect", png.to_str().unwrap(), "--at", "9,0"])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .args([
                "inspect",
                png.to_str().unwrap(),
                "--at",
                "0,0",
                "--channel",
                "cmyk",
            ])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .args([
                "inspect",
                png.to_str().unwrap(),
                "--at",
                "0,0",
                "--size",
                "0",
            ])
            .output()
            .unwrap(),
        "invalid_argument",
    );
    assert_error_json(
        &Command::new(bin)
            .args([
                "inspect",
                dir.join("missing.png").to_str().unwrap(),
                "--at",
                "0,0",
            ])
            .output()
            .unwrap(),
        "io_error",
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pack_commands_are_offline_opt_in_and_structured() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-pack-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let packs_dir = dir.join("packs");
    let manifest = dir.join("packs.json");
    std::fs::create_dir_all(&dir).unwrap();
    // Loopback on an unused port: refuses immediately with no external network needed.
    let manifest_json = json!({
        "schema_version": 1,
        "packs": [{
            "name": "echo",
            "version": "0.1.0",
            "url": "https://127.0.0.1:1/peekaboo-echo",
            "sha256": "0".repeat(64),
            "binary": pack_binary_name("peekaboo-echo"),
            "idle_secs": 1
        }]
    });
    std::fs::write(&manifest, manifest_json.to_string()).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let run = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PEEKABOO_PACKS_DIR", &packs_dir)
            .env("PEEKABOO_PACKS_MANIFEST", &manifest)
            .output()
            .unwrap()
    };

    let list = run(&["pack", "list"]);
    assert!(list.status.success(), "stderr: {:?}", list.stderr);
    let v: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["packs"].as_array().unwrap().len(), 1);
    assert_eq!(v["packs"][0]["name"], "echo");
    assert_eq!(v["packs"][0]["installed"], false);
    assert!(
        !packs_dir.exists(),
        "list must never create or download packs"
    );

    assert_error_json(&run(&["pack", "install", "echo"]), "write_denied");
    assert_error_json(&run(&["pack", "remove", "echo"]), "write_denied");
    assert_error_json(
        &run(&["pack", "run", "echo", "--request", "{\"op\":\"ping\"}"]),
        "pack_missing",
    );
    assert_error_json(
        &run(&["pack", "run", "unknown", "--request", "{}"]),
        "pack_not_found",
    );
    assert_error_json(
        &run(&["pack", "run", "echo", "--request", "[1,2]"]),
        "invalid_argument",
    );
    assert_error_json(
        &run(&["pack", "install", "echo", "--allow-writes"]),
        "pack_download_error",
    );
    assert_error_json(
        &run(&["pack", "run", "echo", "--request", "{}", "--allow-download"]),
        "pack_download_error",
    );

    // The core viewer works with no pack store and no manifest at all.
    let offline_dir = dir.join("never-created");
    let png = dir.join("sample.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
        .save(&png)
        .unwrap();
    let info = Command::new(bin)
        .args(["info", png.to_str().unwrap()])
        .env("PEEKABOO_PACKS_DIR", &offline_dir)
        .env_remove("PEEKABOO_PACKS_MANIFEST")
        .output()
        .unwrap();
    assert!(info.status.success(), "stderr: {:?}", info.stderr);
    let info_json: Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(info_json["dimensions"]["display"]["width"], 4);
    assert!(!offline_dir.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let script =
            "#!/bin/sh\nwhile IFS= read -r line; do printf '{\"echo\":%s}\\n' \"$line\"; done\n";
        let pack_bin = packs_dir
            .join("echo/0.1.0")
            .join(pack_binary_name("peekaboo-echo"));
        std::fs::create_dir_all(pack_bin.parent().unwrap()).unwrap();
        std::fs::write(&pack_bin, script).unwrap();
        let mut perms = std::fs::metadata(&pack_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&pack_bin, perms).unwrap();

        let sha = peekaboo_packs::sha256_file(&pack_bin).unwrap();
        let mut spec = manifest_json.clone();
        spec["packs"][0]["sha256"] = json!(sha);
        std::fs::write(&manifest, spec.to_string()).unwrap();

        let listed: Value = serde_json::from_slice(&run(&["pack", "list"]).stdout).unwrap();
        assert_eq!(listed["packs"][0]["installed"], true);

        let called = run(&["pack", "run", "echo", "--request", "{\"op\":\"ping\"}"]);
        assert!(called.status.success(), "stderr: {:?}", called.stderr);
        let result: Value = serde_json::from_slice(&called.stdout).unwrap();
        assert_eq!(result["schema_version"], 1);
        assert_eq!(result["pack"], "echo");
        assert_eq!(result["downloaded"], false);
        assert_eq!(result["response"]["echo"]["op"], "ping");

        let removed = run(&["pack", "remove", "echo", "--allow-writes"]);
        assert!(removed.status.success(), "stderr: {:?}", removed.stderr);
        let removed_json: Value = serde_json::from_slice(&removed.stdout).unwrap();
        assert_eq!(removed_json["removed"], true);
        let listed: Value = serde_json::from_slice(&run(&["pack", "list"]).stdout).unwrap();
        assert_eq!(listed["packs"][0]["installed"], false);

        // Local-only pack (no URL) installs from a built binary with digest verification.
        let mut local_spec = spec.clone();
        local_spec["packs"][0]
            .as_object_mut()
            .unwrap()
            .remove("url");
        std::fs::write(&manifest, local_spec.to_string()).unwrap();
        let source = dir.join("built-echo");
        std::fs::write(&source, script).unwrap();
        let installed = run(&[
            "pack",
            "install",
            "echo",
            "--allow-writes",
            "--from-local",
            source.to_str().unwrap(),
        ]);
        assert!(installed.status.success(), "stderr: {:?}", installed.stderr);
        let installed_json: Value = serde_json::from_slice(&installed.stdout).unwrap();
        assert_eq!(installed_json["downloaded"], false);
        assert_eq!(installed_json["sha256"], sha);
        let listed: Value = serde_json::from_slice(&run(&["pack", "list"]).stdout).unwrap();
        assert_eq!(listed["packs"][0]["downloadable"], false);
        assert_eq!(listed["packs"][0]["installed"], true);
        assert!(
            run(&["pack", "run", "echo", "--request", "{}"])
                .status
                .success()
        );
    }

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_pack_status_quarantine_reset_and_digest_mismatch() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-pack-status-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let packs_dir = dir.join("packs");
    let manifest = dir.join("packs.json");
    std::fs::create_dir_all(&dir).unwrap();
    let binary = if cfg!(target_os = "windows") {
        "peekaboo-crash.exe"
    } else {
        "peekaboo-crash"
    };
    let payload = b"#!/bin/sh\nexit 1\n";
    let source = dir.join("built-crash");
    std::fs::write(&source, payload).unwrap();
    let sha = peekaboo_packs::sha256_file(&source).unwrap();
    let manifest_json = json!({
        "schema_version": 1,
        "packs": [{
            "name": "crash",
            "version": "0.1.0",
            "sha256": sha,
            "binary": binary,
            "idle_secs": 1,
            "timeout_secs": 5,
            "description": "crash loop fixture"
        }]
    });
    std::fs::write(&manifest, manifest_json.to_string()).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let run = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PEEKABOO_PACKS_DIR", &packs_dir)
            .env("PEEKABOO_PACKS_MANIFEST", &manifest)
            .output()
            .unwrap()
    };

    // status before install: declared but unavailable, with a reason and host platform.
    let status = run(&["pack", "status", "--json"]);
    assert!(status.status.success(), "stderr: {:?}", status.stderr);
    let v: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["platform"], std::env::consts::OS);
    assert_eq!(v["packs"][0]["name"], "crash");
    assert_eq!(v["packs"][0]["version"], "0.1.0");
    assert_eq!(v["packs"][0]["platform"], std::env::consts::OS);
    assert_eq!(v["packs"][0]["available"], false);
    assert_eq!(v["packs"][0]["quarantined"], false);
    assert!(
        v["packs"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("not installed")
    );
    assert_error_json(&run(&["pack", "status", "ghost"]), "pack_not_found");

    // Install locally, then confirm status flips to available with no reason.
    let installed = run(&[
        "pack",
        "install",
        "crash",
        "--allow-writes",
        "--from-local",
        source.to_str().unwrap(),
    ]);
    assert!(installed.status.success(), "stderr: {:?}", installed.stderr);
    let status = run(&["pack", "status", "crash"]);
    let v: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(v["packs"].as_array().unwrap().len(), 1);
    assert_eq!(v["packs"][0]["installed"], true);
    assert_eq!(v["packs"][0]["available"], true);
    assert_eq!(v["packs"][0]["quarantined"], false);
    assert!(v["packs"][0]["reason"].is_null(), "{v}");

    // A pinned SHA-256 mismatch refuses to launch with a structured error.
    let installed_bin = packs_dir.join("crash").join("0.1.0").join(binary);
    std::fs::write(&installed_bin, b"tampered bytes").unwrap();
    let mismatch = run(&["pack", "run", "crash", "--request", "{}"]);
    assert_error_json(&mismatch, "pack_digest_mismatch");
    let status: Value = serde_json::from_slice(&run(&["pack", "status"]).stdout).unwrap();
    assert_eq!(status["packs"][0]["available"], false);
    assert!(
        status["packs"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("digest mismatch")
    );
    std::fs::write(&installed_bin, payload).unwrap();
    let status: Value = serde_json::from_slice(&run(&["pack", "status"]).stdout).unwrap();
    assert_eq!(status["packs"][0]["available"], true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&installed_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&installed_bin, perms).unwrap();

        // Three crashes within five minutes quarantine the sidecar.
        for attempt in 1..=3 {
            let out = run(&["pack", "run", "crash", "--request", "{}"]);
            assert_error_json(&out, "pack_error");
            let status: Value = serde_json::from_slice(&run(&["pack", "status"]).stdout).unwrap();
            if attempt < 3 {
                assert_eq!(status["packs"][0]["quarantined"], false);
                assert_eq!(status["packs"][0]["available"], true);
            } else {
                assert_eq!(status["packs"][0]["quarantined"], true);
                assert_eq!(status["packs"][0]["available"], false);
                let reason = status["packs"][0]["reason"].as_str().unwrap();
                assert!(reason.contains("peekaboo pack reset crash"), "{reason}");
            }
        }

        // Quarantined: launching is refused with a structured error.
        let blocked = assert_error_json(
            &run(&["pack", "run", "crash", "--request", "{}"]),
            "pack_quarantined",
        );
        assert!(
            blocked["error"]["message"]
                .as_str()
                .unwrap()
                .contains("peekaboo pack reset crash")
        );

        // Explicit reset clears the quarantine and allows a launch attempt again.
        let reset = run(&["pack", "reset", "crash"]);
        assert!(reset.status.success(), "stderr: {:?}", reset.stderr);
        let reset_json: Value = serde_json::from_slice(&reset.stdout).unwrap();
        assert_eq!(reset_json["schema_version"], 1);
        assert_eq!(reset_json["name"], "crash");
        assert_eq!(reset_json["reset"], true);
        let again: Value =
            serde_json::from_slice(&run(&["pack", "reset", "crash"]).stdout).unwrap();
        assert_eq!(again["reset"], false);

        let status: Value = serde_json::from_slice(&run(&["pack", "status"]).stdout).unwrap();
        assert_eq!(status["packs"][0]["quarantined"], false);
        assert_eq!(status["packs"][0]["available"], true);
        assert!(status["packs"][0]["reason"].is_null());
        // Launch is attempted again (and crashes once, which is below the threshold).
        assert_error_json(
            &run(&["pack", "run", "crash", "--request", "{}"]),
            "pack_error",
        );
        let status: Value = serde_json::from_slice(&run(&["pack", "status"]).stdout).unwrap();
        assert_eq!(status["packs"][0]["quarantined"], false);
    }

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn formats_report_and_unsupported_format_error() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-formats-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let formats = Command::new(bin).arg("formats").output().unwrap();
    assert!(formats.status.success(), "stderr: {:?}", formats.stderr);
    let report: Value = serde_json::from_slice(&formats.stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert!(!report["platform"].as_str().unwrap().is_empty());
    let rows = report["formats"].as_array().unwrap();
    let row = |name: &str| {
        rows.iter()
            .find(|r| r["format"] == name)
            .unwrap_or_else(|| panic!("formats report is missing {name}"))
            .clone()
    };
    assert_eq!(row("JPEG")["decoder"], "builtin");
    assert_eq!(row("JPEG")["available"], true);
    assert!(
        row("JPEG").get("hint").is_none(),
        "available formats carry no hint"
    );
    assert_eq!(row("PNG")["available"], true);
    for name in ["HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG", "RAW"] {
        let r = row(name);
        assert_eq!(r["decoder"], "optional", "{name}");
        assert_eq!(r["available"], false, "{name}");
        assert!(
            r["hint"]
                .as_str()
                .unwrap()
                .contains("not decoded by this build"),
            "{name} hint must explain the missing decoder"
        );
    }
    assert_eq!(row("PSD/PSB")["extensions"], json!(["psd", "psb"]));
    assert_eq!(row("SVG")["extensions"], json!(["svg", "svgz"]));

    // A HEIC header must fail with a named structured error, not a generic decode error.
    let mut heic = Vec::new();
    heic.extend_from_slice(&24u32.to_be_bytes());
    heic.extend_from_slice(b"ftypheic");
    heic.extend_from_slice(&0u32.to_be_bytes());
    heic.extend_from_slice(b"mif1heic");
    let path = dir.join("photo.heic");
    std::fs::write(&path, &heic).unwrap();
    let out = Command::new(bin)
        .args(["info", path.to_str().unwrap()])
        .output()
        .unwrap();
    let err = assert_error_json(&out, "unsupported_format");
    assert_eq!(err["error"]["format"], "HEIC");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("unsupported format HEIC:")
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pixel_commands_accept_profile_flag_and_env_and_name_profile_in_errors() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("a.png");
    image::RgbaImage::from_pixel(32, 24, image::Rgba([12, 34, 56, 255]))
        .save(&png)
        .unwrap();
    let png_str = png.to_str().unwrap();
    let missing = dir.join("missing.png");
    let missing_str = missing.to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // Default profile (no flag, no env) works.
    let out = Command::new(bin)
        .args(["pick-color", png_str, "--at", "3,4"])
        .env_remove("PEEKABOO_PROFILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let sample: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(sample["r"], 12);
    assert_eq!(sample["g"], 34);
    assert_eq!(sample["b"], 56);

    // PEEKABOO_PROFILE env is honoured on pixel commands.
    let out = Command::new(bin)
        .args(["histogram", png_str, "--buckets", "4"])
        .env("PEEKABOO_PROFILE", "lean")
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let hist: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(hist["sampled_pixels"], 32 * 24);
    assert_eq!(hist["bins"], 4);

    // --profile flag overrides PEEKABOO_PROFILE: env would fail if read, flag succeeds.
    let out = Command::new(bin)
        .args(["compare", png_str, png_str, "--profile", "roomy"])
        .env("PEEKABOO_PROFILE", "bogus-env")
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let cmp: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cmp["identical"], true);

    // Unknown --profile value names --profile and the offending value.
    let out = Command::new(bin)
        .args(["pick-color", png_str, "--at", "0,0", "--profile", "huge"])
        .env("PEEKABOO_PROFILE", "lean")
        .output()
        .unwrap();
    let err = assert_error_json(&out, "invalid_argument");
    let msg = err["error"]["message"].as_str().unwrap();
    assert!(msg.contains("--profile") && msg.contains("huge"), "{msg}");

    // Unknown PEEKABOO_PROFILE value names the env var and the offending value.
    let out = Command::new(bin)
        .args(["pick-color", png_str, "--at", "0,0"])
        .env("PEEKABOO_PROFILE", "bogus-env")
        .output()
        .unwrap();
    let err = assert_error_json(&out, "invalid_argument");
    let msg = err["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("PEEKABOO_PROFILE") && msg.contains("bogus-env"),
        "{msg}"
    );

    // Out-of-bounds pick-color keeps machine code "error" and names the selected profile.
    let out = Command::new(bin)
        .args(["pick-color", png_str, "--at", "99,99", "--profile", "lean"])
        .env("PEEKABOO_PROFILE", "roomy")
        .output()
        .unwrap();
    let err = assert_error_json(&out, "error");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("(profile 'lean')"),
        "{err}"
    );

    // Missing input keeps io_error and names the profile for compare / histogram / thumb.
    for args in [
        vec!["compare", png_str, missing_str, "--profile", "roomy"],
        vec!["histogram", missing_str, "--profile", "roomy"],
        vec!["thumb", missing_str, "--allow-writes", "--profile", "roomy"],
    ] {
        let out = Command::new(bin)
            .args(&args)
            .env_remove("PEEKABOO_PROFILE")
            .output()
            .unwrap();
        let err = assert_error_json(&out, "io_error");
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("(profile 'roomy')"),
            "{args:?}: {err}"
        );
    }

    // Batch convert failure names the profile in item details and stderr summary.
    let plan_path = dir.join("plan.json");
    std::fs::write(
        &plan_path,
        serde_json::to_string(&json!({
            "operations": [
                {"op": "convert", "path": missing_str, "out": dir.join("out.png").to_str().unwrap()}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let out = Command::new(bin)
        .args(["batch", plan_path.to_str().unwrap(), "--allow-writes"])
        .env("PEEKABOO_PROFILE", "lean")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "stdout: {:?}", out.stdout);
    let stderr_json: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(
        stderr_json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("(profile 'lean')"),
        "{stderr_json}"
    );
    let stdout_json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stdout_json["results"][0]["status"], "error");
    assert!(
        stdout_json["results"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("(profile 'lean')"),
        "{stdout_json}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(windows)]
mod windows_assoc {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    static SEQ: AtomicU32 = AtomicU32::new(0);

    struct RegRoot {
        key: String,
        dir: PathBuf,
    }

    impl Drop for RegRoot {
        fn drop(&mut self) {
            let _ = Command::new("reg.exe")
                .args(["delete", &self.key, "/f"])
                .output();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fresh(name: &str) -> RegRoot {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let key = format!(
            r"HKCU\Software\PeekabooAssocTest-{}-{seq}",
            std::process::id()
        );
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-assoc-test-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = Command::new("reg.exe")
            .args(["delete", &key, "/f"])
            .output();
        RegRoot { key, dir }
    }

    fn reg_ok(args: &[&str]) -> bool {
        Command::new("reg.exe")
            .args(args)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn reg_text(args: &[&str]) -> String {
        let out = Command::new("reg.exe").args(args).output().unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn run_assoc(
        bin: &str,
        root: &RegRoot,
        packs_dir: Option<&Path>,
        args: &[&str],
    ) -> std::process::Output {
        let mut cmd = Command::new(bin);
        cmd.args(args).env("PEEKABOO_ASSOC_REG_ROOT", &root.key);
        if let Some(dir) = packs_dir {
            cmd.env("PEEKABOO_PACKS_DIR", dir);
            cmd.env_remove("PEEKABOO_PACKS_MANIFEST");
        }
        cmd.output().unwrap()
    }

    fn json_ok(out: &std::process::Output) -> Value {
        assert!(
            out.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    #[test]
    fn cli_assoc_status_dry_run_apply_remove_and_launch_view() {
        let bin = env!("CARGO_BIN_EXE_peekaboo");
        let root = fresh("basic");
        let packs = root.dir.join("packs-empty");
        std::fs::create_dir_all(&packs).unwrap();

        let status = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "status"]));
        assert_eq!(status["supported"], true);
        assert_eq!(status["registered"], false);
        assert_eq!(status["launch_command_ok"], false);
        let formats = status["formats"].as_array().unwrap();
        assert!(
            formats
                .iter()
                .any(|f| f["format"] == "JPEG" && f["available"] == true)
        );
        let heic = formats.iter().find(|f| f["format"] == "HEIC").unwrap();
        assert_eq!(heic["available"], false);
        assert_eq!(heic["associated"], false);

        let preview = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "install"]));
        assert_eq!(preview["dry_run"], true);
        assert_eq!(preview["applied"], false);
        let extensions: Vec<&str> = preview["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(extensions, [".jpeg", ".jpg", ".png"]);
        assert!(
            preview["skipped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["format"] == "HEIC"),
            "uninstalled codec pack must be reported as skipped"
        );
        assert!(
            !reg_ok(&["query", &root.key]),
            "dry-run preview must not create registry keys"
        );

        let applied = json_ok(&run_assoc(
            bin,
            &root,
            Some(&packs),
            &["assoc", "install", "--allow-writes"],
        ));
        assert_eq!(applied["dry_run"], false);
        assert_eq!(applied["applied"], true);
        let command = applied["command"].as_str().unwrap().to_string();
        assert!(
            command.ends_with(r#" view "%1""#),
            "command must invoke the view subcommand: {command}"
        );
        assert!(
            reg_ok(&["query", &format!(r"{}\Peekaboo.Image", root.key)]),
            "ProgID key must exist after install"
        );
        let actual = reg_text(&[
            "query",
            &format!(r"{}\Peekaboo.Image\shell\open\command", root.key),
            "/ve",
        ]);
        assert!(
            actual.contains("view \"%1\""),
            "registered command: {actual}"
        );
        assert!(!reg_ok(&["query", &format!(r"{}\.heic", root.key)]));
        assert!(reg_ok(&[
            "query",
            &format!(r"{}\.png\OpenWithProgids", root.key),
            "/v",
            "Peekaboo.Image"
        ]));

        let status = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "status"]));
        assert_eq!(status["registered"], true);
        assert_eq!(status["launch_command_ok"], true);
        assert_eq!(status["command"], applied["command"]);

        // Simulate double-click: run the registered command line with %1 replaced by an image.
        // PEEKABOO_GUI points at a tiny batch file that records the argument it receives and
        // exits 0, proving `peekaboo.exe view "%1"` reaches the GUI launcher with the clicked file.
        let png = root.dir.join("clicked.png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
            .save(&png)
            .unwrap();
        let gui = root.dir.join("fake-gui.cmd");
        let captured = root.dir.join("captured.txt");
        std::fs::write(
            &gui,
            format!(
                "@echo off\r\necho %~1>\"{}\"\r\nexit /b 0\r\n",
                captured.display()
            ),
        )
        .unwrap();
        let filled = command.replace("\"%1\"", &format!("\"{}\"", png.to_string_lossy()));
        let launched = Command::new("cmd.exe")
            .arg("/C")
            .raw_arg(format!("\"{filled}\""))
            .env("PEEKABOO_GUI", &gui)
            .env("PEEKABOO_PACKS_DIR", &packs)
            .output()
            .unwrap();
        let viewed = json_ok(&launched);
        assert_eq!(viewed["exit_code"], 0);
        assert_eq!(viewed["path"], png.to_string_lossy().as_ref());
        assert_eq!(
            std::fs::read_to_string(&captured).unwrap().trim(),
            png.to_string_lossy()
        );
        assert!(
            viewed["gui"]
                .as_str()
                .unwrap()
                .to_ascii_lowercase()
                .ends_with("fake-gui.cmd")
        );

        // Another viewer value must survive removal.
        assert!(reg_ok(&[
            "add",
            &format!(r"{}\.png\OpenWithProgids", root.key),
            "/v",
            "Other.Viewer",
            "/t",
            "REG_SZ",
            "/d",
            "",
            "/f"
        ]));

        let rm_preview = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "remove"]));
        assert_eq!(rm_preview["dry_run"], true);
        assert_eq!(rm_preview["applied"], false);
        let status = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "status"]));
        assert_eq!(status["registered"], true, "remove preview must not delete");

        json_ok(&run_assoc(
            bin,
            &root,
            Some(&packs),
            &["assoc", "remove", "--allow-writes"],
        ));
        let status = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "status"]));
        assert_eq!(status["registered"], false);
        assert_eq!(status["launch_command_ok"], false);
        assert!(!reg_ok(&[
            "query",
            &format!(r"{}\Peekaboo.Image", root.key)
        ]));
        assert!(!reg_ok(&["query", &format!(r"{}\.jpg", root.key)]));
        assert!(!reg_ok(&["query", &format!(r"{}\.jpeg", root.key)]));
        assert!(reg_ok(&[
            "query",
            &format!(r"{}\.png\OpenWithProgids", root.key),
            "/v",
            "Other.Viewer"
        ]));
        assert!(!reg_ok(&[
            "query",
            &format!(r"{}\.png\OpenWithProgids", root.key),
            "/v",
            "Peekaboo.Image"
        ]));

        assert_error_json(
            &run_assoc(
                bin,
                &root,
                Some(&packs),
                &["assoc", "install", "--allow-writes", "--dry-run"],
            ),
            "invalid_argument",
        );
    }

    #[test]
    fn cli_assoc_install_associates_optional_formats_only_with_codec_pack() {
        let bin = env!("CARGO_BIN_EXE_peekaboo");
        let root = fresh("pack");
        let packs = root.dir.join("packs-home");
        let codec_dir = packs.join("codec").join("0.2.0");
        std::fs::create_dir_all(&codec_dir).unwrap();
        std::fs::write(codec_dir.join(pack_binary_name("peekaboo-codec")), b"test").unwrap();
        std::fs::write(
            packs.join("packs.json"),
            json!({
                "schema_version": 1,
                "packs": [{
                    "name": "codec",
                    "version": "0.2.0",
                    "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
                    "binary": pack_binary_name("peekaboo-codec"),
                    "description": "test codec pack"
                }]
            })
            .to_string(),
        )
        .unwrap();

        let status = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "status"]));
        let heic = status["formats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["format"] == "HEIC")
            .unwrap();
        assert_eq!(
            heic["available"], true,
            "codec pack should unlock HEIC family"
        );

        let preview = json_ok(&run_assoc(bin, &root, Some(&packs), &["assoc", "install"]));
        let extensions: Vec<&str> = preview["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for ext in [".jpg", ".jpeg", ".png", ".heic", ".heif", ".avif", ".jxl"] {
            assert!(extensions.contains(&ext), "missing {ext}: {extensions:?}");
        }
        assert!(
            preview["skipped"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["format"] != "HEIC"),
            "installed codec pack must not be skipped"
        );
        assert!(
            preview["skipped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["format"] == "RAW"),
            "RAW stays gated on an installed raw pack"
        );

        json_ok(&run_assoc(
            bin,
            &root,
            Some(&packs),
            &["assoc", "install", "--allow-writes"],
        ));
        assert!(reg_ok(&[
            "query",
            &format!(r"{}\.heic\OpenWithProgids", root.key),
            "/v",
            "Peekaboo.Image"
        ]));
        json_ok(&run_assoc(
            bin,
            &root,
            Some(&packs),
            &["assoc", "remove", "--allow-writes"],
        ));
        assert!(!reg_ok(&["query", &format!(r"{}\.heic", root.key)]));
    }
}

#[test]
fn region_roi_contract_covers_in_bounds_out_of_bounds_and_missing_region() {
    let dir = std::env::temp_dir().join(format!("peekaboo-region-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    // 16x8: left half red, right half blue.
    image::RgbImage::from_fn(16, 8, |x, _| {
        image::Rgb(if x < 8 { [220, 30, 30] } else { [30, 30, 220] })
    })
    .save(&a)
    .unwrap();
    let mut b_img = image::RgbImage::from_pixel(16, 8, image::Rgb([0, 0, 0]));
    for (x, _y, px) in b_img.enumerate_pixels_mut() {
        *px = if x < 8 {
            image::Rgb([220, 30, 30])
        } else {
            image::Rgb([30, 30, 220])
        };
    }
    b_img.put_pixel(2, 2, image::Rgb([30, 200, 30])); // inside left region
    b_img.put_pixel(12, 2, image::Rgb([230, 210, 30])); // inside right region
    b_img.save(&b).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // histogram: region restricts counts and reports the region used.
    let hist = Command::new(bin)
        .args(["histogram", a.to_str().unwrap(), "--region", "0,0,8,8"])
        .output()
        .unwrap();
    assert!(hist.status.success(), "{:?}", hist.stderr);
    let v: Value = serde_json::from_slice(&hist.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 8, "h": 8}));
    assert_eq!(v["sampled_pixels"], 64);
    assert_eq!(v["red"][220], 64);
    assert_eq!(v["blue"][220], 0);

    // Missing region reports the whole image and covers every pixel.
    let full_hist = Command::new(bin)
        .args(["histogram", a.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(full_hist.status.success(), "{:?}", full_hist.stderr);
    let v: Value = serde_json::from_slice(&full_hist.stdout).unwrap();
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));
    assert_eq!(v["sampled_pixels"], 128);
    assert_eq!(v["red"][220], 64);
    assert_eq!(v["blue"][220], 64);

    // Stride is region-local inside a region.
    let strided = Command::new(bin)
        .args([
            "histogram",
            a.to_str().unwrap(),
            "--region",
            "0,0,8,4",
            "--stride",
            "2",
        ])
        .output()
        .unwrap();
    assert!(strided.status.success(), "{:?}", strided.stderr);
    let v: Value = serde_json::from_slice(&strided.stdout).unwrap();
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 8, "h": 4}));
    assert_eq!(v["sampled_pixels"], 8);
    assert_eq!(v["approximate"], true);

    // Out-of-bounds, non-positive and malformed regions are structured invalid_argument.
    for bad in ["12,0,8,8", "0,0,0,4", "0,0,8", "0,0,-2,4"] {
        let out = Command::new(bin)
            .args(["histogram", a.to_str().unwrap(), "--region", bad])
            .output()
            .unwrap();
        let e = assert_error_json(&out, "invalid_argument");
        assert!(e["error"]["message"].as_str().unwrap().contains("region"));
    }

    // pick-color: point must lie inside the region; region is reported.
    let pick = Command::new(bin)
        .args([
            "pick-color",
            a.to_str().unwrap(),
            "--at",
            "2,2",
            "--region",
            "0,0,8,8",
        ])
        .output()
        .unwrap();
    assert!(pick.status.success(), "{:?}", pick.stderr);
    let v: Value = serde_json::from_slice(&pick.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 8, "h": 8}));
    assert_eq!(v["r"], 220);
    assert_eq!(v["b"], 30);

    let pick_full = Command::new(bin)
        .args(["pick-color", a.to_str().unwrap(), "--at", "2,2"])
        .output()
        .unwrap();
    assert!(pick_full.status.success(), "{:?}", pick_full.stderr);
    let v: Value = serde_json::from_slice(&pick_full.stdout).unwrap();
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));

    let outside_point = Command::new(bin)
        .args([
            "pick-color",
            a.to_str().unwrap(),
            "--at",
            "12,2",
            "--region",
            "0,0,8,8",
        ])
        .output()
        .unwrap();
    assert_error_json(&outside_point, "invalid_argument");
    let oob_region = Command::new(bin)
        .args([
            "pick-color",
            a.to_str().unwrap(),
            "--at",
            "12,2",
            "--region",
            "10,0,8,8",
        ])
        .output()
        .unwrap();
    assert_error_json(&oob_region, "invalid_argument");

    // compare: pixel diff is restricted to the region and reports it.
    let cmp = Command::new(bin)
        .args([
            "compare",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
            "--region",
            "0,0,8,8",
        ])
        .output()
        .unwrap();
    assert!(cmp.status.success(), "{:?}", cmp.stderr);
    let v: Value = serde_json::from_slice(&cmp.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 8, "h": 8}));
    assert_eq!(v["pixels"]["total_pixels"], 64);
    assert_eq!(v["pixels"]["changed_pixels"], 1);
    assert_eq!(v["identical"], false);

    let cmp_right = Command::new(bin)
        .args([
            "compare",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
            "--region",
            "8,0,8,8",
        ])
        .output()
        .unwrap();
    assert!(cmp_right.status.success(), "{:?}", cmp_right.stderr);
    let v: Value = serde_json::from_slice(&cmp_right.stdout).unwrap();
    assert_eq!(v["region"], json!({"x": 8, "y": 0, "w": 8, "h": 8}));
    assert_eq!(v["pixels"]["changed_pixels"], 1);

    let cmp_full = Command::new(bin)
        .args(["compare", a.to_str().unwrap(), b.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(cmp_full.status.success(), "{:?}", cmp_full.stderr);
    let v: Value = serde_json::from_slice(&cmp_full.stdout).unwrap();
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));
    assert_eq!(v["pixels"]["changed_pixels"], 2);

    let cmp_oob = Command::new(bin)
        .args([
            "compare",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
            "--region",
            "10,0,8,8",
        ])
        .output()
        .unwrap();
    assert_error_json(&cmp_oob, "invalid_argument");

    // thumb: crops to the region, reports it, and rejects bad regions before writing.
    let thumb_out = dir.join("right_thumb.png");
    let thumb = Command::new(bin)
        .args([
            "thumb",
            a.to_str().unwrap(),
            "--size",
            "8",
            "--region",
            "8,0,8,8",
            "--out",
            thumb_out.to_str().unwrap(),
            "--allow-writes",
        ])
        .output()
        .unwrap();
    assert!(thumb.status.success(), "{:?}", thumb.stderr);
    let v: Value = serde_json::from_slice(&thumb.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["region"], json!({"x": 8, "y": 0, "w": 8, "h": 8}));
    let written = image::open(&thumb_out).unwrap().to_rgb8();
    assert_eq!(written.dimensions(), (8, 8));
    assert!(
        written.pixels().all(|p| p[2] > 170 && p[0] < 90),
        "cropped thumbnail must contain only the blue right half"
    );

    let thumb_full = Command::new(bin)
        .args([
            "thumb",
            a.to_str().unwrap(),
            "--size",
            "8",
            "--out",
            dir.join("full_thumb.png").to_str().unwrap(),
            "--allow-writes",
        ])
        .output()
        .unwrap();
    assert!(thumb_full.status.success(), "{:?}", thumb_full.stderr);
    let v: Value = serde_json::from_slice(&thumb_full.stdout).unwrap();
    assert_eq!(v["region"], json!({"x": 0, "y": 0, "w": 16, "h": 8}));

    for bad in ["0,0,0,8", "10,0,8,8"] {
        let bad_out = dir.join(format!("bad_{}.png", bad.replace(',', "_")));
        let out = Command::new(bin)
            .args([
                "thumb",
                a.to_str().unwrap(),
                "--size",
                "8",
                "--region",
                bad,
                "--out",
                bad_out.to_str().unwrap(),
                "--allow-writes",
            ])
            .output()
            .unwrap();
        assert_error_json(&out, "invalid_argument");
        assert!(
            !bad_out.exists(),
            "invalid region must not write a thumbnail"
        );
    }

    // Oriented JPEG: region coordinates are display-oriented (orientation 6 swaps axes).
    let oriented = dir.join("oriented.jpg");
    write_oriented_jpeg(&oriented, 6);
    let (ew, eh) = (48_u32, 64_u32); // 64x48 raw rotated 90 degrees
    let pick_oriented = Command::new(bin)
        .args([
            "pick-color",
            oriented.to_str().unwrap(),
            "--at",
            "12,16",
            "--region",
            &format!("0,0,{},{}", ew / 2, eh / 2),
        ])
        .output()
        .unwrap();
    assert!(pick_oriented.status.success(), "{:?}", pick_oriented.stderr);
    let v: Value = serde_json::from_slice(&pick_oriented.stdout).unwrap();
    assert_eq!(
        v["region"],
        json!({"x": 0, "y": 0, "w": ew / 2, "h": eh / 2})
    );
    // Display top-left quadrant is the raw bottom-left quadrant (30, 30, 220) for orientation 6.
    let got = [
        v["r"].as_u64().unwrap() as u8,
        v["g"].as_u64().unwrap() as u8,
        v["b"].as_u64().unwrap() as u8,
    ];
    assert!(
        got.iter()
            .zip([30_u8, 30, 220].iter())
            .all(|(a, b)| a.abs_diff(*b) <= 45),
        "orientation 6 display-quadrant sample: {got:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_scan_layers_skip_rules_include_exclude_and_errors() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(root.join(".hidden")).unwrap();
    std::fs::create_dir_all(root.join("$RECYCLE.BIN")).unwrap();
    std::fs::create_dir_all(root.join("System Volume Information")).unwrap();
    std::fs::create_dir_all(root.join("skipme")).unwrap();

    image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 200])
    })
    .save(root.join("a.png"))
    .unwrap();
    image::RgbImage::from_fn(32, 24, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
    })
    .save(root.join("sub").join("b.jpg"))
    .unwrap();
    image::RgbImage::from_fn(8, 8, |_, _| image::Rgb([1, 2, 3]))
        .save(root.join("skipme").join("out.png"))
        .unwrap();
    image::RgbImage::from_fn(4, 4, |_, _| image::Rgb([1, 2, 3]))
        .save(root.join(".hidden").join("h.png"))
        .unwrap();
    image::RgbImage::from_fn(4, 4, |_, _| image::Rgb([1, 2, 3]))
        .save(root.join("$RECYCLE.BIN").join("r.png"))
        .unwrap();
    image::RgbImage::from_fn(4, 4, |_, _| image::Rgb([1, 2, 3]))
        .save(root.join("System Volume Information").join("s.png"))
        .unwrap();
    std::fs::write(root.join("broken.png"), b"not an image").unwrap();
    std::fs::write(root.join("notes.txt"), b"ignored").unwrap();

    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let root_arg = root.to_str().unwrap();

    // Default: L0 + L1, hidden/system/recycle skipped, corrupt image still listed.
    let out = Command::new(bin).args(["scan", root_arg]).output().unwrap();
    assert!(out.status.success(), "stderr: {:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["roots"], json!([root_arg]));
    assert_eq!(v["stats"]["layers"], json!(["l0", "l1"]));
    assert_eq!(v["stats"]["files"], 4);
    assert_eq!(v["stats"]["skipped"]["hidden"], 1);
    assert_eq!(v["stats"]["skipped"]["recycle_dir"], 1);
    assert_eq!(v["stats"]["skipped"]["system_dir"], 1);
    assert_eq!(v["stats"]["skipped"]["unsupported_extension"], 1);
    assert!(v["stats"]["bytes"].as_u64().unwrap() > 0);
    assert!(v["stats"]["elapsed_ms"]["l0"].is_u64());
    let entries = v["entries"].as_array().unwrap();
    let rels: Vec<String> = entries
        .iter()
        .map(|e| {
            let p = Path::new(e["path"].as_str().unwrap());
            p.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        rels,
        vec!["a.png", "broken.png", "skipme/out.png", "sub/b.jpg"]
    );
    let a = entries
        .iter()
        .find(|e| e["path"].as_str().unwrap().ends_with("a.png"))
        .unwrap();
    assert_eq!(a["l1"]["format"], "Png");
    assert_eq!(a["l1"]["width"], 64);
    assert_eq!(a["l1"]["height"], 48);
    assert_eq!(a["l1"]["color_type"], "Rgb8");
    assert!(a.get("l2").is_none(), "L2 is opt-in");
    let broken = entries
        .iter()
        .find(|e| e["path"].as_str().unwrap().ends_with("broken.png"))
        .unwrap();
    assert!(broken["l1"]["error"].is_string());
    assert_eq!(broken["size"], 12);
    assert_eq!(v["stats"]["l1_errors"], 1);

    // L0 only: entries carry path/size/mtime and no header fields at all.
    let l0 = Command::new(bin)
        .args(["scan", root_arg, "--layers", "l0", "--json"])
        .output()
        .unwrap();
    assert!(l0.status.success(), "stderr: {:?}", l0.stderr);
    let v: Value = serde_json::from_slice(&l0.stdout).unwrap();
    assert_eq!(v["stats"]["layers"], json!(["l0"]));
    assert_eq!(v["stats"]["l1_errors"], 0);
    for entry in v["entries"].as_array().unwrap() {
        assert!(entry.get("l1").is_none(), "L0 must not read headers");
        assert!(entry["size"].as_u64().unwrap() > 0);
        assert!(entry["mtime_ns"].is_u64());
    }
    assert!(
        !l0.stdout.trim_ascii().contains(&b'\n'),
        "--json emits compact single-line JSON"
    );

    // L2 thumbnails under the lean profile.
    let l2 = Command::new(bin)
        .args([
            "scan",
            root_arg,
            "--layers",
            "l0,l1,l2",
            "--thumb-size",
            "16",
            "--profile",
            "lean",
            "--pretty",
        ])
        .output()
        .unwrap();
    assert!(l2.status.success(), "stderr: {:?}", l2.stderr);
    assert!(String::from_utf8_lossy(&l2.stdout).contains('\n'));
    let v: Value = serde_json::from_slice(&l2.stdout).unwrap();
    assert_eq!(v["stats"]["profile"], "lean");
    assert_eq!(v["stats"]["layers"], json!(["l0", "l1", "l2"]));
    assert_eq!(v["stats"]["l2_errors"], 1);
    let a = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"].as_str().unwrap().ends_with("a.png"))
        .unwrap();
    assert_eq!(a["l2"]["width"], 16);
    assert_eq!(a["l2"]["height"], 12);
    assert_eq!(a["l2"]["bytes"], 16 * 12 * 4);
    assert!(
        a["l2"].get("thumbnail").is_none(),
        "pixels are not serialized"
    );

    // Include + exclude lists.
    let filtered = Command::new(bin)
        .args([
            "scan",
            root_arg,
            "--include",
            "*.png",
            "--exclude",
            "skipme",
        ])
        .output()
        .unwrap();
    assert!(filtered.status.success(), "stderr: {:?}", filtered.stderr);
    let v: Value = serde_json::from_slice(&filtered.stdout).unwrap();
    let names: Vec<String> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            Path::new(e["path"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, vec!["a.png", "broken.png"]);
    assert_eq!(v["stats"]["skipped"]["excluded"], 1);
    assert!(v["stats"]["skipped"]["not_included"].as_u64().unwrap() >= 1);

    // Non-recursive scan lists top-level files only.
    let flat = Command::new(bin)
        .args(["scan", root_arg, "--no-recursive", "--threads", "1"])
        .output()
        .unwrap();
    assert!(flat.status.success(), "stderr: {:?}", flat.stderr);
    let v: Value = serde_json::from_slice(&flat.stdout).unwrap();
    assert_eq!(v["stats"]["files"], 2);
    assert!(v["stats"]["skipped"]["not_recursive"].as_u64().unwrap() >= 1);

    // Disabling default excludes reaches hidden, system and recycle directories.
    let all = Command::new(bin)
        .args(["scan", root_arg, "--no-default-excludes", "--layers", "l0"])
        .output()
        .unwrap();
    assert!(all.status.success(), "stderr: {:?}", all.stderr);
    let v: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(v["stats"]["files"], 7);
    assert_eq!(v["stats"]["skipped"]["hidden"], 0);
    assert_eq!(v["stats"]["skipped"]["recycle_dir"], 0);

    // No roots, bad layer list and bad profile are structured invalid_argument errors.
    let no_roots = Command::new(bin).arg("scan").output().unwrap();
    assert_error_json(&no_roots, "invalid_argument");
    let bad_layer = Command::new(bin)
        .args(["scan", root_arg, "--layers", "l9"])
        .output()
        .unwrap();
    let err = assert_error_json(&bad_layer, "invalid_argument");
    assert!(err["error"]["message"].as_str().unwrap().contains("l9"));
    let bad_profile = Command::new(bin)
        .args(["scan", root_arg, "--profile", "huge"])
        .output()
        .unwrap();
    assert_error_json(&bad_profile, "invalid_argument");
    let missing_root = Command::new(bin)
        .args(["scan", root.join("does-not-exist").to_str().unwrap()])
        .output()
        .unwrap();
    assert_error_json(&missing_root, "io_error");
    assert!(missing_root.stdout.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ocr_alias_uses_sidecar_and_reports_missing() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-cli-ocr-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let packs_dir = dir.join("never-created-packs");
    let image = dir.join("sample.png");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
        .save(&image)
        .unwrap();
    let bin = env!["CARGO_BIN_EXE_peekaboo"];
    let invoke = |sidecar: Option<&Path>| {
        let mut cmd = Command::new(bin);
        cmd.args(["ocr", image.to_str().unwrap()])
            .env("PEEKABOO_PACKS_DIR", &packs_dir)
            .env("PATH", "")
            .env_remove("PEEKABOO_OCR_BIN");
        if let Some(bin_path) = sidecar {
            cmd.env("PEEKABOO_OCR_BIN", bin_path);
        }
        cmd.output().unwrap()
    };

    assert_error_json(&invoke(None), "pack_missing");
    assert!(!packs_dir.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let make = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).unwrap();
            path
        };
        let ok = make("ocr-ok", r#"printf '{"text":"hello","blocks":[]}'"#);
        let out = invoke(Some(&ok));
        assert!(out.status.success(), "stderr: {:?}", out.stderr);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["path"], image.display().to_string());
        assert_eq!(v["result"]["text"], "hello");

        let bad = make("ocr-bad", "printf 'not json'");
        assert_error_json(&invoke(Some(&bad)), "pack_error");

        // Auto-discovery from the installed pack store when no env override is set.
        let pack_bin = packs_dir.join("ocr/0.1.0/peekaboo-ocr");
        std::fs::create_dir_all(pack_bin.parent().unwrap()).unwrap();
        std::fs::copy(&ok, &pack_bin).unwrap();
        let out = invoke(None);
        assert!(out.status.success(), "stderr: {:?}", out.stderr);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["result"]["text"], "hello");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_index_refresh_stats_incremental_and_corrupt_reports() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-cli-index-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let photos = dir.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    let index = dir.join("cache").join("index.jsonl");
    let a = photos.join("a.png");
    let b = photos.join("b.png");
    image::RgbImage::from_pixel(12, 8, image::Rgb([10, 20, 30]))
        .save(&a)
        .unwrap();
    image::RgbImage::from_pixel(9, 7, image::Rgb([40, 50, 60]))
        .save(&b)
        .unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let index_str = index.to_str().unwrap();
    let roots_str = photos.to_str().unwrap();
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();

    let first = invoke(&["index", "refresh", roots_str, "--index", index_str]);
    assert!(first.status.success(), "stderr: {:?}", first.stderr);
    let v: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["inserted"], 2);
    assert_eq!(v["live"], 2);
    assert_eq!(v["tombstones"], 0);

    let stats = invoke(&["index", "stats", "--index", index_str]);
    assert!(stats.status.success(), "stderr: {:?}", stats.stderr);
    let v: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(v["format"], "peekaboo-index-jsonl-v1");
    assert_eq!(v["live"], 2);
    assert_eq!(v["roots"][0], roots_str);

    let noop = invoke(&["index", "refresh", roots_str, "--index", index_str]);
    let v: Value = serde_json::from_slice(&noop.stdout).unwrap();
    assert_eq!(v["unchanged"], 2);
    assert_eq!(v["stats"]["resumed_l1"], 2);

    std::fs::remove_file(&b).unwrap();
    let changed = invoke(&["index", "refresh", roots_str, "--index", index_str]);
    let v: Value = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(v["deleted"], 1);
    assert_eq!(v["live"], 1);
    assert_eq!(v["tombstones"], 1);

    // A truncated index is rejected with a structured error, never read as valid.
    std::fs::write(
        &index,
        "{\"schema_version\":1,\"format\":\"peekaboo-index-jsonl-v1\"",
    )
    .unwrap();
    let err = invoke(&["index", "stats", "--index", index_str]);
    assert_error_json(&err, "invalid_argument");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_index_groups_collections_and_batch_export() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-cli-idx04-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let photos = dir.join("photos");
    let one = photos.join("one");
    let two = photos.join("two");
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    let index = dir.join("cache").join("index.jsonl");
    let a = one.join("a.png");
    let b = one.join("b.png");
    let c = two.join("a.png");
    image::RgbImage::from_pixel(12, 8, image::Rgb([10, 20, 30]))
        .save(&a)
        .unwrap();
    image::RgbImage::from_pixel(9, 7, image::Rgb([40, 50, 60]))
        .save(&b)
        .unwrap();
    image::RgbImage::from_pixel(12, 8, image::Rgb([70, 80, 90]))
        .save(&c)
        .unwrap();
    let original_a = std::fs::read(&a).unwrap();
    let original_b = std::fs::read(&b).unwrap();
    let original_c = std::fs::read(&c).unwrap();

    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let index_str = index.to_str().unwrap();
    let a_str = a.to_str().unwrap();
    let b_str = b.to_str().unwrap();
    let c_str = c.to_str().unwrap();
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();

    let refresh = invoke(&[
        "index",
        "refresh",
        photos.to_str().unwrap(),
        "--index",
        index_str,
    ]);
    assert!(refresh.status.success(), "stderr: {:?}", refresh.stderr);

    // Grouping defaults to the directory an image lives in and exposes overlay axes.
    let groups = invoke(&["index", "groups", "--index", index_str]);
    assert!(groups.status.success(), "stderr: {:?}", groups.stderr);
    let v: Value = serde_json::from_slice(&groups.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["by"], "directory");
    assert_eq!(v["total"], 3);
    assert_eq!(v["groups"].as_array().unwrap().len(), 2);
    assert_eq!(v["groups"][0]["overlays"]["formats"]["Png"], 2);
    assert_eq!(v["groups"][0]["overlays"]["resolutions"]["12x8"], 1);
    assert_eq!(v["groups"][0]["overlays"]["resolutions"]["9x7"], 1);

    let by_format = invoke(&["index", "groups", "--by", "format", "--index", index_str]);
    assert!(by_format.status.success(), "stderr: {:?}", by_format.stderr);
    let v: Value = serde_json::from_slice(&by_format.stdout).unwrap();
    assert_eq!(v["by"], "format");
    assert_eq!(v["groups"][0]["key"], "Png");
    assert_eq!(v["groups"][0]["count"], 3);

    let bad_axis = invoke(&["index", "groups", "--by", "bogus", "--index", index_str]);
    assert_error_json(&bad_axis, "invalid_argument");

    // Collection lifecycle: create, add, show, list, remove, tags grouping.
    let create = invoke(&[
        "index",
        "collections",
        "create",
        "fav",
        a_str,
        c_str,
        "--index",
        index_str,
    ]);
    assert!(create.status.success(), "stderr: {:?}", create.stderr);
    let v: Value = serde_json::from_slice(&create.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["action"], "create");
    assert_eq!(v["count"], 2);
    assert_eq!(v["changed"], 2);

    let duplicate = invoke(&[
        "index",
        "collections",
        "create",
        "fav",
        a_str,
        "--index",
        index_str,
    ]);
    assert_error_json(&duplicate, "invalid_argument");

    let add = invoke(&[
        "index",
        "collections",
        "add",
        "fav",
        b_str,
        "--index",
        index_str,
    ]);
    assert!(add.status.success(), "stderr: {:?}", add.stderr);
    let v: Value = serde_json::from_slice(&add.stdout).unwrap();
    assert_eq!(v["changed"], 1);
    assert_eq!(v["count"], 3);

    let unknown_path = invoke(&[
        "index",
        "collections",
        "add",
        "fav",
        dir.join("missing.png").to_str().unwrap(),
        "--index",
        index_str,
    ]);
    assert_error_json(&unknown_path, "invalid_argument");

    let show = invoke(&["index", "collections", "show", "fav", "--index", index_str]);
    assert!(show.status.success(), "stderr: {:?}", show.stderr);
    let v: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["name"], "fav");
    assert_eq!(v["count"], 3);
    assert_eq!(v["paths"].as_array().unwrap().len(), 3);

    let list = invoke(&["index", "collections", "list", "--index", index_str]);
    assert!(list.status.success(), "stderr: {:?}", list.stderr);
    let v: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["collections"][0]["name"], "fav");
    assert_eq!(v["collections"][0]["count"], 3);

    let tags = invoke(&["index", "groups", "--by", "tags", "--index", index_str]);
    assert!(tags.status.success(), "stderr: {:?}", tags.stderr);
    let v: Value = serde_json::from_slice(&tags.stdout).unwrap();
    let counts: std::collections::BTreeMap<String, u64> = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["key"].as_str().unwrap().to_string(),
                g["count"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        counts,
        std::collections::BTreeMap::from([("fav".to_string(), 3)])
    );

    let remove = invoke(&[
        "index",
        "collections",
        "remove",
        "fav",
        b_str,
        "--index",
        index_str,
    ]);
    assert!(remove.status.success(), "stderr: {:?}", remove.stderr);
    let v: Value = serde_json::from_slice(&remove.stdout).unwrap();
    assert_eq!(v["changed"], 1);
    assert_eq!(v["count"], 2);

    // Export through the batch write path: dry-run first, then opt-in copy.
    let dest = dir.join("export");
    let dest_str = dest.to_str().unwrap();
    let dry = invoke(&[
        "index",
        "collections",
        "export",
        "fav",
        "--to",
        dest_str,
        "--index",
        index_str,
    ]);
    assert!(dry.status.success(), "stderr: {:?}", dry.stderr);
    let v: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["results"].as_array().unwrap().len(), 2);
    assert_eq!(v["results"][0]["status"], "planned");
    assert!(!dest.exists(), "dry-run must not create files");

    let write = invoke(&[
        "index",
        "collections",
        "export",
        "fav",
        "--to",
        dest_str,
        "--index",
        index_str,
        "--allow-writes",
    ]);
    assert!(write.status.success(), "stderr: {:?}", write.stderr);
    let v: Value = serde_json::from_slice(&write.stdout).unwrap();
    assert_eq!(v["dry_run"], false);
    assert_eq!(v["results"][0]["status"], "ok");
    // Colliding file names from different folders get a deterministic suffix.
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), original_a);
    assert_eq!(std::fs::read(dest.join("a-2.png")).unwrap(), original_c);
    assert_eq!(std::fs::read(&a).unwrap(), original_a);
    assert_eq!(std::fs::read(&c).unwrap(), original_c);

    // A second export refuses to overwrite existing files.
    let again = invoke(&[
        "index",
        "collections",
        "export",
        "fav",
        "--to",
        dest_str,
        "--index",
        index_str,
        "--allow-writes",
    ]);
    assert_eq!(again.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(v["results"][0]["status"], "error");
    let err: Value = serde_json::from_slice(&again.stderr).unwrap();
    assert_eq!(err["error"]["code"], "error");

    let forced = invoke(&[
        "index",
        "collections",
        "export",
        "fav",
        "--to",
        dest_str,
        "--index",
        index_str,
        "--allow-writes",
        "--force",
    ]);
    assert!(forced.status.success(), "stderr: {:?}", forced.stderr);
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), original_a);

    // Delete removes only the virtual collection.
    let delete = invoke(&[
        "index",
        "collections",
        "delete",
        "fav",
        "--index",
        index_str,
    ]);
    assert!(delete.status.success(), "stderr: {:?}", delete.stderr);
    let v: Value = serde_json::from_slice(&delete.stdout).unwrap();
    assert_eq!(v["changed"], 2);
    let list = invoke(&["index", "collections", "list", "--index", index_str]);
    let v: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert!(v["collections"].as_array().unwrap().is_empty());

    // Scanning, grouping, collection edits and export leave every source byte-identical.
    assert_eq!(std::fs::read(&a).unwrap(), original_a);
    assert_eq!(std::fs::read(&b).unwrap(), original_b);
    assert_eq!(std::fs::read(&c).unwrap(), original_c);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_batch_preflight_conflicts_force_and_atomic_writes() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-cli-batch-force-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let src = dir.join("a.png");
    let other = dir.join("b.png");
    let existing = dir.join("existing.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
        .save(&src)
        .unwrap();
    image::RgbImage::from_pixel(8, 8, image::Rgb([40, 50, 60]))
        .save(&other)
        .unwrap();
    image::RgbImage::from_pixel(8, 8, image::Rgb([90, 90, 90]))
        .save(&existing)
        .unwrap();
    let original_existing = std::fs::read(&existing).unwrap();
    let plan_path = dir.join("plan.json");
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();

    // Duplicate outputs, an existing destination, and a failing middle op in one plan.
    let dup = dir.join("dup.jpg");
    let plan = json!({ "operations": [
        {"op":"convert","path":src,"out":dup},
        {"op":"convert","path":other,"out":dup},
        {"op":"resize","path":src,"out":existing,"size":4},
        {"op":"convert","path":dir.join("missing.png"),"out":dir.join("never.jpg")}
    ] });
    std::fs::write(&plan_path, plan.to_string()).unwrap();
    let out = invoke(&["batch", plan_path.to_str().unwrap(), "--allow-writes"]);
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = v["results"].as_array().unwrap();
    assert_eq!(results[0]["status"], "ok");
    assert!(results[1]["detail"].as_str().unwrap().contains("conflicts"));
    assert!(
        results[2]["detail"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    assert_eq!(results[3]["status"], "error");
    assert_eq!(std::fs::read(&existing).unwrap(), original_existing);
    assert!(!dir.join("never.jpg").exists());
    assert_eq!(
        std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("tmp"))
            .count(),
        0,
        "failed writes leave no temp files"
    );

    // --force permits overwriting the existing destination but never cross-op conflicts.
    let out = invoke(&[
        "batch",
        plan_path.to_str().unwrap(),
        "--allow-writes",
        "--force",
    ]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = v["results"].as_array().unwrap();
    assert_eq!(results[0]["status"], "ok");
    assert_eq!(
        results[1]["status"], "error",
        "cross-op conflict still refused"
    );
    assert_eq!(
        results[2]["status"], "ok",
        "--force overwrites an existing output"
    );
    assert_ne!(std::fs::read(&existing).unwrap(), original_existing);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_cache_stats_and_purge_report_json_and_respect_categories() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("peekaboo-cli-cache-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(dir.join("thumbs")).unwrap();
    std::fs::create_dir_all(dir.join("entry_a")).unwrap();
    std::fs::write(dir.join("index.jsonl"), vec![9u8; 32]).unwrap();
    std::fs::write(dir.join("thumbs").join("a.jpg"), vec![8u8; 64]).unwrap();
    std::fs::write(dir.join("entry_a").join("tile_0_0.rgba"), vec![7u8; 128]).unwrap();
    let cache = dir.to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();

    let stats = invoke(&["cache", "stats", "--cache-dir", cache]);
    assert!(stats.status.success(), "{:?}", stats.stderr);
    let v: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["index"]["bytes"], 32);
    assert_eq!(v["index"]["cap_bytes"], 64 * 1024 * 1024);
    assert_eq!(v["thumbs"]["bytes"], 64);
    assert_eq!(v["thumbs"]["cap_bytes"], 256 * 1024 * 1024);
    assert_eq!(v["tiles"]["bytes"], 128);
    assert_eq!(v["tiles"]["cap_bytes"], 512 * 1024 * 1024);
    assert_eq!(v["total_bytes"], 224);

    let purge = invoke(&["cache", "purge", "--what", "thumbs", "--cache-dir", cache]);
    assert!(purge.status.success(), "{:?}", purge.stderr);
    let p: Value = serde_json::from_slice(&purge.stdout).unwrap();
    assert_eq!(p["schema_version"], 1);
    assert_eq!(p["what"], "thumbs");
    assert_eq!(p["removed"], 1);
    assert_eq!(p["freed_bytes"], 64);
    assert_eq!(p["after"]["total_bytes"], 160);
    assert!(dir.join("index.jsonl").exists());
    assert!(dir.join("entry_a").exists());

    let all = invoke(&["cache", "purge", "--what", "all", "--cache-dir", cache]);
    assert!(all.status.success(), "{:?}", all.stderr);
    let a: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(a["removed"], 2);
    assert_eq!(a["after"]["total_bytes"], 0);

    let bad = invoke(&["cache", "purge", "--what", "bogus", "--cache-dir", cache]);
    assert_error_json(&bad, "invalid_argument");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_list_natural_sort_and_modes_share_one_comparator() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("peekaboo-cli-sort-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, w, h, color) in [
        ("img1.png", 8u32, 8u32, 10u8),
        ("img2.png", 16, 8, 20),
        ("img02.png", 8, 16, 30),
        ("img10.png", 16, 16, 40),
    ] {
        image::RgbImage::from_pixel(w, h, image::Rgb([color, color, color]))
            .save(dir.join(name))
            .unwrap();
    }
    let root = dir.to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();
    let names = |out: &std::process::Output| -> Vec<String> {
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["schema_version"], 1);
        v["images"]
            .as_array()
            .unwrap()
            .iter()
            .map(|img| {
                Path::new(img["path"].as_str().unwrap())
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    };

    let natural = invoke(&["list", root]);
    assert!(natural.status.success(), "{:?}", natural.stderr);
    let v: Value = serde_json::from_slice(&natural.stdout).unwrap();
    assert_eq!(v["sort"], "natural");
    assert_eq!(v["order_id"], "peekaboo-natural-v1");
    assert_eq!(
        names(&natural),
        vec!["img1.png", "img2.png", "img02.png", "img10.png"]
    );

    let bytes = invoke(&["list", root, "--sort", "name-bytes"]);
    assert!(bytes.status.success(), "{:?}", bytes.stderr);
    assert_eq!(
        names(&bytes),
        vec!["img02.png", "img1.png", "img10.png", "img2.png"]
    );

    let pixels = invoke(&["list", root, "--sort", "pixels"]);
    assert!(pixels.status.success(), "{:?}", pixels.stderr);
    assert_eq!(
        names(&pixels),
        vec!["img1.png", "img2.png", "img02.png", "img10.png"]
    );

    let captured = invoke(&["list", root, "--sort", "captured"]);
    assert!(captured.status.success(), "{:?}", captured.stderr);
    let cv: Value = serde_json::from_slice(&captured.stdout).unwrap();
    assert_eq!(cv["sort"], "captured");
    assert_eq!(cv["sort_fallback"], "mtime");

    let bad = invoke(&["list", root, "--sort", "bogus"]);
    assert_error_json(&bad, "invalid_argument");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_batch_apply_journal_resume_receipt_and_staging_ignored() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-cli-batch-resume-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();
    let good = dir.join("good.png");
    let broken = dir.join("broken.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
        .save(&good)
        .unwrap();
    std::fs::write(&broken, b"not an image").unwrap();
    // A leftover staging file must be invisible to list and kept while fresh.
    let staged = dir.join(".peekaboo-tmp-00000000-0000-4000-8000-000000000009.png");
    image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
        .save(&staged)
        .unwrap();
    let list = invoke(&["list", dir.to_str().unwrap()]);
    assert!(list.status.success(), "{:?}", list.stderr);
    let lv: Value = serde_json::from_slice(&list.stdout).unwrap();
    let listed: Vec<String> = lv["images"]
        .as_array()
        .unwrap()
        .iter()
        .map(|img| {
            Path::new(img["path"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(listed.contains(&"good.png".to_string()));
    assert!(
        !listed.iter().any(|name| name.starts_with(".peekaboo-tmp-")),
        "staging files must be ignored by list: {listed:?}"
    );

    let out_a = dir.join("a.jpg");
    let out_b = dir.join("b.jpg");
    let out_c = dir.join("c.png");
    let plan_path = dir.join("plan.json");
    let plan = json!({ "operations": [
        {"op":"convert","path":good,"out":out_a},
        {"op":"convert","path":broken,"out":out_b},
        {"op":"resize","path":good,"out":out_c,"size":4}
    ] });
    std::fs::write(&plan_path, plan.to_string()).unwrap();

    // --apply writes a journal before the first write and a receipt; one op fails.
    let first = invoke(&["batch", plan_path.to_str().unwrap(), "--apply"]);
    assert_eq!(first.status.code(), Some(1), "{:?}", first.stderr);
    let fv: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(fv["dry_run"], false);
    assert_eq!(fv["resumed"], false);
    let journal_path = fv["journal"].as_str().unwrap().to_string();
    let receipt_path = fv["receipt"].as_str().unwrap().to_string();
    assert_eq!(
        Path::new(&journal_path).file_name().unwrap(),
        ".peekaboo-batch-journal.json"
    );
    assert_eq!(
        Path::new(&receipt_path).file_name().unwrap(),
        "receipt.json"
    );
    let statuses: Vec<&str> = fv["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["ok", "error", "ok"]);
    assert!(
        Path::new(&journal_path).is_file(),
        "failed run keeps the journal"
    );
    let receipt: Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], 1);
    assert_eq!(receipt["complete"], false);
    assert_eq!(receipt["done"].as_array().unwrap().len(), 2);
    assert_eq!(receipt["failed"].as_array().unwrap().len(), 1);
    assert_eq!(receipt["skipped"].as_array().unwrap().len(), 0);

    // Fix the broken input and resume: completed ops are skipped, the rest completes.
    image::RgbImage::from_pixel(8, 8, image::Rgb([70, 80, 90]))
        .save(&broken)
        .unwrap();
    let resumed = invoke(&["batch", "--resume", &journal_path]);
    assert!(resumed.status.success(), "{:?}", resumed.stderr);
    let rv: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(rv["resumed"], true);
    let statuses: Vec<&str> = rv["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["skipped", "ok", "skipped"]);
    assert!(out_a.exists() && out_b.exists() && out_c.exists());
    let receipt: Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["schema_version"], 1);
    assert_eq!(receipt["complete"], true);
    assert_eq!(receipt["done"].as_array().unwrap().len(), 1);
    assert_eq!(receipt["done"][0]["index"], 1);
    assert_eq!(receipt["skipped"].as_array().unwrap().len(), 2);
    assert_eq!(receipt["failed"].as_array().unwrap().len(), 0);
    assert!(
        !Path::new(&journal_path).exists(),
        "journal removed on success"
    );

    // Fresh staging files are not swept; no new staging file is left by the batch.
    let leftover_staging = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".peekaboo-tmp-"))
        })
        .count();
    assert_eq!(
        leftover_staging, 1,
        "only the pre-seeded fresh staging file remains"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_compare_bbox_different_sizes_and_zero_size_selection() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-view03-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    let small = dir.join("small.png");
    image::RgbaImage::from_pixel(20, 12, image::Rgba([10, 20, 30, 255]))
        .save(&a)
        .unwrap();
    let mut diff = image::RgbaImage::from_pixel(20, 12, image::Rgba([10, 20, 30, 255]));
    diff.put_pixel(2, 3, image::Rgba([200, 10, 10, 255]));
    diff.put_pixel(15, 9, image::Rgba([10, 200, 10, 255]));
    diff.save(&b).unwrap();
    image::RgbaImage::from_pixel(10, 8, image::Rgba([10, 20, 30, 255]))
        .save(&small)
        .unwrap();

    let bin = env!("CARGO_BIN_EXE_peekaboo");

    // Full-image differing-pixel bounding box.
    let out = Command::new(bin)
        .args(["compare", a.to_str().unwrap(), b.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["pixels"]["changed_pixels"], 2);
    assert_eq!(
        v["pixels"]["changed_bbox"],
        json!({"x": 2, "y": 3, "w": 14, "h": 7})
    );

    // Region-scoped bounding box is absolute in source pixels.
    let out = Command::new(bin)
        .args([
            "compare",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
            "--region",
            "10,0,10,12",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["pixels"]["changed_pixels"], 1);
    assert_eq!(
        v["pixels"]["changed_bbox"],
        json!({"x": 15, "y": 9, "w": 1, "h": 1})
    );

    // Different sizes: no pixel diff or bbox; identical: count 0 and null bbox.
    let out = Command::new(bin)
        .args(["compare", a.to_str().unwrap(), small.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["same_dimensions"], false);
    assert_eq!(v["pixels"], Value::Null);
    assert_eq!(v["region"], Value::Null);

    let out = Command::new(bin)
        .args(["compare", a.to_str().unwrap(), a.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["identical"], true);
    assert_eq!(v["pixels"]["changed_bbox"], Value::Null);

    // Zero-size selection is a structured invalid_argument error (never clamped).
    let out = Command::new(bin)
        .args([
            "compare",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
            "--region",
            "0,0,0,0",
        ])
        .output()
        .unwrap();
    assert_error_json(&out, "invalid_argument");

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn cli_view_forwards_compare_flags_to_gui() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap();

    let dir = std::env::temp_dir().join(format!("peekaboo-view-compare-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    std::fs::write(&a, b"fake").unwrap();
    std::fs::write(&b, b"fake").unwrap();
    let args_file = dir.join("args.txt");
    let stub = dir.join("fake-gui");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
            args_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let previous = std::env::var_os("PEEKABOO_GUI");
    // SAFETY: serialized by ENV_LOCK and restored before returning.
    unsafe { std::env::set_var("PEEKABOO_GUI", &stub) };
    let result = Command::new(env!("CARGO_BIN_EXE_peekaboo"))
        .args([
            "view",
            a.to_str().unwrap(),
            "--compare",
            b.to_str().unwrap(),
            "--compare-mode",
            "side-by-side",
            "--split",
            "0.35",
            "--diff",
        ])
        .output();
    unsafe {
        match previous {
            Some(value) => std::env::set_var("PEEKABOO_GUI", value),
            None => std::env::remove_var("PEEKABOO_GUI"),
        }
    }
    let out = result.unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let forwarded = std::fs::read_to_string(&args_file).unwrap();
    let lines: Vec<&str> = forwarded.lines().collect();
    assert_eq!(lines[0], a.to_str().unwrap());
    assert_eq!(lines[1], "--compare");
    assert_eq!(lines[2], b.to_str().unwrap());
    assert_eq!(lines[3], "--compare-mode");
    assert_eq!(lines[4], "side-by-side");
    assert_eq!(lines[5], "--split");
    assert_eq!(lines[6], "0.35");
    assert_eq!(lines[7], "--diff");

    // Invalid mode / split fail with structured invalid_argument before launching.
    for extra in [
        vec!["--compare-mode", "diagonal"],
        vec!["--split", "1.5"],
        vec!["--split", "nan"],
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_peekaboo"));
        cmd.arg("view").arg(a.to_str().unwrap()).args(extra);
        let out = cmd.output().unwrap();
        assert_error_json(&out, "invalid_argument");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_measure_ruler_palette_stats_and_diff_export() {
    let dir = std::env::temp_dir().join(format!("peekaboo-cli-measure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    let out = dir.join("diff.png");
    image::RgbaImage::from_fn(8, 6, |x, y| {
        if (x, y) == (0, 0) {
            image::Rgba([0, 0, 0, 255])
        } else if y == 5 {
            image::Rgba([255, 255, 255, 255])
        } else {
            image::Rgba([100, 150, 200, 255])
        }
    })
    .save(&a)
    .unwrap();
    image::RgbaImage::from_fn(8, 6, |x, y| {
        if (x, y) == (3, 2) {
            image::Rgba([250, 150, 200, 255])
        } else if (x, y) == (0, 0) {
            image::Rgba([0, 0, 0, 255])
        } else if y == 5 {
            image::Rgba([255, 255, 255, 255])
        } else {
            image::Rgba([100, 150, 200, 255])
        }
    })
    .save(&b)
    .unwrap();
    let a_bytes = std::fs::read(&a).unwrap();
    let b_bytes = std::fs::read(&b).unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let invoke = |args: &[&str]| Command::new(bin).args(args).output().unwrap();
    let a_s = a.to_str().unwrap();
    let b_s = b.to_str().unwrap();
    let out_s = out.to_str().unwrap();

    // Ruler: distance, angle, and out-of-bounds rejection.
    let ruler = invoke(&["measure", "ruler", a_s, "--from", "1,1", "--to", "4,5"]);
    assert!(ruler.status.success(), "{:?}", ruler.stderr);
    let rv: Value = serde_json::from_slice(&ruler.stdout).unwrap();
    assert_eq!(rv["schema_version"], 1);
    assert_eq!(rv["result"]["distance"], 5.0);
    assert_eq!(rv["result"]["angle_deg"], 53.13);
    let bad_ruler = invoke(&["measure", "ruler", a_s, "--from", "0,0", "--to", "8,0"]);
    assert_error_json(&bad_ruler, "invalid_argument");

    // Single-pixel and full-image palette + stats.
    let pal = invoke(&[
        "measure", "palette", a_s, "--region", "0,0,1,1", "--top", "2",
    ]);
    assert!(pal.status.success(), "{:?}", pal.stderr);
    let pv: Value = serde_json::from_slice(&pal.stdout).unwrap();
    assert_eq!(pv["result"]["total_pixels"], 1);
    assert_eq!(pv["result"]["colors"][0]["hex"], "#000000");
    assert_eq!(pv["result"]["colors"][0]["count"], 1);

    let full_pal = invoke(&["measure", "palette", a_s, "--top", "2"]);
    assert!(full_pal.status.success(), "{:?}", full_pal.stderr);
    let fpv: Value = serde_json::from_slice(&full_pal.stdout).unwrap();
    assert_eq!(fpv["result"]["total_pixels"], 48);
    assert_eq!(fpv["result"]["colors"][0]["hex"], "#6496c8");
    assert_eq!(fpv["result"]["colors"][0]["count"], 39);

    let stats = invoke(&["measure", "stats", a_s]);
    assert!(stats.status.success(), "{:?}", stats.stderr);
    let sv: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(sv["result"]["total_pixels"], 48);
    assert_eq!(sv["result"]["clipped_black_pixels"], 1);
    assert_eq!(sv["result"]["clipped_white_pixels"], 8);
    assert_eq!(sv["result"]["clipped_pixels"], 9);
    assert_eq!(sv["result"]["clipping_percent"], 18.75);
    assert!(sv["result"]["luma_mean"].as_f64().unwrap() > 0.0);

    let oob = invoke(&["measure", "stats", a_s, "--region", "6,0,4,2"]);
    assert_error_json(&oob, "invalid_argument");
    let zero = invoke(&["measure", "palette", a_s, "--region", "0,0,0,1"]);
    assert_error_json(&zero, "invalid_argument");
    let bad_top = invoke(&["measure", "palette", a_s, "--top", "0"]);
    assert_error_json(&bad_top, "invalid_argument");

    // Read-only diff report: differing-pixel count and bounding box.
    let diff = invoke(&["measure", "diff", a_s, b_s]);
    assert!(diff.status.success(), "{:?}", diff.stderr);
    let dv: Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(dv["schema_version"], 1);
    assert_eq!(dv["highlight"]["changed_pixels"], 1);
    assert_eq!(dv["highlight"]["bounding_box"]["x"], 3);
    assert_eq!(dv["highlight"]["bounding_box"]["y"], 2);
    assert_eq!(dv["highlight"]["bounding_box"]["w"], 1);
    assert_eq!(dv["highlight"]["bounding_box"]["h"], 1);

    // Export requires --allow-writes; refuses to overwrite an input or an existing output.
    let denied = invoke(&["measure", "diff", a_s, b_s, "--out", out_s]);
    assert_error_json(&denied, "write_denied");
    assert!(!out.exists());
    let overwrite_input = invoke(&["measure", "diff", a_s, b_s, "--out", a_s, "--allow-writes"]);
    assert_error_json(&overwrite_input, "invalid_argument");
    assert_eq!(std::fs::read(&a).unwrap(), a_bytes);

    let exported = invoke(&[
        "measure",
        "diff",
        a_s,
        b_s,
        "--out",
        out_s,
        "--allow-writes",
    ]);
    assert!(exported.status.success(), "{:?}", exported.stderr);
    let ev: Value = serde_json::from_slice(&exported.stdout).unwrap();
    assert_eq!(ev["path"], out_s);
    assert_eq!(ev["highlight"]["changed_pixels"], 1);
    let png = image::open(&out).unwrap().to_rgba8();
    assert_eq!((png.width(), png.height()), (8, 6));
    assert_eq!(png.get_pixel(3, 2).0, [255, 48, 48, 255]);
    assert_eq!(std::fs::read(&a).unwrap(), a_bytes);
    assert_eq!(std::fs::read(&b).unwrap(), b_bytes);

    let exists = invoke(&[
        "measure",
        "diff",
        a_s,
        b_s,
        "--out",
        out_s,
        "--allow-writes",
    ]);
    assert_error_json(&exists, "invalid_argument");
    let forced = invoke(&[
        "measure",
        "diff",
        a_s,
        b_s,
        "--out",
        out_s,
        "--allow-writes",
        "--force",
    ]);
    assert!(forced.status.success(), "{:?}", forced.stderr);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn formats_and_pack_status_report_codec_pack_capabilities() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-psd-caps-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let packs_dir = dir.join("packs");
    let manifest = dir.join("packs.json");
    let binary = b"#!/bin/sh\necho '{}'\n";
    let installed = packs_dir
        .join("codec")
        .join("0.2.0")
        .join(pack_binary_name("peekaboo-codec"));
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, binary).unwrap();
    let sha = peekaboo_packs::sha256_file(&installed).unwrap();
    std::fs::write(
        &manifest,
        json!({
            "schema_version": 1,
            "packs": [{
                "name": "codec",
                "version": "0.2.0",
                "sha256": sha,
                "binary": pack_binary_name("peekaboo-codec"),
                "description": "test codec pack"
            }]
        })
        .to_string(),
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");
    let run = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PEEKABOO_PACKS_DIR", &packs_dir)
            .env("PEEKABOO_PACKS_MANIFEST", &manifest)
            .output()
            .unwrap()
    };

    let formats = run(&["formats"]);
    assert!(formats.status.success(), "stderr: {:?}", formats.stderr);
    let report: Value = serde_json::from_slice(&formats.stdout).unwrap();
    let psd = report["formats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["format"] == "PSD/PSB")
        .unwrap();
    assert_eq!(psd["decoder"], "pack");
    assert_eq!(psd["available"], true);
    assert!(psd.get("hint").is_none(), "{psd}");

    let status = run(&["pack", "status", "--json"]);
    assert!(status.status.success(), "stderr: {:?}", status.stderr);
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["packs"][0]["available"], true);
    assert_eq!(
        status["packs"][0]["formats"],
        json!(["HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG"])
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_scope_flag_refuses_write_targets_outside_directory() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-scope-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let allowed = dir.join("allowed");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let src = allowed.join("src.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
        .save(&src)
        .unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    let denied = Command::new(bin)
        .args([
            "--scope",
            allowed.to_str().unwrap(),
            "thumb",
            "--allow-writes",
            "--out",
            outside.join("out.png").to_str().unwrap(),
            src.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_error_json(&denied, "write_denied");
    assert!(!outside.join("out.png").exists());

    let ok = Command::new(bin)
        .args([
            "--scope",
            allowed.to_str().unwrap(),
            "thumb",
            "--allow-writes",
            "--out",
            allowed.join("out.png").to_str().unwrap(),
            src.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(ok.status.success(), "stderr: {:?}", ok.stderr);
    assert!(allowed.join("out.png").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

/// AGENT-17: `peekaboo retouch` / `plan` drive the local line-JSON sidecar
/// protocol end to end, honour --allow-writes gating and never overwrite the
/// source; the sidecar lifecycle (env discovery, structured errors) matches the GUI.
#[cfg(unix)]
#[test]
fn ai_edit_subcommands_drive_local_backends_end_to_end() {
    let dir = std::env::temp_dir().join(format!(
        "peekaboo-ai-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("src.png");
    image::RgbaImage::from_pixel(16, 12, image::Rgba([5, 6, 7, 255]))
        .save(&src)
        .unwrap();
    let template = dir.join("template.png");
    image::RgbaImage::from_pixel(2, 2, image::Rgba([40, 50, 60, 255]))
        .save(&template)
        .unwrap();
    let bin = env!("CARGO_BIN_EXE_peekaboo");

    fn fake_backend(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    // Write commands refuse without --allow-writes.
    let denied = Command::new(bin)
        .args([
            "retouch",
            &src.to_string_lossy(),
            "--mode",
            "erase",
            "--prompt",
            "x",
        ])
        .output()
        .unwrap();
    assert_error_json(&denied, "write_denied");

    // Fake retouch backend writes the template beside the source and answers
    // the line-JSON protocol with progress + result.
    let out = dir.join("src-retouch.png");
    let backend = dir.join("peekaboo-retouch");
    let body = format!(
        "cat > /dev/null\ncp '{}' '{}'\nprintf '%s\\n' '{{\"schema_version\":1,\"event\":\"progress\",\"progress\":40,\"stage\":\"mask\"}}'\nprintf '%s\\n' '{{\"schema_version\":1,\"event\":\"result\",\"output\":\"{}\"}}'\n",
        template.display(),
        out.display(),
        out.display()
    );
    fake_backend(&backend, &body);

    let ok = Command::new(bin)
        .args([
            "retouch",
            &src.to_string_lossy(),
            "--mode",
            "erase",
            "--prompt",
            "remove the person",
            "--allow-writes",
        ])
        .env("PEEKABOO_RETOUCH_BIN", &backend)
        .output()
        .unwrap();
    assert!(ok.status.success(), "stderr: {:?}", ok.stderr);
    let v: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["output"], out.display().to_string());
    assert_eq!(v["mode"], "erase");
    assert!(out.is_file());

    // Running again with the same explicit output refuses to overwrite.
    let again = Command::new(bin)
        .args([
            "retouch",
            &src.to_string_lossy(),
            "--mode",
            "erase",
            "--prompt",
            "x",
            "--allow-writes",
            "--out",
            &out.to_string_lossy(),
        ])
        .env("PEEKABOO_RETOUCH_BIN", &backend)
        .output()
        .unwrap();
    let v = assert_error_json(&again, "invalid_argument");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{}",
        v["error"]["message"]
    );

    // Fake agent backend returns a valid plan; `plan` is read-only.
    let agent = dir.join("peekaboo-agent");
    fake_backend(
        &agent,
        r#"cat > /dev/null
printf '%s\n' '{"schema_version":1,"event":"plan","explanation":"pixelate","ops":[{"kind":"mosaic","x":0,"y":0,"width":8,"height":8,"block":8}]}'
"#,
    );
    let planned = Command::new(bin)
        .args([
            "plan",
            &src.to_string_lossy(),
            "--instruction",
            "pixelate the corner",
        ])
        .env("PEEKABOO_AGENT_BIN", &agent)
        .output()
        .unwrap();
    assert!(planned.status.success(), "stderr: {:?}", planned.stderr);
    let v: Value = serde_json::from_slice(&planned.stdout).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["explanation"], "pixelate");
    assert_eq!(v["ops"].as_array().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}
