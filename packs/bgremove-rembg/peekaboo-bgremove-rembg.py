#!/usr/bin/env python3
"""Offline CPU rembg / U2-Net background removal sidecar pack (AGENT-15).

Reads one JSON request line at a time from stdin and writes JSON line(s) to
stdout, flushing after each. Stays alive until stdin closes so PackSupervisor
can reuse the warm process and reap it after idle_secs.

Dialect 1 - Canonical AGENT-12 envelope (one JSON object reply per request):
    {"op": "cutout" | "remove_bg", "path": "/abs/in.png",
     "params": {"background": "transparent"|"white"|"black"|"#RRGGBB", "model": "u2net"},
     "profile": "default", "out": "/abs/new.png"}
    -> {"schema_version": 1, "output_path": ..., "diff_summary": ..., "confidence": null,
        "timing_ms": ..., "model_id": ..., "weight_license": ..., "commercial_use": ...}
    -> errors: {"schema_version": 1, "error": {"code": ..., "message": ...}}

Dialect 2 - GUI / peekaboo-sidecar bgremove wire protocol:
    {"schema_version": 1, "op": "remove_bg", "image": "/abs/in.png",
     "output": "/abs/out.png", "background": "transparent"|"white"|"black"}
    -> {"schema_version": 1, "event": "result", "output": "/abs/out.png", ...}
    -> errors: {"schema_version": 1, "event": "error", "error": "..."}

Model governance: only U2-Net family weights are permitted (u2net default,
u2netp, u2net_human_seg), licensed Apache-2.0 upstream (commercial use allowed).
Newer rembg defaults to bria-rmbg, whose weights require a PAID commercial
agreement, and withoutbg / atlascloud are cloud APIs that upload user images;
all of those are refused. Local weights must already exist on disk before
inference is spawned so rembg never auto-downloads at runtime.
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

PNG_SIG = b"\x89PNG\r\n\x1a\n"

# model -> (model_id label, weight_license, commercial_use)
MODELS = {
    "u2net": ("u2net", "Apache-2.0", "allowed"),
    "u2netp": ("u2netp", "Apache-2.0", "allowed"),
    "u2net_human_seg": ("u2net_human_seg", "Apache-2.0", "allowed"),
}
FORBIDDEN_MODELS = {
    "bria-rmbg": "BRIA RMBG weights require a paid commercial agreement; use model 'u2net'",
    "withoutbg": "cloud model 'withoutbg' uploads images off-machine; only local u2net is allowed",
    "atlascloud": "cloud model 'atlascloud' uploads images off-machine; only local u2net is allowed",
}
U2NET_DOWNLOAD_URL = "https://github.com/danielgatis/rembg/releases/download/v0.0.0/{model}.onnx"
BACKEND_TIMEOUT_S = 160
DEFAULT_MODEL = "u2net"

_CLI_BACKEND: str | None = None
_CLI_MODEL_DIR: str | None = None
_CLI_REMBG: str | None = None
_SESSIONS: dict = {}


class PackError(Exception):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.message = message


def emit(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


# ---------------------------------------------------------------------------
# Pure-stdlib PNG RGBA decode / encode
# ---------------------------------------------------------------------------

def png_dimensions(data: bytes) -> tuple[int, int]:
    if not data.startswith(PNG_SIG) or data[12:16] != b"IHDR":
        raise PackError("invalid_output", "output is not a valid PNG file")
    return struct.unpack(">II", data[16:24])


def _chunk(tag: bytes, payload: bytes) -> bytes:
    body = tag + payload
    crc = zlib.crc32(body) & 0xFFFFFFFF
    return struct.pack(">I", len(payload)) + body + struct.pack(">I", crc)


def write_png_rgba(path: Path, width: int, height: int, rgba: bytes | bytearray) -> None:
    if len(rgba) != width * height * 4:
        raise PackError("pack_error", "internal RGBA buffer size mismatch")
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    stride = width * 4
    scan = bytearray()
    for y in range(height):
        scan.append(0)
        scan.extend(rgba[y * stride:(y + 1) * stride])
    data = PNG_SIG + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", zlib.compress(bytes(scan), 6)) + _chunk(b"IEND", b"")
    path.write_bytes(data)


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def read_png_rgba(path: Path) -> tuple[int, int, bytearray]:
    data = path.read_bytes()
    if not data.startswith(PNG_SIG):
        raise PackError("invalid_argument", f"'{path}' is not a PNG")
    pos = 8
    width = height = 0
    color_type = -1
    depth = 0
    interlace = 0
    idat = bytearray()
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        tag = data[pos + 4:pos + 8]
        payload = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if tag == b"IHDR":
            width, height, depth, color_type, _c, _f, interlace = struct.unpack(">IIBBBBB", payload)
        elif tag == b"IDAT":
            idat.extend(payload)
        elif tag == b"IEND":
            break
    channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(color_type, 0)
    if not channels or depth != 8 or interlace != 0 or not width or not height or not idat:
        raise PackError("unsupported_input", "expected 8-bit non-interlaced grayscale/RGB/RGBA PNG")
    raw = zlib.decompress(bytes(idat))
    stride = width * channels
    if len(raw) < (stride + 1) * height:
        raise PackError("invalid_output", "PNG IDAT stream is truncated")
    out = bytearray(width * height * 4)
    prev = bytearray(stride)
    for y in range(height):
        ftype = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        if ftype == 1:
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                up = prev[i]
                up_left = prev[i - channels] if i >= channels else 0
                line[i] = (line[i] + _paeth(left, up, up_left)) & 0xFF
        elif ftype != 0:
            raise PackError("unsupported_input", f"unsupported PNG filter {ftype}")
        for x in range(width):
            o = (y * width + x) * 4
            if color_type == 0:
                v = line[x]
                out[o] = out[o + 1] = out[o + 2] = v
                out[o + 3] = 255
            elif color_type == 4:
                v = line[x * 2]
                out[o] = out[o + 1] = out[o + 2] = v
                out[o + 3] = line[x * 2 + 1]
            elif color_type == 2:
                out[o], out[o + 1], out[o + 2] = line[x * 3], line[x * 3 + 1], line[x * 3 + 2]
                out[o + 3] = 255
            else:
                idx = x * 4
                out[o], out[o + 1], out[o + 2], out[o + 3] = line[idx], line[idx + 1], line[idx + 2], line[idx + 3]
        prev = line
    return width, height, out


def parse_background(value) -> tuple[int, int, int] | None:
    """Returns None for transparent, or (r,g,b) for solid background fill."""
    if value is None or value == "transparent":
        return None
    if value == "white":
        return (255, 255, 255)
    if value == "black":
        return (0, 0, 0)
    if isinstance(value, str) and len(value) == 7 and value.startswith("#"):
        try:
            return (int(value[1:3], 16), int(value[3:5], 16), int(value[5:7], 16))
        except ValueError as exc:
            raise PackError("invalid_argument", f"invalid hex background '{value}'") from exc
    raise PackError("invalid_argument", f"background must be transparent, white, black or #RRGGBB (got '{value}')")


def apply_background(src_path: Path, dst_path: Path, bg_value) -> tuple[int, int]:
    w, h, rgba = read_png_rgba(src_path)
    solid = parse_background(bg_value)
    if solid is None:
        write_png_rgba(dst_path, w, h, rgba)
        return w, h
    r, g, b = solid
    for i in range(0, len(rgba), 4):
        a = rgba[i + 3]
        inv = 255 - a
        rgba[i] = (rgba[i] * a + r * inv) // 255
        rgba[i + 1] = (rgba[i + 1] * a + g * inv) // 255
        rgba[i + 2] = (rgba[i + 2] * a + b * inv) // 255
        rgba[i + 3] = 255
    write_png_rgba(dst_path, w, h, rgba)
    return w, h


# ---------------------------------------------------------------------------
# Model governance and offline weights lookup
# ---------------------------------------------------------------------------

def model_dir() -> Path:
    if _CLI_MODEL_DIR:
        return Path(_CLI_MODEL_DIR).expanduser()
    env = os.environ.get("PEEKABOO_BGREMOVE_MODEL_DIR") or os.environ.get("U2NET_HOME")
    if env:
        return Path(env).expanduser()
    return Path.home() / ".u2net"


def select_model(value) -> str:
    model = DEFAULT_MODEL if value in (None, "") else str(value).strip()
    if model in FORBIDDEN_MODELS:
        raise PackError("invalid_argument", FORBIDDEN_MODELS[model])
    if model not in MODELS:
        raise PackError(
            "invalid_argument",
            f"unsupported model '{model}' (allowed: {', '.join(MODELS)})",
        )
    return model


def backend_timeout() -> int:
    raw = os.environ.get("PEEKABOO_BGREMOVE_TIMEOUT_S", "")
    try:
        value = int(raw)
    except ValueError:
        return BACKEND_TIMEOUT_S
    return value if 1 <= value <= 3600 else BACKEND_TIMEOUT_S


def require_weights(model: str, directory: Path) -> None:
    expected = directory / f"{model}.onnx"
    if expected.is_file():
        return
    raise PackError(
        "model_missing",
        f"local {model} weights not found at '{expected}'; provision once online "
        f"(curl -L -o '{expected}' {U2NET_DOWNLOAD_URL.format(model=model)}) or set "
        f"PEEKABOO_BGREMOVE_MODEL_DIR, then run offline",
    )


def backend_env(directory: Path) -> dict:
    env = os.environ.copy()
    env["U2NET_HOME"] = str(directory)
    env["HF_HUB_OFFLINE"] = "1"
    env["TRANSFORMERS_OFFLINE"] = "1"
    return env


# ---------------------------------------------------------------------------
# Inference backends
# ---------------------------------------------------------------------------

def run_custom_backend(cmd: str, model: str, source: Path, mid: Path, env: dict) -> None:
    argv = shlex.split(cmd) + ["cutout", str(source), str(mid), model]
    timeout = backend_timeout()
    try:
        proc = subprocess.run(
            argv, env=env, capture_output=True, timeout=timeout, check=False
        )
    except subprocess.TimeoutExpired as exc:
        raise PackError("timeout", f"background backend timed out after {timeout}s") from exc
    except OSError as exc:
        raise PackError("pack_error", f"failed to launch background backend: {exc}") from exc
    if proc.returncode != 0:
        tail = proc.stderr.decode("utf-8", "replace")[-300:].strip()
        raise PackError(
            "pack_error", f"background backend exited with {proc.returncode}: {tail}"
        )


def run_rembg(model: str, source: Path, mid: Path, env: dict) -> None:
    directory = model_dir()
    require_weights(model, directory)
    os.environ["U2NET_HOME"] = str(directory)
    try:
        from rembg import new_session, remove  # type: ignore
    except ImportError:
        cli = _CLI_REMBG or shutil.which("rembg")
        if not cli:
            raise PackError(
                "model_missing",
                "rembg is not installed locally (pip install 'rembg[cpu]' or 'rembg') "
                "and PEEKABOO_BGREMOVE_BACKEND is unset",
            )
        argv = [cli, "i", "-m", model, str(source), str(mid)]
        timeout = backend_timeout()
        try:
            proc = subprocess.run(
                argv, env=env, capture_output=True, timeout=timeout, check=False
            )
        except subprocess.TimeoutExpired as exc:
            raise PackError("timeout", f"rembg CLI timed out after {timeout}s") from exc
        except OSError as exc:
            raise PackError("pack_error", f"failed to launch rembg CLI: {exc}") from exc
        if proc.returncode != 0:
            tail = proc.stderr.decode("utf-8", "replace")[-300:].strip()
            raise PackError("pack_error", f"rembg CLI exited with {proc.returncode}: {tail}")
        return

    # Python API path: cache the warm session per model for the life of the process;
    # PackSupervisor reaps the sidecar after idle_secs.
    try:
        session = _SESSIONS.get(model)
        if session is None:
            try:
                session = new_session(model, providers=["CPUExecutionProvider"])
            except TypeError:
                session = new_session(model)
            _SESSIONS[model] = session
        payload = remove(source.read_bytes(), session=session)
    except Exception as exc:
        raise PackError("pack_error", f"rembg inference failed: {exc}") from exc
    mid.write_bytes(payload if isinstance(payload, (bytes, bytearray)) else bytes(payload))


def produce_cutout(model: str, source: Path, mid: Path) -> str:
    env = backend_env(model_dir())
    cmd = (_CLI_BACKEND or os.environ.get("PEEKABOO_BGREMOVE_BACKEND", "")).strip()
    if cmd:
        run_custom_backend(cmd, model, source, mid, env)
        return f"custom-backend:{shlex.split(cmd)[0]}"
    run_rembg(model, source, mid, env)
    return f"rembg-cpu:{model_dir()}"


# ---------------------------------------------------------------------------
# Request handling
# ---------------------------------------------------------------------------

def resolve_output(source: Path, explicit) -> Path:
    if explicit in (None, ""):
        candidate = source.with_name(f"{source.stem}-cutout.png")
        n = 2
        while candidate.exists():
            candidate = source.with_name(f"{source.stem}-cutout-{n}.png")
            n += 1
        return candidate
    out = Path(str(explicit)).expanduser()
    if out.suffix.lower() != ".png":
        raise PackError("invalid_argument", f"output must end with .png (got '{out}')")
    if out.exists():
        raise PackError("invalid_argument", f"refusing to overwrite existing output '{out}'")
    if out.resolve() == source.resolve():
        raise PackError("invalid_argument", "refusing to overwrite the input image")
    if not out.parent.is_dir():
        raise PackError("invalid_argument", f"output directory '{out.parent}' does not exist")
    return out


def handle_request(req) -> dict:
    if not isinstance(req, dict):
        raise PackError("invalid_argument", "request must be a JSON object")
    wire = "image" in req and "path" not in req
    op = req.get("op")
    if wire:
        if op not in (None, "remove_bg", "bgremove", "cutout"):
            raise PackError(
                "invalid_argument", f"unsupported wire op '{op}' (expected 'remove_bg')"
            )
        source_value = req.get("image")
        explicit_out = req.get("output")
        params = {}
    else:
        if op not in (None, "cutout", "remove_bg", "bgremove"):
            raise PackError(
                "invalid_argument", f"unsupported op '{op}' (expected 'cutout' or 'remove_bg')"
            )
        source_value = req.get("path")
        explicit_out = req.get("out", req.get("output"))
        params = req.get("params") or {}
        if not isinstance(params, dict):
            raise PackError("invalid_argument", "'params' must be a JSON object")
    if not isinstance(source_value, str) or not source_value:
        raise PackError("invalid_argument", "missing source image path ('path' or 'image')")
    source = Path(source_value).expanduser()
    if not source.is_file():
        raise PackError("invalid_argument", f"source image '{source}' does not exist")

    # canonical params win over top-level fields; wire puts them at top level
    raw_background = params.get("background")
    background = raw_background if raw_background is not None else req.get("background")
    raw_model = params.get("model")
    model = select_model(raw_model if raw_model is not None else req.get("model"))
    background = "transparent" if background in (None, "") else background
    # Fail fast on bad background before spawning any backend.
    parse_background(background)

    out = resolve_output(source, explicit_out)
    started = time.monotonic()
    mid = out.parent / f".peekaboo-rembg-{os.getpid()}-{int(started * 1_000_000)}.png"
    try:
        kind = produce_cutout(model, source, mid)
        width, height = apply_background(mid, out, background)
    finally:
        try:
            mid.unlink()
        except OSError:
            pass
    elapsed_ms = int((time.monotonic() - started) * 1000)
    model_id, weight_license, commercial_use = MODELS[model]

    if wire:
        return {
            "schema_version": 1,
            "event": "result",
            "output": str(out.resolve()),
            "width": width,
            "height": height,
            "wall_ms": elapsed_ms,
            "model": model,
            "model_id": model_id,
            "weight_license": weight_license,
            "commercial_use": commercial_use,
            "backend": kind,
        }
    return {
        "schema_version": 1,
        "output_path": str(out.resolve()),
        "diff_summary": (
            f"background {background} cutout ({model}) produced a new PNG; input untouched"
        ),
        "confidence": None,
        "timing_ms": elapsed_ms,
        "width": width,
        "height": height,
        "background": background,
        "model": model,
        "model_id": model_id,
        "weight_license": weight_license,
        "commercial_use": commercial_use,
        "backend": kind,
    }


def parse_cli_args(argv: list[str]) -> None:
    global _CLI_BACKEND, _CLI_MODEL_DIR, _CLI_REMBG
    i = 0
    while i < len(argv):
        if argv[i] == "--backend" and i + 1 < len(argv):
            _CLI_BACKEND = argv[i + 1]
            i += 2
        elif argv[i] == "--model-dir" and i + 1 < len(argv):
            _CLI_MODEL_DIR = argv[i + 1]
            i += 2
        elif argv[i] == "--rembg" and i + 1 < len(argv):
            _CLI_REMBG = argv[i + 1]
            i += 2
        else:
            i += 1


def error_payload(req, err: PackError) -> dict:
    wire = isinstance(req, dict) and "image" in req and "path" not in req
    if wire:
        return {
            "schema_version": 1,
            "event": "error",
            "error": f"{err.code}: {err.message}",
        }
    return {
        "schema_version": 1,
        "error": {"code": err.code, "message": err.message},
    }


def main() -> int:
    parse_cli_args(sys.argv[1:])
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        req = None
        try:
            try:
                req = json.loads(line)
            except json.JSONDecodeError as exc:
                raise PackError("invalid_argument", f"invalid JSON request: {exc}") from exc
            emit(handle_request(req))
        except PackError as err:
            emit(error_payload(req, err))
        except Exception as exc:  # keep the warm process alive on unexpected failures
            emit(error_payload(req, PackError("pack_error", f"unexpected error: {exc}")))
    return 0


if __name__ == "__main__":
    sys.exit(main())
