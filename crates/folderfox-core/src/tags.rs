//! Colored tags assigned to files and folders (persisted as JSON).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagDef {
    pub id: String,
    pub name: String,
    /// RGB hex without `#`, e.g. `"ef4444"`.
    pub color: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagStore {
    pub defs: Vec<TagDef>,
    /// Normalized path key -> list of tag IDs.
    pub files: BTreeMap<String, Vec<String>>,
}

impl Default for TagStore {
    fn default() -> Self {
        Self {
            defs: vec![
                TagDef { id: "red".into(), name: "Важное".into(), color: "ef4444".into() },
                TagDef { id: "orange".into(), name: "В работе".into(), color: "f97316".into() },
                TagDef { id: "yellow".into(), name: "Позже".into(), color: "eab308".into() },
                TagDef { id: "green".into(), name: "Готово".into(), color: "22c55e".into() },
                TagDef { id: "blue".into(), name: "Личное".into(), color: "3b82f6".into() },
                TagDef { id: "purple".into(), name: "Архив".into(), color: "a855f7".into() },
            ],
            files: BTreeMap::new(),
        }
    }
}

impl TagStore {
    pub fn key(path: &Path) -> String {
        let s = path.to_string_lossy().replace('/', "\\");
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            path.to_string_lossy().into_owned()
        }
    }

    pub fn tags_of(&self, path: &Path) -> Vec<&TagDef> {
        let Some(ids) = self.files.get(&Self::key(path)) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| self.defs.iter().find(|d| d.id == *id))
            .collect()
    }

    pub fn has_tag(&self, path: &Path, tag_id: &str) -> bool {
        self.files
            .get(&Self::key(path))
            .is_some_and(|v| v.iter().any(|x| x == tag_id))
    }

    pub fn toggle(&mut self, path: &Path, tag_id: &str) -> bool {
        let k = Self::key(path);
        let list = self.files.entry(k.clone()).or_default();
        if let Some(pos) = list.iter().position(|x| x == tag_id) {
            list.remove(pos);
            if list.is_empty() {
                self.files.remove(&k);
            }
            false
        } else {
            list.push(tag_id.to_string());
            true
        }
    }

    /// Sort key for a path: lowest definition index of its tags (`usize::MAX` if untagged).
    pub fn sort_rank(&self, path: &Path) -> usize {
        let Some(ids) = self.files.get(&Self::key(path)) else {
            return usize::MAX;
        };
        ids.iter()
            .filter_map(|id| self.defs.iter().position(|d| d.id == *id))
            .min()
            .unwrap_or(usize::MAX)
    }

    /// Moves the tags of `from` to `to`; for a folder, every tagged path below
    /// it is re-rooted too. Returns true if anything changed.
    pub fn rename_path(&mut self, from: &Path, to: &Path) -> bool {
        let old = Self::key(from);
        let new = Self::key(to);
        if old == new {
            return false;
        }
        let sep = if cfg!(windows) { '\\' } else { '/' };
        let prefix = format!("{}{sep}", old.trim_end_matches(sep));
        let new_prefix = format!("{}{sep}", new.trim_end_matches(sep));
        let children: Vec<String> = self.files.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).map(|(k, _)| k.clone()).collect();
        let mut changed = false;
        if let Some(v) = self.files.remove(&old) {
            self.files.insert(new, v);
            changed = true;
        }
        for k in children {
            if let Some(v) = self.files.remove(&k) {
                if let Some(rest) = k.strip_prefix(&prefix) {
                    self.files.insert(format!("{new_prefix}{rest}"), v);
                    changed = true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_and_rank_tags() {
        let mut store = TagStore::default();
        let p = Path::new("/tmp/report.pdf");
        assert_eq!(store.sort_rank(p), usize::MAX);
        assert!(store.toggle(p, "green"));
        assert!(store.has_tag(p, "green"));
        assert_eq!(store.sort_rank(p), 3);
        assert!(!store.toggle(p, "green"));
        assert!(!store.has_tag(p, "green"));
    }

    #[test]
    fn rename_path_moves_file_and_folder_children() {
        let mut store = TagStore::default();
        store.toggle(Path::new("/d/a.txt"), "red");
        store.toggle(Path::new("/d/dir"), "blue");
        store.toggle(Path::new("/d/dir/x/y.txt"), "green");
        store.toggle(Path::new("/d/dir2/z.txt"), "green");
        assert!(store.rename_path(Path::new("/d/a.txt"), Path::new("/d/b.txt")));
        assert!(store.has_tag(Path::new("/d/b.txt"), "red"));
        assert!(!store.has_tag(Path::new("/d/a.txt"), "red"));
        assert!(store.rename_path(Path::new("/d/dir"), Path::new("/e/moved")));
        assert!(store.has_tag(Path::new("/e/moved"), "blue"));
        assert!(store.has_tag(Path::new("/e/moved/x/y.txt"), "green"));
        // A sibling that merely shares the name prefix is untouched.
        assert!(store.has_tag(Path::new("/d/dir2/z.txt"), "green"));
        assert!(!store.rename_path(Path::new("/nope"), Path::new("/nope2")));
    }
}
