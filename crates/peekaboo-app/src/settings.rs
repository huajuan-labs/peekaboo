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
            Self::Interface => "界面",
            Self::Interaction => "交互",
            Self::Browsing => "浏览",
            Self::Recent => "最近打开",
            Self::Associations => "文件关联",
            Self::Cache => "缓存",
            Self::Print => "打印",
            Self::About => "关于",
        }
    }

    /// Heading shown at the top of the content column.
    pub fn title(self) -> &'static str {
        match self {
            Self::Interface => "界面",
            Self::Interaction => "滚轮与触控板",
            Self::Browsing => "浏览",
            Self::Recent => "最近打开",
            Self::Associations => "默认查看器",
            Self::Cache => "缓存与空间",
            Self::Print => "打印布局",
            Self::About => "关于秒看",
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
pub const RENDERING_INTENTS: [Choice<peekaboo_core::RenderingIntent>; 2] = [
    Choice {
        value: peekaboo_core::RenderingIntent::RelativeColorimetric,
        label: "相对色度（默认）",
        detail: "精确保持现有矩阵 + TRC 转换，超色域像素裁切到目标边界",
    },
    Choice {
        value: peekaboo_core::RenderingIntent::Perceptual,
        label: "感知",
        detail: "对高饱和超色域像素启用柔和肩部压缩，中性白点不变；改变派生图块缓存键",
    },
];

/// Chrome appearance choices (UX-05). The image canvas backdrop stays dark in
/// both light and dark chrome so photo colour judgement is unaffected.
pub const APPEARANCES: [Choice<Appearance>; 3] = [
    Choice {
        value: Appearance::System,
        label: "跟随系统",
        detail: "按操作系统外观自动切换（深色为默认）",
    },
    Choice {
        value: Appearance::Light,
        label: "浅色界面",
        detail: "浅色工具栏与面板，画布背景仍保持深色",
    },
    Choice {
        value: Appearance::Dark,
        label: "深色界面",
        detail: "始终使用深色界面，画布背景保持深色",
    },
];

/// Dock edges for the thumbnail strip.
pub const STRIP_POSITIONS: [Choice<StripPosition>; 3] = [
    Choice {
        value: StripPosition::Bottom,
        label: StripPosition::Bottom.label(),
        detail: "缩略图栏横排在画布下方",
    },
    Choice {
        value: StripPosition::Left,
        label: StripPosition::Left.label(),
        detail: "缩略图栏竖排在画布左侧",
    },
    Choice {
        value: StripPosition::Right,
        label: StripPosition::Right.label(),
        detail: "缩略图栏竖排在画布右侧",
    },
];

/// How wheel and two-finger scroll gestures act on the canvas.
pub const SCROLL_MODES: [Choice<ScrollMode>; 3] = [
    Choice {
        value: ScrollMode::Smart,
        label: ScrollMode::Smart.short_label(),
        detail: if cfg!(target_os = "macos") {
            "滚轮 / 双指滚动切换图片；按住 Ctrl 或 ⌘ 滚动缩放"
        } else {
            "滚轮 / 双指滚动切换图片；按住 Ctrl 滚动缩放"
        },
    },
    Choice {
        value: ScrollMode::Zoom,
        label: ScrollMode::Zoom.short_label(),
        detail: "滚轮 / 双指滚动直接缩放画布（以指针为中心）",
    },
    Choice {
        value: ScrollMode::Navigate,
        label: ScrollMode::Navigate.short_label(),
        detail: "滚轮 / 双指滚动切换图片；按住 Ctrl 滚动缩放",
    },
];

/// Which images the thumbnail strip lists.
pub const SCAN_SCOPES: [Choice<ScanScope>; 3] = [
    Choice {
        value: ScanScope::Folder,
        label: ScanScope::Folder.label(),
        detail: "只列出图片所在文件夹里的图片",
    },
    Choice {
        value: ScanScope::Recursive,
        label: ScanScope::Recursive.label(),
        detail: "包含图片所在文件夹的所有子文件夹",
    },
    Choice {
        value: ScanScope::Library,
        label: ScanScope::Library.label(),
        detail: "通过系统索引列出整台电脑上的图片（目前仅 macOS）",
    },
];

/// Strip sort presets shared with CLI and MCP (`peekaboo-natural-v1` by default).
pub const SORT_MODES: [Choice<SortMode>; 6] = [
    Choice {
        value: SortMode::Natural,
        label: "自然顺序",
        detail: "数字按数值排序，img2 在 img10 之前；与 CLI / MCP 一致",
    },
    Choice {
        value: SortMode::NameBytes,
        label: "文件名逐字节",
        detail: "按路径原始字节排序，区分大小写",
    },
    Choice {
        value: SortMode::Mtime,
        label: "修改时间",
        detail: "按文件修改时间从旧到新",
    },
    Choice {
        value: SortMode::Captured,
        label: "拍摄时间",
        detail: "按 EXIF 拍摄时间；无 EXIF 的图片回退修改时间",
    },
    Choice {
        value: SortMode::Size,
        label: "文件体积",
        detail: "按文件字节数从小到大",
    },
    Choice {
        value: SortMode::Pixels,
        label: "像素数量",
        detail: "按宽 × 高从小到大",
    },
];

/// Minimum zoom presets (percent of source pixels).
pub const ZOOM_MIN_CHOICES: [Choice<u32>; 4] = [
    Choice {
        value: 2,
        label: "2%",
        detail: "默认，可缩小到很小的总览",
    },
    Choice {
        value: 5,
        label: "5%",
        detail: "适合超大图总览",
    },
    Choice {
        value: 10,
        label: "10%",
        detail: "避免缩得过小",
    },
    Choice {
        value: 25,
        label: "25%",
        detail: "最小也保持较清晰的概览",
    },
];

/// Maximum zoom presets (percent of source pixels).
pub const ZOOM_MAX_CHOICES: [Choice<u32>; 4] = [
    Choice {
        value: 400,
        label: "400%",
        detail: "轻量，适合一般查看",
    },
    Choice {
        value: 800,
        label: "800%",
        detail: "默认上限",
    },
    Choice {
        value: 1600,
        label: "1600%",
        detail: "放大到 16 倍查看细节",
    },
    Choice {
        value: 3200,
        label: "3200%",
        detail: "最大 32 倍，逐像素检查",
    },
];

/// Exponential zoom-step presets for `+` / `-` (percent multiplier, ZOOM-01).
pub const ZOOM_STEP_CHOICES: [Choice<u32>; 4] = [
    Choice {
        value: 110,
        label: "1.10×",
        detail: "细腻步进，适合精细检查",
    },
    Choice {
        value: 125,
        label: "1.25×",
        detail: "默认，一按即可明显放大或缩小",
    },
    Choice {
        value: 150,
        label: "1.50×",
        detail: "快速跨越缩放级别",
    },
    Choice {
        value: 200,
        label: "2.00×",
        detail: "每次翻倍，最快",
    },
];

/// Slideshow interval choices in seconds (BRW-04, 2–30 s).
pub const SLIDESHOW_INTERVALS: [Choice<u32>; 6] = [
    Choice {
        value: 2,
        label: "2 秒",
        detail: "快速浏览",
    },
    Choice {
        value: 3,
        label: "3 秒",
        detail: "较快节奏",
    },
    Choice {
        value: 5,
        label: "5 秒",
        detail: "默认，适合细看",
    },
    Choice {
        value: 8,
        label: "8 秒",
        detail: "舒缓节奏",
    },
    Choice {
        value: 15,
        label: "15 秒",
        detail: "慢速展示",
    },
    Choice {
        value: 30,
        label: "30 秒",
        detail: "最长间隔",
    },
];

/// Multi-image print layout presets (PRINT-03).
pub const PRINT_LAYOUTS: [Choice<LayoutPreset>; 4] = [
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
];

/// How the thumbnail strip arranges images.
pub const GROUPINGS: [Choice<Grouping>; 2] = [
    Choice {
        value: Grouping::Flat,
        label: Grouping::Flat.label(),
        detail: "所有图片按顺序排成一条连续列表",
    },
    Choice {
        value: Grouping::ByFolder,
        label: Grouping::ByFolder.label(),
        detail: "在缩略图之间显示文件夹分隔",
    },
];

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
        let strip: Vec<_> = STRIP_POSITIONS.iter().map(|choice| choice.value).collect();
        assert_eq!(
            strip,
            vec![
                StripPosition::Bottom,
                StripPosition::Left,
                StripPosition::Right
            ]
        );

        let modes: Vec<_> = SCROLL_MODES.iter().map(|choice| choice.value).collect();
        assert_eq!(
            modes,
            vec![ScrollMode::Smart, ScrollMode::Zoom, ScrollMode::Navigate]
        );

        let scopes: Vec<_> = SCAN_SCOPES.iter().map(|choice| choice.value).collect();
        assert_eq!(
            scopes,
            vec![ScanScope::Folder, ScanScope::Recursive, ScanScope::Library]
        );

        let groupings: Vec<_> = GROUPINGS.iter().map(|choice| choice.value).collect();
        assert_eq!(groupings, vec![Grouping::Flat, Grouping::ByFolder]);

        let layouts: Vec<_> = PRINT_LAYOUTS.iter().map(|choice| choice.value).collect();
        assert_eq!(layouts, LayoutPreset::ALL.to_vec());

        let sorts: Vec<_> = SORT_MODES.iter().map(|choice| choice.value).collect();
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

        assert!(ZOOM_MIN_CHOICES.iter().any(|c| c.value == 2));
        assert!(ZOOM_MAX_CHOICES.iter().any(|c| c.value == 800));
        assert!(ZOOM_STEP_CHOICES.iter().any(|c| c.value == 125));
        for choice in ZOOM_STEP_CHOICES.iter() {
            assert!(crate::prefs::valid_zoom_step_pct(choice.value).is_some());
        }
        for min in ZOOM_MIN_CHOICES.iter() {
            for max in ZOOM_MAX_CHOICES.iter() {
                assert!(
                    crate::state::valid_zoom_bounds(min.value, max.value).is_some(),
                    "invalid zoom range {}%..{}%",
                    min.value,
                    max.value
                );
            }
        }

        assert_eq!(APPEARANCES.len(), APPEARANCE_TOKENS.len());
        for (choice, token) in APPEARANCES.iter().zip(APPEARANCE_TOKENS.iter()) {
            assert_eq!(choice.value.token(), *token);
            assert!(!choice.label.is_empty());
            assert!(!choice.detail.is_empty());
        }

        for (label, detail) in STRIP_POSITIONS
            .iter()
            .map(|choice| (choice.label, choice.detail))
            .chain(
                SCROLL_MODES
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                SCAN_SCOPES
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(GROUPINGS.iter().map(|choice| (choice.label, choice.detail)))
            .chain(
                SORT_MODES
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                ZOOM_MIN_CHOICES
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                ZOOM_MAX_CHOICES
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                ZOOM_STEP_CHOICES
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
            .chain(
                PRINT_LAYOUTS
                    .iter()
                    .map(|choice| (choice.label, choice.detail)),
            )
        {
            assert!(!label.is_empty());
            assert!(!detail.is_empty());
        }
    }
}
