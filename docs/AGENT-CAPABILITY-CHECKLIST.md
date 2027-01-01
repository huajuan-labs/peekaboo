# Peekaboo 作为多模态 Agent 图片工具：能力对照清单与缺口登记

> 基于 `huajuan-labs/peekaboo` v0.3.0（`c480993`）的 `docs/AGENT-NATIVE.md`、`docs/CLI.md`、`ROADMAP.md`、`dev-loop/backlog.toml` 和 `skills/peekaboo/SKILL.md` 盘点。
> 目标宿主：WorkBuddy 多模态 agent。日期：2027-01-01。

## 0. 评估框架

多模态 agent 使用图片走的是四段闭环：**看图 → 定位 → 编辑 → 验证**。
Peekaboo 的现有设计几乎完整覆盖了「看图/定位」的程序化侧，缺口集中在「视觉回传」与「编辑—验证闭环」。

| 段 | 核心问题 | Peekaboo 现状 |
|----|---------|--------------|
| ① 看图 | 如何低成本、高保真地把图像信息交给模型 | 元数据/直方图/采样很强，但没有 image content 回传 |
| ② 定位 | 如何把自然语言描述对齐到精确像素坐标 | `region` 坐标系统一，但缺相似图/内容定位 |
| ③ 编辑 | 如何按意图精确、安全地修改图像 | 只读默认 + batch 日志很稳，但操作集偏窄 |
| ④ 验证 | 如何确认改对了、并能回退 | 有 diff/测量/dry-run，但缺前后视觉回看闭环 |

---

## 1. 四段能力对照清单

### ① 看图（Perception）

| 能力项 | 多模态 agent 痛点 | Peekaboo 现状 | 判定 | 关联缺口 |
|--------|-----------------|--------------|------|---------|
| 结构化元数据 | ICC/P3/HDR、透明通道、位深、EXIF 方向看图像素看不出来 | `info` / `exif` / `formats` 全部 header-only，Image Info Schema v1 统一 CLI/MCP/索引/GUI | ✅ 已覆盖 | — |
| 大图低开销 | 50–100MP 解码可能 OOM/超时 | 有界 tile 缓存、streaming 解码、lean/default/roomy 预算，v0.3.0 50MP 240MB | ✅ 已覆盖 | — |
| 程序化真值 | 模型目测颜色、数量、文字易幻觉 | `pick_color`、`inspect` 像素网格、`histogram`、`measure_palette/stats` | ✅ 已覆盖 | — |
| 缩略图/区域视觉回传 | 整图塞上下文 token 膨胀；缩略糊掉小字；缺 zoom→crop→重看的主动视觉循环 | `thumbnail` 仅写 PNG 文件；MCP 工具全部只返回 JSON text，无 `image content` | ❌ 关键缺口 | **AGENT-01 (P0)** |
| 远程图像输入 | agent 常拿到 URL，core 无网络 | 仅本地路径；by design 无网络/无遥测 | ⚠️ 需宿主绕行 | **AGENT-02 (P0)** |
| 多图对比 | 并排看容易漏细节 | `compare_images` 有 `changed_bbox` + `measure_diff`；缺视觉并排回传 | ⚠️ 部分覆盖 | AGENT-01 |
| 动图多帧 | 多帧 GIF/WebP 无法逐帧查看 | `info` 报告 `frames {count, loop}`，无逐帧导出 | ⚠️ P2 | AGENT-09 |

### ② 定位（Grounding）

| 能力项 | 多模态 agent 痛点 | Peekaboo 现状 | 判定 | 关联缺口 |
|--------|-----------------|--------------|------|---------|
| 坐标系一致性 | EXIF 旋转、缩放倍率、DPR、letterbox 导致 bbox 对不上源像素 | `region {x,y,w,h}` / 共览 `ViewState` 统一到 EXIF 归一化后的源像素；越界报 `invalid_argument` 不静默裁剪 | ✅ 已覆盖 | — |
| 目录枚举与分组 | 海量文件枚举消耗上下文 | `list_images`、`browse_groups`（目录/日期/格式/分辨率/相机/标签）、`collections` | ✅ 已覆盖 | — |
| 按内容定位 | "找到和这张相似的图""找出重复图" | dHash 感知哈希写入索引（`peekaboo index hashes`），只读工具 `find_similar` / `find_duplicates` 返回距离并支持 `under`/`collection` 过滤 | ✅ 已覆盖 | ~~AGENT-06~~ |
| 文字定位 | 从图片中找出某段文字所在区域 | `ocr` 由 sidecar 返回 JSON，但无 bbox 定位/内容搜索；Linux 无 OCR pack | ⚠️ 部分覆盖 | **AGENT-11 (P2)** |

