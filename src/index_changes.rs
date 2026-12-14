//! What changed on disk since `index.bin` was built, kept per folder.
//!
//! The index on disk is a snapshot. Instead of patching it, FolderFox keeps
//! the current listing of every folder known to have changed since then
//! (created, deleted or renamed entries inside it). A search reads the
//! snapshot and then:
//! - drops a hit when one of its folders is gone or no longer lists it;
//! - adds the entries of the changed folders that match.
//!
//! Only changed folders take memory, so the layer stays small; it is saved
//! next to the index and survives restarts. Sources of "this folder
//! changed": the live watcher while FolderFox runs, the NTFS USN journal
//! (Windows) and a folder mtime sweep (Linux) for what happened while it
//! was closed. A new or moved-in folder is listed with everything inside it,
//! since the snapshot does not know its contents.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Folders listed above this many entries in total: the layer gives up and
/// asks for a full rebuild instead.
pub const MAX_ENTRIES: usize = 300_000;

/// Comparison key of a path or name: case-insensitive on Windows, where
/// `/` and `\` are the same separator.
pub fn key(s: &str) -> String {
    let t = s.trim_end_matches(['/', '\\']);
    if cfg!(windows) { t.replace('/', "\\").to_lowercase() } else { t.to_string() }
}

fn path_key(p: &Path) -> String {
    key(&p.to_string_lossy())
}

/// One entry of a changed folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Child {
    pub name: String,
    pub is_dir: bool,
}

/// `DirState::mtime` of a folder that is gone (what the sweep reads for a
/// missing folder, so it is not listed again every time).
pub const GONE: i64 = -1;

/// The current state of a changed folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DirState {
    pub path: PathBuf,
    /// Modification time when listed (seconds since the epoch, `GONE` when gone).
    pub mtime: i64,
    /// Entries sorted by `key(name)`; `None` when the folder is gone.
    pub children: Option<Vec<Child>>,
}

impl DirState {
    fn has_child(&self, name: &str) -> bool {
        let Some(list) = &self.children else { return false };
        let k = key(name);
        list.binary_search_by(|c| key(&c.name).cmp(&k)).is_ok()
    }
}

/// Lists a folder: `None` when it does not exist (or is not a folder).
#[cfg(test)]
pub type Lister<'a> = dyn Fn(&Path) -> Option<(i64, Vec<Child>)> + 'a;

#[derive(Default, Serialize, Deserialize)]
pub struct Changes {
    /// Build time (seconds) of the index this layer belongs to.
    pub built: u64,
    pub dirs: HashMap<String, DirState>,
    /// NTFS journal positions by volume root (`C:\`): id and next USN.
    #[serde(default)]
    pub journals: HashMap<String, (u64, i64)>,
    /// Entries listed in all folders (kept for the size limit).
    #[serde(default)]
    entries: usize,
    /// Too much changed: a full rebuild is due.
    #[serde(default)]
    pub overflow: bool,
    #[serde(skip)]
    pub dirty: bool,
}

impl Changes {
    pub fn new(built: u64) -> Self {
        Self { built, ..Self::default() }
    }

    pub fn len(&self) -> usize {
        self.dirs.len()
    }

    /// Lists `dir` again and records it. A child folder that is new for this
    /// layer (`base_dirs` = child folders the snapshot has, asked only when
    /// the folder had no state yet) is listed with all its contents.
    /// `skip` leaves folders out (excluded or pruned ones).
    /// Snapshot of known child directory names currently in the layer for `dir`.
    pub fn known_child_dirs(&self, dir: &Path) -> Option<HashSet<String>> {
        let k = path_key(dir);
        self.dirs
            .get(&k)
            .map(|st| st.children.iter().flatten().filter(|c| c.is_dir).map(|c| key(&c.name)).collect())
    }

