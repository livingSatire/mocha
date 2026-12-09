//! Explorer sidebar tree. Directories first, alphabetical within each
//! group; `.git`, `target`, and `node_modules` are skipped entirely.

use std::io;
use std::path::{Path, PathBuf};

use crate::finder::is_skipped_dir;

#[derive(Debug, Clone)]
pub struct TreeNode {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub expanded: bool,
    pub children: Vec<TreeNode>,
}

pub struct FileTree {
    pub root: PathBuf,
    pub nodes: Vec<TreeNode>,
    pub selected: usize,
}

fn build_level(dir: &Path) -> io::Result<Vec<TreeNode>> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    entries.sort_by(|a, b| {
        let da = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let db = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
        db.cmp(&da).then_with(|| {
            a.file_name()
                .to_string_lossy()
                .to_lowercase()
                .cmp(&b.file_name().to_string_lossy().to_lowercase())
        })
    });
    let mut nodes = Vec::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir && is_skipped_dir(&name) {
            continue;
        }
        let path = entry.path();
        let children = if is_dir {
            build_level(&path).unwrap_or_default()
        } else {
            Vec::new()
        };
        nodes.push(TreeNode {
            name,
            path,
            is_dir,
            expanded: is_dir, // top levels start expanded; build marks all
            children,
        });
    }
    Ok(nodes)
}

fn collapse_below(nodes: &mut [TreeNode], depth: usize) {
    for n in nodes.iter_mut() {
        if depth >= 2 {
            n.expanded = false;
        }
        if n.is_dir {
            collapse_below(&mut n.children, depth + 1);
        }
    }
}

impl FileTree {
    pub fn build(root: &Path) -> io::Result<Self> {
        let mut nodes = build_level(root)?;
        collapse_below(&mut nodes, 1);
        Ok(Self {
            root: root.to_path_buf(),
            nodes,
            selected: 0,
        })
    }

    /// Visible nodes in display order (expanded directories only).
    pub fn visible(&self) -> Vec<&TreeNode> {
        fn walk<'a>(nodes: &'a [TreeNode], out: &mut Vec<&'a TreeNode>) {
            for n in nodes {
                out.push(n);
                if n.is_dir && n.expanded {
                    walk(&n.children, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.nodes, &mut out);
        out
    }

    /// Visible nodes with their tree depth (for indentation in the UI).
    pub fn visible_with_depth(&self) -> Vec<(&TreeNode, usize)> {
        fn walk<'a>(nodes: &'a [TreeNode], depth: usize, out: &mut Vec<(&'a TreeNode, usize)>) {
            for n in nodes {
                out.push((n, depth));
                if n.is_dir && n.expanded {
                    walk(&n.children, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.nodes, 0, &mut out);
        out
    }

    pub fn move_selection(&mut self, delta: i32) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        let cur = self.selected.min(len - 1) as i64;
        self.selected = (cur + delta as i64).clamp(0, len as i64 - 1) as usize;
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        self.visible().get(self.selected).map(|n| n.path.clone())
    }

    /// Toggle the selected directory, or return the selected file to open.
    pub fn toggle_or_open(&mut self) -> Option<PathBuf> {
        let idx = self.selected;
        // find the idx-th visible node mutably by walking with a counter
        fn find<'a>(
            nodes: &'a mut [TreeNode],
            idx: usize,
            counter: &mut usize,
        ) -> Option<&'a mut TreeNode> {
            for n in nodes.iter_mut() {
                if *counter == idx {
                    return Some(n);
                }
                *counter += 1;
                if n.is_dir && n.expanded {
                    if let Some(hit) = find(&mut n.children, idx, counter) {
                        return Some(hit);
                    }
                }
            }
            None
        }
        let mut counter = 0usize;
        let node = find(&mut self.nodes, idx, &mut counter)?;
        if node.is_dir {
            node.expanded = !node.expanded;
            None
        } else {
            Some(node.path.clone())
        }
    }

    /// Expand the ancestors of `path` and select it (used when a file is
    /// opened from the finder/editor so the explorer follows along).
    pub fn reveal(&mut self, path: &Path) {
        fn expand_ancestors(nodes: &mut [TreeNode], target: &Path) -> bool {
            for n in nodes.iter_mut() {
                if n.path == target {
                    return true;
                }
                if n.is_dir && target.starts_with(&n.path) {
                    n.expanded = true;
                    if expand_ancestors(&mut n.children, target) {
                        return true;
                    }
                }
            }
            false
        }
        if expand_ancestors(&mut self.nodes, path) {
            if let Some(idx) = self.visible().iter().position(|n| n.path == path) {
                self.selected = idx;
            }
        }
    }

    pub fn refresh(&mut self) -> io::Result<()> {
        let sel_path = self.selected_path();
        let rebuilt = FileTree::build(&self.root)?;
        self.nodes = rebuilt.nodes;
        if let Some(p) = sel_path {
            self.reveal(&p);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("mocha-tree-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("src/sub/deep.rs"), "").unwrap();
        std::fs::write(root.join("aaa.txt"), "").unwrap();
        std::fs::write(root.join(".git/config"), "").unwrap();
        root
    }

    #[test]
    fn build_orders_dirs_first_and_skips_git() {
        let root = fixture("a");
        let tree = FileTree::build(&root).unwrap();
        let vis = tree.visible();
        assert_eq!(vis[0].name, "src"); // dir before aaa.txt
        assert!(vis.iter().all(|n| n.name != ".git"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toggle_expands_and_collapses() {
        let root = fixture("b");
        let mut tree = FileTree::build(&root).unwrap();
        tree.selected = 0; // src (dir)
        let before = tree.visible().len();
        assert!(tree.toggle_or_open().is_none()); // it was expanded -> collapse
        assert!(tree.visible().len() < before);
        assert!(tree.toggle_or_open().is_none()); // expand again
        assert_eq!(tree.visible().len(), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reveal_selects_nested_file() {
        let root = fixture("c");
        let mut tree = FileTree::build(&root).unwrap();
        tree.reveal(&root.join("src/sub/deep.rs"));
        assert_eq!(
            tree.selected_path().unwrap(),
            root.join("src/sub/deep.rs")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