### ③ 编辑（Editing）

| 能力项 | 多模态 agent 痛点 | Peekaboo 现状 | 判定 | 关联缺口 |
|--------|-----------------|--------------|------|---------|
| 安全默认 | 误覆盖原图、批量误操作不可逆 | 只读默认，写操作需 `--allow-writes`，拒绝返回结构化错误，绝不覆盖输入 | ✅ 已覆盖 | — |
| 最小权限授权 | 宿主无法按工具/目录限制写范围 | 支持 `--allow-writes` 叠加 `--allow-tool` 与 `--scope` 目录白名单，越权返回结构化错误 | ✅ 已覆盖 | ~~AGENT-03~~ |
| 批量计划与日志 | 多步编辑中途失败难恢复 | `batch` 类型化校验 + preflight + 原子写 + journal/resume/receipts | ✅ 已覆盖 | — |
| 几何编辑 | "裁掉白边""旋转 90°" 最高频 | batch 支持 `crop`（`region`）、`rotate`（`degrees` 90/180/270）、`flip`（`horizontal`/`vertical`），支持链式输入 | ✅ 已覆盖 | ~~AGENT-04~~ |
| 标注重绘 | 解释截图需画框、箭头、文字、打码 | batch `annotate` 支持 rect / arrow / text / mosaic 图元（上限 64 个），统一 EXIF 归一化像素坐标 | ✅ 已覆盖 | ~~AGENT-05~~ |
| 格式输出 | 交付常用 WebP/AVIF | convert/thumb 仅 PNG/JPEG | ⚠️ P2 | **AGENT-09 (P2)** |
| 语义编辑 | 去背景、超分、降噪等语义操作 | 通过 `packs/` sidecar 提供（OCR / upscale / bgremove 带崩溃隔离）；AGENT-15 已落地离线 rembg/U²-Net CPU 抠图 pack（`packs/bgremove-rembg`），Linux parity 与 CLI/MCP/GUI 可用性一致报告 | ✅ 已覆盖（抠图） | — |
| 隐私处理 | 分享前去 GPS/EXIF | convert / resize / thumb / batch 默认剥离 EXIF（含 GPS）/XMP/IPTC，`keep_icc` 显式保留 ICC，`strip_metadata: false` 保留 EXIF；receipt 记录 `metadata_stripped` | ✅ 已覆盖 | ~~AGENT-07~~ |

### ④ 验证（Verification）

| 能力项 | 多模态 agent 痛点 | Peekaboo 现状 | 判定 | 关联缺口 |
|--------|-----------------|--------------|------|---------|
| 程序化校验 | 改完无法证明改对 | `compare_images`、`measure_diff`、`histogram`、`measure_stats`、Image Info Schema v1 一致性测试 | ✅ 已覆盖 | — |
| 编辑前视觉确认 | 自然语言→像素定位偏差不该直接落盘 | MCP `batch` 无 dry-run（权限由宿主授予），CLI 有 dry-run | ⚠️ 部分覆盖 | AGENT-03 |
| 编辑后视觉回看 | 改完模型看不到结果，闭环断在第三步 | 无 image content 回传，需落盘再读 | ❌ 关键缺口 | **AGENT-01 (P0)** |
| 目录变更感知 | 等待外部工具产出新图的截图管道 | `watch` 发出 `event_type: created/modified/deleted`、`event_id`、`timestamp`，保持 `event: "image"` 向后兼容；MCP 增加 `watch_events` 与 `resources/subscribe` 流式订阅（AGENT-19） | ✅ 已覆盖 | ~~AGENT-08~~ / ~~AGENT-19~~ |
| 长任务进度 | 大批量处理无中间反馈 | 协议 `2024-11-05`、仅 tools，无 resources/prompts/progress | ⚠️ P2 | **AGENT-10 (P2)** |