    /// Applies pre-listed directory states computed outside the lock.
    pub fn apply_states(&mut self, states: Vec<(String, PathBuf, i64, Option<Vec<Child>>)>) {
        for (k, path, mtime, children) in states {
            if self.overflow {
                return;
            }
            if self.dirs.get(&k).is_some_and(|st| st.mtime == mtime && st.children == children) {
                continue;
            }
            let old = self.dirs.get(&k).and_then(|s| s.children.as_ref()).map_or(0, Vec::len);
            let new = children.as_ref().map_or(0, Vec::len);
            self.entries = (self.entries + new).saturating_sub(old);
            self.dirs.insert(k, DirState { path, mtime, children });
            self.dirty = true;
            if self.entries > MAX_ENTRIES {
                self.overflow = true;
                return;
            }
        }
    }

    #[cfg(test)]
    pub fn refresh(
        &mut self,
        dir: &Path,
        list: &Lister,
        base_dirs: &dyn Fn(&Path) -> HashSet<String>,
        skip: &dyn Fn(&Path) -> bool,
    ) {
        let mut stack = vec![(dir.to_path_buf(), true)];
        while let Some((d, check_base)) = stack.pop() {
            if self.overflow {
                return;
            }
            if skip(&d) {
                continue;
            }
            let k = path_key(&d);
            let known: HashSet<String> = match self.dirs.get(&k) {
                Some(st) => st.children.iter().flatten().filter(|c| c.is_dir).map(|c| key(&c.name)).collect(),
                None if check_base => base_dirs(&d),
                // A folder found new: nothing of it is in the snapshot.
                None => HashSet::new(),
            };
            let old = self.dirs.get(&k).and_then(|s| s.children.as_ref()).map_or(0, Vec::len);
            let (mtime, children) = match list(&d) {
                Some((m, mut ch)) => {
                    // Excluded and system entries stay out, as in the snapshot.
                    ch.retain(|c| !skip(&d.join(&c.name)));
                    ch.sort_by_key(|c| key(&c.name));
                    (m, Some(ch))
                }
                None => (GONE, None),
            };
            if let Some(ch) = &children {
                for c in ch.iter().filter(|c| c.is_dir && !known.contains(&key(&c.name))) {
                    stack.push((d.join(&c.name), false));
                }
            }
            if self.dirs.get(&k).is_some_and(|st| st.mtime == mtime && st.children == children) {
                continue;
            }
            let new = children.as_ref().map_or(0, Vec::len);
            self.entries = (self.entries + new).saturating_sub(old);
            self.dirs.insert(k, DirState { path: d, mtime, children });
            self.dirty = true;
            if self.entries > MAX_ENTRIES {
                self.overflow = true;
            }
        }
    }

    /// Whether `path` (a hit from the snapshot) still exists as far as the
    /// changed folders tell.
    pub fn visible(&self, path: &Path) -> bool {
        if self.dirs.is_empty() {
            return true;
        }
        if self.dirs.get(&path_key(path)).is_some_and(|s| s.children.is_none()) {
            return false;
        }
        let mut child = path;
        while let Some(parent) = child.parent() {
            if let Some(st) = self.dirs.get(&path_key(parent)) {
                let Some(name) = child.file_name() else { return true };
                if !st.has_child(&name.to_string_lossy()) {
                    return false;
                }
            }
            child = parent;
        }
        true
    }

    /// Entries of the changed folders that are still visible.
    pub fn entries(&self) -> impl Iterator<Item = (PathBuf, bool)> + '_ {
        self.dirs
            .values()
            .filter(move |st| self.visible(&st.path))
            .flat_map(|st| st.children.iter().flatten().map(move |c| (st.path.join(&c.name), c.is_dir)))
    }

    /// Entries listed in all changed folders.
    pub fn entry_count(&self) -> usize {
        self.entries
    }

    /// Drops the folders at or under `dir` (they were scanned into the snapshot).
    pub fn forget_under(&mut self, dir: &Path) {
        let before = self.dirs.len();
        self.dirs.retain(|_, st| !crate::util::path_starts_with(&st.path, dir));
        if self.dirs.len() != before {
            self.entries = self.dirs.values().map(|s| s.children.as_ref().map_or(0, Vec::len)).sum();
            self.dirty = true;
        }
    }
}

/// Lists `dir` from the file system (names that are not UTF-8 are skipped,
/// as in the index).
pub fn list_fs(dir: &Path) -> Option<(i64, Vec<Child>)> {
    let meta = std::fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        out.push(Child { name, is_dir });
    }
    Some((mtime_secs(&meta), out))
}

