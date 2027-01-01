//! Context menus for the canvas, thumbnail strip and folder tree (UXH-08).
//!
//! GPUI 0.2.2 exposes the native menu bar and titlebar window menu, but no general
//! show-context-menu entry point. The menu is therefore rendered as an occluding GPUI
//! overlay next to the pointer, using the same native palette and the same command
//! actions as the menu bar and shortcut sheet. Every entry has a keyboard equivalent.

use crate::i18n::tr;

/// Surface the pointer right-clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuTarget {
    Canvas,
    ThumbnailStrip,
    FolderTree,
}

/// Semantic menu action; the shell maps each variant to an existing command handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuAction {
    OpenImageOrFolder,
    OpenFolderDialog,
    OpenContainingFolder,
    CopyImage,
    CopyPath,
    CopyColor,
    AddToCompare,
    ExportCopy,
    Print,
}

impl ContextMenuAction {
    /// All menu actions (used by the shortcut-parity test).
    #[cfg(test)]
    pub const ALL: [Self; 9] = [
        Self::OpenImageOrFolder,
        Self::OpenFolderDialog,
        Self::OpenContainingFolder,
        Self::CopyImage,
        Self::CopyPath,
        Self::CopyColor,
        Self::AddToCompare,
        Self::ExportCopy,
        Self::Print,
    ];

    /// Discoverable keyboard equivalent for this action.
    pub fn shortcut(self) -> &'static str {
        match self {
            Self::OpenImageOrFolder => "⌘O",
            Self::OpenFolderDialog => "⇧⌘O",
            Self::OpenContainingFolder => "⇧⌘R",
            Self::CopyImage => "⌘C",
            Self::CopyPath => "⇧⌘C",
            Self::CopyColor => "⌥⌘C",
            Self::AddToCompare => "A",
            Self::ExportCopy => "E",
            Self::Print => "⌘P",
        }
    }
}

/// One rendered menu entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub action: ContextMenuAction,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub enabled: bool,
    pub separator_before: bool,
}

/// Layout constants shared by placement math and the shell overlay.
pub const MENU_WIDTH: f32 = 232.0;
pub const ROW_HEIGHT: f32 = 32.0;
pub const SEPARATOR_HEIGHT: f32 = 9.0;
pub const MENU_PADDING: f32 = 8.0;
pub const MENU_MARGIN: f32 = 8.0;
pub const MENU_OFFSET: f32 = 4.0;

fn item(
    action: ContextMenuAction,
    label: &'static str,
    enabled: bool,
    separator_before: bool,
) -> ContextMenuItem {
    ContextMenuItem {
        action,
        label,
        shortcut: action.shortcut(),
        enabled,
        separator_before,
    }
}

/// Builds the context-appropriate menu for `target`.
///
/// `has_image` is true when an image is opened; `has_path` is true when the right-click
/// carried an explicit image or folder path (thumbnail row / tree row).
pub fn items(target: ContextMenuTarget, has_image: bool, has_path: bool) -> Vec<ContextMenuItem> {
    match target {
        ContextMenuTarget::Canvas => vec![
            item(
                ContextMenuAction::OpenImageOrFolder,
                tr("打开图片或文件夹…"),
                true,
                false,
            ),
            item(
                ContextMenuAction::OpenContainingFolder,
                tr("打开所在文件夹"),
                has_image,
                false,
            ),
            item(
                ContextMenuAction::CopyImage,
                tr("复制图片"),
                has_image,
                true,
            ),
            item(
                ContextMenuAction::CopyPath,
                tr("复制路径"),
                has_image,
                false,
            ),
            item(
                ContextMenuAction::CopyColor,
                tr("复制颜色 (#rrggbb)"),
                has_image,
                false,
            ),
            item(
                ContextMenuAction::AddToCompare,
                tr("加入对比"),
                has_image,
                true,
            ),
            item(
                ContextMenuAction::ExportCopy,
                tr("导出编辑副本"),
                has_image,
                false,
            ),
            item(ContextMenuAction::Print, tr("打印…"), has_image, false),
        ],
        ContextMenuTarget::ThumbnailStrip => vec![
            item(
                ContextMenuAction::OpenImageOrFolder,
                tr("打开图片或文件夹…"),
                true,
                false,
            ),
            item(
                ContextMenuAction::OpenContainingFolder,
                tr("打开所在文件夹"),
                has_path,
                false,
            ),
            item(ContextMenuAction::CopyPath, tr("复制路径"), has_path, true),
            item(
                ContextMenuAction::AddToCompare,
                tr("加入对比"),
                has_path,
                false,
            ),
            item(
                ContextMenuAction::ExportCopy,
                tr("导出编辑副本"),
                has_image,
                true,
            ),
            item(ContextMenuAction::Print, tr("打印…"), has_image, false),
        ],
        ContextMenuTarget::FolderTree => vec![
            item(
                ContextMenuAction::OpenImageOrFolder,
                tr("打开图片或文件夹…"),
                true,
                false,
            ),
            item(
                ContextMenuAction::OpenFolderDialog,
                tr("打开文件夹…"),
                true,
                false,
            ),
            item(
                ContextMenuAction::OpenContainingFolder,
                tr("在文件管理器中打开"),
                has_path,
                true,
            ),
            item(
                ContextMenuAction::CopyPath,
                tr("复制文件夹路径"),
                has_path,
                false,
            ),
        ],
    }
}

