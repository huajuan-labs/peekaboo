//! Platform print dispatch (PRINT-01 / PRINT-02).
//!
//! macOS keeps the native AppKit `NSPrintOperation` panel. Windows uses the
//! offline `System.Drawing.Printing.PrintDialog` sidecar when installed, with
//! a print-ready PDF export beside the original file as fallback. Linux sends
//! a print-ready PDF to CUPS `lp` when available and otherwise exports the PDF
//! beside the original file. No third-party print stack enters the core crate.

#[cfg(target_os = "windows")]
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "windows")]
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
#[cfg(any(target_os = "windows", target_os = "linux"))]
use std::process::{Command, Stdio};
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "windows", test))]
use serde_json::json;

#[cfg(any(target_os = "windows", target_os = "linux", test))]
#[cfg(any(target_os = "windows", target_os = "linux", test))]
use crate::print_pdf::{PrintOptions, build_pdf, load_rgb_for_print};
use crate::print_source::PrintRequest;
use crate::print_source::next_print_pdf_path;

/// Result of one print action. `submitted` is true when sent to a print system;
/// `message` is shown in the shell status strip when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintOutcome {
    pub submitted: bool,
    pub message: Option<String>,
}

/// Print the current image on the host platform without modifying the source.
pub fn run_print(req: &PrintRequest<'_>) -> PrintOutcome {
    #[cfg(target_os = "macos")]
    {
        match crate::macos_print::run_print_panel(req) {
            Ok(true) => PrintOutcome {
                submitted: true,
                message: Some(crate::i18n::tr("已发送到打印").to_string()),
            },
            Ok(false) => PrintOutcome {
                submitted: false,
                message: None,
            },
            Err(err) => PrintOutcome {
                submitted: false,
                message: Some(err),
            },
        }
    }
    #[cfg(target_os = "windows")]
    {
        windows_print(req)
    }
    #[cfg(target_os = "linux")]
    {
        linux_print(req)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = req;
        PrintOutcome {
            submitted: false,
            message: Some(crate::i18n::tr("当前平台没有打印面板").to_string()),
        }
    }
}

/// Print a rendered multi-page layout PDF (PRINT-03) without modifying any
/// source image. macOS hands the PDF to the native PDFKit print panel, Linux
/// spools it to CUPS `lp`, and Windows exports it beside the original file
/// (the GDI+ sidecar prints a single image only). Every fallback writes a new
/// never-overwriting `<stem>-print.pdf` beside `original_path`.
pub fn run_layout_print(pdf_path: &Path, original_path: &Path) -> PrintOutcome {
    #[cfg(target_os = "macos")]
    {
        match crate::macos_print::run_pdf_print_panel(pdf_path) {
            Ok(true) => PrintOutcome {
                submitted: true,
                message: Some(crate::i18n::tr("已发送到打印").to_string()),
            },
            Ok(false) => PrintOutcome {
                submitted: false,
                message: None,
            },
            Err(err) => export_layout_pdf(
                pdf_path,
                original_path,
                &crate::fmt!("系统打印面板不可用（{err}），已生成打印用 PDF", err = err),
            ),
        }
    }
    #[cfg(target_os = "windows")]
    {
        export_layout_pdf(
            pdf_path,
            original_path,
            crate::i18n::tr("Windows 打印面板仅支持单张图片，已生成多页布局打印用 PDF"),
        )
    }
    #[cfg(target_os = "linux")]
    {
        linux_layout_print(pdf_path, original_path)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (pdf_path, original_path);
        PrintOutcome {
            submitted: false,
            message: Some(crate::i18n::tr("当前平台没有打印面板").to_string()),
        }
    }
}

