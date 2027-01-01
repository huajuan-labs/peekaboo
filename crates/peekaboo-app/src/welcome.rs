//! Pure product-copy and label helpers for the welcome / empty state (UX-04).
//!
//! Everything here is side-effect free apart from reading file metadata for
//! recent-entry timestamps, so the UI can stay thin and unit-testable.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use peekaboo_core::formats::{CODEC_PACK_INSTALL, CODEC_PACK_SIZE};

/// Maximum characters shown for a single recent filename (single-line, ellipsised).
pub const RECENT_NAME_MAX_CHARS: usize = 28;
/// Maximum characters shown for the abbreviated recent path line.
pub const RECENT_PATH_MAX_CHARS: usize = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    MissingPath,
    UnsupportedFormat,
    EmptyFolder,
    Unreadable,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorGuidance {
    pub title: &'static str,
    pub reason: String,
    pub action: String,
    pub kind: ErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentRowLabel {
    pub name: String,
    pub subtitle: String,
    pub is_folder: bool,
    pub missing: bool,
}

/// Truncates to `max_chars` Unicode characters with a trailing ellipsis.
pub fn ellipsize(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let kept: String = text.chars().take(max_chars - 1).collect();
    format!("{kept}…")
}

/// Compact relative time in Chinese, suitable for a single-line recent row.
pub fn relative_time(modified: SystemTime, now: SystemTime) -> String {
    let Ok(elapsed) = now.duration_since(modified) else {
        return crate::i18n::tr("刚刚").to_string();
    };
    let secs = elapsed.as_secs();
    if secs < 60 {
        crate::i18n::tr("刚刚").to_string()
    } else if secs < 3_600 {
        crate::fmt!("{} 分钟前", secs / 60)
    } else if secs < 86_400 {
        crate::fmt!("{} 小时前", secs / 3_600)
    } else if secs < 7 * 86_400 {
        crate::fmt!("{} 天前", secs / 86_400)
    } else if secs < 30 * 86_400 {
        crate::fmt!("{} 周前", secs / (7 * 86_400))
    } else if secs < 365 * 86_400 {
        crate::fmt!("{} 个月前", secs / (30 * 86_400))
    } else {
        crate::fmt!("{} 年前", secs / (365 * 86_400))
    }
}

/// Abbreviates a path with `~` for the user's home directory, keeping the tail
/// when the path is too long for a single line.
pub fn abbreviate_path(path: &Path, home: Option<&Path>, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let text = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => {
            let rest = rest.to_string_lossy();
            if rest.is_empty() {
                "~".to_string()
            } else {
                format!("~/{rest}")
            }
        }
        None => path.to_string_lossy().into_owned(),
    };
    let normalized = text.replace('\\', "/");
    if normalized.chars().count() <= max_chars {
        return normalized;
    }
    // Prefer head + tail when both ends are informative; fall back to a simple tail.
    let head = if normalized.starts_with("~/") {
        "~"
    } else {
        ""
    };
    let tail = normalized.rsplit('/').next().unwrap_or("");
    let budget = max_chars.saturating_sub(head.chars().count() + 1 + tail.chars().count());
    if budget >= 4 && !tail.is_empty() {
        let head_part: String = normalized.chars().take(head.chars().count() + 4).collect();
        let tail_part: String = tail
            .chars()
            .take(max_chars.saturating_sub(head_part.chars().count() + 1))
            .collect();
        return format!("{head_part}…/{tail_part}");
    }
    let kept: String = normalized
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    format!("{kept}…")
}

