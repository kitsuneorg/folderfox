//! The Shelf: staging basket for collecting files and folders across different
//! locations before copying, moving, or deleting them together.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
type Key = PathBuf;
#[cfg(windows)]
type Key = String;

fn key(path: &Path) -> Key {
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
    #[cfg(windows)]
    {
        path.to_string_lossy().to_ascii_lowercase()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shelf {
    items: Vec<PathBuf>,
    index: HashSet<Key>,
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
        self.index.contains(&key(path))
    }

    /// Adds `path` if not already present. Returns true if inserted.
    pub fn add(&mut self, path: PathBuf) -> bool {
        if !self.index.insert(key(&path)) {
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
        if !self.index.remove(&key(path)) {
            return false;
        }
        self.items.retain(|p| !same_path(p, path));
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.index.clear();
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

    fn assert_consistent(s: &Shelf) {
        assert_eq!(s.index.len(), s.items.len());
        for item in s.items() {
            assert!(s.index.contains(&key(item)));
            assert!(s.contains(item));
        }
    }

    #[test]
    fn shelf_deduplicates_and_preserves_order() {
        let mut s = Shelf::default();
        assert!(s.add(PathBuf::from("/a/1.txt")));
        assert!(!s.add(PathBuf::from("/a/1.txt")));
        assert!(s.add(PathBuf::from("/b/2.txt")));
        assert_eq!(s.len(), 2);
        assert!(s.remove(Path::new("/a/1.txt")));
        assert_eq!(s.items(), &[PathBuf::from("/b/2.txt")]);
        assert_consistent(&s);
    }

    #[test]
    fn duplicate_heavy_add_many_preserves_order_and_counts() {
        let mut s = Shelf::default();
        let paths: Vec<PathBuf> = ["/a", "/b", "/a", "/c", "/b", "/d", "/a", "/e"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(s.add_many(paths.clone()), 5);
        assert_eq!(s.add_many(paths), 0);
        assert_eq!(s.len(), 5);
        assert_eq!(
            s.items(),
            &[
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c"),
                PathBuf::from("/d"),
                PathBuf::from("/e"),
            ]
        );
        assert!(s.contains(Path::new("/c")));
        assert!(!s.contains(Path::new("/z")));
        assert_consistent(&s);
    }

    #[test]
    fn remove_then_readd_and_clear() {
        let mut s = Shelf::default();
        assert_eq!(
            s.add_many(["/a", "/b", "/c"].into_iter().map(PathBuf::from)),
            3
        );
        assert!(s.remove(Path::new("/b")));
        assert!(!s.remove(Path::new("/b")));
        assert!(!s.contains(Path::new("/b")));
        assert_eq!(s.items(), &[PathBuf::from("/a"), PathBuf::from("/c")]);
        assert_consistent(&s);

        assert!(s.add(PathBuf::from("/b")));
        assert_eq!(
            s.items(),
            &[
                PathBuf::from("/a"),
                PathBuf::from("/c"),
                PathBuf::from("/b")
            ]
        );
        assert_consistent(&s);

        s.clear();
        assert!(s.is_empty());
        assert!(!s.contains(Path::new("/a")));
        assert_consistent(&s);

        assert!(s.add(PathBuf::from("/a")));
        assert_eq!(s.items(), &[PathBuf::from("/a")]);
        assert_consistent(&s);
    }

    #[test]
    fn derived_equality_matches_items() {
        let mut a = Shelf::default();
        a.add_many(["/a", "/b"].into_iter().map(PathBuf::from));
        let mut b = Shelf::default();
        b.add_many(["/b", "/a"].into_iter().map(PathBuf::from));
        let mut c = Shelf::default();
        c.add(PathBuf::from("/a"));
        c.add(PathBuf::from("/b"));
        assert_eq!(a, c);
        assert_ne!(a, b);
    }

    #[cfg(unix)]
    #[test]
    fn unix_paths_are_case_sensitive_and_exact() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut s = Shelf::default();
        assert!(s.add(PathBuf::from("/A")));
        assert!(!s.add(PathBuf::from("/A")));
        assert!(s.contains(Path::new("/A")));
        assert!(!s.contains(Path::new("/a")));
        assert!(s.add(PathBuf::from("/a")));

        // Distinct non-UTF-8 paths must stay distinct (no lossy-string key).
        let raw_a = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff"));
        let raw_b = PathBuf::from(OsStr::from_bytes(b"/tmp/\xfe"));
        assert!(s.add(raw_a.clone()));
        assert!(!s.add(raw_a.clone()));
        assert!(s.add(raw_b.clone()));
        assert_eq!(s.items().len(), 4);
        assert_consistent(&s);
        assert!(s.remove(&raw_a));
        assert!(!s.contains(&raw_a));
        assert!(s.contains(&raw_b));
        assert_consistent(&s);
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_are_ascii_case_insensitive() {
        let mut s = Shelf::default();
        assert!(s.add(PathBuf::from("C:\\Dir\\File.TXT")));
        assert!(!s.add(PathBuf::from("c:\\dir\\file.txt")));
        assert!(s.contains(Path::new("C:\\DIR\\file.txt")));
        assert_eq!(s.len(), 1);
        assert_eq!(s.items(), &[PathBuf::from("C:\\Dir\\File.TXT")]);
        assert_consistent(&s);

        assert!(s.remove(Path::new("c:\\dir\\FILE.txt")));
        assert!(!s.contains(Path::new("C:\\Dir\\File.TXT")));
        assert_consistent(&s);
    }
}