pub fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn new_deleted_and_renamed_entries() {
        let root = tmp("basic");
        std::fs::create_dir_all(root.join("old/inner")).unwrap();
        std::fs::write(root.join("old/inner/a.txt"), b"").unwrap();
        std::fs::write(root.join("gone.txt"), b"").unwrap();
        // The snapshot has `old` (with its contents) and `gone.txt`.
        let r2 = root.clone();
        let base = move |d: &Path| -> HashSet<String> {
            if d == r2 { [key("old")].into() } else { HashSet::new() }
        };
        let mut ch = Changes::new(1);
        assert!(ch.visible(&root.join("gone.txt")));

        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::rename(root.join("old"), root.join("new")).unwrap();
        std::fs::create_dir_all(root.join("fresh/deep")).unwrap();
        std::fs::write(root.join("fresh/deep/b.txt"), b"").unwrap();
        ch.refresh(&root, &list_fs, &base, &|_| false);

        assert!(!ch.visible(&root.join("gone.txt")));
        assert!(!ch.visible(&root.join("old/inner/a.txt")));
        let all: Vec<PathBuf> = ch.entries().map(|e| e.0).collect();
        // The renamed folder and the new one are listed with their contents.
        assert!(all.contains(&root.join("new/inner/a.txt")));
        assert!(all.contains(&root.join("fresh/deep/b.txt")));
        assert!(!all.contains(&root.join("gone.txt")));

        // A folder deleted afterwards hides what was listed inside it.
        std::fs::remove_dir_all(root.join("fresh")).unwrap();
        ch.refresh(&root, &list_fs, &base, &|_| false);
        let all: Vec<PathBuf> = ch.entries().map(|e| e.0).collect();
        assert!(!all.contains(&root.join("fresh/deep/b.txt")));
        assert!(!ch.visible(&root.join("fresh/deep/b.txt")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn known_folders_are_not_relisted() {
        let root = tmp("known");
        std::fs::create_dir_all(root.join("big/x")).unwrap();
        let r2 = root.clone();
        let base = move |d: &Path| -> HashSet<String> {
            if d == r2 { [key("big")].into() } else { HashSet::new() }
        };
        let mut ch = Changes::new(1);
        std::fs::write(root.join("note.txt"), b"").unwrap();
        ch.refresh(&root, &list_fs, &base, &|_| false);
        // Only the root itself: `big` is in the snapshot already.
        assert_eq!(ch.len(), 1);
        assert!(ch.visible(&root.join("big/x")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skipped_children_stay_out_and_same_listing_is_not_dirty() {
        let root = tmp("skip");
        std::fs::create_dir_all(root.join("excluded")).unwrap();
        std::fs::write(root.join("a.txt"), b"").unwrap();
        let ex = root.join("excluded");
        let skip = move |p: &Path| p == ex;
        let mut ch = Changes::new(1);
        ch.refresh(&root, &list_fs, &|_| HashSet::new(), &skip);
        let all: Vec<PathBuf> = ch.entries().map(|e| e.0).collect();
        assert!(all.contains(&root.join("a.txt")));
        assert!(!all.contains(&root.join("excluded")));
        ch.dirty = false;
        ch.refresh(&root, &list_fs, &|_| HashSet::new(), &skip);
        assert!(!ch.dirty, "nothing changed, nothing to save");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn survives_a_round_trip() {
        let mut ch = Changes::new(7);
        ch.dirs.insert(
            key("/a"),
            DirState { path: "/a".into(), mtime: 3, children: Some(vec![Child { name: "b".into(), is_dir: false }]) },
        );
        ch.journals.insert("C:\\".into(), (1, 2));
        let text = serde_json::to_string(&ch).unwrap();
        let back: Changes = serde_json::from_str(&text).unwrap();
        assert_eq!(back.built, 7);
        assert!(!back.visible(Path::new("/a/c")));
        assert!(back.visible(Path::new("/a/b")));
        assert_eq!(back.journals["C:\\"], (1, 2));
    }
}
