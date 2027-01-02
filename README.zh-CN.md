<p align="center">
  <img src="design/logo/peekaboo.png" alt="Peekaboo logo" width="160" height="160">
</p>

# Peekaboo

[English](README.md) | **简体中文**

**极省资源、零广告零弹窗、为 AI agent 时代而生的 Rust 看图工具。**

### 事实卡片

- **名称：** Peekaboo（秒看）
- **一句话定义：** 极省资源、零广告零弹窗、为 AI agent 时代而生的 Rust 看图工具。
- **当前版本：** **v0.3.0** — **Apache-2.0**（见 [CHANGELOG.md](CHANGELOG.md)）
- **状态：** **alpha（pre-1.0）**；JSON CLI 与 MCP stdio 服务现已可用，GPUI 查看器外壳可在 macOS、Windows 与 Linux（X11/Wayland）上构建运行
- **技术栈：** Rust（edition 2024）、GPUI 查看器外壳、JSON CLI、MCP stdio 服务；无 GC、无运行时、无 WebView、无常驻后台进程
- **关键实测数字（v0.3.0 基线，macOS M4）：** 二进制 3.80 / 3.46 / 5.75 MiB（`peekaboo` / `peekaboo-mcp` / `peekaboo-gui`），CLI `info` 4.05 MB / 11.67 ms，MCP 往返 3.22 MB / 9.26 ms，空闲 footprint 122.0 MB，50 MP footprint 240.0 MB（侧栏 208.0 MB）；见 [BENCHMARKS.md](docs/BENCHMARKS.md) 与 [v0.3.0.json](docs/benchmarks/v0.3.0.json)。
- **已知限制：** 空闲窗口、50 MP footprint 与 GUI 二进制体积的未达标项如实保留在 [BENCHMARKS.md](docs/BENCHMARKS.md)，未调低目标；完整 ICC CMM / HDR 与额外格式不在 core 内（HEIC/AVIF/JXL/PSD/SVG/RAW 需显式安装 `codec` pack）。
<!-- END FACT CARD -->

> 状态：**alpha（pre-1.0）**。JSON CLI 和 MCP stdio 服务现在可用。GPUI 查看器外壳可在 macOS、Windows 与 Linux（X11/Wayland，M1-17）上构建运行，可直接打开 JPEG/PNG 原图——`peekaboo-gui <image.jpg>`，或用 `--cache-dir` 打开预切瓦片目录。当前公开正式版为 **v0.3.0**（发布时 164 条跟踪需求全部完成）；已完成工作见[路线图](ROADMAP.md)，带日期的[设计评审](docs/DESIGN-REVIEW-2026-12-24.md)列出了当时发现的缺口，并逐项对应到 backlog 编号。所有实测数字、回归门槛、框架基线与未达标项统一记录在 [BENCHMARKS.md](docs/BENCHMARKS.md) 及 `docs/benchmarks/` 下的冻结 JSON。

<details>
<summary>测量历史与门槛结果（macOS M4 与 Windows，2026 年 12 月）</summary>