/// Linux layout printing: spool the already-paginated PDF to CUPS `lp` (no
/// fit-to-page or orientation override, pages are pre-laid out); fall back to
/// exporting the PDF beside the original when no queue accepts the job.
#[cfg(target_os = "linux")]
fn linux_layout_print(pdf_path: &Path, original_path: &Path) -> PrintOutcome {
    let pdf = match std::fs::read(pdf_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(crate::fmt!("无法读取打印布局文件：{err}", err = err)),
            };
        }
    };
    let mut child = Command::new("lp")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(ref mut child) = child
        && let Some(stdin) = child.stdin.as_mut()
    {
        let _ = stdin.write_all(&pdf);
    }
    if let Ok(mut child) = child
        && let Ok(status) = child.wait()
        && status.success()
    {
        return PrintOutcome {
            submitted: true,
            message: Some(crate::i18n::tr("已发送到打印").to_string()),
        };
    }
    export_layout_pdf(
        pdf_path,
        original_path,
        crate::i18n::tr("未检测到可用的 CUPS 打印队列，已导出打印用 PDF"),
    )
}

/// Write an already-rendered layout PDF beside the original user file as a
/// new `<stem>-print.pdf` (never overwrites; existing files are never touched).
fn export_layout_pdf(pdf_path: &Path, original_path: &Path, reason: &str) -> PrintOutcome {
    let pdf = match std::fs::read(pdf_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(crate::fmt!("无法读取打印布局文件：{err}", err = err)),
            };
        }
    };
    let path = match next_print_pdf_path(original_path) {
        Ok(path) => path,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    if let Err(err) = std::fs::write(&path, &pdf) {
        return PrintOutcome {
            submitted: false,
            message: Some(crate::fmt!("无法写入打印用 PDF：{err}", err = err)),
        };
    }
    #[cfg(target_os = "linux")]
    {
        // Best-effort open in the desktop PDF viewer; never block the GUI.
        let _ = Command::new("xdg-open").arg(&path).spawn();
    }
    PrintOutcome {
        submitted: false,
        message: Some(format!("{}：{}", reason, path.display())),
    }
}

/// Build the line-JSON request for the Windows `peekaboo-print` sidecar.
#[cfg(any(target_os = "windows", test))]
pub fn windows_request_json(req: &PrintRequest<'_>) -> Result<String, String> {
    serde_json::to_string(&json!({
        "schema_version": 1,
        "op": "print",
        "image": req.path,
        "title": req.title,
        "width": req.width,
        "height": req.height,
        "fit": req.fit,
    }))
    .map_err(|err| crate::fmt!("无法序列化打印请求：{err}", err = err))
}

/// Locates the Windows native print sidecar: `PEEKABOO_PRINT_BIN`, the newest
/// installed `print/<version>/peekaboo-print.exe`, then `PATH`.
#[cfg(target_os = "windows")]
pub fn find_print_binary_in(
    env_bin: Option<&OsStr>,
    root: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(bin) = env_bin.filter(|v| !v.is_empty()) {
        let bin = PathBuf::from(bin);
        if crate::plugins::is_executable(&bin) {
            return Some(bin);
        }
    }
    if let Some(root) = root
        && let Some(bin) = crate::plugins::newest_pack_binary(root, "print", "peekaboo-print")
    {
        return Some(bin);
    }
    path_var.and_then(|var| crate::plugins::find_in_path("peekaboo-print", var))
}

#[cfg(target_os = "windows")]
pub fn find_print_binary() -> Option<PathBuf> {
    find_print_binary_in(
        std::env::var_os("PEEKABOO_PRINT_BIN").as_deref(),
        crate::plugins::packs_root().as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

#[cfg(target_os = "windows")]
fn windows_print(req: &PrintRequest<'_>) -> PrintOutcome {
    let Some(binary) = find_print_binary() else {
        return export_print_pdf(
            req,
            "未安装 Windows 打印 sidecar，已生成打印用 PDF（运行 packs\\print-windows\\build.ps1 可启用系统打印面板）",
        );
    };
    let line = match windows_request_json(req) {
        Ok(line) => line,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    let mut child = match Command::new(&binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            return export_print_pdf(req, &crate::fmt!("打印 sidecar 启动失败：{err}", err = err));
        }
    };
    if let Some(stdin) = child.stdin.as_mut()
        && let Err(err) = writeln!(stdin, "{line}")
    {
        let _ = child.kill();
        return export_print_pdf(req, &crate::fmt!("打印 sidecar 写入失败：{err}", err = err));
    }
    drop(child.stdin.take());
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut reply = String::new();
            let result = BufReader::new(stdout).read_line(&mut reply);
            let _ = tx.send(result.map(|_| reply));
        });
    }
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut reply = String::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(line)) => {
                reply = line;
                break;
            }
            Ok(Err(err)) => {
                return export_print_pdf(
                    req,
                    &crate::fmt!("打印 sidecar 读取失败：{err}", err = err),
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return export_print_pdf(req, crate::i18n::tr("打印面板超时"));
        }
        if let Err(err) = child.try_wait() {
            return export_print_pdf(req, &crate::fmt!("打印 sidecar 状态错误：{err}", err = err));
        }
    }
    let _ = child.wait();
    let value = reply.trim();
    if value.contains("\"event\":\"printed\"") || value.contains("\"event\": \"printed\"") {
        return PrintOutcome {
            submitted: true,
            message: Some(crate::i18n::tr("已发送到打印").to_string()),
        };
    }
    if value.contains("\"event\":\"cancelled\"") || value.contains("\"event\": \"cancelled\"") {
        return PrintOutcome {
            submitted: false,
            message: None,
        };
    }
    let reason = serde_json::from_str::<serde_json::Value>(value)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_else(|| crate::i18n::tr("打印 sidecar 未返回有效结果").to_string());
    export_print_pdf(req, &reason)
}