/// Builds a single-line name and subtitle for a recent file or folder row.
/// Uses the recorded open time when known; legacy untimed entries fall back to the
/// file's mtime. Missing paths always report `已不可用`.
pub fn recent_row_label(
    path: &Path,
    opened_at: Option<SystemTime>,
    now: SystemTime,
    home: Option<&Path>,
) -> RecentRowLabel {
    let meta = std::fs::metadata(path).ok();
    let missing = meta.is_none();
    let is_folder = meta.as_ref().is_some_and(|meta| meta.is_dir());
    let fallback_mtime = meta.and_then(|meta| meta.modified().ok());
    let time = if missing {
        crate::i18n::tr("已不可用").to_string()
    } else {
        opened_at
            .or(fallback_mtime)
            .map(|time| relative_time(time, now))
            .unwrap_or_else(|| crate::i18n::tr("最近打开").to_string())
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let subtitle = if is_folder {
        crate::fmt!(
            "文件夹 · {time} · {}",
            abbreviate_path(path, home, RECENT_PATH_MAX_CHARS),
            time = time
        )
    } else {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let parent_text = if parent.as_os_str().is_empty() {
            String::new()
        } else {
            abbreviate_path(parent, home, RECENT_PATH_MAX_CHARS)
        };
        if parent_text.is_empty() {
            time
        } else {
            format!("{time} · {parent_text}")
        }
    };
    RecentRowLabel {
        name: ellipsize(&name, RECENT_NAME_MAX_CHARS),
        subtitle: ellipsize(&subtitle, RECENT_PATH_MAX_CHARS + 20),
        is_folder,
        missing,
    }
}

/// Recovery action for an unsupported format: names the `codec` pack, its measured size and
/// one host-local install command (FMT-01). RAW has no published pack yet, so it gets an honest
/// conversion route instead of a fake command or size.
fn unsupported_format_action(error: &str) -> String {
    let lower = error.to_lowercase();
    if lower.contains("camera raw")
        || lower.contains("raw is not")
        || lower.contains(": raw")
        || lower.contains("'raw'")
    {
        return crate::i18n::tr(
            "camera RAW 暂无可用编解码包；先用系统「预览」或 darktable 转成 PNG / JPEG 再打开",
        )
        .to_string();
    }
    crate::fmt!(
        "安装可选 'codec' 编解码包（{CODEC_PACK_SIZE}）：{CODEC_PACK_INSTALL}（手动执行，不会自动下载），或先转换成 PNG / JPEG 再打开",
        CODEC_PACK_SIZE = CODEC_PACK_SIZE,
        CODEC_PACK_INSTALL = CODEC_PACK_INSTALL
    )
}

/// Turns a raw open error into a concrete reason plus a recovery action.
/// Match either the source zh diagnostic or its active-locale translation.
fn error_mentions(lower: &str, zh: &'static str) -> bool {
    lower.contains(zh) || lower.contains(&crate::i18n::tr(zh).to_lowercase())
}

pub fn open_error_guidance(error: &str) -> ErrorGuidance {
    let lower = error.to_lowercase();
    let kind = if lower.contains("no such file")
        || lower.contains("not found")
        || error_mentions(&lower, "不存在")
        || error_mentions(&lower, "已移动")
    {
        ErrorKind::MissingPath
    } else if lower.contains("unsupported")
        || error_mentions(&lower, "不支持")
        || lower.contains("codec")
        || error_mentions(&lower, "编解码")
    {
        ErrorKind::UnsupportedFormat
    } else if error_mentions(&lower, "没有支持的图片")
        || error_mentions(&lower, "空文件夹")
        || lower.contains("empty")
    {
        ErrorKind::EmptyFolder
    } else if lower.contains("permission")
        || lower.contains("denied")
        || error_mentions(&lower, "权限")
        || error_mentions(&lower, "不可读")
    {
        ErrorKind::Unreadable
    } else {
        ErrorKind::Other
    };
    let (title, action) = match kind {
        ErrorKind::MissingPath => (
            crate::i18n::tr("文件不存在或已被移动"),
            crate::i18n::tr("重新选择图片，或从「最近打开」里打开仍可用的位置").to_string(),
        ),
        ErrorKind::UnsupportedFormat => (
            crate::i18n::tr("暂不支持这个图片格式"),
            unsupported_format_action(error),
        ),
        ErrorKind::EmptyFolder => (
            crate::i18n::tr("这里没有可显示的图片"),
            crate::i18n::tr("打开其他文件夹，或在工具栏切换到「递归子目录」").to_string(),
        ),
        ErrorKind::Unreadable => (
            crate::i18n::tr("无法读取这个位置"),
            crate::i18n::tr("检查文件权限，或换一个可访问的文件夹").to_string(),
        ),
        ErrorKind::Other => (
            crate::i18n::tr("无法打开图片"),
            crate::i18n::tr("重试，或打开另一张图片").to_string(),
        ),
    };
    ErrorGuidance {
        title,
        reason: ellipsize(error, 120),
        action,
        kind,
    }
}

/// Short, product-facing bottom hint for the welcome state. Never contains CLI
/// flags, `0 / 0` strip counters or image-edit shortcuts.
pub fn welcome_hint(has_recents: bool) -> &'static str {
    let macos = cfg!(target_os = "macos");
    match (macos, has_recents) {
        (true, true) => crate::i18n::tr("⌘O 打开 · ⌘, 设置 · 也可把图片或文件夹拖进窗口"),
        (true, false) => crate::i18n::tr("把图片或文件夹拖进窗口 · ⌘O 打开 · ⌘, 设置"),
        (false, true) => crate::i18n::tr("Ctrl+O 打开 · Ctrl+, 设置 · 也可把图片或文件夹拖进窗口"),
        (false, false) => crate::i18n::tr("把图片或文件夹拖进窗口 · Ctrl+O 打开 · Ctrl+, 设置"),
    }
}

