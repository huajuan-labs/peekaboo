#!/usr/bin/env python3
"""Peekaboo dev-loop: pick, claim, track and verify requirements from dev-loop/backlog.toml.

Standard library only (Python 3.11+ for tomllib). Run from anywhere:

    python3 dev-loop/dev_loop.py next            # what to work on now
    python3 dev-loop/dev_loop.py next --json     # same, machine-readable
    python3 dev-loop/dev_loop.py list --status open
    python3 dev-loop/dev_loop.py show M05B-01
    python3 dev-loop/dev_loop.py start M05B-01 --session <id>   # claims the item
    python3 dev-loop/dev_loop.py verify M05B-01                 # pre-check, records result
    python3 dev-loop/dev_loop.py done M05B-01 --note "..." --commit abc1234
    python3 dev-loop/dev_loop.py status
    python3 dev-loop/dev_loop.py lint

`done` re-runs the requirement's verify commands and refuses on failure; override
only with `--skip-verify --note "why"`. Claims default to $DEV_LOOP_SESSION or
user@host; another session's claim blocks start/done unless --force is given.

Exit codes: 0 success, 1 failure (invalid backlog, failed verification, blocked transition), 2 usage error.
"""

from __future__ import annotations

import argparse
import datetime as dt
import getpass
import json
import os
import re
import socket
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BACKLOG = Path(__file__).resolve().parent / "backlog.toml"
ID_RE = re.compile(r"^[A-Z0-9]+-[0-9]+$")
REQUIRED = ("id", "title", "milestone", "area", "priority", "status", "source", "acceptance", "verify")
PRIORITY_ORDER = {"P0": 0, "P1": 1, "P2": 2}
# Fields the CLI owns and rewrites in backlog.toml (in this order).
MANAGED_FIELDS = ("status", "session", "claimed_at", "verified_at", "verified_head", "done_at", "commit", "notes")


def load() -> tuple[dict, list[dict]]:
    with BACKLOG.open("rb") as fh:
        data = tomllib.load(fh)
    meta = data.get("meta", {})
    reqs = data.get("requirement", [])
    return meta, reqs


def index(reqs: list[dict]) -> dict[str, dict]:
    return {r["id"]: r for r in reqs if "id" in r}


def unresolved(req: dict, by_id: dict[str, dict]) -> list[str]:
    return [d for d in req.get("depends_on", []) if by_id.get(d, {}).get("status") != "done"]


def milestone_rank(meta: dict, milestone: str) -> int:
    order = meta.get("milestones", [])
    return order.index(milestone) if milestone in order else len(order)


def sort_key(meta: dict, req: dict) -> tuple:
    return (
        PRIORITY_ORDER.get(req.get("priority", "P2"), 9),
        milestone_rank(meta, req.get("milestone", "")),
        req.get("id", ""),
    )


