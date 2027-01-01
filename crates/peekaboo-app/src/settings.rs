//! Settings dialog model: sections and plain-language option copy (UX-02).
//!
//! Pure data so the section list and every option table can be unit tested without
//! a window. The GPUI shell renders these entries and applies the selected values
//! through [`crate::state::ShellState`] and [`crate::prefs::Preferences`].

use crate::prefs::Appearance;
use crate::print_layout::LayoutPreset;
use crate::state::{Grouping, ScanScope, ScrollMode, StripPosition};
use peekaboo_core::SortMode;

/// One navigation entry / page of the settings dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Interface,
    Interaction,
    Browsing,
    Recent,
    Associations,
    Cache,
    Print,
    About,
}

impl SettingsSection {
    /// Navigation order shown in the dialog's left column.
    pub const ALL: [SettingsSection; 8] = [
        SettingsSection::Interface,
        SettingsSection::Interaction,
        SettingsSection::Browsing,
        SettingsSection::Recent,
        SettingsSection::Associations,
        SettingsSection::Cache,
        SettingsSection::Print,
        SettingsSection::About,
    ];

    /// Short label in the navigation column.
    pub fn label(self) -> &'static str {
        match self {
            Self::Interface => crate::i18n::tr("界面"),
            Self::Interaction => crate::i18n::tr("交互"),
            Self::Browsing => crate::i18n::tr("浏览"),
            Self::Recent => crate::i18n::tr("最近打开"),
            Self::Associations => crate::i18n::tr("文件关联"),
            Self::Cache => crate::i18n::tr("缓存"),
            Self::Print => crate::i18n::tr("打印"),
            Self::About => crate::i18n::tr("关于"),
        }
    }

    /// Heading shown at the top of the content column.
    pub fn title(self) -> &'static str {
        match self {
            Self::Interface => crate::i18n::tr("界面"),
            Self::Interaction => crate::i18n::tr("滚轮与触控板"),
            Self::Browsing => crate::i18n::tr("浏览"),
            Self::Recent => crate::i18n::tr("最近打开"),
            Self::Associations => crate::i18n::tr("默认查看器"),
            Self::Cache => crate::i18n::tr("缓存与空间"),
            Self::Print => crate::i18n::tr("打印布局"),
            Self::About => crate::i18n::tr("关于秒看"),
        }
    }

    /// Next section in navigation order, wrapping around at the end.
    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    /// Previous section in navigation order, wrapping around at the start.
    pub fn prev(self) -> Self {
        let index = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// A selectable option with a short label and a one-line explanation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice<T> {
    pub value: T,
    pub label: &'static str,
    pub detail: &'static str,
}

/// ICC rendering intent choices for the display colour pass (M3-11).
static RENDERING_INTENTS_TABLE: std::sync::Mutex<
    Option<&'static [Choice<peekaboo_core::RenderingIntent>]>,
