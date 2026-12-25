//! Left source-navigation folder tree (BRW-02).
//!
//! Directories are enumerated one level at a time and only when expanded, so a
//! large folder such as Downloads never decodes images or walks the whole tree
//! on open. No image is decoded here; counts come from directory entries only.

use std::path::{Path, PathBuf};

use peekaboo_core::is_supported_image_name;

/// Upper bound on child directories materialised per expanded directory.
pub const MAX_CHILDREN_PER_DIR: usize = 512;
/// Upper bound on immediate child directories eagerly counted for their direct
/// image count when their parent is expanded (zero image decode).
pub const MAX_COUNT_CHILDREN: usize = 64;
/// Upper bound on rows rendered in the sidebar.
pub const MAX_VISIBLE_ROWS: usize = 200;

/// One directory's immediate entries, without descending into grandchildren.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirEntries {
    pub dirs: Vec<PathBuf>,
    pub direct_images: usize,
    pub truncated: bool,
}

/// Enumerates a single directory: child directories and direct supported image
/// count. Hidden entries and symlinks are skipped, no image is decoded.
pub fn scan_directory(dir: &Path) -> std::io::Result<DirEntries> {
    let mut out = DirEntries::default();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') || path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            if out.dirs.len() < MAX_CHILDREN_PER_DIR {
                out.dirs.push(path);
            } else {
                out.truncated = true;
            }
        } else if path.is_file() && is_supported_image_name(name) {
            out.direct_images += 1;
        }
    }
    out.dirs.sort();
    Ok(out)
}

/// A node's internal state. `loaded` means its immediate children have been
/// enumerated; `expanded` means those children are visible in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeNode {
    path: PathBuf,
    name: String,
    depth: usize,
    direct_images: usize,
    child_dirs: usize,
    children: Vec<TreeNode>,
    loaded: bool,
    expanded: bool,
}

/// Flattened rendering view of one tree row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub direct_images: usize,
    pub has_children: bool,
    pub loaded: bool,
    pub expanded: bool,
}

/// Lazy, bounded source-navigation tree rooted at the opened folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTree {
    root: TreeNode,
    selected: PathBuf,
}

