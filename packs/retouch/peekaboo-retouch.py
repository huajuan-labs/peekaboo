#!/usr/bin/env python3
"""Reference local AI retouch line-JSON adapter (PLUG-03).

The viewer sends one JSON request line on stdin and expects line-JSON progress /
result / error events on stdout. This adapter carries no model weights and makes
no network requests: it forwards the request to a user-supplied local executable
pointed to by PEEKABOO_RETOUCH_BACKEND (for example a LaMa / diffusion / Ollama
wrapper that runs entirely on the local machine).

Backend invocation (no shell, arguments from shlex.split):
    <backend> <image> <output> <mode> <prompt> <rect-json>

The backend must write a PNG to <output> and must never modify <image>.
"""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import sys
from pathlib import Path

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
MODES = {"erase", "inpaint", "text_edit"}


def emit(event: dict) -> None:
    sys.stdout.write(json.dumps(event, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def fail(message: str) -> int:
    emit({"schema_version": 1, "event": "error", "error": message})
    return 1


def main() -> int:
    raw = sys.stdin.readline()
    if not raw.strip():
        return fail("empty request")
    try:
        request = json.loads(raw)
    except json.JSONDecodeError as exc:
        return fail(f"invalid request JSON: {exc}")
    if not isinstance(request, dict) or request.get("schema_version") != 1:
        return fail("unsupported request schema_version")
    if request.get("op") != "retouch":
        return fail("unsupported op")
    mode = request.get("mode")
    if mode not in MODES:
        return fail(f"unsupported retouch mode: {mode}")
    image = request.get("image")
    output = request.get("output")
    prompt = request.get("prompt", "")
    rect = request.get("rect")
    if not isinstance(image, str) or not isinstance(output, str):
        return fail("image and output must be strings")
    if Path(image).resolve() == Path(output).resolve():
        return fail("output must never be the source image")
    if Path(output).suffix.lower() != ".png":
        return fail("output must be a .png file")
    if len(prompt) > 200:
        return fail("prompt exceeds 200 characters")

    command = os.environ.get("PEEKABOO_RETOUCH_BACKEND", "").strip()
    if not command:
        return fail(
            "PEEKABOO_RETOUCH_BACKEND is not set; point it at a local backend executable "
            "(see docs/RETOUCH.md; no download is attempted)"
        )
    try:
        argv = shlex.split(command)
    except ValueError as exc:
        return fail(f"invalid PEEKABOO_RETOUCH_BACKEND command: {exc}")
    if not argv:
        return fail("PEEKABOO_RETOUCH_BACKEND is empty")

    emit(
        {
            "schema_version": 1,
            "event": "progress",
            "progress": 10,
            "stage": "start",
        }
    )
    rect_json = json.dumps(rect) if rect is not None else ""
    env = dict(os.environ)
    env.update(
        {
            "PEEKABOO_RETOUCH_IMAGE": image,
            "PEEKABOO_RETOUCH_OUTPUT": output,
            "PEEKABOO_RETOUCH_MODE": mode,
            "PEEKABOO_RETOUCH_PROMPT": prompt,
            "PEEKABOO_RETOUCH_RECT": rect_json,
        }
    )
    try:
        child = subprocess.run(
            [*argv, image, output, mode, prompt, rect_json],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as exc:
        return fail(f"cannot start local backend: {exc}")

    for line in child.stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(event, dict) and event.get("event") == "progress":
            emit(event)
    if child.returncode != 0:
        detail = child.stderr.strip() or child.stdout.strip() or "no error output"
        return fail(f"local backend exited with {child.returncode}: {detail[:500]}")

    output_path = Path(output)
    if not output_path.is_file():
        return fail("local backend did not write the output PNG")
    with output_path.open("rb") as handle:
        if handle.read(8) != PNG_SIGNATURE:
            output_path.unlink(missing_ok=True)
            return fail("local backend output is not a PNG")
    emit(
        {
            "schema_version": 1,
            "event": "progress",
            "progress": 95,
            "stage": "verify",
        }
    )
    emit({"schema_version": 1, "event": "result", "output": output})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