---

## 2. 缺口登记表（与前述 11 项一致）

| ID | 优先级 | 四段归属 | 缺口 | 现状 | agent 影响 | 建议做法 |
|----|-------|---------|------|------|-----------|---------|
| **AGENT-01** | **P0** | 看图 / 验证 | 视觉回传 | MCP 全部只返回 JSON text，`thumbnail` 只落盘 | 多模态 agent 无法直接看图或回看编辑结果；无文件系统宿主被硬阻断 | 支持 MCP `image content`（base64）返回缩略图/区域裁剪/编辑前后对比，并受写权限与大小上限约束 |
| **AGENT-02** | **P0** | 看图 | URL 输入 | 只吃本地路径，core 无网络（by design） | agent 拿到的常是 URL，只能靠宿主绕行 | 新增显式 `--allow-download` 的 fetch 入口；或在 SKILL.md 明确约定由宿主下载后传路径 |
| **AGENT-03** | **P0** | 编辑 | 写权限粒度 | `--allow-writes` 服务级全局开关 | 宿主无法做最小授权 | 按工具/按目录 scope（如 `--scope <DIR>`），配合 MCP annotations 动态暴露工具集 |
| **AGENT-04** | **P1** | 编辑 | crop / rotate / flip | batch 仅 convert/rename/resize/copy/watermark | 裁剪、纠正是最高频图片操作 | 复用已有 `region` 参数，作为 batch 计划的新操作类型加入 |
| **AGENT-05** | **P1** | 编辑 | 标注工具 | 只有 watermark 能绘制 | 解释截图需画框、箭头、文字、打码 | 新增 `annotate` batch 操作，或独立 sidecar（保持 core 精简） |
| **AGENT-06** | **P1** | 定位 | 相似图 / 去重 | `compare` 仅同尺寸像素 diff | 整理相册、找重复图无法完成 | dHash/pHash 写入索引，提供 `find_similar` / `duplicates` 只读工具 |
| **AGENT-07** | **P1** | 编辑 | EXIF 隐私剥离 | EXIF 只读不可写 | "分享前去 GPS"类请求无法处理 | convert/resize 增加 `strip_metadata` 选项（保留 ICC 需可配） |
| **AGENT-08** | **P1** | 验证 | watch 事件窄 | 仅"新文件"事件 | 修改/删除无感知，监听场景受限 | 事件增加 `created` / `modified` / `deleted` 类型与稳定 `event_id` |
| **AGENT-09** | **P2** | 看图 / 编辑 | 输出格式与动图帧 | convert/thumb 仅 PNG/JPEG；无逐帧导出 | 缺 WebP/AVIF 输出与 GIF/WebP 逐帧检查 | 扩展 codec 输出目标列表，新增 `frames` 只读工具 |
| **AGENT-10** | **P2** | 验证 | MCP 资源面与进度 | 仅 tools，协议 `2024-11-05` | 长 batch 无进度通知，宿主只能阻塞等待 | 跟进新版 MCP 协议的 progress 通知与 resources/prompts |
| **AGENT-11** | **P2** | 定位 | Linux OCR | OCR pack 仅 macOS Vision / Windows.Media.Ocr | Linux 宿主无法调用 `ocr` 工具 | 走 M4-08 通用本地 AI 桥提供 Linux OCR sidecar |

**优先级口径**

- **P0（接入阻断）**：视觉回传、URL 输入、写权限粒度 —— 不做则宿主难以接入或必须大量绕行。
- **P1（高频任务缺失）**：几何编辑、标注、相似图、EXIF 剥离、watch 事件。
- **P2（体验增强）**：输出格式、MCP 进度/资源、Linux OCR。

**建议落地顺序**：AGENT-01 → AGENT-03 → AGENT-04 / AGENT-07 → 其余 P1 → P2。
其中 AGENT-04 与 AGENT-07 实现成本最低（`region` 体系已就位、convert 路径已存在），可作为首批快速补齐项。

