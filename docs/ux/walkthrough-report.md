# UXH-11 automated walkthrough report

> Mode: **fully automated (no human participants)**, per the 2027-01-02 product decision. Fixed task set: [`task-set.md`](task-set.md). Machine-readable results: [`walkthrough.json`](walkthrough.json).

中文摘要：按 2027-01-02 的产品决定，本报告由离线自动化脚本真实驱动 CLI 与 GUI 测试套件生成，不含任何真人样本或伪造的主观反馈。5 个固定任务与 4 项视觉层级/过渡结构性检查全部通过；发现的打印 CLI/MCP 等价缺口已分诊为 `UXH-12`，真人走查保留为 `POOL-08`。

## 1. Fixed task set results

| Task | Target steps | Actual steps | Target time | Measured | Status |
| --- | ---: | ---: | ---: | ---: | --- |
| `T1` — Open an arbitrary image and read its metadata / ingest state | ≤ 3 | 3 | ≤ 2 s | 0.01 s | **pass** |
| `T2` — Find two versions and compare them | ≤ 4 | 4 | ≤ 3 s | 0.02 s | **pass** |
| `T3` — Crop / annotate / redact and export a copy | ≤ 5 | 2 | ≤ 4 s | 0.13 s | **pass** |
| `T4` — Browse a large folder (240 images + nested subdirectory) | ≤ 3 | 2 | ≤ 3 s | 0.06 s | **pass** |
| `T5` — Print the current image | ≤ 3 | 1 | ≤ 6 s | 0.30 s | **pass** |

Measured wall times are machine observations on the build host, not acceptance thresholds; the harness asserts step counts and the stated upper bounds for `T1`–`T4`. `T5` is driven through `cargo test`, so its wall time includes test scheduling and is not compared against the GUI's 6 s interaction target.

### `T1` Open an arbitrary image and read its metadata / ingest state

Observations:
- 128x96 PNG resolved with display dimensions {'width': 128, 'height': 96} and fingerprint 35153 bytes
- formats reports the built-in PNG route
- prepare produced a read-only fingerprint without writing a tile cache

### `T2` Find two versions and compare them

Observations:
- directory listing surfaced both versions
- compare and measure diff agree on 1198 changed pixels in bbox (20,20,40,30)
- peekaboo view exposes the split / side-by-side / diff launch contract

### `T3` Crop / annotate / redact and export a copy

Observations:
- four chained non-destructive ops (crop, filled black rect + arrow, rotate 90, flip h) succeeded
- exported copy is 72x96 and pixel-distinct from the source
- source SHA-256 and mtime_ns are unchanged

### `T4` Browse a large folder (240 images + nested subdirectory)

Observations:
- header-only list returned 240 PNGs under the lean profile
- recursive layered offline scan returned 300 L0 entries with L1 headers (240 top-level + 60 nested)

### `T5` Print the current image

Observations:
- 29 GUI print layout / PDF / preview / source unit tests passed (GUI target time is 6 s; automated wall time includes cargo test scheduling)

## 2. Structural visual-hierarchy and transition checks

| ID | Check | Status | Detail |
| --- | --- | --- | --- |
| `V1` | EN/ZH catalog covers every GUI widget string | **pass** | ok  UXH-04 i18n: 676 EN/ZH entries, no unextracted widget literals |
| `V2` | Command palette, native menu and shortcut registry are single-source | **pass** |      Running unittests src/main.rs (target/debug/deps/peekaboo_gui-1413c3b73230cb47) |
| `V3` | Canvas overlay, workspace preset and interaction-state invariants | **pass** |      Running unittests src/main.rs (target/debug/deps/peekaboo_gui-1413c3b73230cb47) |
| `V4` | VIEWING.md capability matrix refreshed to revision 3 | **pass** | matrix revision 3, arbitrary-file row and stale-cell removal |

## 3. Findings triage

| ID | Priority | Finding | Disposition |
| --- | --- | --- | --- |
| `UXH-12` | P2 | Printing is reachable from the GUI titlebar, menu, context menu and command palette (⌘P), but neither `peekaboo` CLI nor MCP exposes a print / print-layout command. This is a hard-rule 6 parity gap, not a regression; triaged for explicit product decision. | Registered as an open backlog requirement; automated walkthrough does not mask it. |
| `POOL-08` | P2 | The original UXH-11 asked for >= 5 real users. Per the 2027-01-02 product decision this is no longer a gate; no participant observations are invented. | Preserved as a candidate for a later human session using docs/ux/task-set.md as-is. |

## 4. Capability matrix refresh

[`docs/VIEWING.md`](../VIEWING.md) has been refreshed to revision 3 so the GUI / CLI / MCP matrix matches the implemented surfaces (arbitrary-file open, A/B comparison, non-destructive edit stack, context menus, clipboard, command palette, EN/ZH language layer, printing and browsing). Remaining gaps are stated in that matrix and tracked in the backlog.

## 5. Reproduce

```sh
python3 dev-loop/ux_walkthrough.py
python3 dev-loop/ux_walkthrough.py --write-report
```