> = std::sync::Mutex::new(None);
pub fn rendering_intents() -> &'static [Choice<peekaboo_core::RenderingIntent>] {
    let mut cache = RENDERING_INTENTS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<peekaboo_core::RenderingIntent>] = Box::leak(
        vec![
            Choice {
                value: peekaboo_core::RenderingIntent::RelativeColorimetric,
                label: crate::i18n::tr("相对色度（默认）"),
                detail: crate::i18n::tr("精确保持现有矩阵 + TRC 转换，超色域像素裁切到目标边界"),
            },
            Choice {
                value: peekaboo_core::RenderingIntent::Perceptual,
                label: crate::i18n::tr("感知"),
                detail: crate::i18n::tr(
                    "对高饱和超色域像素启用柔和肩部压缩，中性白点不变；改变派生图块缓存键",
                ),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Chrome appearance choices (UX-05). The image canvas backdrop stays dark in
/// both light and dark chrome so photo colour judgement is unaffected.
static APPEARANCES_TABLE: std::sync::Mutex<Option<&'static [Choice<Appearance>]>> =
    std::sync::Mutex::new(None);
pub fn appearances() -> &'static [Choice<Appearance>] {
    let mut cache = APPEARANCES_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<Appearance>] = Box::leak(
        vec![
            Choice {
                value: Appearance::System,
                label: crate::i18n::tr("跟随系统"),
                detail: crate::i18n::tr("按操作系统外观自动切换（深色为默认）"),
            },
            Choice {
                value: Appearance::Light,
                label: crate::i18n::tr("浅色界面"),
                detail: crate::i18n::tr("浅色工具栏与面板，画布背景仍保持深色"),
            },
            Choice {
                value: Appearance::Dark,
                label: crate::i18n::tr("深色界面"),
                detail: crate::i18n::tr("始终使用深色界面，画布背景保持深色"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Dock edges for the thumbnail strip.
static STRIP_POSITIONS_TABLE: std::sync::Mutex<Option<&'static [Choice<StripPosition>]>> =
    std::sync::Mutex::new(None);
pub fn strip_positions() -> &'static [Choice<StripPosition>] {
    let mut cache = STRIP_POSITIONS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<StripPosition>] = Box::leak(
        vec![
            Choice {
                value: StripPosition::Bottom,
                label: StripPosition::Bottom.label(),
                detail: crate::i18n::tr("缩略图栏横排在画布下方"),
            },
            Choice {
                value: StripPosition::Left,
                label: StripPosition::Left.label(),
                detail: crate::i18n::tr("缩略图栏竖排在画布左侧"),
            },
            Choice {
                value: StripPosition::Right,
                label: StripPosition::Right.label(),
                detail: crate::i18n::tr("缩略图栏竖排在画布右侧"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// How wheel and two-finger scroll gestures act on the canvas.
static SCROLL_MODES_TABLE: std::sync::Mutex<Option<&'static [Choice<ScrollMode>]>> =
    std::sync::Mutex::new(None);
pub fn scroll_modes() -> &'static [Choice<ScrollMode>] {
    let mut cache = SCROLL_MODES_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<ScrollMode>] = Box::leak(
        vec![
            Choice {
                value: ScrollMode::Smart,
                label: ScrollMode::Smart.short_label(),
                detail: if cfg!(target_os = "macos") {
                    crate::i18n::tr("滚轮 / 双指滚动切换图片；按住 Ctrl 或 ⌘ 滚动缩放")
                } else {
                    crate::i18n::tr("滚轮 / 双指滚动切换图片；按住 Ctrl 滚动缩放")
                },
            },
            Choice {
                value: ScrollMode::Zoom,
                label: ScrollMode::Zoom.short_label(),
                detail: crate::i18n::tr("滚轮 / 双指滚动直接缩放画布（以指针为中心）"),
            },
            Choice {
                value: ScrollMode::Navigate,
                label: ScrollMode::Navigate.short_label(),
                detail: crate::i18n::tr("滚轮 / 双指滚动切换图片；按住 Ctrl 滚动缩放"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Which images the thumbnail strip lists.
static SCAN_SCOPES_TABLE: std::sync::Mutex<Option<&'static [Choice<ScanScope>]>> =
    std::sync::Mutex::new(None);
pub fn scan_scopes() -> &'static [Choice<ScanScope>] {
    let mut cache = SCAN_SCOPES_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<ScanScope>] = Box::leak(
        vec![
            Choice {
                value: ScanScope::Folder,
                label: ScanScope::Folder.label(),
                detail: crate::i18n::tr("只列出图片所在文件夹里的图片"),
            },
            Choice {
                value: ScanScope::Recursive,
                label: ScanScope::Recursive.label(),
                detail: crate::i18n::tr("包含图片所在文件夹的所有子文件夹"),
            },
            Choice {
                value: ScanScope::Library,
                label: ScanScope::Library.label(),
                detail: crate::i18n::tr("通过系统索引列出整台电脑上的图片（目前仅 macOS）"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Strip sort presets shared with CLI and MCP (`peekaboo-natural-v1` by default).
static SORT_MODES_TABLE: std::sync::Mutex<Option<&'static [Choice<SortMode>]>> =
    std::sync::Mutex::new(None);
pub fn sort_modes() -> &'static [Choice<SortMode>] {
    let mut cache = SORT_MODES_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<SortMode>] = Box::leak(
        vec![
            Choice {
                value: SortMode::Natural,
                label: crate::i18n::tr("自然顺序"),
                detail: crate::i18n::tr("数字按数值排序，img2 在 img10 之前；与 CLI / MCP 一致"),
            },
            Choice {
                value: SortMode::NameBytes,
                label: crate::i18n::tr("文件名逐字节"),
                detail: crate::i18n::tr("按路径原始字节排序，区分大小写"),
            },
            Choice {
                value: SortMode::Mtime,
                label: crate::i18n::tr("修改时间"),
                detail: crate::i18n::tr("按文件修改时间从旧到新"),
            },
            Choice {
                value: SortMode::Captured,
                label: crate::i18n::tr("拍摄时间"),
                detail: crate::i18n::tr("按 EXIF 拍摄时间；无 EXIF 的图片回退修改时间"),
            },
            Choice {
                value: SortMode::Size,
                label: crate::i18n::tr("文件体积"),
                detail: crate::i18n::tr("按文件字节数从小到大"),
            },
            Choice {
                value: SortMode::Pixels,
                label: crate::i18n::tr("像素数量"),
                detail: crate::i18n::tr("按宽 × 高从小到大"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Minimum zoom presets (percent of source pixels).
static ZOOM_MIN_CHOICES_TABLE: std::sync::Mutex<Option<&'static [Choice<u32>]>> =
    std::sync::Mutex::new(None);
pub fn zoom_min_choices() -> &'static [Choice<u32>] {
    let mut cache = ZOOM_MIN_CHOICES_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<u32>] = Box::leak(
        vec![
            Choice {
                value: 2,
                label: "2%",
                detail: crate::i18n::tr("默认，可缩小到很小的总览"),
            },
            Choice {
                value: 5,
                label: "5%",
                detail: crate::i18n::tr("适合超大图总览"),
            },
            Choice {
                value: 10,
                label: "10%",
                detail: crate::i18n::tr("避免缩得过小"),
            },
            Choice {
                value: 25,
                label: "25%",
                detail: crate::i18n::tr("最小也保持较清晰的概览"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Maximum zoom presets (percent of source pixels).
static ZOOM_MAX_CHOICES_TABLE: std::sync::Mutex<Option<&'static [Choice<u32>]>> =
    std::sync::Mutex::new(None);
pub fn zoom_max_choices() -> &'static [Choice<u32>] {
    let mut cache = ZOOM_MAX_CHOICES_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<u32>] = Box::leak(
        vec![
            Choice {
                value: 400,
                label: "400%",
                detail: crate::i18n::tr("轻量，适合一般查看"),
            },
            Choice {
                value: 800,
                label: "800%",
                detail: crate::i18n::tr("默认上限"),
            },
            Choice {
                value: 1600,
                label: "1600%",
                detail: crate::i18n::tr("放大到 16 倍查看细节"),
            },
            Choice {
                value: 3200,
                label: "3200%",
                detail: crate::i18n::tr("最大 32 倍，逐像素检查"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Exponential zoom-step presets for `+` / `-` (percent multiplier, ZOOM-01).
static ZOOM_STEP_CHOICES_TABLE: std::sync::Mutex<Option<&'static [Choice<u32>]>> =
    std::sync::Mutex::new(None);
pub fn zoom_step_choices() -> &'static [Choice<u32>] {
    let mut cache = ZOOM_STEP_CHOICES_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<u32>] = Box::leak(
        vec![
            Choice {
                value: 110,
                label: "1.10×",
                detail: crate::i18n::tr("细腻步进，适合精细检查"),
            },
            Choice {
                value: 125,
                label: "1.25×",
                detail: crate::i18n::tr("默认，一按即可明显放大或缩小"),
            },
            Choice {
                value: 150,
                label: "1.50×",
                detail: crate::i18n::tr("快速跨越缩放级别"),
            },
            Choice {
                value: 200,
                label: "2.00×",
                detail: crate::i18n::tr("每次翻倍，最快"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Slideshow interval choices in seconds (BRW-04, 2–30 s).
static SLIDESHOW_INTERVALS_TABLE: std::sync::Mutex<Option<&'static [Choice<u32>]>> =
    std::sync::Mutex::new(None);
pub fn slideshow_intervals() -> &'static [Choice<u32>] {
    let mut cache = SLIDESHOW_INTERVALS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<u32>] = Box::leak(
        vec![
            Choice {
                value: 2,
                label: crate::i18n::tr("2 秒"),
                detail: crate::i18n::tr("快速浏览"),
            },
            Choice {
                value: 3,
                label: crate::i18n::tr("3 秒"),
                detail: crate::i18n::tr("较快节奏"),
            },
            Choice {
                value: 5,
                label: crate::i18n::tr("5 秒"),
                detail: crate::i18n::tr("默认，适合细看"),
            },
            Choice {
                value: 8,
                label: crate::i18n::tr("8 秒"),
                detail: crate::i18n::tr("舒缓节奏"),
            },
            Choice {
                value: 15,
                label: crate::i18n::tr("15 秒"),
                detail: crate::i18n::tr("慢速展示"),
            },
            Choice {
                value: 30,
                label: crate::i18n::tr("30 秒"),
                detail: crate::i18n::tr("最长间隔"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Multi-image print layout presets (PRINT-03).
static PRINT_LAYOUTS_TABLE: std::sync::Mutex<Option<&'static [Choice<LayoutPreset>]>> =
    std::sync::Mutex::new(None);
pub fn print_layouts() -> &'static [Choice<LayoutPreset>] {
    let mut cache = PRINT_LAYOUTS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<LayoutPreset>] = Box::leak(
        vec![
            Choice {
                value: LayoutPreset::OneUp,
                label: LayoutPreset::OneUp.label(),
                detail: LayoutPreset::OneUp.detail(),
            },
            Choice {
                value: LayoutPreset::TwoUp,
                label: LayoutPreset::TwoUp.label(),
                detail: LayoutPreset::TwoUp.detail(),
            },
            Choice {
                value: LayoutPreset::FourUp,
                label: LayoutPreset::FourUp.label(),
                detail: LayoutPreset::FourUp.detail(),
            },
            Choice {
                value: LayoutPreset::ContactSheet,
                label: LayoutPreset::ContactSheet.label(),
                detail: LayoutPreset::ContactSheet.detail(),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// How the thumbnail strip arranges images.
static GROUPINGS_TABLE: std::sync::Mutex<Option<&'static [Choice<Grouping>]>> =
    std::sync::Mutex::new(None);
pub fn groupings() -> &'static [Choice<Grouping>] {
    let mut cache = GROUPINGS_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<Grouping>] = Box::leak(
        vec![
            Choice {
                value: Grouping::Flat,
                label: Grouping::Flat.label(),
                detail: crate::i18n::tr("所有图片按顺序排成一条连续列表"),
            },
            Choice {
                value: Grouping::ByFolder,
                label: Grouping::ByFolder.label(),
                detail: crate::i18n::tr("在缩略图之间显示文件夹分隔"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Interface language choices (UXH-04).
static LANGUAGES_TABLE: std::sync::Mutex<Option<&'static [Choice<crate::i18n::Language>]>> =
    std::sync::Mutex::new(None);
pub fn languages() -> &'static [Choice<crate::i18n::Language>] {
    let mut cache = LANGUAGES_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(choices) = *cache {
        return choices;
    }
    let choices: &'static [Choice<crate::i18n::Language>] = Box::leak(
        vec![
            Choice {
                value: crate::i18n::Language::System,
                label: crate::i18n::tr("跟随系统"),
                detail: crate::i18n::tr("界面语言跟随操作系统设置"),
            },
            Choice {
                value: crate::i18n::Language::En,
                label: crate::i18n::tr("英文（English）"),
                detail: crate::i18n::tr("所有界面文字使用英文"),
            },
            Choice {
                value: crate::i18n::Language::Zh,
                label: crate::i18n::tr("简体中文"),
                detail: crate::i18n::tr("所有界面文字使用简体中文"),
            },
        ]
        .into_boxed_slice(),
    );
    *cache = Some(choices);
    choices
}

/// Clear cached localized choice tables after a language change (UXH-04).
pub fn invalidate_tables() {
    *RENDERING_INTENTS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *APPEARANCES_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *STRIP_POSITIONS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *SCROLL_MODES_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *SCAN_SCOPES_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *SORT_MODES_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *ZOOM_MIN_CHOICES_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *ZOOM_MAX_CHOICES_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *ZOOM_STEP_CHOICES_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *SLIDESHOW_INTERVALS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *PRINT_LAYOUTS_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *GROUPINGS_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LANGUAGES_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::APPEARANCE_TOKENS;

    #[test]
    fn sections_are_unique_labelled_and_navigate_both_ways() {
        let mut labels = std::collections::HashSet::new();
        for section in SettingsSection::ALL {
            assert!(!section.label().is_empty());
            assert!(!section.title().is_empty());
            assert!(
                labels.insert(section.label()),
                "duplicate {}",
                section.label()
            );
        }
        assert_eq!(SettingsSection::ALL.len(), 8);
        for section in SettingsSection::ALL {
            assert_eq!(section.next().prev(), section);
            assert_eq!(section.prev().next(), section);
        }
        assert_eq!(SettingsSection::Interface.prev(), SettingsSection::About);
        assert_eq!(SettingsSection::About.next(), SettingsSection::Interface);
        assert_eq!(SettingsSection::Cache.next(), SettingsSection::Print);
        assert_eq!(SettingsSection::Print.next(), SettingsSection::About);
        assert_eq!(SettingsSection::Print.prev(), SettingsSection::Cache);
        assert_eq!(SettingsSection::Cache.prev(), SettingsSection::Associations);
    }

    #[test]
    fn option_tables_cover_every_enum_variant_with_distinct_copy() {
        let strip: Vec<_> = strip_positions()
            .iter()
            .map(|choice| choice.value)
            .collect();
        assert_eq!(
            strip,
            vec![
                StripPosition::Bottom,
                StripPosition::Left,
                StripPosition::Right
            ]
        );

        let modes: Vec<_> = scroll_modes().iter().map(|choice| choice.value).collect();
        assert_eq!(
            modes,
            vec![ScrollMode::Smart, ScrollMode::Zoom, ScrollMode::Navigate]
        );

        let scopes: Vec<_> = scan_scopes().iter().map(|choice| choice.value).collect();
        assert_eq!(
            scopes,
            vec![ScanScope::Folder, ScanScope::Recursive, ScanScope::Library]
        );

        let grouping_values: Vec<_> = groupings().iter().map(|choice| choice.value).collect();
        assert_eq!(grouping_values, vec![Grouping::Flat, Grouping::ByFolder]);

        let layouts: Vec<_> = print_layouts().iter().map(|choice| choice.value).collect();
        assert_eq!(layouts, LayoutPreset::ALL.to_vec());

        let sorts: Vec<_> = sort_modes().iter().map(|choice| choice.value).collect();
        assert_eq!(
            sorts,
            vec![
                SortMode::Natural,
                SortMode::NameBytes,
                SortMode::Mtime,
                SortMode::Captured,
                SortMode::Size,
                SortMode::Pixels
            ]
        );

        assert!(zoom_min_choices().iter().any(|c| c.value == 2));
        assert!(zoom_max_choices().iter().any(|c| c.value == 800));
        assert!(zoom_step_choices().iter().any(|c| c.value == 125));
        for choice in zoom_step_choices().iter() {
            assert!(crate::prefs::valid_zoom_step_pct(choice.value).is_some());
        }
        for min in zoom_min_choices().iter() {
            for max in zoom_max_choices().iter() {
                assert!(
                    crate::state::valid_zoom_bounds(min.value, max.value).is_some(),
                    "invalid zoom range {}%..{}%",
                    min.value,
                    max.value
                );
            }
        }

        assert_eq!(appearances().len(), APPEARANCE_TOKENS.len());
        for (choice, token) in appearances().iter().zip(APPEARANCE_TOKENS.iter()) {
            assert_eq!(choice.value.token(), *token);
            assert!(!choice.label.is_empty());
            assert!(!choice.detail.is_empty());
        }

        for (label, detail) in strip_positions()
            .iter()
            .map(|choice| (choice.label, choice.detail))
            .chain(
                scroll_modes()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                scan_scopes()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                groupings()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                sort_modes()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                zoom_min_choices()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                zoom_max_choices()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                zoom_step_choices()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                print_layouts()
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
        {
            assert!(!label.is_empty());
            assert!(!detail.is_empty());
        }
    }

    #[test]
    fn language_options_localize_for_both_locales() {
        let keys = [
            "跟随系统",
            "界面语言跟随操作系统设置",
            "英文（English）",
            "所有界面文字使用英文",
            "简体中文",
            "所有界面文字使用简体中文",
        ];
        for (zh, en) in crate::i18n::CATALOG {
            if keys.contains(zh) {
                assert!(
                    !en.is_empty() && en != zh,
                    "untranslated language option: {zh}"
                );
            }
        }
        let table = languages();
        assert_eq!(table.len(), 3);
        assert_eq!(
            table.iter().map(|c| c.value).collect::<Vec<_>>(),
            vec![
                crate::i18n::Language::System,
                crate::i18n::Language::En,
                crate::i18n::Language::Zh,
            ]
        );
        assert!(
            table
                .iter()
                .all(|c| !c.label.is_empty() && !c.detail.is_empty())
        );
    }
}
