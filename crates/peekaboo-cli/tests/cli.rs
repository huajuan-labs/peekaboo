use serde_json::Value;
use std::process::Command;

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
    assert_eq!(info_json["width"], 64);
    assert_eq!(info_json["height"], 48);
    assert_eq!(info_json["format"], "Png");
    assert_eq!(info_json["color_type"], "Rgb8");

    let budget = Command::new(bin).arg("budget").output().unwrap();
    assert!(budget.status.success());
    let budget_json: Value = serde_json::from_slice(&budget.stdout).unwrap();
    assert_eq!(budget_json["profile"], "default");
    assert_eq!(budget_json["total_mb"], 140);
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

    let roomy = Command::new(bin)
        .args(["budget", "--profile", "roomy"])
        .output()
        .unwrap();
    assert!(roomy.status.success());
    let roomy_json: Value = serde_json::from_slice(&roomy.stdout).unwrap();
    assert_eq!(roomy_json["profile"], "roomy");
    assert_eq!(roomy_json["total_mb"], 256);

    let bad_profile = Command::new(bin)
        .args(["budget", "--profile", "huge"])
        .output()
        .unwrap();
    assert_eq!(bad_profile.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_profile.stderr).starts_with("Error:"));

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
    let thumb_path = thumb_json["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&thumb_path).exists());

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

    let missing = Command::new(bin)
        .args(["info", dir.join("missing.png").to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).starts_with("Error:"));
    assert!(missing.stdout.is_empty(), "diagnostics must stay on stderr");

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
    assert_eq!(denied.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&denied.stderr).contains("--allow-writes"));
    assert!(denied.stdout.is_empty());

    // Never overwrite the input file, even with --allow-writes and --out pointing at it.
    let before = std::fs::read(&png).unwrap();
    let overwrite = Command::new(bin)
        .args([
            "thumb",
            png.to_str().unwrap(),
            "--out",
            png.to_str().unwrap(),
            "--allow-writes",
        ])
        .output()
        .unwrap();
    assert_eq!(overwrite.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&overwrite.stderr).contains("refusing to overwrite"));
    assert_eq!(std::fs::read(&png).unwrap(), before);

    std::fs::remove_dir_all(&dir).unwrap();
}
