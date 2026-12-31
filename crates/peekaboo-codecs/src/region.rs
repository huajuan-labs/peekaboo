//! FMT-02 codec pack capability handshake and bounded region/tile streaming client.
//!
//! The host validates every line before exposing a tile to the viewer; a timeout,
//! crash, malformed line or limits violation produces a structured error naming
//! the pack and never yields a partial or black frame.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Backend, CodecHostError, DECODE_TIMEOUT, PROBE_TIMEOUT};

/// Capability handshake advertised by a codec pack (FMT-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub pack: String,
    pub version: String,
    pub formats: Vec<String>,
    pub region_decode: bool,
    pub scaled_decode: bool,
    pub tile_stream: bool,
    pub max_pixels: u64,
    pub max_alloc_bytes: u64,
    pub max_output_bytes: u64,
    pub max_tile_edge: u32,
    pub licence: Option<String>,
    pub patent_note: Option<String>,
}

/// Region in source pixels (display-oriented, matching `peekaboo_core::Region`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Bounded decode limits passed to the pack (FMT-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    pub max_alloc_bytes: u64,
    pub max_pixels: u64,
    pub max_output_bytes: u64,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_alloc_bytes: 256 * 1024 * 1024,
            max_pixels: 50_000_000,
            max_output_bytes: 128 * 1024 * 1024,
        }
    }
}

/// One bounded RGBA8 tile streamed by the pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Summary line emitted after all tiles have been validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionResult {
    pub width: u32,
    pub height: u32,
    pub tiles: usize,
    pub wall_ms: u64,
}

/// One `decode_region` request (source path, region, optional target size and limits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionRequest {
    pub path: PathBuf,
    pub region: Region,
    pub target: Option<(u32, u32)>,
    pub limits: DecodeLimits,
    pub tile_size: Option<u32>,
}

impl RegionRequest {
    fn to_json_line(&self) -> String {
        json!({
            "schema_version": 1,
            "op": "decode_region",
            "path": self.path,
            "region": {
                "x": self.region.x,
                "y": self.region.y,
                "w": self.region.w,
                "h": self.region.h,
            },
            "target": self.target.map(|(width, height)| json!({"width": width, "height": height})),
            "limits": {
                "max_alloc_bytes": self.limits.max_alloc_bytes,
                "max_pixels": self.limits.max_pixels,
                "max_output_bytes": self.limits.max_output_bytes,
            },
            "tile_size": self.tile_size,
            "format": "rgba8",
        })
        .to_string()
    }
}

/// Strict RFC 4648 base64 decoder; rejects unknown symbols and invalid padding.
fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) || !text.is_ascii() {
        return Err("tile data is not valid padded base64".to_string());
    }
    let pad = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return Err("tile data has invalid base64 padding".to_string());
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 - pad);
    for (index, chunk) in chunks.iter().enumerate() {
        let last = index + 1 == chunks.len();
        let chunk_pad = if last { pad } else { 0 };
        let mut values = [0_u32; 4];
        for (i, &byte) in chunk.iter().enumerate() {
            values[i] = if chunk_pad > 0 && i >= 4 - chunk_pad {
                if byte != b'=' {
                    return Err("misplaced base64 padding".to_string());
                }
                0
            } else {
                table
                    .iter()
                    .position(|&c| c == byte)
                    .ok_or_else(|| "invalid base64 character".to_string())? as u32
            };
        }
        let n = (values[0] << 18) | (values[1] << 12) | (values[2] << 6) | values[3];
        out.push((n >> 16) as u8);
        if chunk_pad < 2 {
            out.push((n >> 8) as u8);
        }
        if chunk_pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn request_one_line(
    backend: &Backend,
    request: &Value,
    timeout: Duration,
) -> Result<Value, CodecHostError> {
    let err = |message: String| CodecHostError::Backend {
        pack: backend.name.clone(),
        message,
    };
    let mut child = Command::new(&backend.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| err(format!("cannot start '{}': {e}", backend.path.display())))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{request}");
    }
    let (tx, rx) = mpsc::channel();
    let reader = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let mut line = String::new();
            let result = BufReader::new(stdout).read_line(&mut line);
            let _ = tx.send((result, line));
        })
    });
    let stderr_reader = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = BufReader::new(stderr).read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let mut reply = None;
    loop {
        if Instant::now() >= deadline {
            stop_child(&mut child, reader, stderr_reader);
            return Err(err(format!(
                "handshake timed out after {} ms",
                timeout.as_millis()
            )));
        }
        if let Ok((result, line)) = rx.recv_timeout(Duration::from_millis(10)) {
            match result {
                Ok(0) => {}
                Ok(_) => reply = Some(line),
                Err(e) => {
                    stop_child(&mut child, reader, stderr_reader);
                    return Err(err(format!("handshake stdout read failed: {e}")));
                }
            }
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            // A fast one-line codec can exit before the reader thread's channel
            // send wins the 10 ms poll race; drain the queued reply once so a
            // loaded CI host never discards a valid capability handshake.
            if let Ok((result, line)) = rx.recv_timeout(Duration::from_millis(50)) {
                match result {
                    Ok(0) => {}
                    Ok(_) => reply = Some(line),
                    Err(e) => {
                        stop_child(&mut child, reader, stderr_reader);
                        return Err(err(format!("handshake stdout read failed: {e}")));
                    }
                }
            }
            break;
        }
    }
    let stderr = join_reader(stderr_reader);
    let _ = child.wait();
    if let Some(handle) = reader {
        let _ = handle.join();
    }
    let line = reply.ok_or_else(|| {
        let detail = String::from_utf8_lossy(&stderr).trim().to_string();
        err(if detail.is_empty() {
            "exited without a capability handshake".to_string()
        } else {
            detail
        })
    })?;
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|e| err(format!("invalid handshake JSON: {e}")))?;
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(err(error.to_string()));
    }
    Ok(value)
}

