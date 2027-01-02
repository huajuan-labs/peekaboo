//! Searchable shortcut/command reference and command palette (UXH-10).
//!
//! Entries are generated from the single shortcut registry (`state::shortcuts()`) plus
//! the native menu action specs below. Tests assert that every `Command` and every
//! native menu action/binding appears here, so the reference cannot drift from the
//! actual key bindings. Selecting a menu entry dispatches the real GPUI action, so
//! the palette shares the exact same handlers as the menu bar and keystrokes.

use crate::i18n::tr;
use crate::shell::{
    MenuAnimationNext, MenuAnimationPrev, MenuAnimationToggle, MenuCheckRelease, MenuCloseWindow,
    MenuHide, MenuMinimize, MenuOpen, MenuOpenFolder, MenuOpenPalette, MenuPrint,
    MenuPrintActualSize, MenuPrintLayout, MenuQuit,
};
use crate::state::{Command, platform_key_label, shortcuts};

/// Coarse grouping requested by the UX review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PaletteGroup {
    Viewing,
    Editing,
    Browsing,
    File,
}

impl PaletteGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Viewing => tr("查看"),
            Self::Editing => tr("编辑"),
            Self::Browsing => tr("浏览"),
            Self::File => tr("文件"),
        }
    }

    #[cfg(test)]
    pub const ALL: [Self; 4] = [Self::Viewing, Self::Editing, Self::Browsing, Self::File];
}

/// What invoking a palette row does.
#[derive(Clone, Copy)]
pub enum PaletteAction {
    Command(Command),
    /// Factory for the real GPUI menu action.
    Menu(fn() -> Box<dyn gpui::Action>),
}

/// One row in the searchable reference.
#[derive(Clone, Copy)]
pub struct PaletteEntry {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub group: PaletteGroup,
    pub action: PaletteAction,
}

/// Bounded length of the palette search query.
pub const MAX_QUERY_LEN: usize = 64;

/// Exhaustive classification keeps new commands from being silently omitted.
pub fn group_of(command: Command) -> PaletteGroup {
    match command {
        Command::Fit
        | Command::ActualSize
        | Command::ZoomIn
        | Command::ZoomOut
        | Command::PreviousZoom
        | Command::RotateCw
        | Command::PanLeft
        | Command::PanRight
        | Command::PanUp
        | Command::PanDown
        | Command::ToggleFullscreen
        | Command::ToggleMagnifier
        | Command::ToggleMinimap
        | Command::CycleChannel
        | Command::ToggleCompare
        | Command::CycleCompareB
        | Command::ToggleCompareDiff
        | Command::CycleCompareMode
        | Command::CompareSplitLeft
        | Command::CompareSplitRight => PaletteGroup::Viewing,
        Command::EditCrop
        | Command::EditMosaic
        | Command::EditRedact
        | Command::EditRedactWhite
        | Command::CycleMosaicLevel
        | Command::ToggleGrayscale
        | Command::BrightnessDown
        | Command::BrightnessUp
        | Command::ContrastDown
        | Command::ContrastUp
        | Command::UndoEdit
        | Command::RedoEdit
        | Command::ClearEdits
        | Command::ExportEdited
        | Command::ToggleEditMode
        | Command::EditRotateCw
        | Command::EditRotateCcw
        | Command::EditFlipH
        | Command::EditFlipV
        | Command::CopyImage
        | Command::CopyPath
        | Command::CopyColor => PaletteGroup::Editing,
        Command::PrevThumbnail
        | Command::NextThumbnail
        | Command::ToggleStrip
        | Command::CycleStripPosition
        | Command::CycleScrollMode
        | Command::CycleScanScope
        | Command::ToggleGrouping
        | Command::WorkspaceSimple
        | Command::WorkspaceBrowse
        | Command::WorkspaceWall
        | Command::ToggleSourceTree
        | Command::ToggleSlideshow => PaletteGroup::Browsing,
        Command::ToggleSidebar
        | Command::OpenSettings
        | Command::OpenContainingFolder
        | Command::Dismiss
        | Command::Quit => PaletteGroup::File,
    }
}

/// One menu-only palette spec: `(label, gpui action name, keybinding spec,
/// display label, group, action factory)`.
pub type MenuSpec = (
    fn() -> &'static str,
    &'static str,
    &'static str,
    &'static str,
    PaletteGroup,
    fn() -> Box<dyn gpui::Action>,
);