> **UI 外壳门槛（M0.5 / M0.5b）：** CPUI spike 在 macOS Retina 的内存与窗口可见时间门槛上失败；GPUI 重测通过了帧时间与图像工作集门槛，但未通过窗口可见时间门槛。[ADR 0001](docs/adr/0001-ui-stack-and-architecture.md) 记录了修订后的相对基线标准；详见 [M0.5 报告](docs/spikes/m0.5-report.md) 与 [M0.5b 报告](docs/spikes/m0.5b-report.md)。
>
> **v0.1.0 基线**（`dcdbadb`，release，冻结于 [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json)）：包含通过有界窗口流式解码 JPEG 缩略图的提交 `aa72859`。
>
> **M3 后 macOS 基线**（`d551d65`，冻结于 [docs/benchmarks/v0.1.0-post-m3.json](docs/benchmarks/v0.1.0-post-m3.json)）：空闲窗口、50 MP 峰值与冷启动的未达标项如实记录，不调低目标。
>
> **Windows GUI 基线**（`67b6946`，冻结于 [docs/benchmarks/v0.1.0-post-m3-windows.json](docs/benchmarks/v0.1.0-post-m3-windows.json)）：工作集、二进制体积与窗口可见时间的未达标项如实记录，不调低目标。
>
> **v0.3.0 基线**（`a77c5f0`，release，冻结于 [docs/benchmarks/v0.3.0.json](docs/benchmarks/v0.3.0.json)）：二进制 3.80 / 3.46 / 5.75 MiB，CLI `info` 4.05 MB / 11.67 ms，MCP 往返 3.22 MB / 9.26 ms，空闲 footprint 122.0 MB，50 MP footprint 240.0 MB（侧栏 208.0 MB）；未达标项（空闲窗口 313.0 ms，裸 GPUI 基线 270.6 ms、50 MP footprint、GUI 二进制体积）如实记录，不调低目标。
>
> **v0.2.0 基线**（`ae8bd19`，release，冻结于 [docs/benchmarks/v0.2.0.json](docs/benchmarks/v0.2.0.json)）：二进制 3.80 / 3.46 / 5.68 MiB，CLI `info` 3.92 MB / 6.43 ms，MCP 往返 3.20 MB / 8.36 ms，空闲 footprint 174.0 MB，50 MP footprint 208.0 MB；未达标项（空闲窗口 217.0 ms、50 MP footprint、GUI 二进制体积）如实记录，不调低目标。
>
> **M1-23 先建窗口再异步加载：** 预制瓦片、文件头信息与 EXIF 现在都在窗口创建之后由后台执行器加载；直方图保持按需懒算。Windows release 版 `peekaboo-gui` 使用 GUI 子系统（不再弹黑色控制台窗口），`peekaboo view` 仍将 stderr 诊断转换为结构化错误 JSON。空闲与 50 MP 目标按平台记为「绝对上限 + 框架基线差值」（`benches/startup.py`）。
>
> **BENCH-06 >100 MP 分档预算与启动重基线**（`279aaba`）：在高负载 M4 主机（负载 56.2）上，108 MP 预制图 GUI 峰值 `phys_footprint` 为 226.0 MB，而 50 MP 预制图为 222.0 MB、无头核心峰值 RSS 为 59.78 MB，说明内存由画布缓冲而非源图像素规模主导；在保持默认档 ≤ 140 / ≤ 160 MB 门槛不变的同时，新增 >100 MP 分档预算（稳态 ≤ 240 MB、峰值 ≤ 260 MB）。外部窗口可见时间中位数（空闲 331.1 ms、50 MP 298.4 ms）高于绝对上限，原因是同机裸 GPUI 窗口地板本身为 343.8 ms；配对差值为 −12.6 / −26.1 ms，`benches/startup.py --gate` 的 8 项相对基线检查全部通过。Windows 启动指标现由 CI 在当前提交上实测。
>
> **BENCH-07 无头平移/缩放覆盖与 Windows 缩放尾延迟预算：** `benches/frame.py --headless-core` 在 Xvfb 无显示同步 tick 的 Linux 主机上，通过 `PreparedImage::render_dirty` 驱动同样的合成平移/缩放流程，报告 `path: "headless-core-render"` 与 `coalescing: "not-applicable"`（平移门槛仍为 ≤ 16 ms p95，缩放仅记录）。50 MP 无头核心路径（2880×1712、无帧合并）Linux CI 平移 p95/p99 为 1.325 / 1.385 ms、0 次卡顿，缩放为 24.758 / 25.072 ms、0 次卡顿；macOS 平移为 1.846 / 2.602 ms、0 次卡顿，缩放为 16.986 / 21.380 ms、1 次卡顿；共享 `windows-latest` runner 上 108 MP 锚定缩放未达标（`c8883c9` 为 25.0 / 25.0 ms、`4646d6f` 为 20.91 / 27.50 ms p95/p99，`gate_pass: false`）已通过 ADR 0001 明确修订记录，新增 ≤ 30 ms 的 CI runner 回归预算，产品 ≤ 16 ms 门槛不变。

全部数值、基线地板与未达标项见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md)；修订规则见 [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md)。

</details>

## 为什么做 Peekaboo

大多数看图软件为了塞给你并不需要的功能，牺牲了内存和耐心：常驻后台进程、弹窗、捆绑安装器。Peekaboo 走相反的路：

- **有界驻留内存** —— 在有界内存内流式处理 50 MP JPEG；GUI 内存与启动按「绝对上限 + 纯 GPUI 裸窗口基线差值」考核（旧「空闲 ≤ 40 MB」承诺在 GPUI 窗口栈上不可达；目标与未达标项公开在 [BENCHMARKS.md](docs/BENCHMARKS.md)）
- **极快的文件分诊** —— `info` 只读文件头，绝不解码像素（数值见 [BENCHMARKS.md](docs/BENCHMARKS.md)）
- **无广告、无捆绑、无遥测、无后台进程**
- **面向 AI agent 原生设计** —— 现在就提供 JSON CLI 和 MCP stdio 服务，默认只读
- **Apache-2.0 许可** —— 带明确专利授权的开源核心