fn stop_child<S: Send + 'static, E: Send + 'static>(
    child: &mut std::process::Child,
    stdout_reader: Option<JoinHandle<S>>,
    stderr_reader: Option<JoinHandle<E>>,
) {
    let _ = child.kill();
    let _ = child.wait();
    if let Some(handle) = stdout_reader {
        let _ = handle.join();
    }
    if let Some(handle) = stderr_reader {
        let _ = handle.join();
    }
}

fn join_reader<R: Send + Default + 'static>(reader: Option<JoinHandle<R>>) -> R {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

/// Performs the FMT-02 capability handshake on `backend`. Older shims that only
/// answer `ping` degrade to a handshake with region/scaled/tile streaming disabled.
pub fn handshake(backend: &Backend) -> Result<Capabilities, CodecHostError> {
    // A loaded CI runner can miss the first short-lived probe process even within
    // PROBE_TIMEOUT; retry the capabilities request once before falling back to
    // the legacy `ping` handshake so transient spawn/scheduling races do not
    // surface as a codec error.
    let caps = json!({"op": "capabilities"});
    let mut caps_error = None;
    let mut reply = None;
    for _ in 0..2 {
        match request_one_line(backend, &caps, PROBE_TIMEOUT) {
            Ok(value) => {
                reply = Some(value);
                break;
            }
            Err(error) => caps_error = Some(error),
        }
    }
    let reply = match reply {
        Some(value) => value,
        None => {
            // Legacy backends only answer `ping`; do not let their "unknown op"
            // error mask the real capabilities failure when ping also fails.
            let ping = request_one_line(backend, &json!({"op": "ping"}), PROBE_TIMEOUT);
            ping.map_err(|_| caps_error.unwrap())?
        }
    };
    let formats = reply
        .get("formats")
        .or_else(|| reply.get("decoders"))
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if formats.is_empty() {
        return Err(CodecHostError::Backend {
            pack: backend.name.clone(),
            message: "capability handshake listed no formats".to_string(),
        });
    }
    let num = |key: &str, default: u64| {
        reply
            .get(key)
            .and_then(Value::as_u64)
            .filter(|v| *v > 0)
            .unwrap_or(default)
    };
    Ok(Capabilities {
        pack: reply
            .get("pack")
            .and_then(Value::as_str)
            .unwrap_or(&backend.name)
            .to_string(),
        version: reply
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("0.0.0")
            .to_string(),
        formats,
        region_decode: reply
            .get("region_decode")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        scaled_decode: reply
            .get("scaled_decode")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tile_stream: reply
            .get("tile_stream")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        max_pixels: num("max_pixels", 50_000_000),
        max_alloc_bytes: num("max_alloc_bytes", 256 * 1024 * 1024),
        max_output_bytes: num("max_output_bytes", 128 * 1024 * 1024),
        max_tile_edge: num("max_tile_edge", 1024) as u32,
        licence: reply
            .get("licence")
            .and_then(Value::as_str)
            .map(str::to_string),
        patent_note: reply
            .get("patent_note")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Streams bounded RGBA8 tiles for one region request, invoking `on_tile` for each
/// validated tile. The host never allocates a full frame; failures kill the child
/// and return a structured error naming the pack (never a black canvas).
pub fn decode_region_stream(
    backend: &Backend,
    caps: &Capabilities,
    request: &RegionRequest,
    mut on_tile: impl FnMut(Tile) -> Result<(), CodecHostError>,
) -> Result<RegionResult, CodecHostError> {
    let err = |message: String| CodecHostError::Backend {
        pack: backend.name.clone(),
        message,
    };
    if !caps.region_decode || !caps.tile_stream {
        return Err(err(
            "pack does not advertise region/tile streaming".to_string()
        ));
    }
    if request.region.w == 0 || request.region.h == 0 {
        return Err(err("region width and height must be >= 1".to_string()));
    }
    if request.limits.max_pixels > caps.max_pixels
        || request.limits.max_alloc_bytes > caps.max_alloc_bytes
        || request.limits.max_output_bytes > caps.max_output_bytes
    {
        return Err(err(
            "requested DecodeLimits exceed pack capabilities".to_string()
        ));
    }
    let (out_w, out_h) = match request.target {
        Some((w, h)) => {
            if w == 0 || h == 0 {
                return Err(err("target width and height must be >= 1".to_string()));
            }
            if !caps.scaled_decode && (w, h) != (request.region.w, request.region.h) {
                return Err(err("pack does not advertise scaled decode".to_string()));
            }
            (w, h)
        }
        None => (request.region.w, request.region.h),
    };
    let tile_edge = request.tile_size.unwrap_or(256);
    if tile_edge == 0 || tile_edge > caps.max_tile_edge {
        return Err(err(format!("tile_size must be 1..={}", caps.max_tile_edge)));
    }
    if u64::from(out_w) * u64::from(out_h) * 4 > request.limits.max_output_bytes {
        return Err(err(
            "target RGBA output exceeds max_output_bytes".to_string()
        ));
    }
    if u64::from(out_w) * u64::from(out_h) * 4 > request.limits.max_alloc_bytes {
        return Err(err("target RGBA output exceeds max_alloc_bytes".to_string()));
    }

    let mut child = Command::new(&backend.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| err(format!("cannot start '{}': {e}", backend.path.display())))?;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = writeln!(stdin, "{}", request.to_json_line())
    {
        return Err(err(format!("cannot write decode region request: {e}")));
    }
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let mut stdout_reader = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let item = line.map_err(|e| format!("stdout read failed: {e}"));
                if tx.send(item).is_err() {
                    break;
                }
            }
        })
    });
    let stderr_reader = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = BufReader::new(stderr).read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + DECODE_TIMEOUT;
    let mut tiles = 0_usize;
    let mut total_bytes = 0_u64;
    let mut result: Option<RegionResult> = None;
    let mut process_line = |line: &str,
                            tiles: &mut usize,
                            total_bytes: &mut u64,
                            result: &mut Option<RegionResult>|
     -> Result<bool, CodecHostError> {
        if line.trim().is_empty() {
            return Ok(false);
        }
        let value = parse_event_line(backend, line)?;
        match value.get("event").and_then(Value::as_str) {
            Some("tile") => {
                let parsed = parse_tile(
                    &value,
                    out_w,
                    out_h,
                    caps.max_tile_edge,
                    request.limits.max_output_bytes - *total_bytes,
                )
                .map_err(err);
                let tile = parsed?;
                *total_bytes += tile.data.len() as u64;
                on_tile(tile)?;
                *tiles += 1;
                Ok(false)
            }
            Some("done") => {
                let width = value.get("width").and_then(Value::as_u64);
                let height = value.get("height").and_then(Value::as_u64);
                let reported = value.get("tiles").and_then(Value::as_u64);
                if width != Some(u64::from(out_w))
                    || height != Some(u64::from(out_h))
                    || reported != Some(*tiles as u64)
                {
                    return Err(err(
                        "done line dimensions or tile count disagree with the stream".to_string(),
                    ));
                }
                *result = Some(RegionResult {
                    width: out_w,
                    height: out_h,
                    tiles: *tiles,
                    wall_ms: value.get("wall_ms").and_then(Value::as_u64).unwrap_or(0),
                });
                Ok(true)
            }
            _ => Err(err("unexpected event in region decode stream".to_string())),
        }
    };
    loop {
        if Instant::now() >= deadline {
            stop_child(&mut child, stdout_reader, stderr_reader);
            return Err(err(format!(
                "region decode timed out after {} ms",
                DECODE_TIMEOUT.as_millis()
            )));
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => match process_line(&line, &mut tiles, &mut total_bytes, &mut result) {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => {
                    stop_child(&mut child, stdout_reader, stderr_reader);
                    return Err(e);
                }
            },
            Ok(Err(e)) => {
                stop_child(&mut child, stdout_reader, stderr_reader);
                return Err(err(e));
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {}
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                // Join the stdout reader first so every line the child emitted is queued
                // before draining; a 20 ms timeout alone can miss lines on slower runners.
                if let Some(handle) = stdout_reader.take() {
                    let _ = handle.join();
                }
                while let Ok(item) = rx.try_recv() {
                    match item {
                        Ok(line) => {
                            match process_line(&line, &mut tiles, &mut total_bytes, &mut result) {
                                Ok(true) => break,
                                Ok(false) => {}
                                Err(e) => {
                                    stop_child(&mut child, stdout_reader, stderr_reader);
                                    return Err(e);
                                }
                            }
                        }
                        Err(e) => {
                            stop_child(&mut child, stdout_reader, stderr_reader);
                            return Err(err(e));
                        }
                    }
                }
                break;
            }
            Ok(None) => {}
            Err(e) => {
                stop_child(&mut child, stdout_reader, stderr_reader);
                return Err(err(format!("cannot wait for codec pack: {e}")));
            }
        }
    }
    let stderr = join_reader(stderr_reader);
    let _ = child.wait();
    if let Some(handle) = stdout_reader {
        let _ = handle.join();
    }
    result.ok_or_else(|| {
        let detail = String::from_utf8_lossy(&stderr).trim().to_string();
        err(if detail.is_empty() {
            "exited without a done event".to_string()
        } else {
            detail
        })
    })
}