impl SourceTree {
    /// Creates a tree rooted at `root` and enumerates only that one directory so
    /// top-level child folders and their direct image counts are visible at once.
    pub fn new(root: PathBuf) -> Self {
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());
        let mut tree = Self {
            root: TreeNode {
                path: root.clone(),
                name,
                depth: 0,
                direct_images: 0,
                child_dirs: 0,
                children: Vec::new(),
                loaded: false,
                expanded: true,
            },
            selected: root,
        };
        Self::load_node(&mut tree.root);
        tree
    }

    pub fn root_path(&self) -> &Path {
        &self.root.path
    }

    pub fn selected(&self) -> &Path {
        &self.selected
    }

    pub fn set_selected(&mut self, path: &Path) {
        self.selected = path.to_path_buf();
    }

    /// Visible rows in pre-order, truncated to [`MAX_VISIBLE_ROWS`].
    pub fn visible_rows(&self) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        self.collect_visible(&self.root, &mut rows);
        rows
    }

    fn collect_visible(&self, node: &TreeNode, rows: &mut Vec<TreeRow>) {
        if rows.len() >= MAX_VISIBLE_ROWS {
            return;
        }
        rows.push(TreeRow {
            path: node.path.clone(),
            name: node.name.clone(),
            depth: node.depth,
            direct_images: node.direct_images,
            has_children: node.child_dirs > 0 || !node.children.is_empty(),
            loaded: node.loaded,
            expanded: node.expanded,
        });
        if !node.expanded {
            return;
        }
        for child in &node.children {
            if rows.len() >= MAX_VISIBLE_ROWS {
                return;
            }
            self.collect_visible(child, rows);
        }
    }

    /// Expands `path`, enumerating its immediate children only on first expansion.
    #[cfg(test)]
    pub fn expand(&mut self, path: &Path) -> bool {
        let Some(node) = self.find_mut(path) else {
            return false;
        };
        if !node.loaded {
            Self::load_node(node);
        }
        node.expanded = true;
        true
    }

    #[cfg(test)]
    pub fn collapse(&mut self, path: &Path) -> bool {
        let Some(node) = self.find_mut(path) else {
            return false;
        };
        node.expanded = false;
        true
    }

    pub fn toggle(&mut self, path: &Path) -> bool {
        let Some(node) = self.find_mut(path) else {
            return false;
        };
        if node.expanded {
            node.expanded = false;
        } else {
            if !node.loaded {
                Self::load_node(node);
            }
            node.expanded = true;
        }
        true
    }

    #[cfg(test)]
    pub fn contains(&self, path: &Path) -> bool {
        self.find(path).is_some()
    }

    fn load_node(node: &mut TreeNode) {
        if node.loaded {
            return;
        }
        let entries = match scan_directory(&node.path) {
            Ok(entries) => entries,
            Err(_) => {
                node.loaded = true;
                node.expanded = false;
                return;
            }
        };
        node.direct_images = entries.direct_images;
        node.child_dirs = entries.dirs.len() + usize::from(entries.truncated);
        node.children = entries
            .dirs
            .into_iter()
            .enumerate()
            .map(|(index, path)| {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                // One-level count prefill so each visible row shows its direct
                // image count without loading grandchildren.
                let (direct_images, child_dirs) = if index < MAX_COUNT_CHILDREN {
                    scan_directory(&path)
                        .map(|child| {
                            (
                                child.direct_images,
                                child.dirs.len() + usize::from(child.truncated),
                            )
                        })
                        .unwrap_or((0, 0))
                } else {
                    (0, 0)
                };
                TreeNode {
                    path,
                    name,
                    depth: node.depth + 1,
                    direct_images,
                    child_dirs,
                    children: Vec::new(),
                    loaded: false,
                    expanded: false,
                }
            })
            .collect();
        node.loaded = true;
    }

    #[cfg(test)]
    fn find(&self, path: &Path) -> Option<&TreeNode> {
        if self.root.path == path {
            return Some(&self.root);
        }
        Self::find_in(&self.root, path)
    }

    #[cfg(test)]
    fn find_in<'a>(node: &'a TreeNode, path: &Path) -> Option<&'a TreeNode> {
        for child in &node.children {
            if child.path == path {
                return Some(child);
            }
            if let Some(found) = Self::find_in(child, path) {
                return Some(found);
            }
        }
        None
    }

    fn find_mut(&mut self, path: &Path) -> Option<&mut TreeNode> {
        if self.root.path == path {
            return Some(&mut self.root);
        }
        Self::find_in_mut(&mut self.root, path)
    }

    fn find_in_mut<'a>(node: &'a mut TreeNode, path: &Path) -> Option<&'a mut TreeNode> {
        for child in &mut node.children {
            if child.path == path {
                return Some(child);
            }
            if let Some(found) = Self::find_in_mut(child, path) {
                return Some(found);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("peekaboo-source-tree-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tree_loads_lazily_with_direct_image_counts_and_disclosure_state() {
        let root = TempDir::new("lazy");
        std::fs::write(root.path().join("root.png"), b"x").unwrap();
        std::fs::write(root.path().join("notes.txt"), b"x").unwrap();
        std::fs::write(root.path().join(".hidden.png"), b"x").unwrap();
        let a = root.path().join("A");
        let b = root.path().join("B");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(a.join("1.jpg"), b"x").unwrap();
        std::fs::write(a.join("2.heic"), b"x").unwrap();
        let nested = a.join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("deep.png"), b"x").unwrap();

        let mut tree = SourceTree::new(root.path().to_path_buf());
        let rows = tree.visible_rows();
        assert_eq!(rows.len(), 3, "root and two child dirs visible on open");
        assert_eq!(
            rows[0].name,
            root.path().file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(rows[0].direct_images, 1);
        assert!(rows[0].expanded && rows[0].loaded);
        assert_eq!(rows[1].name, "A");
        assert_eq!(rows[1].direct_images, 2, "child count from one-level scan");
        assert!(rows[1].has_children);
        assert!(!rows[1].expanded && !rows[1].loaded, "children stay lazy");
        assert_eq!(rows[2].name, "B");
        assert_eq!(rows[2].direct_images, 0);

        assert!(tree.expand(&a));
        let rows = tree.visible_rows();
        assert_eq!(rows.len(), 4);
        assert!(rows[1].expanded && rows[1].loaded);
        assert_eq!(rows[2].name, "nested");
        assert_eq!(rows[2].depth, 2);
        assert_eq!(rows[2].direct_images, 1);

        assert!(tree.collapse(&a));
        assert_eq!(tree.visible_rows().len(), 3);
        // Re-expanding a loaded node reuses cached children.
        assert!(tree.toggle(&a));
        assert_eq!(tree.visible_rows().len(), 4);
        assert!(tree.toggle(&a));
        assert_eq!(tree.visible_rows().len(), 3);

        tree.set_selected(&b);
        assert_eq!(tree.selected(), b.as_path());
        assert!(tree.contains(&nested));
        assert!(!tree.contains(&root.path().join("missing")));
        assert!(!tree.toggle(&root.path().join("missing")));
    }

    #[test]
    fn scan_directory_skips_symlinks_and_handles_missing_dir() {
        let root = TempDir::new("symlink");
        std::fs::write(root.path().join("a.png"), b"x").unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.path().join("link")).unwrap();

        let entries = scan_directory(root.path()).unwrap();
        assert_eq!(entries.direct_images, 1);
        assert_eq!(entries.dirs.len(), 1, "symlink directory is skipped");
        assert!(scan_directory(&root.path().join("missing")).is_err());

        // A root that cannot be read yields a collapsed, empty tree without panicking.
        let tree = SourceTree::new(root.path().join("missing"));
        assert_eq!(tree.visible_rows().len(), 1);
        assert!(!tree.visible_rows()[0].expanded);
    }
}