## 快速上手

### 下载安装（正式版 v0.3.0）

最新公开 Apache-2.0 正式版为 [`v0.3.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.3.0)，已发布到 GitHub Releases，提供长期保留的安装包和 `SHA256SUMS-*.txt` 校验文件（配置签名凭据后 macOS 为 Developer ID 签名 + 公证，否则 ad-hoc 签名；Windows 按同一策略 Authenticode 签名）；较早的 [`v0.2.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.2.0) 与 [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0) 仍可下载：

- **macOS（通用包：Apple Silicon + Intel）** —— [Peekaboo-macos-universal.dmg](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-macos-universal.dmg) 或 [Peekaboo-macos-universal.zip](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-macos-universal.zip)：把 `Peekaboo.app` 拖进「应用程序」。首次打开请右键 → 打开（或 系统设置 → 隐私与安全性 → 仍要打开）。
- **Windows x86_64** —— [Peekaboo-windows-x86_64.zip](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-windows-x86_64.zip)：解压后运行 `Peekaboo\peekaboo-gui.exe`；签名版本下 SmartScreen 不会提示，未签名时选「更多信息」→「仍要运行」。内含 `associate.ps1` 可自选开启文件关联。
- **Linux x86_64** —— [Peekaboo-linux-x86_64.AppImage](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-linux-x86_64.AppImage)（加可执行权限后直接运行）或 [Peekaboo-linux-x86_64.tar.gz](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-linux-x86_64.tar.gz)（包含 `peekaboo`、`peekaboo-mcp` 和 `peekaboo-gui`）。基于 Debian 10 构建，兼容 glibc ≤ 2.28。

包管理器一行安装（清单在 `packaging/`，v0.3.0 校验和已在 CI 验证；下列命令在上游提交合并后生效，流程见 [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md)）：

- **macOS** —— `brew install --cask peekaboo`
- **Windows** —— `winget install HuajuanLabs.Peekaboo` 或 `scoop install peekaboo`
- **Linux（AUR）** —— `yay -S peekaboo-bin`

