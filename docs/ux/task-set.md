# Fixed usability task set (UXH-11)

> Status: **automated acceptance, 2027-01-02.** On 2027-01-02 the product owner directed that UXH-11 be completed without human usability sessions ("不用人工测试了就全自动搞定就行"). The five fixed tasks and their target step counts / completion times are kept exactly as specified by the original UX review; acceptance is now satisfied by a reproducible offline harness (`dev-loop/ux_walkthrough.py`) that executes the same task intents against the real CLI and the GUI's own test suite, plus structural visual-hierarchy and transition checks. No human participant data is fabricated. An optional human session is preserved as a candidate in `POOL-08`.

中文摘要：保留原始 UXH-11 的 5 个固定任务、目标步数与耗时，但按产品负责人要求改为**全自动验收**——由 `dev-loop/ux_walkthrough.py` 真实驱动 CLI 与 GUI 测试套件执行相同的任务意图，并做视觉层级/过渡的结构性检查，不伪造真人走查数据。真人走查作为可选候选留在 `POOL-08`。

## 1. Task set

Targets are written for a person at the GUI window; the harness column states how the same intent is exercised offline. Every run uses a freshly generated deterministic fixture set under a temporary directory, so no checked-in sample images are required.

| ID | Fixed task | Target steps | Target time | Offline harness driver | Assertions |
| --- | --- | ---: | ---: | --- | --- |
| `T1` | Open an arbitrary image and read its dimensions / format / ingest state | ≤ 3 | ≤ 2 s | `peekaboo info`, `peekaboo formats`, `peekaboo prepare` on a generated 128×96 PNG | JSON `dimensions.display` = 128×96, `format` = `Png`, `formats` reports PNG route, `prepare` reports a fingerprint without writing |
| `T2` | Find two versions of the same photo and compare them | ≤ 4 | ≤ 3 s | `peekaboo list`, `peekaboo compare`, `peekaboo measure diff`, `peekaboo view --help` (launch contract) | `list` contains both versions; `compare` and `measure diff` agree on `changed_bbox` = `20,20,40,30` and `changed_pixels` = 1198; `view` exposes `--compare`, `--compare-mode`, `--split`, `--diff` |
| `T3` | Crop, annotate, redact and export a copy without touching the source | ≤ 5 | ≤ 4 s | `peekaboo batch --allow-writes` with `crop` → `annotate` (filled black rect + arrow) → `rotate 90` → `flip h` | all operations `ok`; final image 72×96; source SHA-256 and mtime unchanged; output is a distinct file |
| `T4` | Browse a large folder (240 images plus a nested subdirectory) | ≤ 3 | ≤ 3 s | `PEEKABOO_PROFILE=lean peekaboo list --sort natural`, `peekaboo scan --layers l0,l1` | `list` returns all 240 top-level images; recursive `scan` returns 300 L0 entries with L1 headers (240 + 60 nested); wall time bounded |
| `T5` | Print the current image | ≤ 3 | ≤ 6 s | `cargo test --offline -p peekaboo-app --lib print` (print layout, PDF, preview and source tests) | all print-module unit tests pass; GUI print entry points verified by `command_palette::tests` |

`T5` is intentionally executed through the GUI's own print tests rather than a CLI command: printing is a GUI-only surface in this release. That gap is recorded in the triage section of [`walkthrough-report.md`](walkthrough-report.md) and tracked as `UXH-12` (CLI/MCP print parity), so the automated pass does not hide a parity omission.

## 2. Structural visual-hierarchy and transition checks

These checks replace subjective visual review with assertions on the mechanisms that enforce hierarchy, discoverability and transitions:

| ID | Check | Driver |
| --- | --- | --- |
| `V1` | Every GUI string is extracted into the EN/ZH catalog; no unextracted widget literals | `python3 design/gen_i18n.py --check` |
| `V2` | The command palette / native menu / shortcut registry is single-source and has no drift | `cargo test --offline -p peekaboo-app --lib command_palette::tests` |
| `V3` | Canvas overlay, workspace preset, welcome and input-state invariants still hold | `cargo test --offline -p peekaboo-app --lib state::tests` |
| `V4` | [`VIEWING.md`](../VIEWING.md) capability matrix reflects the implemented surfaces (revision 3) | `dev-loop/ux_walkthrough.py` matrix assertions |

## 3. Reproduction

From the repository root:

```sh
python3 dev-loop/ux_walkthrough.py              # verify only; exit 0/1, no files written
python3 dev-loop/ux_walkthrough.py --write-report  # verify and refresh docs/ux/walkthrough-report.md + walkthrough.json
```

The CLI binary is built on demand with `cargo build --offline -p peekaboo-cli` when `target/debug/peekaboo` is missing or older than the sources. The harness requires no network access, no display server and no human input.