/// CLI arguments passed to CUPS `lp` for the given print options.
#[cfg(any(target_os = "linux", test))]
pub fn lp_args(options: &PrintOptions) -> Vec<String> {
    let mut args = vec!["-n".to_string(), options.copies.to_string()];
    if options.fit {
        args.push("-o".to_string());
        args.push("fit-to-page".to_string());
    }
    args.push("-o".to_string());
    args.push(
        match options.orientation {
            crate::print_pdf::Orientation::Landscape => "orientation-requested=4",
            crate::print_pdf::Orientation::Portrait => "orientation-requested=3",
        }
        .to_string(),
    );
    args
}

#[cfg(target_os = "linux")]
fn linux_print(req: &PrintRequest<'_>) -> PrintOutcome {
    let options = PrintOptions::from_env(req.width, req.height, req.fit);
    let (rgb, width, height) = match load_rgb_for_print(req.path) {
        Ok(data) => data,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    let pdf = match build_pdf(&rgb, width, height, &options) {
        Ok(pdf) => pdf,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    let args = lp_args(&options);
    let mut child = Command::new("lp")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(ref mut child) = child
        && let Some(stdin) = child.stdin.as_mut()
    {
        let _ = stdin.write_all(&pdf);
    }
    if let Ok(mut child) = child
        && let Ok(status) = child.wait()
        && status.success()
    {
        return PrintOutcome {
            submitted: true,
            message: Some(crate::i18n::tr("已发送到打印").to_string()),
        };
    }
    export_print_pdf_bytes(
        req,
        &pdf,
        crate::i18n::tr("未检测到可用的 CUPS 打印队列，已导出打印用 PDF"),
    )
}

/// Export a print-ready PDF beside the original user file (new file only).
#[cfg(any(target_os = "windows", test))]
fn export_print_pdf(req: &PrintRequest<'_>, reason: &str) -> PrintOutcome {
    let options = PrintOptions::from_env(req.width, req.height, req.fit);
    let (rgb, width, height) = match load_rgb_for_print(req.path) {
        Ok(data) => data,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    let pdf = match build_pdf(&rgb, width, height, &options) {
        Ok(pdf) => pdf,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    export_print_pdf_bytes(req, &pdf, reason)
}

#[cfg(any(target_os = "windows", target_os = "linux", test))]
fn export_print_pdf_bytes(req: &PrintRequest<'_>, pdf: &[u8], reason: &str) -> PrintOutcome {
    let path = match next_print_pdf_path(req.original_path) {
        Ok(path) => path,
        Err(err) => {
            return PrintOutcome {
                submitted: false,
                message: Some(err),
            };
        }
    };
    if let Err(err) = std::fs::write(&path, pdf) {
        return PrintOutcome {
            submitted: false,
            message: Some(crate::fmt!("无法写入打印用 PDF：{err}", err = err)),
        };
    }
    #[cfg(target_os = "linux")]
    {
        // Best-effort open in the desktop PDF viewer; never block the GUI.
        let _ = Command::new("xdg-open").arg(&path).spawn();
    }
    PrintOutcome {
        submitted: false,
        message: Some(format!("{}：{}", reason, path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print_pdf::Paper;

    #[test]
    fn windows_request_json_carries_read_only_path_and_fit() {
        let req = PrintRequest {
            path: Path::new("/tmp/proxy.png"),
            original_path: Path::new("/tmp/photo.jpg"),
            title: "photo.jpg",
            width: 4032,
            height: 3024,
            fit: true,
        };
        let value: serde_json::Value =
            serde_json::from_str(&windows_request_json(&req).unwrap()).unwrap();
        assert_eq!(value["op"], "print");
        assert_eq!(value["image"], "/tmp/proxy.png");
        assert_eq!(value["fit"], true);
        assert_eq!(value["width"], 4032);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn find_print_binary_honours_env_override() {
        let exe = std::env::current_exe().unwrap();
        let found = find_print_binary_in(Some(exe.as_os_str()), None, None);
        assert_eq!(found, Some(exe));
    }

    #[test]
    fn lp_args_reflect_copies_orientation_and_fit() {
        let options = PrintOptions {
            paper: Paper::A4,
            orientation: crate::print_pdf::Orientation::Landscape,
            copies: 3,
            fit: true,
            margin_pt: 36.0,
        };
        assert_eq!(
            lp_args(&options),
            vec![
                "-n",
                "3",
                "-o",
                "fit-to-page",
                "-o",
                "orientation-requested=4"
            ]
        );
        let actual = PrintOptions {
            fit: false,
            ..options
        };
        assert!(!lp_args(&actual).contains(&"fit-to-page".to_string()));
    }

    #[test]
    fn layout_pdf_fallback_copies_beside_original_without_overwriting() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-layout-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("photo.jpg");
        std::fs::write(&original, b"source-bytes").unwrap();
        let layout = dir.join("layout.pdf");
        let pdf = b"%PDF-1.4\nlayout".to_vec();
        std::fs::write(&layout, &pdf).unwrap();

        let first = export_layout_pdf(&layout, &original, "no print system");
        assert!(!first.submitted);
        let message = first.message.unwrap();
        assert!(message.contains("photo-print.pdf"), "{message}");
        assert_eq!(std::fs::read(dir.join("photo-print.pdf")).unwrap(), pdf);
        assert_eq!(std::fs::read(&original).unwrap(), b"source-bytes");

        let second = export_layout_pdf(&layout, &original, "no print system");
        assert!(dir.join("photo-print-2.pdf").is_file());
        assert!(second.message.unwrap().contains("photo-print-2.pdf"));

        // A missing layout PDF reports an error instead of writing anything.
        let missing = export_layout_pdf(&dir.join("missing.pdf"), &original, "no print system");
        assert!(!missing.submitted);
        assert!(crate::i18n::contains_any(
            &missing.message.unwrap(),
            "无法读取",
            "Could not read"
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn print_pdf_fallback_never_overwrites_source_or_existing_pdf() {
        let dir = std::env::temp_dir().join(format!(
            "peekaboo-print-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sample.png");
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        img.save(&src).unwrap();
        let before = std::fs::read(&src).unwrap();
        let req = PrintRequest {
            path: &src,
            original_path: &src,
            title: "sample.png",
            width: 4,
            height: 4,
            fit: true,
        };
        let outcome = export_print_pdf(&req, "no print system");
        assert!(!outcome.submitted);
        let message = outcome.message.unwrap();
        assert!(message.contains("-print.pdf"), "{message}");
        let pdf_path = dir.join("sample-print.pdf");
        assert!(pdf_path.is_file());
        assert!(std::fs::read(&pdf_path).unwrap().starts_with(b"%PDF-1.4\n"));
        assert_eq!(std::fs::read(&src).unwrap(), before);
        // Second export picks a fresh name instead of overwriting the first PDF.
        let second = export_print_pdf(&req, "no print system");
        assert!(dir.join("sample-print-2.pdf").is_file());
        assert!(second.message.unwrap().contains("sample-print-2.pdf"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