def git_head() -> str | None:
    """Short HEAD sha, or None outside a git checkout."""
    try:
        proc = subprocess.run(
            ["git", "rev-parse", "--short", "HEAD"],
            cwd=ROOT, capture_output=True, text=True, timeout=10,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    return proc.stdout.strip() or None if proc.returncode == 0 else None


def current_session(args: argparse.Namespace) -> str:
    """Who is claiming / delivering: --session, $DEV_LOOP_SESSION, else user@host."""
    session = getattr(args, "session", None) or os.environ.get("DEV_LOOP_SESSION")
    if session:
        return session
    try:
        user = getpass.getuser()
    except Exception:
        user = "user"
    return f"{user}@{socket.gethostname()}"


def run_verify(req: dict, timeout: int, dry_run: bool = False) -> tuple[int, int]:
    """Run a requirement's verify commands from the repo root. Returns (passed, failed)."""
    commands = req.get("verify", [])
    if dry_run:
        for c in commands:
            print(f"$ {c}")
        return 0, 0
    failed = 0
    for c in commands:
        print(f"$ {c}")
        try:
            proc = subprocess.run(c, shell=True, cwd=ROOT, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            print(f"  FAIL (timeout after {timeout}s)")
            failed += 1
            continue
        tail = (proc.stdout + proc.stderr).strip().splitlines()[-15:]
        for line in tail:
            print(f"  | {line}")
        if proc.returncode == 0:
            print("  PASS")
        else:
            print(f"  FAIL (exit {proc.returncode})")
            failed += 1
    return len(commands) - failed, failed


def find_cycle(reqs: list[dict]) -> list[str] | None:
    by_id = index(reqs)
    state: dict[str, int] = {}  # 0 unvisited, 1 on stack, 2 done
    stack: list[str] = []

    def walk(node: str) -> list[str] | None:
        state[node] = 1
        stack.append(node)
        for dep in by_id[node].get("depends_on", []):
            if dep not in by_id:
                continue
            if state.get(dep) == 1:
                return stack[stack.index(dep):] + [dep]
            if state.get(dep, 0) == 0:
                found = walk(dep)
                if found:
                    return found
        stack.pop()
        state[node] = 2
        return None

    for r in reqs:
        rid = r.get("id")
        if rid and state.get(rid, 0) == 0:
            found = walk(rid)
            if found:
                return found
    return None


def verification_warnings(meta: dict, reqs: list[dict]) -> list[str]:
    """Flag done requirements without verification provenance, minus explicit legacy records."""
    legacy = set(meta.get("legacy_verification", []))
    out: list[str] = []
    ids = {req.get("id") for req in reqs}
    for rid in sorted(legacy - ids):
        out.append(f"meta.legacy_verification: unknown requirement '{rid}'")
    for req in reqs:
        if req.get("status") != "done":
            continue
        rid = req.get("id", "?")
        if rid in legacy:
            if req.get("verified_at") and req.get("commit"):
                out.append(
                    f"{rid}: listed in meta.legacy_verification but records verified_at and commit; "
                    "remove it from the allowlist"
                )
            continue
        if not req.get("verified_at"):
            out.append(f"{rid}: done without verified_at (run verify/done or add to meta.legacy_verification)")
        if not req.get("commit"):
            out.append(f"{rid}: done without commit (record the implementing commit or add to meta.legacy_verification)")
    return out


def cmd_lint(_args: argparse.Namespace) -> int:
    errors: list[str] = []
    warnings: list[str] = []
    try:
        meta, reqs = load()
    except (OSError, tomllib.TOMLDecodeError) as exc:
        print(f"FAIL: cannot read {BACKLOG}: {exc}")
        return 1

    if not meta.get("schema"):
        errors.append("meta.schema is missing")
    for key in ("milestones", "priorities", "statuses"):
        if not isinstance(meta.get(key), list) or not meta[key]:
            errors.append(f"meta.{key} must be a non-empty list")
    if not reqs:
        errors.append("no [[requirement]] entries found")

    seen: set[str] = set()
    for i, req in enumerate(reqs, start=1):
        where = f"requirement #{i}"
        for field in REQUIRED:
            if field not in req:
                errors.append(f"{where}: missing field '{field}'")
        rid = req.get("id", where)
        where = f"{rid}:"
        if not isinstance(req.get("id"), str) or not ID_RE.match(req["id"]):
            errors.append(f"{where} id must match {ID_RE.pattern} (got {req.get('id')!r})")
        elif rid in seen:
            errors.append(f"{where} duplicate id")
        else:
            seen.add(rid)
        for field in ("acceptance", "verify"):
            value = req.get(field)
            if not isinstance(value, list) or not value or not all(isinstance(v, str) and v.strip() for v in value):
                errors.append(f"{where} '{field}' must be a non-empty list of non-empty strings")
        if req.get("status") and meta.get("statuses") and req["status"] not in meta["statuses"]:
            errors.append(f"{where} status {req['status']!r} not in {meta['statuses']}")
        if req.get("priority") and meta.get("priorities") and req["priority"] not in meta["priorities"]:
            errors.append(f"{where} priority {req['priority']!r} not in {meta['priorities']}")
        if req.get("milestone") and meta.get("milestones") and req["milestone"] not in meta["milestones"]:
            errors.append(f"{where} milestone {req['milestone']!r} not in {meta['milestones']}")
        if req.get("status") == "done" and req.get("depends_on"):
            pass  # checked after ids are known

    by_id = index(reqs)
    for req in reqs:
        rid = req.get("id", "?")
        for dep in req.get("depends_on", []):
            if dep == rid:
                errors.append(f"{rid}: depends on itself")
            elif dep not in by_id:
                errors.append(f"{rid}: depends_on '{dep}' does not exist")
        if req.get("status") == "done" and unresolved(req, by_id):
            warnings.append(f"{rid}: marked done while dependencies are unfinished: {unresolved(req, by_id)}")
        if req.get("status") == "in_progress" and not req.get("session"):
            warnings.append(f"{rid}: in_progress without a session claim (run start through the CLI)")

    warnings.extend(verification_warnings(meta, reqs))
    cycle = find_cycle(reqs)
    if cycle:
        errors.append("dependency cycle: " + " -> ".join(cycle))

    for w in warnings:
        print(f"WARN  {w}")
    for e in errors:
        print(f"ERROR {e}")
    if errors:
        print(f"\nlint FAILED: {len(errors)} error(s), {len(warnings)} warning(s), {len(reqs)} requirement(s)")
        return 1
    print(f"lint OK: {len(reqs)} requirement(s), {len(warnings)} warning(s)")
    return 0


def render(req: dict, by_id: dict[str, dict], verbose: bool = True) -> str:
    deps = req.get("depends_on", [])
    state = "blocked by " + ", ".join(unresolved(req, by_id)) if unresolved(req, by_id) else "ready"
    lines = [
        f"{req['id']}  [{req['milestone']}] [{req['priority']}] {req['status']}  ({state})",
        f"  {req['title']}",
    ]
    if verbose:
        lines.append(f"  area: {req.get('area', '-')}   source: {req.get('source', '-')}")
        if deps:
            lines.append("  depends_on: " + ", ".join(f"{d}({by_id.get(d, {}).get('status', '?')})" for d in deps))
        lines.append("  acceptance:")
        lines += [f"    - {a}" for a in req.get("acceptance", [])]
        lines.append("  verify:")
        lines += [f"    $ {v}" for v in req.get("verify", [])]
        for field in ("session", "claimed_at", "verified_at", "verified_head", "notes", "done_at", "commit"):
            if req.get(field):
                lines.append(f"  {field}: {req[field]}")
    return "\n".join(lines)


def select(reqs: list[dict], args: argparse.Namespace) -> list[dict]:
    out = reqs
    if getattr(args, "milestone", None):
        out = [r for r in out if r.get("milestone") == args.milestone]
    if getattr(args, "area", None):
        out = [r for r in out if r.get("area") == args.area]
    status = getattr(args, "status", "all")
    if status and status != "all":
        out = [r for r in out if r.get("status") == status]
    return out


def cmd_list(args: argparse.Namespace) -> int:
    meta, reqs = load()
    by_id = index(reqs)
    rows = sorted(select(reqs, args), key=lambda r: sort_key(meta, r))
    if args.json:
        print(json.dumps(rows, indent=2, ensure_ascii=False))
        return 0
    for req in rows:
        print(render(req, by_id, verbose=False))
    print(f"\n{len(rows)} requirement(s)")
    return 0


def cmd_show(args: argparse.Namespace) -> int:
    _, reqs = load()
    by_id = index(reqs)
    req = by_id.get(args.id)
    if not req:
        print(f"unknown requirement id: {args.id}", file=sys.stderr)
        return 2
    print(json.dumps(req, indent=2, ensure_ascii=False) if args.json else render(req, by_id))
    return 0


def cmd_next(args: argparse.Namespace) -> int:
    meta, reqs = load()
    by_id = index(reqs)
    in_progress = sorted((r for r in reqs if r.get("status") == "in_progress"), key=lambda r: sort_key(meta, r))
    if in_progress:
        req = in_progress[0]
        reason = "already in progress"
    else:
        candidates = [r for r in select(reqs, args) if r.get("status") == "open" and not unresolved(r, by_id)]
        if not candidates:
            print("nothing ready: no open requirement has all dependencies done")
            return 0
        req = sorted(candidates, key=lambda r: sort_key(meta, r))[0]
        reason = "highest-priority ready requirement"
    if args.json:
        print(json.dumps({**req, "_reason": reason, "_blocked": unresolved(req, by_id)}, indent=2, ensure_ascii=False))
    else:
        print(f"next ({reason}):\n")
        print(render(req, by_id))
    return 0


def cmd_state(args: argparse.Namespace) -> int:
    """start / done / reopen — the only commands that rewrite backlog.toml.

    Gates enforced here:
    - start: dependencies done (--force overrides); not already claimed by another session (--force overrides).
    - done:  dependencies done (--force), claim held by this session (--force), and the
             requirement's verify commands pass (--skip-verify --note overrides).
    """
    _, reqs = load()
    by_id = index(reqs)
    req = by_id.get(args.id)
    if not req:
        print(f"unknown requirement id: {args.id}", file=sys.stderr)
        return 2
    blocked = unresolved(req, by_id)
    session = current_session(args)
    holder = req.get("session")
    today = dt.date.today().isoformat()

    if args.command == "start":
        if req.get("status") == "done":
            print(f"{args.id} is done; use 'reopen' first", file=sys.stderr)
            return 1
        if blocked and not args.force:
            print(f"{args.id} is blocked by: {', '.join(blocked)} (use --force to start anyway)", file=sys.stderr)
            return 1
        if req.get("status") == "in_progress" and holder and holder != session and not args.force:
            print(
                f"{args.id} is claimed by {holder} since {req.get('claimed_at', '?')} "
                f"(pass --session {holder}, or --force to take over)",
                file=sys.stderr,
            )
            return 1
        req["status"] = "in_progress"
        if holder != session or not req.get("claimed_at"):
            req["session"] = session
            req["claimed_at"] = today
    elif args.command == "done":
        if blocked and not args.force:
            print(f"{args.id} still has unfinished dependencies: {', '.join(blocked)} (use --force to override)", file=sys.stderr)
            return 1
        if req.get("status") == "in_progress" and holder and holder != session and not args.force:
            print(
                f"{args.id} is claimed by {holder} since {req.get('claimed_at', '?')} "
                f"(pass --session {holder}, or --force to override)",
                file=sys.stderr,
            )
            return 1
        if args.skip_verify:
            if not args.note:
                print(f"{args.id}: --skip-verify requires --note explaining why verification was skipped", file=sys.stderr)
                return 1
        else:
            passed, failed = run_verify(req, args.timeout)
            total = passed + failed
            print(f"\n{args.id}: verify {passed}/{total} passed")
            if failed:
                print(
                    f"refusing to mark {args.id} done: verification failed "
                    f"(fix it, or use --skip-verify --note '...' to override)",
                    file=sys.stderr,
                )
                return 1
            req["verified_at"] = today
            req["verified_head"] = git_head() or "-"
        req["status"] = "done"
        req["done_at"] = today
        if not holder or (args.force and holder != session):
            req["session"] = session
        if args.note:
            req["notes"] = args.note
        if args.commit:
            req["commit"] = args.commit
    else:  # reopen
        req["status"] = "open"
        for field in ("session", "claimed_at", "verified_at", "verified_head", "done_at", "commit"):
            req.pop(field, None)
        if getattr(args, "note", None):
            req["notes"] = args.note
    req["_dirty"] = True
    write(reqs)
    print(f"{args.id} -> {req['status']}" + (f" ({req['done_at']})" if req.get("done_at") else ""))
    if req.get("verified_at"):
        print(f"verified: {req['verified_at']} @ {req.get('verified_head', '-')}")
    if req.get("session"):
        print(f"session: {req['session']}")
    return 0


def cmd_status(args: argparse.Namespace) -> int:
    meta, reqs = load()
    by_id = index(reqs)
    summary: dict[str, dict[str, int]] = {}
    for req in reqs:
        ms = summary.setdefault(req.get("milestone", "?"), {"done": 0, "in_progress": 0, "open": 0, "blocked": 0, "total": 0})
        st = req.get("status", "open")
        ms[st] = ms.get(st, 0) + 1
        ms["total"] += 1
        if st != "done" and unresolved(req, by_id):
            ms["blocked"] += 1
    totals = {"done": 0, "in_progress": 0, "open": 0, "blocked": 0, "total": 0}
    for ms in summary.values():
        for k in totals:
            totals[k] += ms.get(k, 0)
    if args.json:
        print(json.dumps({"milestones": summary, "total": totals}, indent=2, ensure_ascii=False))
        return 0
    print(f"{'milestone':10s} {'done':>5s} {'wip':>5s} {'open':>5s} {'blocked':>8s} {'total':>6s}")
    for ms_name in meta.get("milestones", list(summary)):
        if ms_name in summary:
            ms = summary[ms_name]
            print(f"{ms_name:10s} {ms['done']:5d} {ms['in_progress']:5d} {ms['open']:5d} {ms['blocked']:8d} {ms['total']:6d}")
    print(f"{'TOTAL':10s} {totals['done']:5d} {totals['in_progress']:5d} {totals['open']:5d} {totals['blocked']:8d} {totals['total']:6d}")
    wip = [r["id"] + (f"({r['session']})" if r.get("session") else "") for r in reqs if r.get("status") == "in_progress"]
    if wip:
        print("\nin progress: " + ", ".join(wip))
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    _, reqs = load()
    by_id = index(reqs)
    req = by_id.get(args.id)
    if not req:
        print(f"unknown requirement id: {args.id}", file=sys.stderr)
        return 2
    if args.dry_run:
        run_verify(req, args.timeout, dry_run=True)
        return 0
    passed, failed = run_verify(req, args.timeout)
    total = passed + failed
    print(f"\n{args.id}: {passed}/{total} verification command(s) passed")
    if failed:
        for field in ("verified_at", "verified_head"):
            req.pop(field, None)
    else:
        req["verified_at"] = dt.date.today().isoformat()
        req["verified_head"] = git_head() or "-"
    req["_dirty"] = True
    write(reqs)
    return 1 if failed else 0


def write(reqs: list[dict]) -> None:
    """Rewrite backlog.toml in place, touching only the entries that changed.

    The file is hand-maintained (comments, ordering), so edits are surgical line
    replacements rather than a full TOML re-serialisation.
    """
    # Read/write bytes so Windows does not turn LF files into CRLF.
    lines = BACKLOG.read_bytes().decode("utf-8").splitlines(keepends=True)
    for req in reqs:
        if not req.get("_dirty"):
            continue
        start = find_block(lines, req["id"])
        if start is None:
            raise SystemExit(f"cannot locate block for {req['id']} in {BACKLOG}")
        end = start + 1
        while end < len(lines) and not lines[end].startswith("[[requirement]]"):
            end += 1
        block = lines[start:end]
        block = apply_fields(block, {f: req.get(f) for f in MANAGED_FIELDS if req.get(f)})
        lines[start:end] = block
    BACKLOG.write_bytes("".join(lines).encode("utf-8"))


def find_block(lines: list[str], rid: str) -> int | None:
    needle = f'id = "{rid}"'
    for i, line in enumerate(lines):
        if line.strip() == needle:
            return i
    return None


def apply_fields(block: list[str], values: dict[str, str]) -> list[str]:
    """Replace CLI-managed fields in one requirement block, keeping other lines intact."""
    prefixes = tuple(f"{field} = " for field in MANAGED_FIELDS)
    out = [line for line in block if not line.startswith(prefixes)]
    insert_at = len(out)
    for i, line in enumerate(out):
        if line.startswith(("source = ", "acceptance = ", "verify = ", "depends_on = ")):
            insert_at = i
            break
    new_lines = []
    for field in MANAGED_FIELDS:
        value = values.get(field)
        if value is None:
            continue
        escaped = str(value).replace("\\", "\\\\").replace('"', '\\"')
        new_lines.append(f'{field} = "{escaped}"\n')
    out[insert_at:insert_at] = new_lines
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("lint", help="validate backlog.toml")
    p.set_defaults(func=cmd_lint)

    p = sub.add_parser("list", help="list requirements")
    p.add_argument("--milestone")
    p.add_argument("--area")
    p.add_argument("--status", default="all", choices=["all", "open", "in_progress", "done"])
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_list)

    p = sub.add_parser("show", help="show one requirement")
    p.add_argument("id")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_show)

    p = sub.add_parser("next", help="pick the next requirement to work on")
    p.add_argument("--milestone")
    p.add_argument("--area")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_next)

    p = sub.add_parser("start", help="claim a requirement and mark it in progress")
    p.add_argument("id")
    p.add_argument("--session", help="session id claiming the work (default: $DEV_LOOP_SESSION or user@host)")
    p.add_argument("--force", action="store_true", help="start despite unfinished dependencies or another session's claim")
    p.set_defaults(func=cmd_state)

    p = sub.add_parser("done", help="verify a requirement and mark it done")
    p.add_argument("id")
    p.add_argument("--note")
    p.add_argument("--commit")
    p.add_argument("--session", help="session id delivering the work (default: $DEV_LOOP_SESSION or user@host)")
    p.add_argument("--timeout", type=int, default=900, help="per-command verify timeout in seconds")
    p.add_argument("--skip-verify", action="store_true", help="skip the verify gate; requires --note")
    p.add_argument("--force", action="store_true", help="ignore unfinished dependencies or another session's claim")
    p.set_defaults(func=cmd_state)

    p = sub.add_parser("reopen", help="move a requirement back to open")
    p.add_argument("id")
    p.add_argument("--note", help="reason for reopening")
    p.set_defaults(func=cmd_state)

    p = sub.add_parser("status", help="progress summary")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_status)

    p = sub.add_parser("verify", help="run a requirement's verification commands")
    p.add_argument("id")
    p.add_argument("--dry-run", action="store_true")
    p.add_argument("--timeout", type=int, default=900)
    p.set_defaults(func=cmd_verify)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