fn parse_event_line(backend: &Backend, line: &str) -> Result<Value, CodecHostError> {
    let value: Value = serde_json::from_str(line.trim()).map_err(|e| CodecHostError::Backend {
        pack: backend.name.clone(),
        message: format!("malformed JSON line: {e}"),
    })?;
    if value.get("event").and_then(Value::as_str) == Some("error") || value.get("error").is_some() {
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown backend error")
            .to_string();
        return Err(CodecHostError::Backend {
            pack: backend.name.clone(),
            message,
        });
    }
    Ok(value)
}

fn parse_tile(
    value: &Value,
    out_w: u32,
    out_h: u32,
    max_tile_edge: u32,
    remaining_bytes: u64,
) -> Result<Tile, String> {
    let num = |key: &str| -> Result<u32, String> {
        value
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| format!("tile missing {key}"))
    };
    let x = num("x")?;
    let y = num("y")?;
    let width = num("width")?;
    let height = num("height")?;
    if width == 0 || height == 0 || width > max_tile_edge || height > max_tile_edge {
        return Err(format!(
            "tile {width}x{height} exceeds max_tile_edge {max_tile_edge}"
        ));
    }
    if x.saturating_add(width) > out_w || y.saturating_add(height) > out_h {
        return Err("tile lies outside the requested target region".to_string());
    }
    if value.get("channels").and_then(Value::as_u64) != Some(4) {
        return Err("tile must have 4 channels (rgba8)".to_string());
    }
    if value.get("encoding").and_then(Value::as_str) != Some("base64") {
        return Err("tile encoding must be base64".to_string());
    }
    let encoded = value
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| "tile missing data".to_string())?;
    let data = base64_decode(encoded)?;
    let expected = width as usize * height as usize * 4;
    if data.len() != expected {
        return Err(format!(
            "tile has {} bytes, expected {expected}",
            data.len()
        ));
    }
    if data.len() as u64 > remaining_bytes {
        return Err("tile stream exceeds max_output_bytes".to_string());
    }
    Ok(Tile {
        x,
        y,
        width,
        height,
        data,
    })
}
