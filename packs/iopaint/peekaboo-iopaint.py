#!/usr/bin/env python3
"""Offline local IOPaint / LaMa sidecar pack for erase, inpaint and outpaint (AGENT-14).

One process speaks line-delimited JSON on stdin -> stdout and stays alive until
stdin closes (so PackSupervisor can keep it warm and reap it after idle_secs).
Two request dialects are supported on the same loop:

1. Canonical AGENT-12 envelope:
   {"op": "erase"|"inpaint"|"outpaint", "path": "/abs/in.png",
    "region": {"x":0,"y":0,"w":32,"h":32} OR "mask": "/abs/mask.png",
    "params": {"expand": {"left":64,"top":64,"right":64,"bottom":64}, "prompt": ""},
    "profile": "default", "out": "/abs/optional-out.png"}
   -> exactly one JSON object per request (PackSupervisor compatible):
   {"schema_version": 1, "output_path": ..., "diff_summary": ..., "confidence": null,
    "timing_ms": ..., "model_id": ..., "weight_license": ..., "commercial_use": ...}
   or {"schema_version": 1, "error": {"code": ..., "message": ...}} (process stays alive).

2. GUI / peekaboo-sidecar retouch line-JSON wire request:
   {"schema_version": 1, "op": "retouch", "mode": "erase"|"inpaint",
    "image": "/abs/in.png", "output": "/abs/out.png", "rect": [x,y,w,h] or null,
    "mask": null or path, "prompt": "...", "width": W, "height": H}
   -> {"schema_version": 1, "event": "result", "output": "/abs/out.png", ...}
   or {"schema_version": 1, "event": "error", "error": "..."} (exit code stays 0 on
   domain errors so GUI/MCP readers see the error event, while genuine crashes
   still count towards M4-06 quarantine).

All inference reduces to masked inpainting on (prepared_image, mask_png):
- erase / inpaint: original image + binary mask from region (or supplied mask).
- outpaint: image placed on an expanded canvas; mask marks the new border pixels.

Backend resolution (offline only, never downloads at runtime):
- PEEKABOO_IOPAINT_BACKEND: local executable command (no shell; shlex.split),
  invoked as: <backend> <mode> <image> <mask> <output> <params-json>
  Must write a PNG to <output> and never modify <image>.
- Otherwise local `iopaint` CLI (or PEEKABOO_IOPAINT_CLI) with LaMa weights already
  provisioned in PEEKABOO_IOPAINT_MODEL_DIR (default ~/.cache/iopaint/models):
  iopaint run --model=lama --device=cpu --image=... --mask=... --output=...
  Environment sets HF_HUB_OFFLINE=1 and TRANSFORMERS_OFFLINE=1 so no network fetch
  can happen; missing local weights fail clearly with model_missing.

Weight governance (AGENT-12): model_id="lama" (LaMa / IOPaint big-lama weights),
weight_license="Apache-2.0", commercial_use="allowed".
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
MODEL_ID = "lama"
WEIGHT_LICENSE = "Apache-2.0"
COMMERCIAL_USE = "allowed"
DEFAULT_TIMEOUT_S = 170
DEFAULT_EXPAND_PX = 64
BACKEND_TIMEOUT_S = 165

# Optional process-wide overrides from CLI flags (--backend / --model-dir),
# useful when a PackSpec passes fixed `args` to the sidecar.
_CLI_BACKEND: str | None = None
_CLI_MODEL_DIR: str | None = None


def emit(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


class PackError(Exception):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.message = message


# ---------------------------------------------------------------------------
# Pure-stdlib PNG helpers (8-bit RGB/RGBA non-interlaced decode + PNG encode)
# ---------------------------------------------------------------------------

def png_dimensions(data: bytes) -> tuple[int, int]:
    if not data.startswith(PNG_SIG) or data[12:16] != b"IHDR":
        raise PackError("invalid_argument", "source is not a PNG with IHDR header")
    return struct.unpack(">II", data[16:24])


def _chunk(tag: bytes, payload: bytes) -> bytes:
    body = tag + payload
    return (
        struct.pack(">I", len(payload))
        + body
        + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)
    )


def write_png(path: Path, width: int, height: int, color_type: int, channels: int, raw: bytes) -> None:
    stride = width * channels
    if len(raw) != stride * height:
        raise PackError("pack_error", "internal buffer size mismatch while encoding PNG")
    ihdr = struct.pack(">IIBBBBB", width, height, 8, color_type, 0, 0, 0)
    scan = bytearray()
    for y in range(height):
        scan.append(0)
        scan.extend(raw[y * stride:(y + 1) * stride])
    data = (
        PNG_SIG
        + _chunk(b"IHDR", ihdr)
        + _chunk(b"IDAT", zlib.compress(bytes(scan), 6))
        + _chunk(b"IEND", b"")
    )
    path.write_bytes(data)


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def read_png_rgb(path: Path) -> tuple[int, int, bytearray]:
    """Decodes an 8-bit non-interlaced RGB/RGBA/gray PNG into RGB pixels (stdlib only)."""
    data = path.read_bytes()
    if not data.startswith(PNG_SIG):
        raise PackError("unsupported_input", f"'{path}' is not a PNG")
    pos = 8
    width = height = 0
    color_type = -1
    interlace = 0
    idat = bytearray()
    while pos + 8 <= len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        tag = data[pos + 4:pos + 8]
        payload = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if tag == b"IHDR":
            width, height, depth, color_type, _comp, _filt, interlace = struct.unpack(">IIBBBBB", payload)
            if depth != 8 or interlace != 0:
                break
        elif tag == b"IDAT":
            idat.extend(payload)
        elif tag == b"IEND":
            break
    channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(color_type, 0)
    if not channels or not width or not height or not idat:
        raise PackError("unsupported_input", "PNG must be 8-bit non-interlaced gray/RGB/RGBA")
    raw = zlib.decompress(bytes(idat))
    stride = width * channels
    out = bytearray(width * height * 3)
    prev = bytearray(stride)
    expected = (stride + 1) * height
    if len(raw) < expected:
        raise PackError("unsupported_input", "PNG IDAT stream is truncated")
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
            raise PackError("unsupported_input", f"unsupported PNG filter type {ftype}")
        for x in range(width):
            if color_type in (0, 4):
                v = line[x * channels]
                r = g = b = v
            else:
                r, g, b = line[x * channels], line[x * channels + 1], line[x * channels + 2]
            o = (y * width + x) * 3
            out[o], out[o + 1], out[o + 2] = r, g, b
        prev = line
    return width, height, out


def make_mask(width: int, height: int, rect: tuple[int, int, int, int]) -> bytearray:
    x0, y0, w, h = rect
    if x0 < 0 or y0 < 0 or w < 1 or h < 1 or x0 + w > width or y0 + h > height:
        raise PackError(
            "invalid_argument",
            f"region {rect} is outside image bounds {width}x{height}",
        )
    buf = bytearray(width * height)
    for y in range(y0, y0 + h):
        row = y * width
        for x in range(x0, x0 + w):
            buf[row + x] = 255
    return buf


# ---------------------------------------------------------------------------
# Validation & job preparation
# ---------------------------------------------------------------------------

def norm_rect(value, name: str) -> tuple[int, int, int, int]:
    if isinstance(value, dict):
        keys = ("x", "y", "w", "h")
        if not all(k in value for k in keys):
            raise PackError("invalid_argument", f"{name} requires x, y, w, h")
        vals = [value[k] for k in keys]
    elif isinstance(value, list) and len(value) == 4:
        vals = value
    else:
        raise PackError("invalid_argument", f"{name} must be {{x,y,w,h}} or [x,y,w,h]")
    if not all(isinstance(v, int) and not isinstance(v, bool) for v in vals):
        raise PackError("invalid_argument", f"{name} fields must be integers")
    if vals[0] < 0 or vals[1] < 0 or vals[2] < 1 or vals[3] < 1:
        raise PackError("invalid_argument", f"{name} must have non-negative origin and positive size")
    return vals[0], vals[1], vals[2], vals[3]


def unique_output_path(image: Path, suffix: str) -> Path:
    parent = image.parent
    stem = image.stem
    for n in range(1, 1000):
        name = f"{stem}{suffix}.png" if n == 1 else f"{stem}{suffix}-{n}.png"
        candidate = parent / name
        if not candidate.exists():
            return candidate
    raise PackError("invalid_argument", f"could not find a free output filename beside {image}")


def prepare_job(op: str, image: Path, region, mask_path, params: dict, tmp: Path) -> tuple[Path, Path, dict]:
    w, h, rgb = read_png_rgb(image)
    meta: dict = {"source_width": w, "source_height": h}
    if mask_path is not None and region is not None:
        raise PackError("invalid_argument", "region and mask are mutually exclusive")

    if op in ("erase", "inpaint"):
        src = tmp / "source.png"
        shutil.copyfile(image, src)
        mask_out = tmp / "mask.png"
        if mask_path is not None:
            mpath = Path(mask_path)
            if not mpath.is_file():
                raise PackError("invalid_argument", f"mask '{mpath}' does not exist")
            if mpath.resolve() == image.resolve():
                raise PackError("invalid_argument", "mask must not be the input image itself")
            # Validate mask PNG and match dimensions.
            mw, mh, _ = read_png_rgb(mpath)
            if (mw, mh) != (w, h):
                raise PackError("invalid_argument", f"mask size {mw}x{mh} differs from image {w}x{h}")
            shutil.copyfile(mpath, mask_out)
            meta["mask_source"] = str(mpath)
        else:
            if region is None:
                raise PackError("invalid_argument", f"{op} requires region or mask")
            rx, ry, rw, rh = norm_rect(region, "region")
            write_png(mask_out, w, h, 0, 1, make_mask(w, h, (rx, ry, rw, rh)))
            meta["region"] = {"x": rx, "y": ry, "w": rw, "h": rh}
        return src, mask_out, meta

    # outpaint: expand canvas; mask = newly added border pixels.
    expand = params.get("expand")
    if region is not None and expand is not None:
        raise PackError("invalid_argument", "for outpaint pass region (placement in canvas) or params.expand, not both")
    if expand is not None:
        if not isinstance(expand, dict):
            raise PackError("invalid_argument", "params.expand must be an object {left,top,right,bottom}")
        l = expand.get("left", 0)
        t = expand.get("top", 0)
        r = expand.get("right", 0)
        b = expand.get("bottom", 0)
        if not all(isinstance(v, int) and not isinstance(v, bool) and v >= 0 for v in (l, t, r, b)):
            raise PackError("invalid_argument", "params.expand values must be non-negative integers")
        if l + t + r + b == 0:
            raise PackError("invalid_argument", "params.expand must add at least one border pixel")
    elif region is not None:
        rx, ry, rw, rh = norm_rect(region, "region")
        # Interpret region as placement of the source image in the expanded canvas.
        if rx < 0 or ry < 0 or rw != w or rh != h:
            raise PackError(
                "invalid_argument",
                f"for outpaint region placement size must equal source {w}x{h}; use params.expand for margins",
            )
        l, t, r, b = rx, ry, 0, 0
    else:
        l = t = r = b = DEFAULT_EXPAND_PX

    cw, ch = w + l + r, h + t + b
    # Edge-pixel extension fill for the unmasked context, clean border for mask.
    canvas = bytearray(cw * ch * 3)
    mask = bytearray(cw * ch)
    for y in range(ch):
        sy = min(max(y - t, 0), h - 1)
        for x in range(cw):
            sx = min(max(x - l, 0), w - 1)
            ci = (y * cw + x) * 3
            si = (sy * w + sx) * 3
            canvas[ci], canvas[ci + 1], canvas[ci + 2] = rgb[si], rgb[si + 1], rgb[si + 2]
            if x < l or x >= l + w or y < t or y >= t + h:
                mask[y * cw + x] = 255
    canvas_path = tmp / "outpaint-canvas.png"
    mask_out = tmp / "outpaint-mask.png"
    write_png(canvas_path, cw, ch, 2, 3, bytes(canvas))
    write_png(mask_out, cw, ch, 0, 1, bytes(mask))
    meta.update({
        "output_width": cw,
        "output_height": ch,
        "expand": {"left": l, "top": t, "right": r, "bottom": b},
    })
    return canvas_path, mask_out, meta


# ---------------------------------------------------------------------------
# Local inference backends (offline)
# ---------------------------------------------------------------------------

def find_iopaint_cli() -> str | None:
    explicit = os.environ.get("PEEKABOO_IOPAINT_CLI")
    if explicit:
        return explicit
    return shutil.which("iopaint")


def local_model_dir() -> Path:
    if _CLI_MODEL_DIR:
        return Path(_CLI_MODEL_DIR).expanduser()
    override = os.environ.get("PEEKABOO_IOPAINT_MODEL_DIR")
    if override:
        return Path(override).expanduser()
    xdg = os.environ.get("XDG_CACHE_HOME")
    base = Path(xdg) if xdg else Path.home() / ".cache"
    return base / "iopaint" / "models"


def has_local_lama_weights(model_dir: Path) -> bool:
    if not model_dir.is_dir():
        return False
    # LaMa weights live either in a `lama` model folder or as .pt checkpoints.
    return (model_dir / "lama").is_dir() or any(model_dir.rglob("*.pt"))


def run_backend(mode: str, img: Path, mask: Path, out: Path, params: dict) -> str:
    backend_cmd = (_CLI_BACKEND or os.environ.get("PEEKABOO_IOPAINT_BACKEND", "")).strip()
    env = os.environ.copy()
    # Never permit a runtime model download in either backend mode.
    env["HF_HUB_OFFLINE"] = "1"
    env["TRANSFORMERS_OFFLINE"] = "1"

    if backend_cmd:
        argv = shlex.split(backend_cmd) + [mode, str(img), str(mask), str(out), json.dumps(params)]
        timeout = int(os.environ.get("PEEKABOO_IOPAINT_TIMEOUT_S", str(BACKEND_TIMEOUT_S)))
        try:
            proc = subprocess.run(argv, env=env, capture_output=True, timeout=timeout, check=False)
        except subprocess.TimeoutExpired as exc:
            raise PackError("timeout", f"IOPaint backend timed out after {timeout}s") from exc
        except OSError as exc:
            raise PackError("pack_error", f"failed to launch local backend: {exc}") from exc
        if proc.returncode != 0:
            tail = proc.stderr.decode("utf-8", "replace")[-300:].strip()
            raise PackError("pack_error", f"IOPaint backend exited with {proc.returncode}: {tail}")
        return "custom-local-backend"

    cli = find_iopaint_cli()
    if not cli:
        raise PackError(
            "model_missing",
            "no local IOPaint CLI or PEEKABOO_IOPAINT_BACKEND found; install iopaint locally "
            "(pip install iopaint), provision LaMa weights once offline into the model dir, "
            "or set PEEKABOO_IOPAINT_BACKEND",
        )
    model_dir = local_model_dir()
    # IOPaint's `run` command calls cli_download_model() when scan_models() finds no
    # local model. Refuse to spawn it unless weights are already on disk so a
    # runtime call can never trigger a model download.
    if not has_local_lama_weights(model_dir):
        raise PackError(
            "model_missing",
            f"local LaMa weights not found under '{model_dir}'; provision LaMa (~200 MB) "
            "once online into that model directory (or point PEEKABOO_IOPAINT_MODEL_DIR at it) "
            "before offline use",
        )
    model_dir_abs = model_dir.resolve()
    img_arg = "--image=" + str(img)
    mask_arg = "--mask=" + str(mask)
    out_arg = "--output=" + str(out)
    model_arg = "--model-dir=" + str(model_dir_abs)
    argv = [
        cli, "run", "--model=lama", "--device=cpu",
        img_arg, mask_arg, out_arg, model_arg,
    ]
    timeout = int(os.environ.get("PEEKABOO_IOPAINT_TIMEOUT_S", str(BACKEND_TIMEOUT_S)))
    try:
        proc = subprocess.run(
            argv, env=env, capture_output=True, timeout=timeout, check=False,
            cwd=str(out.parent),
        )
    except subprocess.TimeoutExpired as exc:
        raise PackError("timeout", f"iopaint timed out after {timeout}s") from exc
    except OSError as exc:
        raise PackError("pack_error", f"failed to launch iopaint CLI: {exc}") from exc
    if proc.returncode != 0:
        tail = proc.stderr.decode("utf-8", "replace")[-300:].strip()
        raise PackError("pack_error", f"iopaint exited with {proc.returncode}: {tail}")
    if not out.is_file() or not out.read_bytes().startswith(PNG_SIG):
        raise PackError("invalid_output", "iopaint did not write a PNG to --output")
    return f"iopaint-cli-cpu:{model_dir_abs}"


# ---------------------------------------------------------------------------
# Request handlers
# ---------------------------------------------------------------------------

def validate_common(source_str: str) -> Path:
    source = Path(source_str).expanduser().resolve()
    if not source.is_file():
        raise PackError("invalid_argument", f"source image '{source}' does not exist")
    return source


def check_output(source: Path, out: Path) -> Path:
    out = out.expanduser().resolve()
    if out == source:
        raise PackError("invalid_argument", "refusing to overwrite the input image")
    if out.exists():
        raise PackError("invalid_argument", f"output '{out}' already exists; pass a fresh output path")
    out.parent.mkdir(parents=True, exist_ok=True)
    return out


def run_op(op: str, source: Path, region, mask_path, params: dict, out_req, default_suffix: str) -> dict:
    t0 = time.monotonic()
    out = check_output(source, Path(out_req) if out_req else unique_output_path(source, default_suffix))
    tmp = Path(tempfile.mkdtemp(prefix="peekaboo-iopaint-"))
    try:
        img, mask, meta = prepare_job(op, source, region, mask_path, params, tmp)
        backend = run_backend(op, img, mask, out, params)
        if not out.is_file() or not out.read_bytes().startswith(PNG_SIG):
            raise PackError("invalid_output", f"backend did not produce a valid PNG at '{out}'")
        ow, oh = png_dimensions(out.read_bytes()[:24])
        timing_ms = int(round((time.monotonic() - t0) * 1000))
        diff_summary = (
            f"{op} produced {ow}x{oh} PNG from {source.name} via {backend}; input untouched"
        )
        return {
            "output_path": str(out),
            "diff_summary": diff_summary,
            "confidence": None,
            "timing_ms": timing_ms,
            "model_id": MODEL_ID,
            "weight_license": WEIGHT_LICENSE,
            "commercial_use": COMMERCIAL_USE,
            "meta": meta,
        }
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def handle_gui_retouch(req: dict) -> dict:
    mode = req.get("mode")
    if mode not in ("erase", "inpaint"):
        raise PackError("invalid_argument", f"IOPaint/LaMa pack supports erase and inpaint, got mode '{mode}'")
    image_str, output_str = req.get("image"), req.get("output")
    if not isinstance(image_str, str) or not isinstance(output_str, str):
        raise PackError("invalid_argument", "image and output must be strings")
    source = validate_common(image_str)
    rect = req.get("rect")
    region = None if rect is None else list(rect)
    mask = req.get("mask")
    params = {"prompt": req.get("prompt", "")}
    # GUI requests pass output path for a new file; respect overwrite guard.
    res = run_op(mode, source, region, mask, params, output_str, "-retouch")
    return {
        "schema_version": 1,
        "event": "result",
        "id": req.get("id"),
        "output": res["output_path"],
        "mode": mode,
        "diff_summary": res["diff_summary"],
        "confidence": None,
        "timing_ms": res["timing_ms"],
        "model_id": MODEL_ID,
        "weight_license": WEIGHT_LICENSE,
        "commercial_use": COMMERCIAL_USE,
    }


def handle_envelope(req: dict) -> dict:
    op = req.get("op")
    if op not in ("erase", "inpaint", "outpaint"):
        raise PackError("invalid_argument", f"unsupported op '{op}' (expected erase, inpaint or outpaint)")
    path_str = req.get("path")
    if not isinstance(path_str, str) or not path_str:
        raise PackError("invalid_argument", "path must be a non-empty string")
    source = validate_common(path_str)
    params = req.get("params")
    if params is None:
        params = {}
    if not isinstance(params, dict):
        raise PackError("invalid_argument", "params must be a JSON object")
    profile = req.get("profile", "default")
    if profile not in ("lean", "default", "roomy"):
        raise PackError("invalid_argument", "profile must be lean, default or roomy")
    mask = req.get("mask")
    if mask is not None and (not isinstance(mask, str) or not mask):
        raise PackError("invalid_argument", "mask must be a non-empty path string")
    res = run_op(op, source, req.get("region"), mask, params, req.get("out"), f"-{op}")
    res.update({"schema_version": 1, "op": op, "profile": profile})
    return res


def parse_cli_args(argv: list[str]) -> None:
    global _CLI_BACKEND, _CLI_MODEL_DIR
    i = 0
    while i < len(argv):
        if argv[i] == "--backend" and i + 1 < len(argv):
            _CLI_BACKEND = argv[i + 1]
            i += 2
        elif argv[i] == "--model-dir" and i + 1 < len(argv):
            _CLI_MODEL_DIR = argv[i + 1]
            i += 2
        else:
            i += 1


def main() -> int:
    parse_cli_args(sys.argv[1:])
    for raw in sys.stdin:
        if not raw.strip():
            continue
        gui_mode = False
        try:
            req = json.loads(raw)
            if not isinstance(req, dict):
                raise PackError("invalid_argument", "request must be a JSON object")
            gui_mode = req.get("op") == "retouch" and ("image" in req or "output" in req)
            resp = handle_gui_retouch(req) if gui_mode else handle_envelope(req)
            emit(resp)
        except PackError as exc:
            if gui_mode:
                emit({"schema_version": 1, "event": "error", "error": f"{exc.code}: {exc.message}"})
            else:
                emit({"schema_version": 1, "error": {"code": exc.code, "message": exc.message}})
        except Exception as exc:  # defensive: report cleanly rather than crashing loop on bad input
            if gui_mode:
                emit({"schema_version": 1, "event": "error", "error": f"pack_error: {exc}"})
            else:
                emit({"schema_version": 1, "error": {"code": "pack_error", "message": str(exc)}})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