/// Total overlay height for `items`, matching the shell row/separator heights.
pub fn menu_height(items: &[ContextMenuItem]) -> f32 {
    MENU_PADDING * 2.0
        + items.len() as f32 * ROW_HEIGHT
        + items.iter().filter(|item| item.separator_before).count() as f32 * SEPARATOR_HEIGHT
}

/// Places a menu of `size` near `origin` inside `window`, flipping when it would
/// overflow an edge and clamping to a margin so the menu never leaves the window.
pub fn position(origin: (f32, f32), size: (f32, f32), window: (f32, f32)) -> (f32, f32) {
    let (menu_w, menu_h) = size;
    let (win_w, win_h) = window;
    let right = (win_w - menu_w - MENU_MARGIN).max(MENU_MARGIN);
    let bottom = (win_h - menu_h - MENU_MARGIN).max(MENU_MARGIN);
    let mut x = origin.0 + MENU_OFFSET;
    let mut y = origin.1 + MENU_OFFSET;
    if x > right {
        x = origin.0 - menu_w - MENU_OFFSET;
    }
    if y > bottom {
        y = origin.1 - menu_h - MENU_OFFSET;
    }
    (x.clamp(MENU_MARGIN, right), y.clamp(MENU_MARGIN, bottom))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_menu_item_has_a_keyboard_equivalent_and_context_appropriate_entries() {
        for target in [
            ContextMenuTarget::Canvas,
            ContextMenuTarget::ThumbnailStrip,
            ContextMenuTarget::FolderTree,
        ] {
            let enabled = items(target, true, true);
            assert!(enabled.len() >= 4, "{target:?} menu is too sparse");
            for item in &enabled {
                assert!(
                    !item.shortcut.is_empty(),
                    "{target:?} {:?} has no shortcut",
                    item.action
                );
                assert!(item.enabled, "{target:?} should enable all items");
            }
            let empty = items(target, false, false);
            assert!(
                enabled
                    .iter()
                    .any(|i| i.enabled && !empty.iter().any(|e| e.action == i.action && e.enabled)),
                "{target:?} must disable image/path actions when nothing is available"
            );
        }
        let canvas = items(ContextMenuTarget::Canvas, true, true);
        assert!(
            canvas
                .iter()
                .any(|i| i.action == ContextMenuAction::CopyColor)
        );
        assert!(
            canvas
                .iter()
                .any(|i| i.action == ContextMenuAction::AddToCompare)
        );
        let tree = items(ContextMenuTarget::FolderTree, true, true);
        assert!(
            tree.iter()
                .any(|i| i.action == ContextMenuAction::OpenFolderDialog)
        );
        assert!(
            !tree
                .iter()
                .any(|i| i.action == ContextMenuAction::CopyColor)
        );
    }

    #[test]
    fn position_flips_near_edges_and_never_overflows_window() {
        let size = (MENU_WIDTH, 240.0);
        let window = (1000.0, 700.0);
        assert_eq!(position((100.0, 100.0), size, window), (104.0, 104.0));
        // Near right edge: flip to the left of the pointer.
        let (x, y) = position((900.0, 100.0), size, window);
        assert!(x < 900.0 && x + size.0 <= window.0 - MENU_MARGIN);
        assert_eq!(y, 104.0);
        // Near bottom edge: flip above the pointer.
        let (x, y) = position((100.0, 650.0), size, window);
        assert_eq!(x, 104.0);
        assert!(y < 650.0 && y + size.1 <= window.1 - MENU_MARGIN);
        // Tiny window: stay inside the margin.
        let (x, y) = position((10.0, 10.0), size, (120.0, 100.0));
        assert!(x >= MENU_MARGIN && y >= MENU_MARGIN);
        assert!(x + size.0 <= 120.0 || x == MENU_MARGIN);
        assert!(y + size.1 <= 100.0 || y == MENU_MARGIN);
    }

    #[test]
    fn every_menu_shortcut_is_registered_in_sheet_or_menu_bindings() {
        let sheet_keys: Vec<&str> = crate::state::shortcuts().iter().map(|s| s.key).collect();
        let bindings = crate::shell::menu_key_bindings();
        let menu_specs = [
            ("secondary-o", "MenuOpen", "⌘O"),
            ("secondary-shift-o", "MenuOpenFolder", "⇧⌘O"),
            ("secondary-shift-r", "MenuRevealInFinder", "⇧⌘R"),
            ("secondary-p", "MenuPrint", "⌘P"),
            ("secondary-c", "MenuCopyImage", "⌘C"),
            ("secondary-shift-c", "MenuCopyPath", "⇧⌘C"),
            ("secondary-alt-c", "MenuCopyColor", "⌥⌘C"),
        ];
        for action in ContextMenuAction::ALL {
            let label = action.shortcut();
            let registered = sheet_keys.contains(&label)
                || menu_specs.iter().any(|(spec, name, shown)| {
                    *shown == label
                        && bindings.iter().any(|binding| {
                            binding.action().name().ends_with(name)
                                && binding.match_keystrokes(std::slice::from_ref(
                                    &gpui::Keystroke::parse(spec).expect("valid keystroke"),
                                )) == Some(false)
                        })
                });
            assert!(registered, "{action:?} shortcut {label} is not registered");
        }
    }

    #[test]
    fn menu_height_accounts_for_rows_separators_and_padding() {
        let items = items(ContextMenuTarget::Canvas, true, true);
        let separators = items.iter().filter(|i| i.separator_before).count() as f32;
        assert_eq!(
            menu_height(&items),
            MENU_PADDING * 2.0 + items.len() as f32 * ROW_HEIGHT + separators * SEPARATOR_HEIGHT
        );
    }
}
