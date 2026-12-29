//! FMT-02 codec pack contract tests against the line-JSON host route.
//!
//! Covers the capability handshake, a bounded region/tile request, an unsupported
//! format, a crashed pack and a missing pack. Every failure must name the pack and
//! never deliver a partial or black frame to the viewer.
//!
//! Uses POSIX shell fixtures, so the entire contract crate is Unix-only.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use peekaboo_codecs::region::{
    DecodeLimits, Region, RegionRequest, decode_region_stream, handshake,
};
use peekaboo_codecs::{Backend, CodecHostError};

#[cfg(unix)]
fn temp_dir(tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("peekaboo-fmt02-{tag}-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
fn fake_backend(dir: &Path, name: &str, body: &str) -> Backend {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    Backend {
        path,
        name: "contract-codec".to_string(),
        decoders: vec![
            "HEIC".to_string(),
            "AVIF".to_string(),
            "JPEG XL".to_string(),
        ],
        platform: false,
    }
}

#[cfg(unix)]
fn request_in(dir: &Path) -> RegionRequest {
    RegionRequest {
        path: dir.join("photo.heic"),
        region: Region {
            x: 0,
            y: 0,
            w: 8,
            h: 4,
        },
        target: Some((8, 4)),
        limits: DecodeLimits::default(),
        tile_size: Some(4),
    }
}

#[cfg(unix)]
#[test]
fn contract_handshake_advertises_formats_region_scaled_and_licence() {
    let dir = temp_dir("handshake");
    let backend = fake_backend(
        &dir,
        "codec",
        r#"read -r line
printf '%s\n' '{"schema_version":1,"op":"capabilities","pack":"contract-codec","version":"0.2.0","formats":["HEIC","AVIF","JPEG XL"],"region_decode":true,"scaled_decode":true,"tile_stream":true,"max_pixels":50000000,"max_alloc_bytes":268435456,"max_output_bytes":134217728,"max_tile_edge":1024,"licence":"Apache-2.0","patent_note":"HEIC/AVIF patent-encumbered"}'"#,
    );
    let caps = handshake(&backend).unwrap();
    assert_eq!(caps.pack, "contract-codec");
    assert_eq!(caps.version, "0.2.0");
    assert_eq!(caps.formats, vec!["HEIC", "AVIF", "JPEG XL"]);
    assert!(caps.region_decode && caps.scaled_decode && caps.tile_stream);
    assert_eq!(caps.max_tile_edge, 1024);
    assert_eq!(caps.licence.as_deref(), Some("Apache-2.0"));
    assert!(caps.patent_note.unwrap().contains("patent"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn contract_region_request_streams_validated_tiles() {
    let dir = temp_dir("region");
    // 8x4 rgba8 = 128 bytes; two 4x4 tiles of 64 bytes each, base64 encoded.
    let tile =
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
    let backend = fake_backend(
        &dir,
        "codec",
        &format!(
            r#"read -r line
case "$line" in
  *'"op":"capabilities"'*) printf '%s\n' '{{"schema_version":1,"pack":"contract-codec","version":"0.2.0","formats":["HEIC"],"region_decode":true,"scaled_decode":true,"tile_stream":true,"max_pixels":50000000,"max_alloc_bytes":268435456,"max_output_bytes":134217728,"max_tile_edge":256}}' ;;
  *'"op":"decode_region"'*)
    printf '%s\n' '{{"schema_version":1,"event":"tile","x":0,"y":0,"width":4,"height":4,"channels":4,"encoding":"base64","data":"{tile}"}}'
    printf '%s\n' '{{"schema_version":1,"event":"tile","x":4,"y":0,"width":4,"height":4,"channels":4,"encoding":"base64","data":"{tile}"}}'
    printf '%s\n' '{{"schema_version":1,"event":"done","width":8,"height":4,"tiles":2,"wall_ms":12}}' ;;
  *) printf '%s\n' '{{"schema_version":1,"error":"unknown op"}}' ;;
esac"#
        ),
    );
    let caps = handshake(&backend).unwrap();
    let mut tiles = Vec::new();
    let result = decode_region_stream(&backend, &caps, &request_in(&dir), |tile| {
        tiles.push(tile);
        Ok(())
    })
    .unwrap();
    assert_eq!((result.width, result.height, result.tiles), (8, 4, 2));
    assert_eq!(tiles.len(), 2);
    assert_eq!(tiles[0].data.len(), 64);
    assert_eq!((tiles[1].x, tiles[1].y), (4, 0));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn contract_unsupported_format_returns_structured_error_naming_pack() {
    let dir = temp_dir("unsupported");
    let backend = fake_backend(
        &dir,
        "codec",
        r#"read -r line
case "$line" in
  *'"op":"capabilities"'*) printf '%s\n' '{"schema_version":1,"pack":"contract-codec","version":"0.2.0","formats":["HEIC"],"region_decode":true,"scaled_decode":true,"tile_stream":true}' ;;
  *) printf '%s\n' '{"schema_version":1,"event":"error","pack":"contract-codec","error":"unsupported format: this pack decodes HEIC only"}' ;;
esac"#,
    );
    let caps = handshake(&backend).unwrap();
    let err = decode_region_stream(&backend, &caps, &request_in(&dir), |_| Ok(())).unwrap_err();
    assert!(matches!(err, CodecHostError::Backend { .. }));
    assert_eq!(err.code(), "decode_error");
    assert!(err.to_string().contains("contract-codec"), "{err}");
    assert!(err.to_string().contains("unsupported format"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn contract_crashed_pack_never_reports_success_or_black_frame() {
    let dir = temp_dir("crash");
    let valid_tile = "A".repeat(86) + "==";
    let backend = fake_backend(
        &dir,
        "codec",
        &format!(
            r#"read -r line
case "$line" in
  *'"op":"capabilities"'*) printf '%s\n' '{{"schema_version":1,"pack":"contract-codec","version":"0.2.0","formats":["HEIC"],"region_decode":true,"scaled_decode":true,"tile_stream":true}}' ;;
  *'"op":"decode_region"'*)
    printf '%s\n' '{{"schema_version":1,"event":"tile","x":0,"y":0,"width":4,"height":4,"channels":4,"encoding":"base64","data":"{valid_tile}"}}'
    echo "codec crashed while decoding" >&2
    exit 9 ;;
esac"#
        ),
    );
    let caps = handshake(&backend).unwrap();
    let mut delivered = 0;
    let err = decode_region_stream(&backend, &caps, &request_in(&dir), |_| {
        delivered += 1;
        Ok(())
    })
    .unwrap_err();
    assert_eq!(delivered, 1, "one valid tile before the crash");
    assert!(err.to_string().contains("contract-codec"), "{err}");
    assert!(err.to_string().contains("crashed"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn contract_missing_pack_falls_through_and_explicit_missing_binary_is_structured() {
    let dir = temp_dir("missing");
    let empty_root = dir.join("empty-packs");
    std::fs::create_dir_all(&empty_root).unwrap();
    assert_eq!(
        peekaboo_codecs::discover_backend_in(None, Some(empty_root), None),
        None
    );
    let missing = Backend {
        path: dir.join("does-not-exist"),
        name: "missing-codec".to_string(),
        decoders: vec!["HEIC".to_string()],
        platform: false,
    };
    let err = handshake(&missing).unwrap_err();
    assert_eq!(err.code(), "decode_error");
    assert!(err.to_string().contains("missing-codec"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}
