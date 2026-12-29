#!/usr/bin/env python3
"""Reference local AI chat-edit agent line-JSON adapter (PLUG-04).

The viewer sends one JSON instruction line on stdin and expects one JSON plan
(or error) line on stdout. This adapter ships no model weights and makes no
network requests: it forwards the request line to a user-supplied local backend
pointed to by PEEKABOO_AGENT_BACKEND (for example a local Ollama/llama.cpp
wrapper that maps a natural-language instruction to a structured edit plan).
"""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import sys

MAX_INSTRUCTION_LEN = 500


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
    if request.get("op") != "plan":
        return fail("unsupported op")
    instruction = request.get("instruction", "")
    if not isinstance(instruction, str) or not instruction.strip():
        return fail("instruction must be a non-empty string")
    if len(instruction) > MAX_INSTRUCTION_LEN:
        return fail(f"instruction exceeds {MAX_INSTRUCTION_LEN} characters")

    command = os.environ.get("PEEKABOO_AGENT_BACKEND", "").strip()
    if not command:
        return fail(
            "PEEKABOO_AGENT_BACKEND is not set; point it at a local LLM backend "
            "(see docs/AGENT-EDIT.md; no download is attempted)"
        )
    try:
        argv = shlex.split(command)
    except ValueError as exc:
        return fail(f"invalid PEEKABOO_AGENT_BACKEND command: {exc}")
    if not argv:
        return fail("PEEKABOO_AGENT_BACKEND is empty")

    env = dict(os.environ)
    env["PEEKABOO_AGENT_INSTRUCTION"] = instruction
    try:
        child = subprocess.run(
            argv,
            input=raw,
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
    except OSError as exc:
        return fail(f"cannot start local backend: {exc}")

    response = next(
        (line for line in child.stdout.splitlines() if line.strip()),
        "",
    )
    if child.returncode != 0:
        if response:
            try:
                parsed = json.loads(response)
                if isinstance(parsed, dict) and "error" in parsed:
                    emit(parsed)
                    return 1
            except json.JSONDecodeError:
                pass
        detail = child.stderr.strip() or "no error output"
        return fail(f"local backend exited with {child.returncode}: {detail[:500]}")
    if not response:
        return fail("local backend produced no plan")
    try:
        parsed = json.loads(response)
    except json.JSONDecodeError as exc:
        return fail(f"local backend returned invalid JSON: {exc}")
    if not isinstance(parsed, dict):
        return fail("local backend returned a non-object plan")
    emit(parsed)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