---

## 3. 可直接并入 `dev-loop/backlog.toml` 的条目草案

字段与现有 schema 对齐（id / title / milestone / area / priority / status / source / acceptance / verify），`milestone = "M2"` 对应 Agent-native。

```toml
[[requirement]]
id = "AGENT-01"
title = "MCP image content return for visual perception and edit verification"
milestone = "M2"
area = "mcp"
priority = "P0"
status = "open"
source = "docs/AGENT-NATIVE.md §MCP tools; agent capability checklist §1"
acceptance = [
  "A read-only tool (e.g. view_thumbnail / crop_preview) returns MCP image content blocks in addition to or instead of a file path, bounded by a configurable max edge and byte limit",
  "Write tools can optionally return an image content block of the result for visual verification when --allow-writes is granted",
  "No network access, no background process; image content is produced from the existing bounded tile/thumbnail pipeline",
]
verify = ["cargo test -p peekaboo-mcp", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-02"
title = "Explicit opt-in URL input for agent hosts"
milestone = "M2"
area = "cli"
priority = "P0"
status = "open"
source = "docs/AGENT-NATIVE.md §Principles (no network in core); agent capability checklist §1"
acceptance = [
  "A host-level --allow-download flag enables fetching an http(s) URL into a bounded temporary file before any tool operates on it",
  "Without --allow-download, a URL argument fails with a structured unsupported_input error and no network call",
  "peekaboo-core stays network-free; SKILL.md documents the host-download alternative",
]
verify = ["cargo test -p peekaboo-cli", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-03"
title = "Scoped write permissions for MCP/CLI hosts"
milestone = "M2"
area = "mcp"
priority = "P0"
status = "open"
source = "docs/AGENT-NATIVE.md §Protocol rules; agent capability checklist §1"
acceptance = [
  "Host can restrict writes by allowed tools and by path scope (--scope <DIR>), with path traversal refused",
  "tools/list reflects the effective permission set so agents cannot see disabled write tools",
  "Denied writes still return structured is_error JSON, never a silent no-op",
]
verify = ["cargo test -p peekaboo-mcp", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-04"
title = "crop / rotate / flip batch operations"
milestone = "M2"
area = "core"
priority = "P1"
status = "open"
source = "agent capability checklist §1 (Editing)"
acceptance = [
  "Batch plan accepts typed crop (reusing region semantics), rotate (90/180/270), and flip (h/v) operations with preflight and atomic writes",
  "EXIF orientation is normalised once; results carry schema_version: 1 and pass the existing parity checks",
  "Dry-run and journal/resume/receipts work identically to existing operations",
]
verify = ["cargo test -p peekaboo-core", "cargo test -p peekaboo-cli", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-05"
title = "Annotation operation for screenshot explanation"
milestone = "M2"
area = "core"
priority = "P1"
status = "open"
source = "agent capability checklist §1 (Editing)"
acceptance = [
  "An annotate batch operation supports rectangle, arrow, text and blur/mosaic primitives in source-pixel coordinates",
  "Primitives scale consistently with source image resolution and respect colour management",
  "Implemented in core or an explicit sidecar without increasing the GUI binary past its gate",
]
verify = ["cargo test -p peekaboo-core", "python benches/check_ceilings.py --self-test", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-06"
title = "Perceptual hash index for similar-image search and deduplication"
milestone = "M2"
area = "mcp"
priority = "P1"
status = "open"
source = "agent capability checklist §1 (Grounding)"
acceptance = [
  "Index stores a bounded perceptual hash (dHash/pHash) computed through the streaming thumbnail path",
  "New read-only tools find_similar / find_duplicates return ranked paths with distance, scoped to an indexed directory or collection",
  "Hash computation stays inside the existing memory budget; index schema bump is documented in CHANGELOG.md",
]
verify = ["cargo test -p peekaboo-core", "cargo test -p peekaboo-mcp", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-07"
title = "strip_metadata option on write paths"
milestone = "M2"
area = "core"
priority = "P1"
status = "open"
source = "agent capability checklist §1 (Editing)"
acceptance = [
  "convert / resize / batch accept strip_metadata to drop EXIF (including GPS) and other identifying segments",
  "Optional ICC preservation is explicit; stripping never silently changes pixel dimensions or colour space",
  "Batch receipts record whether metadata was stripped",
]
verify = ["cargo test -p peekaboo-core", "cargo test -p peekaboo-cli", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-08"
title = "Typed watch events (created / modified / deleted)"
milestone = "M2"
area = "cli"
priority = "P1"
status = "open"
source = "agent capability checklist §1 (Verification)"
acceptance = [
  "peekaboo watch emits event_type (created/modified/deleted) plus a stable event_id and timestamp while keeping header-only metadata",
  "Existing consumers of the ready + image event stream remain compatible or are versioned via schema_version",
  "No daemon and no polling storm; bounded by --max-events / --timeout",
]
verify = ["cargo test -p peekaboo-cli", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-09"
title = "WebP/AVIF output targets and animated frame inspection"
milestone = "M2"
area = "codecs"
priority = "P2"
status = "open"
source = "agent capability checklist §1 (Perception / Editing)"
acceptance = [
  "formats reports encode capability distinctly from decode capability per host",
  "convert/thumb can target WebP (and AVIF where a local codec backend is available) under --allow-writes",
  "A read-only frames tool exports bounded inspection of individual animated frames",
]
verify = ["cargo test -p peekaboo-codecs", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-10"
title = "MCP progress notifications and resources surface"
milestone = "M2"
area = "mcp"
priority = "P2"
status = "open"
source = "agent capability checklist §1 (Verification)"
acceptance = [
  "Long-running batch/collection_export operations emit progress notifications under a supported MCP protocol version",
  "Protocol version negotiation stays backward compatible with 2024-11-05 clients",
  "Structured error and schema_version: 1 guarantees are unchanged",
]
verify = ["cargo test -p peekaboo-mcp", "python3 dev-loop/dev_loop.py lint"]

[[requirement]]
id = "AGENT-11"
title = "Linux OCR through the generic local AI backend bridge"
milestone = "M2"
area = "packs"
priority = "P2"
status = "open"
source = "agent capability checklist §1 (Grounding); ROADMAP.md M4-08"
acceptance = [
  "The ocr tool is available on Linux through an explicitly installed local backend with no automatic download",
  "Crash-loop quarantine and tools/list omission behave identically to the macOS/Windows OCR packs",
  "When no backend is installed, ocr returns a structured is_error naming the provider",
]
verify = ["cargo test -p peekaboo-packs", "cargo test -p peekaboo-mcp", "python3 dev-loop/dev_loop.py lint"]
```

