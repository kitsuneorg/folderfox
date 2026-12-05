//! The Shelf: staging basket for collecting files and folders across different
//! locations before copying, moving, or deleting them together.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shelf {
    items: Vec<PathBuf>,
}

impl Shelf {
    pub fn items(&self) -> &[PathBuf] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.items.iter().any(|p| same_path(p, path))
    }

    /// Adds `path` if not already present. Returns true if inserted.
    pub fn add(&mut self, path: PathBuf) -> bool {
        if self.contains(&path) {
            return false;
        }
        self.items.push(path);
        true
    }

    pub fn add_many(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut added = 0;
        for p in paths {
            if self.add(p) {
                added += 1;
            }
        }
        added
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.items.len();
        self.items.retain(|p| !same_path(p, path));
        self.items.len() != before
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_deduplicates_and_preserves_order() {
        let mut s = Shelf::default();
        assert!(s.add(PathBuf::from("/a/1.txt")));
        assert!(!s.add(PathBuf::from("/a/1.txt")));
        assert!(s.add(PathBuf::from("/b/2.txt")));
        assert_eq!(s.len(), 2);
        assert!(s.remove(Path::new("/a/1.txt")));
        assert_eq!(s.items(), &[PathBuf::from("/b/2.txt")]);
    }
}