/// Resolves a path argument for tests that need a stable `~` home root.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_760_000_000)
    }

    #[test]
    fn ellipsize_keeps_single_line_and_unicode_chars() {
        assert_eq!(ellipsize("short.png", 20), "short.png");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
        assert_eq!(ellipsize("超长文件名测试.jpg", 5), "超长文件…");
        assert_eq!(ellipsize("abc", 1), "…");
    }

    #[test]
    fn relative_time_buckets() {
        assert_eq!(relative_time(now(), now()), crate::i18n::tr("刚刚"));
        assert_eq!(
            relative_time(now() - Duration::from_secs(120), now()),
            crate::fmt!("{} 分钟前", 2)
        );
        assert_eq!(
            relative_time(now() - Duration::from_secs(7_200), now()),
            crate::fmt!("{} 小时前", 2)
        );
        assert_eq!(
            relative_time(now() - Duration::from_secs(3 * 86_400), now()),
            crate::fmt!("{} 天前", 3)
        );
        assert_eq!(
            relative_time(now() - Duration::from_secs(14 * 86_400), now()),
            crate::fmt!("{} 周前", 2)
        );
        assert_eq!(
            relative_time(now() - Duration::from_secs(90 * 86_400), now()),
            crate::fmt!("{} 个月前", 3)
        );
        assert_eq!(
            relative_time(now() - Duration::from_secs(400 * 86_400), now()),
            crate::fmt!("{} 年前", 1)
        );
        assert_eq!(
            relative_time(now() + Duration::from_secs(10), now()),
            crate::i18n::tr("刚刚")
        );
    }

    #[test]
    fn abbreviate_path_uses_home_and_keeps_tail() {
        let home = Path::new("/Users/wu");
        assert_eq!(
            abbreviate_path(&home.join("Downloads/photo.jpg"), Some(home), 40),
            "~/Downloads/photo.jpg"
        );
        let long = home.join("Pictures/2026/12/very-long-folder-name/IMG_0001.heic");
        let short = abbreviate_path(&long, Some(home), 36);
        assert!(short.starts_with("~"), "{short}");
        assert!(short.ends_with("IMG_0001.heic"), "{short}");
        assert!(short.chars().count() <= 36, "{short}");
    }

    #[test]
    fn recent_row_labels_folder_and_missing_file() {
        let dir =
            std::env::temp_dir().join(format!("peekaboo-welcome-labels-{}", std::process::id()));
        let sub = dir.join("相册备份");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("a_very_long_hash_name_that_never_wraps_1234567890.png");
        std::fs::write(&file, b"png").unwrap();
        let t = now();
        let file_label = recent_row_label(&file, None, t, Some(&dir));
        assert!(!file_label.is_folder);
        assert!(!file_label.missing);
        assert!(file_label.name.ends_with('…'), "{}", file_label.name);
        assert!(file_label.name.chars().count() <= RECENT_NAME_MAX_CHARS);
        assert!(
            file_label.subtitle.contains(crate::i18n::tr("刚刚")),
            "{}",
            file_label.subtitle
        );

        // Recorded open time wins over file mtime: an old photo opened 3 minutes ago
        // must read "3 分钟前", not its years-old modification date.
        let opened_label =
            recent_row_label(&file, Some(t - Duration::from_secs(180)), t, Some(&dir));
        assert!(
            opened_label.subtitle.contains(&crate::fmt!("{} 分钟前", 3)),
            "{}",
            opened_label.subtitle
        );

        let folder_label = recent_row_label(&sub, None, t, Some(&dir));
        assert!(folder_label.is_folder);
        assert!(
            crate::i18n::contains_any(&folder_label.subtitle, "文件夹 · ", "Folder · "),
            "{}",
            folder_label.subtitle
        );
        assert_eq!(folder_label.name, "相册备份");

        let missing = recent_row_label(&dir.join("gone.png"), Some(t), t, Some(&dir));
        assert!(missing.missing);
        assert!(
            crate::i18n::contains_any(&missing.subtitle, "已不可用", "No longer available"),
            "{}",
            missing.subtitle
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_error_guidance_names_reason_and_recovery() {
        let missing = open_error_guidance("No such file or directory (os error 2)");
        assert_eq!(missing.kind, ErrorKind::MissingPath);
        assert_eq!(missing.title, crate::i18n::tr("文件不存在或已被移动"));
        assert!(crate::i18n::contains_any(
            &missing.action,
            "重新选择",
            "Choose another image"
        ));

        let unsupported = open_error_guidance("unsupported image format: HEIC");
        assert_eq!(unsupported.kind, ErrorKind::UnsupportedFormat);
        assert!(crate::i18n::contains_any(
            &unsupported.action,
            "编解码包",
            "codec"
        ));
        assert!(
            unsupported.action.contains(CODEC_PACK_SIZE),
            "{}",
            unsupported.action
        );
        assert_eq!(
            unsupported.action.matches(CODEC_PACK_INSTALL).count(),
            1,
            "{}",
            unsupported.action
        );
        let raw = open_error_guidance(
            "unsupported image format: RAW: camera RAW is not decoded by this build; the planned 'raw' pack has no published build yet",
        );
        assert_eq!(raw.kind, ErrorKind::UnsupportedFormat);
        assert!(!raw.action.contains(CODEC_PACK_INSTALL), "{}", raw.action);
        assert!(!raw.action.contains("MiB"), "{}", raw.action);

        let empty = open_error_guidance("'/tmp/pics' 中没有支持的图片");
        assert_eq!(empty.kind, ErrorKind::EmptyFolder);
        assert!(crate::i18n::contains_any(
            &empty.action,
            "递归子目录",
            "Recursive subfolders"
        ));

        let denied = open_error_guidance("permission denied");
        assert_eq!(denied.kind, ErrorKind::Unreadable);
        assert_eq!(open_error_guidance("weird").kind, ErrorKind::Other);
    }

    #[test]
    fn welcome_hint_stays_product_facing() {
        for hint in [welcome_hint(false), welcome_hint(true)] {
            assert!(!hint.contains("--folder"), "{hint}");
            assert!(!hint.contains("0 / 0"), "{hint}");
            assert!(!hint.contains("马赛克"), "{hint}");
            assert!(!hint.contains("黑条"), "{hint}");
        }
    }
}
