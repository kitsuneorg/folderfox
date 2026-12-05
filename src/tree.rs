//! The folder tree of the sidebar: roots (drives, home), opened down to the
//! current folder; other folders open with their arrow. Children are listed
//! in the background and cached until the folder changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::fs;

/// One visible line of the tree.
pub struct Row {
    pub path: PathBuf,
    pub label: String,
    pub depth: usize,
    pub open: bool,
    /// None until the folder has been listed.
    pub has_children: Option<bool>,
}

#[derive(Default)]
pub struct FolderTree {
    children: HashMap<PathBuf, Vec<PathBuf>>,
    /// Opened by hand, and closed by hand (on the way to the current folder).
    expanded: HashSet<PathBuf>,
    collapsed: HashSet<PathBuf>,
    loading: HashSet<PathBuf>,
    /// Listed before but changed since: shown as they were until listed again.
    stale: HashSet<PathBuf>,
}

/// Rows at most, so a huge opened folder can't stall the sidebar.
const MAX_ROWS: usize = 20_000;

impl FolderTree {
    fn is_open(&self, node: &Path, current: &Path) -> bool {
        self.expanded.contains(node)
            || (crate::util::path_starts_with(current, node) && !self.collapsed.contains(node))
    }

    pub fn rows(&self, roots: &[PathBuf], current: &Path) -> Vec<Row> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for root in roots {
            if seen.insert(root.clone()) {
                self.push(root, 0, current, &mut out);
            }
        }
        out
    }

    fn push(&self, node: &Path, depth: usize, current: &Path, out: &mut Vec<Row>) {
        if out.len() >= MAX_ROWS {
            return;
        }
        let open = self.is_open(node, current);
        let kids = self.children.get(node);
        let label = if depth == 0 {
            match node.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => node.to_string_lossy().trim_end_matches('\\').to_string(),
            }
        } else {
            fs::display_name(node)
        };
        out.push(Row { path: node.to_path_buf(), label, depth, open, has_children: kids.map(|k| !k.is_empty()) });
        if open && let Some(kids) = kids {
            for kid in kids {
                self.push(kid, depth + 1, current, out);
            }
        }
    }

    /// Opened folders whose children are not known yet.
    pub fn missing(&self, rows: &[Row]) -> Vec<PathBuf> {
        rows.iter()
            .filter(|r| {
                r.open
                    && (!self.children.contains_key(&r.path) || self.stale.contains(&r.path))
                    && !self.loading.contains(&r.path)
            })
            .map(|r| r.path.clone())
            .collect()
    }

    pub fn toggle(&mut self, path: &Path, open: bool) {
        if open {
            self.expanded.remove(path);
            self.collapsed.insert(path.to_path_buf());
        } else {
            self.collapsed.remove(path);
            self.expanded.insert(path.to_path_buf());
        }
    }

    /// The folder changed: list it again when shown.
    pub fn forget(&mut self, path: &Path) {
        if self.children.contains_key(path) {
            self.stale.insert(path.to_path_buf());
        }
    }

    /// Marks `dirs` as loading; returns those not loading already.
    pub fn start_loading(&mut self, dirs: Vec<PathBuf>) -> Vec<PathBuf> {
        dirs.into_iter().filter(|d| self.loading.insert(d.clone())).collect()
    }

    pub fn finish_loading(&mut self, loaded: Vec<(PathBuf, Vec<PathBuf>)>) {
        for (dir, kids) in loaded {
            self.loading.remove(&dir);
            self.stale.remove(&dir);
            self.children.insert(dir, kids);
        }
    }
}

/// Subfolders of each folder, sorted by name (dot folders first, as names).
pub fn list_children(dirs: Vec<PathBuf>) -> Vec<(PathBuf, Vec<PathBuf>)> {
    dirs.into_iter()
        .map(|dir| {
            let mut kids: Vec<fs::Entry> =
                fs::list_dir(&dir).unwrap_or_default().into_iter().filter(|e| e.is_dir).collect();
            kids.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));
            let kids = kids.into_iter().map(|e| dir.join(&e.name)).collect();
            (dir, kids)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_down_to_the_current_folder() {
        let mut t = FolderTree::default();
        let root = PathBuf::from("/r");
        t.finish_loading(vec![
            (root.clone(), vec![root.join("a"), root.join("b")]),
            (root.join("a"), vec![root.join("a/x")]),
        ]);
        let current = root.join("a/x");
        let rows = t.rows(std::slice::from_ref(&root), &current);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels.len(), 4, "{labels:?}");
        assert_eq!(rows[2].depth, 2);
        // a/x is open (on the path) but not listed yet.
        assert_eq!(t.missing(&rows), vec![root.join("a/x")]);
        // Closing "a" by hand hides x even though the current folder is in it.
        t.toggle(&root.join("a"), true);
        assert_eq!(t.rows(std::slice::from_ref(&root), &current).len(), 3);
        // Opening "b" by hand lists it.
        t.toggle(&root.join("b"), false);
        let rows = t.rows(std::slice::from_ref(&root), &current);
        assert!(t.missing(&rows).contains(&root.join("b")));
    }
}