---

## 4. 开源 sidecar 组合方案（ADR 0004，不依赖美图云端）

不依赖美图 AI 开放平台（云端上传、按量计费、1000 次 / 1 QPS 试用限制、商用授权需另购），也不 fork GIMP/Krita（GPL 与 GUI 耦合破坏 core 硬约束）。采用**确定性 core + 开源 AI sidecar** 组合，已登记为 `AGENT-12` ~ `AGENT-16`。

| 层 | 开源方案 | 许可证 | 登记项 |
|----|---------|--------|-------|
| L1 几何/像素 | `image-rs` / `zune-*` / `libvips` / ImageMagick | MIT / LGPL-2.1 | `AGENT-04`、`AGENT-07` |
| L2 调色/滤镜 | GEGL、OpenCV | LGPL / Apache-2.0 | `AGENT-13` |
| L3 合成/排版 | 自研轻量 JSON op 渲染 + `cosmic-text` | MIT / Apache-2.0 | `AGENT-05` |
| L4 语义 AI | IOPaint (Apache-2.0)、rembg (MIT)、Real-ESRGAN (BSD-3)、Step1X-Edit (Apache-2.0)、GFPGAN/CodeFormer、ComfyUI (GPL-3.0，可选外部引擎) | 多为宽松 | `AGENT-14`、`AGENT-15`、`AGENT-16` |