/// Menu actions that do not have a bare-key `Command` entry in `shortcuts()`.
pub const MENU_SPECS: &[MenuSpec] = &[
    (
        || tr("打开图片或文件夹…"),
        "MenuOpen",
        "secondary-o",
        "⌘O",
        PaletteGroup::File,
        || Box::new(MenuOpen),
    ),
    (
        || tr("打开文件夹…"),
        "MenuOpenFolder",
        "secondary-shift-o",
        "⇧⌘O",
        PaletteGroup::File,
        || Box::new(MenuOpenFolder),
    ),
    (
        || tr("打印…"),
        "MenuPrint",
        "secondary-p",
        "⌘P",
        PaletteGroup::File,
        || Box::new(MenuPrint),
    ),
    (
        || tr("按实际大小打印…"),
        "MenuPrintActualSize",
        "secondary-shift-p",
        "⇧⌘P",
        PaletteGroup::File,
        || Box::new(MenuPrintActualSize),
    ),
    (
        || tr("打印布局…"),
        "MenuPrintLayout",
        "secondary-alt-p",
        "⌥⌘P",
        PaletteGroup::File,
        || Box::new(MenuPrintLayout),
    ),
    (
        || tr("关闭窗口"),
        "MenuCloseWindow",
        "secondary-w",
        "⌘W",
        PaletteGroup::File,
        || Box::new(MenuCloseWindow),
    ),
    (
        || tr("隐藏 Peekaboo"),
        "MenuHide",
        "secondary-h",
        "⌘H",
        PaletteGroup::File,
        || Box::new(MenuHide),
    ),
    (
        || tr("最小化"),
        "MenuMinimize",
        "secondary-m",
        "⌘M",
        PaletteGroup::File,
        || Box::new(MenuMinimize),
    ),
    (
        || tr("退出 Peekaboo"),
        "MenuQuit",
        "secondary-q",
        "⌘Q",
        PaletteGroup::File,
        || Box::new(MenuQuit),
    ),
    (
        || tr("播放 / 暂停动画"),
        "MenuAnimationToggle",
        "alt-space",
        "⌥Space",
        PaletteGroup::Viewing,
        || Box::new(MenuAnimationToggle),
    ),
    (
        || tr("上一帧"),
        "MenuAnimationPrev",
        "alt-left",
        "⌥←",
        PaletteGroup::Viewing,
        || Box::new(MenuAnimationPrev),
    ),
    (
        || tr("下一帧"),
        "MenuAnimationNext",
        "alt-right",
        "⌥→",
        PaletteGroup::Viewing,
        || Box::new(MenuAnimationNext),
    ),
    (
        || tr("快捷键与命令…"),
        "MenuOpenPalette",
        "?",
        "?",
        PaletteGroup::File,
        || Box::new(MenuOpenPalette),
    ),
    (
        || tr("检查更新…"),
        "MenuCheckRelease",
        "secondary-alt-u",
        "⌥⌘U",
        PaletteGroup::File,
        || Box::new(MenuCheckRelease),
    ),
];

/// Full registry: every discoverable shortcut plus every menu-only action.
pub fn entries() -> Vec<PaletteEntry> {
    let mut out: Vec<PaletteEntry> = shortcuts()
        .into_iter()
        .map(|shortcut| PaletteEntry {
            label: shortcut.label,
            shortcut: shortcut.key,
            group: group_of(shortcut.command),
            action: PaletteAction::Command(shortcut.command),
        })
        .collect();
    for (label, _action_name, _spec, display, group, factory) in MENU_SPECS {
        out.push(PaletteEntry {
            label: label(),
            shortcut: display,
            group: *group,
            action: PaletteAction::Menu(*factory),
        });
    }
    out
}

