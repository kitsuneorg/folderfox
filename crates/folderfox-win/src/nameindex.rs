//! Compact Structure-of-Arrays (SoA) in-memory name index with string interning,
//! unprivileged USN journal catch-up, and explicit memory cap / idle unloading.
//!
//! Layout: 9 bytes per entry (`parent: u32`, `name_id: u32`, `flags: u8`) +
//! deduplicated UTF-8 name pool. A drive with millions of files fits in tens of
//! megabytes, and `clear()` releases all allocations immediately when entering
//! idle background tray mode.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::usn::{self, JournalPos};

const FLAG_DIR: u8 = 1;
const FLAG_REMOVED: u8 = 128;

#[derive(Default)]
struct NamePool {
    bytes: Vec<u8>,
    offsets: Vec<u32>,
    lookup: HashMap<u64, Vec<u32>>,
}

impl NamePool {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            offsets: vec![0],
            lookup: HashMap::new(),
        }
    }

    fn intern(&mut self, name: &str) -> u32 {
        let raw = name.as_bytes();
        let h = fnv1a(raw);
        if let Some(bucket) = self.lookup.get(&h) {
            for &id in bucket {
                if self.get(id) == raw {
                    return id;
                }
            }
        }
        let id = (self.offsets.len() - 1) as u32;
        self.bytes.extend_from_slice(raw);
        self.offsets.push(self.bytes.len() as u32);
        self.lookup.entry(h).or_default().push(id);
        id
    }

    fn get(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.bytes[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    fn memory_bytes(&self) -> usize {
        self.bytes.capacity() + self.offsets.capacity() * 4 + self.lookup.capacity() * 32
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Compact SoA index for a single volume root.
pub struct SoaIndex {
    pub root: PathBuf,
    parent: Vec<u32>,
    name_id: Vec<u32>,
    flags: Vec<u8>,
    names: NamePool,
    /// NTFS FRN -> node id for O(1) USN journal catch-up.
    frn_to_dir: HashMap<u64, u32>,
    pub journal: Option<JournalPos>,
}

impl SoaIndex {
    /// Builds an index for `root`, stopping early if memory exceeds `max_ram_bytes`.
    pub fn build(root: PathBuf, skip_names: &[&str], max_ram_bytes: usize) -> Self {
        let journal = usn::query(&root);
        let mut idx = Self {
            root: root.clone(),
            parent: vec![0],
            name_id: vec![0],
            flags: vec![FLAG_DIR],
            names: NamePool::new(),
            frn_to_dir: HashMap::new(),
            journal,
        };
        idx.names.intern("");
        if let Some(fid) = usn::file_id(&root) {
            idx.frn_to_dir.insert(fid, 0);
        }

        let mut stack: Vec<(u32, PathBuf)> = vec![(0, root)];
        while let Some((dir_id, dir_path)) = stack.pop() {
            if idx.memory_bytes() >= max_ram_bytes {
                break;
            }
            let Ok(rd) = std::fs::read_dir(&dir_path) else {
                continue;
            };
            for entry in rd.flatten() {
                let fname = entry.file_name();
                let Some(name) = fname.to_str() else { continue };
                if skip_names.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                    continue;
                }
                let ft = match entry.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if ft.is_symlink() {
                    continue;
                }
                let is_dir = ft.is_dir();
                let nid = idx.names.intern(name);
                let node_id = idx.parent.len() as u32;
                idx.parent.push(dir_id);
                idx.name_id.push(nid);
                idx.flags.push(if is_dir { FLAG_DIR } else { 0 });
                if is_dir {
                    let full = dir_path.join(name);
                    if let Some(fid) = usn::file_id(&full) {
                        idx.frn_to_dir.insert(fid, node_id);
                    }
                    stack.push((node_id, full));
                }
            }
        }
        idx.shrink_to_fit();
        idx
    }

    /// Catches up changes via unprivileged USN journal without re-walking the drive.
    /// Returns `Ok(refreshed_dirs)` or `Err(())` if a full rebuild is required.
    #[allow(clippy::result_unit_err)]
    pub fn catch_up_usn(&mut self, max_changed: usize) -> Result<usize, ()> {
        let Some(pos) = self.journal else {
            return Err(());
        };
        let (changed_frns, next) =
            usn::changed_folders(&self.root, pos.id, pos.next, max_changed).map_err(|_| ())?;
        let mut refreshed = 0usize;
        for frn in changed_frns {
            let Some(&dir_id) = self.frn_to_dir.get(&frn) else {
                continue;
            };
            if self.flags[dir_id as usize] & FLAG_REMOVED != 0 {
                continue;
            }
            let dir_path = self.reconstruct_path(dir_id);
            self.refresh_dir(dir_id, &dir_path);
            refreshed += 1;
        }
        self.journal = Some(JournalPos { next, ..pos });
        Ok(refreshed)
    }

    fn refresh_dir(&mut self, dir_id: u32, dir_path: &Path) {
        // Match current entries against the live direct children: an existing
        // folder keeps its node id, so its already-indexed grandchildren stay
        // reachable instead of becoming orphaned under a duplicate node.
        let mut existing: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
        for i in 1..self.parent.len() {
            if self.parent[i] == dir_id && self.flags[i] & FLAG_REMOVED == 0 {
                if let Ok(name) = std::str::from_utf8(self.names.get(self.name_id[i])) {
                    existing.entry(name.to_lowercase()).or_default().push((i as u32, self.name_id[i]));
                } else {
                    self.flags[i] |= FLAG_REMOVED;
                }
            }
        }
        let Ok(rd) = std::fs::read_dir(dir_path) else {
            for nodes in existing.into_values() {
                for (node_id, _) in nodes {
                    self.flags[node_id as usize] |= FLAG_REMOVED;
                }
            }
            return;
        };
        for entry in rd.flatten() {
            let fname = entry.file_name();
            let Some(name) = fname.to_str() else { continue };
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink());
            let key = name.to_lowercase();
            let reused = existing.get_mut(&key).and_then(|v| (!v.is_empty()).then(|| v.remove(0)));
            if let Some((node_id, old_name_id)) = reused {
                let idx = node_id as usize;
                let was_dir = self.flags[idx] & FLAG_DIR != 0;
                if is_dir {
                    self.flags[idx] |= FLAG_DIR;
                } else {
                    self.flags[idx] &= !FLAG_DIR;
                }
                if was_dir && !is_dir {
                    // A folder replaced by a file: hide its former children too.
                    for j in 1..self.parent.len() {
                        if self.parent[j] == node_id && self.flags[j] & FLAG_REMOVED == 0 {
                            self.flags[j] |= FLAG_REMOVED;
                        }
                    }
                }
                let nid = self.names.intern(name);
                if nid != old_name_id {
                    self.name_id[idx] = nid;
                }
                if is_dir
                    && let Some(fid) = usn::file_id(&dir_path.join(name))
                {
                    self.frn_to_dir.insert(fid, node_id);
                }
            } else {
                let nid = self.names.intern(name);
                let node_id = self.parent.len() as u32;
                self.parent.push(dir_id);
                self.name_id.push(nid);
                self.flags.push(if is_dir { FLAG_DIR } else { 0 });
                if is_dir
                    && let Some(fid) = usn::file_id(&dir_path.join(name))
                {
                    self.frn_to_dir.insert(fid, node_id);
                }
            }
        }
        for nodes in existing.into_values() {
            for (node_id, _) in nodes {
                self.flags[node_id as usize] |= FLAG_REMOVED;
            }
        }
    }

    /// Searches all unique names once (case-insensitive substring), then collects matching paths.
    pub fn search(&self, query: &str, limit: usize) -> Vec<(PathBuf, bool)> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut matched_names = vec![false; self.names.len()];
        for (nid, matched) in matched_names.iter_mut().enumerate().skip(1) {
            if let Ok(s) = std::str::from_utf8(self.names.get(nid as u32))
                && s.to_lowercase().contains(&q)
            {
                *matched = true;
            }
        }
        let mut out = Vec::new();
        for i in 1..self.parent.len() {
            if self.flags[i] & FLAG_REMOVED != 0 {
                continue;
            }
            if matched_names[self.name_id[i] as usize] && !self.ancestor_removed(i as u32) {
                let is_dir = self.flags[i] & FLAG_DIR != 0;
                out.push((self.reconstruct_path(i as u32), is_dir));
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    fn ancestor_removed(&self, mut id: u32) -> bool {
        let mut guard = 0;
        while id != 0 && guard < 128 {
            if self.flags[id as usize] & FLAG_REMOVED != 0 {
                return true;
            }
            id = self.parent[id as usize];
            guard += 1;
        }
        false
    }

    pub fn reconstruct_path(&self, mut id: u32) -> PathBuf {
        let mut parts: Vec<&str> = Vec::new();
        let mut guard = 0;
        while id != 0 && guard < 128 {
            if let Ok(s) = std::str::from_utf8(self.names.get(self.name_id[id as usize])) {
                parts.push(s);
            }
            id = self.parent[id as usize];
            guard += 1;
        }
        let mut p = self.root.clone();
        for part in parts.into_iter().rev() {
            p.push(part);
        }
        p
    }

    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.len() <= 1
    }

    pub fn memory_bytes(&self) -> usize {
        self.parent.capacity() * 4
            + self.name_id.capacity() * 4
            + self.flags.capacity()
            + self.names.memory_bytes()
            + self.frn_to_dir.capacity() * 24
    }

    fn shrink_to_fit(&mut self) {
        self.parent.shrink_to_fit();
        self.name_id.shrink_to_fit();
        self.flags.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soa_index_builds_searches_and_catches_up_via_usn() {
        let dir = std::env::temp_dir().join(format!("folderfox-soa-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/hello_world.txt"), b"1").unwrap();

        let mut idx = SoaIndex::build(dir.clone(), &[], 32 << 20);
        let hits = idx.search("hello_world", 10);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0.ends_with("hello_world.txt"));

        // Add a new file and verify USN catch-up finds it without re-walking.
        std::fs::write(dir.join("sub/brand_new.rs"), b"2").unwrap();
        if idx.catch_up_usn(10_000).is_ok() {
            let hits2 = idx.search("brand_new", 10);
            assert_eq!(hits2.len(), 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_dir_keeps_existing_subdirectory_nodes() {
        let dir = std::env::temp_dir().join(format!("folderfox-soa-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/grandchild.txt"), b"1").unwrap();
        let mut idx = SoaIndex::build(dir.clone(), &[], 32 << 20);
        let before = idx.len();
        assert_eq!(idx.search("grandchild", 10).len(), 1);

        std::fs::write(dir.join("new.txt"), b"2").unwrap();
        idx.refresh_dir(0, &dir);
        let hits = idx.search("grandchild", 10);
        assert_eq!(hits.len(), 1, "grandchild under the reused sub folder must stay searchable");
        assert!(hits[0].0.ends_with(Path::new("sub").join("grandchild.txt")));
        assert_eq!(idx.search("new.txt", 10).len(), 1);
        assert_eq!(idx.len(), before + 1, "existing folder must not be duplicated");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