如需滚动预发布版本，[Snapshot build](https://github.com/huajuan-labs/peekaboo/actions/workflows/snapshot.yml) 工作流每晚和按需生成保留 7 天的快照产物。

### 从源码构建

也可以用 stable Rust（edition 2024）从源码构建：

```bash
cargo build --release
./target/release/peekaboo info photo.jpg --pretty
./target/release/peekaboo-gui photo.jpg   # macOS、Windows 与 Linux（X11/Wayland）
./target/release/peekaboo view photo.jpg  # 也可通过 CLI 启动 GUI
```

要在 MCP 宿主中使用，注册该 stdio 服务即可（默认只读，加 `--allow-writes` 才开放写入）：

```json
{
  "mcpServers": {
    "peekaboo": {
      "command": "/absolute/path/to/peekaboo-mcp"
    }
  }
}
```

工具链前置条件见 [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)；全部子命令与 JSON 字段见 [docs/CLI.md](docs/CLI.md)。

## 现在能用哪些功能

- **GUI（macOS、Windows）：** 直接打开 JPEG/PNG 文件与文件夹、缩略图条、平移/缩放/旋转/适应/1:1、EXIF 与直方图侧栏、设置对话框（缩略图栏、信息栏、滚轮模式、扫描范围、归类、最近打开、文件关联、打印布局）、可选的系统文件关联、macOS 系统打印面板（⌘P 适应纸张 / ⇧⌘P 实际大小）与带预览的多图打印布局（⌘⌥P，1 张 / 2 张 / 4 张 / 3×3 联系表，[docs/PRINTING.md](docs/PRINTING.md)）
- **CLI（macOS、Windows、Linux）：** 覆盖文件头检查、缩略图、EXIF、直方图、取色、对比、批量转换/重命名/缩放/复制、逻辑分组与虚拟集合、索引/缓存维护、sidecar 扩展包与文件关联的 JSON 子命令——详见 [docs/CLI.md](docs/CLI.md)
- **MCP stdio 服务：** 11 个只读工具 + 8 个需 `--allow-writes` 的写入工具——详见 [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md)

`info` **只读取图像文件头**——不解码任何像素数据。输出为 JSON，可直接交给 Claude、Codex 或你自己的工具链：

```json
{
  "path": "photo.jpg",
  "format": "Jpeg",
  "width": 4032,
  "height": 3024,
  "color_type": "Rgb8",
  "bytes": 2841932
}
```

内置像素解码支持 **PNG 和 JPEG**（JPEG 全尺寸解码走 `zune-jpeg` 流式路径，缩略图使用 reduced-IDCT 降采样解码）。`peekaboo info` 和 `peekaboo formats` 还能从文件头识别 HEIC/HEIF、AVIF、JPEG XL、PSD/PSB、SVG/SVGZ 和常见相机 RAW 特征，并报告各格式的支持能力状态（含已安装扩展包）；HEIC/AVIF/JXL 像素解码、PSD/PSB 合成图预览（8/16 位 RGB 与灰度，不含图层编辑）与静态 SVG/SVGZ 栅格预览（`resvg`，禁用脚本与外部资源，仅使用系统字体）由可选的本地独立 sidecar 扩展包提供（[`packs/codec`](packs/codec)，M3-07 / FMT-05 / FMT-06，解码输出为 PNG）。EXIF 方向（1–8）已归一化（M1-20）；内嵌 ICC 配置从文件头解析用于 `color` 元数据、矩阵 + TRC 配置的 `--color-space srgb` 归一化（M3-04），以及按显示器代次标记的生成式显示色彩变换：每块图块只转换一次并写入派生缓存，原始图块与磁盘缓存保持色彩中性（M3-09）；支持可选的 PQ/HLG → SDR 色调映射（默认关闭，M3-10），并可选择相对色度 / 感知 ICC 渲染意图（M3-11）。完整字段参考见 [docs/CLI.md](docs/CLI.md)；格式策略与许可证说明见 [docs/CODECS.md](docs/CODECS.md)。

macOS 与 Windows 的 release 二进制体积、CLI/MCP 往返与 GUI 内存占用均可按可复现命令测量；数值表、门槛、冲刺目标与优化日志见 [BENCHMARKS.md](docs/BENCHMARKS.md)，v0.1.0、v0.2.0 与 v0.3.0 冻结数据见 [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json)、[docs/benchmarks/v0.2.0.json](docs/benchmarks/v0.2.0.json) 与 [docs/benchmarks/v0.3.0.json](docs/benchmarks/v0.3.0.json)。

## 设计原则

1. **绝不为显示而整图解码。** 基于瓦片流式加载，只加载视口及邻近瓦片。
2. **所有重要内存分配都经过统一的配额管理器（Quota Manager）。** 超预算时触发 LRU 淘汰，绝不换页。
3. **无 GC、无运行时、无 WebView。** 单个 Rust 二进制。
4. **AI 是可选 sidecar，绝不塞进核心。** 内置扩展包须显式离线安装（无自动下载或更新检查）；带 `url` 的清单扩展包仅在显式 `--allow-download` 时下载。sidecar 以独立进程运行并在空闲后退出；详见 [PACKS.md](docs/PACKS.md)。
5. **机器可读优先。** GUI 具备的能力，CLI 都以 JSON 形式开放。

架构与路线图详见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 和 [ROADMAP.md](ROADMAP.md)。

## 构建方式

- **UI 外壳：GPUI（Zed）** —— 在 CPUI spike 未通过 macOS Retina 门槛后选定；macOS、Windows 与 Linux 外壳已可用（M1-16、M1-17）
- **图像画布：** 在 `core` 内自研软件渲染器，让 UI 外壳保持可替换（帧时间结果见 [BENCHMARKS.md](docs/BENCHMARKS.md)）
- **CLI / MCP：** 纯 Rust、JSON 输出，不依赖任何 UI 库
- **AI 是可选 sidecar：** 独立进程，绝不链接进核心二进制

决策记录、被否决方案与门槛标准见 [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md)。

## 已知限制

- **GUI 原图导入状态：** 任意 JPEG/PNG 文件已通过有界导入管线直接打开（M1-18），包含 EXIF 方向归一化与先预览后瓦片；HEIC/HEIF、AVIF、JPEG XL、PSD/PSB 合成图、静态 SVG/SVGZ 栅格图与 RAW 仍需显式安装本地 `codec` 扩展包或暂不支持，`--cache-dir` 预切瓦片目录仍然可用。详见 [docs/CLI.md](docs/CLI.md)、[docs/CODECS.md](docs/CODECS.md) 与 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#ingest-pipeline)。
- **平台覆盖：** macOS、Windows 与 Linux（X11/Wayland）的 GPUI 外壳均已可用（M1-16、M1-17），但各平台内存与启动未达标项均如实列于 [BENCHMARKS.md](docs/BENCHMARKS.md)。Windows 精确式触控板捏合走 Ctrl+滚轮子类路径，尚未在实体硬件上确认；Linux 无原生捏合事件，缩放使用 Ctrl+滚轮。
- **色彩管理：** 已实现仅读文件头的 ICC 元数据解析、矩阵 + TRC 配置（sRGB、Display P3、Adobe RGB）的 sRGB 归一化与显示色彩变换（M3-04、M3-09）；变换按显示器代次写入派生缓存，原始图块与磁盘缓存保持色彩中性。相对色度（默认）与感知两种 ICC 渲染意图可在 GUI 设置、CLI/MCP 色彩视图选项与协同查看控制通道中选择，并纳入派生缓存键（M3-11）。不支持的配置返回 `color_unmanaged: true` 并跳过变换；可选的 PQ/HLG → SDR 色调映射（默认关闭、写入派生缓存）可压缩 HDR 高光，不支持的 HDR 传递函数保持原样。感知映射是有界的 CPU 柔和肩部近似，而非完整的 ICC CMM 查表评估。
- **浏览与编辑：** GUI 定位为查看器，编辑为非破坏性并导出副本。缩略图墙、全屏幻灯片、放大镜/小地图、通道视图、A/B 对比、虚拟集合与带预览的多图打印排版均已落地（BRW-01、BRW-04、VIEW-02、VIEW-03、IDX-04、PRINT-03）。

## 文档索引

| 文档 | 内容覆盖 |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 技术栈、crate 布局、帧管线、内存预算与硬性规则 |
| [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md) | UI 选型决策：确认 GPUI、淘汰 CPUI、门槛标准及修订 |
| [docs/CLI.md](docs/CLI.md) | 所有子命令、JSON 字段与退出码 |
| [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md) | CLI / MCP 契约、默认只读原则、MCP 工具清单 |
| [docs/VIEWING.md](docs/VIEWING.md) | 看图体验规格：五个维度、人机能力对齐、共享视图状态，以及扫描 / 索引 / 缓存 / 文件关联 / 缩放 / 格式策略 |
| [`skills/peekaboo/SKILL.md`](skills/peekaboo/SKILL.md) | 宿主无关的 agent 技能说明（对应 JSON CLI 与 MCP stdio 服务） |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | 工具链、常用命令、目录结构、依赖规则与测试素材 |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | 基准测量方法、版本基线、回归门槛、冲刺目标与优化记录 |
| [docs/SPIKE-M0.5.md](docs/SPIKE-M0.5.md) | CPUI 验证（spike）计划与通过标准 |
| [docs/DESIGN-TOKENS.md](docs/DESIGN-TOKENS.md) | GPUI 外壳的设计令牌：颜色、字体、间距、尺寸与无障碍说明 |
| [docs/PRINTING.md](docs/PRINTING.md) | 打印快捷键、适应纸张与实际大小行为、多图打印版式、只读源文件保证 |
| [docs/RETOUCH.md](docs/RETOUCH.md) | 本地 AI 修复 line-JSON 协议、后端配置、取消与输出安全保证 |
| [docs/AGENT-EDIT.md](docs/AGENT-EDIT.md) | 本地 AI 对话改图方案协议、校验、撤销与默认离线行为 |
| [docs/UPSCALE.md](docs/UPSCALE.md) | 按需放大 / 降噪 / 去模糊 sidecar 协议与输出安全保证 |
| [docs/BG-REMOVE.md](docs/BG-REMOVE.md) | 按需去除背景 sidecar 协议、背景填充选项与输出安全保证 |
| [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) | 发行产物、签名、包管理器与发布检查清单 |
| [dev-loop/README.md](dev-loop/README.md) | 需求 backlog、迭代协议与 `dev_loop.py` 命令 |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 硬性规则与 PR 流程（含 CLA） |
| [SECURITY.md](SECURITY.md) | 漏洞报告方式与威胁模型 |
| [CHANGELOG.md](CHANGELOG.md) | 变更记录 |

> 注：以上深层文档目前主要用英文撰写，以保证与代码和工具链术语一致；如后续需要也可以为常用文档补充中文镜像。

## 路线图

| 阶段 | 范围 | 状态 |
| --- | --- | --- |
| M0 | 仓库、CLI 骨架、基准、CI | **已完成**（公开 Apache-2.0 正式版 [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0)、[`v0.2.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.2.0) 与 [`v0.3.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.3.0) 已发布；包管理清单已填入真实 Release 校验和） |
| M0.5 | CPUI 外壳 spike：50 MP 图像、平移缩放、内存与帧时间门槛 | **已完成 —— Retina 上未过门槛，外壳切换到 GPUI** |
| M0.5b | GPUI 基线 + 画布移植，重跑门槛 | **已完成 —— 确认 GPUI**（帧时间与图像工作集门槛通过，窗口可见时间门槛未通过；见 [BENCHMARKS.md](docs/BENCHMARKS.md)） |
| M1 | GPUI 外壳 + 自研瓦片渲染器、配额管理器、文件关联 | **已完成** —— macOS、Windows 与 Linux（x11/wayland）GPUI 外壳、手势与缩放上下限、设置页、浅色界面、放大镜/小地图/通道视图、A/B 对比、动图播放、人机共享视图状态、缩略图流水线、瓦片预取、懒启动、任意原图导入与 EXIF 方向归一化均已落地 |
| M2 | CLI + MCP 服务与 agent 原生工具 | **已完成** —— JSON CLI（含 `view`、`exif`、`formats`、`index`、`cache`、`collection`、`measure`、`watch`）、MCP stdio 服务（只读与需显式开启的写入工具）、批量日志/续跑、流式像素命令与稳定版 Image Info Schema v1 已落地 |
| M3 | 批量转换/重命名、EXIF、直方图、格式支持 | **已完成** —— 批量 dry-run/日志/续跑、EXIF 查看器、直方图、色彩元数据、显示色彩转换、可选 HDR 色调映射、可选格式嗅探（`formats`）、编解码扩展包能力契约、离线平台解码器 shim 与 CLI/MCP 宿主路由（M3-05）以及逻辑分组/虚拟集合（IDX-04）已落地 |
| M4 | 可选 AI 扩展包（OCR、超分、抠图）以独立 sidecar 运行 | **已完成** —— 扩展包生命周期（M4-04）与崩溃隔离（M4-06）、本地 macOS Vision 与 Windows OCR sidecar（M4-01/M4-05）、Windows GDI+ 增强与去背景 sidecar（M4-07）、编解码扩展包（M3-07）、按需放大/降噪/去模糊（M4-02）、去除背景（M4-03）、本地 AI 修复（PLUG-03）与对话改图（PLUG-04）已落地 |

每条路线图需求都在 [`dev-loop/backlog.toml`](dev-loop/backlog.toml) 中记录验收标准与验证命令；运行 `python3 dev-loop/dev_loop.py next` 可查看下一个待办。

## 参与贡献

欢迎贡献代码。提交前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)——尤其是关于内存使用的硬性规则。AI 生成的代码同样欢迎，但不允许内存退化。

## 许可证

本项目采用 **Apache License, Version 2.0** 许可——见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。

- Apache-2.0 包含来自贡献者的明确专利授权，并允许商业使用与修改。我们的 crate 的直接依赖仅限 MIT 或 Apache-2.0（由 `dev-loop/audit.py` 强制检查）。
- **商标：** 该许可证不授予将 Peekaboo 名称或 Logo 作为商标用于修改版或再分发构建的权利（见 [NOTICE](NOTICE)）。
- **贡献：** 外部贡献遵循轻量级的[贡献者许可协议](CLA.md)（CLA），既保证贡献以 Apache-2.0 开源，也允许维护者将其纳入未来的商业版/双许可证版本。签署只需在 `CLA-SIGNATURES.md` 中添加一行记录（见 [CONTRIBUTING.md](CONTRIBUTING.md)），无需任何机器人或 GitHub Actions。
- **历史说明：** 公开前的 `v0.1.0` tag 及其 MIT 时期的发行二进制已于 2026-12-24 转公开前退役（删除）；首个公开正式版为 Apache-2.0 的 [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0)，由 CI 于 2026-12-25 重新构建发布。`docs/benchmarks/` 下的带日期基准记录与冻结 JSON 基线作为测量历史保留。