**统一 sidecar 契约（AGENT-12 ✅ 已落地）**：`{op, path, region|mask, params, profile}` → `{output_path, schema_version, diff_summary, confidence, timing_ms}`（ADR 0004 已规范化定义，并在 CLI `retouch`/`upscale`/`bgremove` 与 MCP `retouch_image`/`upscale_image`/`remove_background` 实现，保留旧 `output`/`wall_ms` 字段兼容）；不覆盖输入、走 `--allow-writes` 与 `--scope` 校验，复用 M4-04/M4-06 显式安装、SHA-256 校验、空闲退出与崩溃隔离。**代码开源不等于模型权重可商用**：`PackSpec` 已新增 `semantic`/`model_id`/`weight_license`/`commercial_use` 并对 semantic pack 强制校验，`tools/list` 对所有语义包执行 quarantine 与写权限双重省略。

**落地顺序**：L1/L2 确定性算子 → CPU 可跑的小权重 pack（IOPaint/LaMa ~200 MB、rembg/U2-Net ~176 MB）→ GPU pack（Real-ESRGAN、Step1X-Edit）。详见 [ADR 0004](adr/0004-agent-image-editing-sidecars.md)。

---

## 5. GUI parity 与 MCP 表面缺口（补充登记：AGENT-17 ~ AGENT-21）

深挖发现仓库已有 4 套本地 AI 编辑协议，但**只在 GUI 可用**，违反 [AGENT-NATIVE.md](AGENT-NATIVE.md) §Principles 4「GUI parity」：

| 已有能力 | 文档 | 现有暴露面 |
|---------|------|-----------|
| `AI 对话改图`（PLUG-04）：自然语言 → 校验过的 `crop/adjust/mosaic/redact/rotate/flip/retouch` 计划 | `AGENT-EDIT.md` | 仅 GUI |
| `AI 修复`（PLUG-03）：erase / inpaint / text_edit | `RETOUCH.md` | 仅 GUI |
| 按需超分 / 降噪 / 去模糊 | `UPSCALE.md` | 仅 GUI |
| 按需抠图 | `BG-REMOVE.md` | GUI + CLI `bgremove` + MCP `remove_background`（AGENT-17），离线 rembg/U²-Net CPU pack 覆盖 Linux（AGENT-15） |

因此 ADR 0004 已修正：应**复用现有 line-JSON 协议**并补 MCP 暴露，而非另起炉灶。补充登记项：

| ID | 优先级 | 缺口 | 说明 |
|----|-------|------|------|
| **AGENT-17** ✅ 已实现 | **P0** | GUI AI 编辑协议未暴露 | 已落地（2027-01-01）：新增共享离线协议驱动 crate `peekaboo-sidecar`；MCP 工具 `plan_edits`（只读）/ `retouch_image` / `upscale_image` / `remove_background`，CLI 子命令 `plan` / `retouch` / `upscale` / `bgremove`；沿用 GUI 校验极限（1–16 ops、bounded rects、prompt ≤ 200、timeout 120/180 s）、结构化错误（`pack_missing` / `pack_quarantined` / `pack_error` / `timeout` / `invalid_plan` / `invalid_output`）、`--allow-writes` 门控、仅写新 PNG、与 OCR 相同的 crash-loop 隔离与 `tools/list` 省略 |
| **AGENT-18** | **P1** | MCP 缺 pack 生命周期工具 | ✅ `pack_list/status/install/run/reset` 已落地（SHA-256 校验、M4-06 隔离、tools/list 同步、自愈重试） |
| **AGENT-19** | **P1** | MCP 缺流式 watch | ✅ `resources/subscribe` + `notifications/resources/updated` 流式推送（需 `--allow-watch-stream`），并保留 `watch_events` 非流式工具与清晰错误提示 |
| **AGENT-20** | **P2** | MCP 缺索引/缓存管理 parity | `index_refresh/stats`、`cache_stats/purge`、`measure_diff` PNG 导出 |
| **AGENT-21** | **P2** | MCP 协议与测试补齐 | progress / `tools/list_changed` 通知 + `crates/peekaboo-mcp/tests/` 集成测试 |