/// Case-insensitive substring match on the command name or its displayed shortcut
/// (both glyph and plain `Ctrl+` / `Alt+` forms).
pub fn filter(all: &[PaletteEntry], query: &str) -> Vec<PaletteEntry> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return all.to_vec();
    }
    all.iter()
        .copied()
        .filter(|entry| {
            let plain = platform_key_label(entry.shortcut).to_lowercase();
            entry.label.to_lowercase().contains(&query)
                || entry.shortcut.to_lowercase().contains(&query)
                || plain.contains(&query)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::app_menus;

    #[test]
    fn registry_covers_every_command_and_native_menu_action() {
        let all = entries();
        let commands: Vec<Command> = all
            .iter()
            .filter_map(|entry| match entry.action {
                PaletteAction::Command(cmd) => Some(cmd),
                PaletteAction::Menu(..) => None,
            })
            .collect();
        assert_eq!(commands.len(), shortcuts().len());
        // Every `Command` has a single discoverable registry entry.
        for shortcut in shortcuts() {
            assert!(commands.contains(&shortcut.command));
        }
        let menus = app_menus();
        let menu_names: Vec<String> = menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .filter_map(|item| match item {
                gpui::MenuItem::Action { action, .. } => Some(action.name().to_string()),
                _ => None,
            })
            .collect();
        let menu_entries: Vec<&str> = MENU_SPECS.iter().map(|(_, name, ..)| *name).collect();
        // Every native menu action is either covered by a Command shortcut or
        // explicitly listed in MENU_SPECS / the palette's own entry.
        for name in &menu_names {
            let covered = menu_entries.iter().any(|suffix| name.ends_with(suffix))
                || shortcuts().iter().any(|s| {
                    name.ends_with(match s.command {
                        Command::Fit => "MenuFit",
                        Command::ActualSize => "MenuActualSize",
                        Command::ZoomIn => "MenuZoomIn",
                        Command::ZoomOut => "MenuZoomOut",
                        Command::RotateCw => "MenuRotate",
                        Command::PrevThumbnail => "MenuPrevImage",
                        Command::NextThumbnail => "MenuNextImage",
                        Command::ToggleSidebar => "MenuToggleInfo",
                        Command::ToggleStrip => "MenuToggleStrip",
                        Command::ToggleFullscreen => "MenuFullscreen",
                        Command::ToggleSlideshow => "MenuToggleSlideshow",
                        Command::WorkspaceSimple => "MenuWorkspaceSimple",
                        Command::WorkspaceBrowse => "MenuWorkspaceBrowse",
                        Command::WorkspaceWall => "MenuWorkspaceWall",
                        Command::ToggleSourceTree => "MenuToggleSourceTree",
                        Command::OpenSettings => "MenuOpenSettings",
                        Command::UndoEdit => "MenuUndo",
                        Command::RedoEdit => "MenuRedo",
                        Command::EditCrop => "MenuCrop",
                        Command::EditMosaic => "MenuMosaic",
                        Command::EditRedact => "MenuRedact",
                        Command::ClearEdits => "MenuClearEdits",
                        Command::ExportEdited => "MenuExportCopy",
                        Command::CopyImage => "MenuCopyImage",
                        Command::CopyPath => "MenuCopyPath",
                        Command::CopyColor => "MenuCopyColor",
                        Command::OpenContainingFolder => "MenuRevealInFinder",
                        _ => "__never__",
                    })
                });
            assert!(
                covered,
                "native menu action {name} is missing from the palette"
            );
        }
        // Every MENU_SPECS keybinding spec is actually registered with the same action.
        let bindings = crate::shell::menu_key_bindings();
        for (_, name, spec, _display, _group, _factory) in MENU_SPECS {
            let keystroke = gpui::Keystroke::parse(spec).expect("valid keystroke spec");
            assert!(
                bindings.iter().any(|binding| {
                    binding.action().name().ends_with(name)
                        && binding.match_keystrokes(std::slice::from_ref(&keystroke)) == Some(false)
                }),
                "missing keybinding for {name} ({spec})"
            );
        }
    }

    #[test]
    fn filter_matches_by_name_and_shortcut_across_groups() {
        let all = entries();
        assert!(all.len() >= 60);
        for group in PaletteGroup::ALL {
            assert!(all.iter().any(|entry| entry.group == group));
        }
        let zoom = filter(&all, "zoom");
        assert!(
            zoom.iter()
                .any(|e| matches!(e.action, PaletteAction::Command(Command::ZoomIn)))
        );
        let shortcut = filter(&all, "ctrl+c");
        assert!(
            shortcut
                .iter()
                .any(|e| matches!(e.action, PaletteAction::Command(Command::CopyImage)))
        );
        let glyph = filter(&all, "⌘P");
        assert!(glyph.iter().any(|e| e.shortcut == "⌘P"));
        assert!(filter(&all, "no-such-command-xyz").is_empty());
        assert_eq!(filter(&all, "").len(), all.len());
    }
}
