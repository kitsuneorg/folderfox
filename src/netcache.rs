//! Offline cache of network/SMB/GVfs directory listings.
//!
//! Whenever a network folder is listed successfully, FolderFox persists a compact
//! JSON snapshot under `<cache_dir>/FolderFox/netcache/`. If the share later goes
//! offline or times out, the pane displays the last known listing with an
//! "Offline (cache)" banner and a Retry button instead of an empty error screen.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::fs::Entry;

const MAX_CACHED_FOLDERS: usize = 64;
const MAX_ENTRIES_PER_FOLDER: usize = 20_000;

#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    path: String,
    saved_unix: u64,
    entries: Vec<CachedEntry>,
    /// How many items the folder had; more than `entries` when cut. None in
    /// snapshots from before it was kept.
    #[serde(default)]
    total: Option<usize>,
}

/// A snapshot as loaded: its items, when it was taken, and how many the
/// folder had then (None: not known).
pub struct Cached {
    pub entries: Vec<Entry>,
    pub saved_unix: u64,
    pub total: Option<usize>,
}

impl Cached {
    /// The listing of the snapshot and its banner. The banner counts the
    /// entries, so it is made before they are moved out.
    pub fn into_listing(self) -> (Vec<Entry>, String) {
        let banner = self.banner();
        (self.entries, banner)
    }

    /// The banner over a folder shown from its snapshot.
    fn banner(&self) -> String {
        use crate::i18n::trf;
        let when = format_cached_at(self.saved_unix);
        match self.total {
            Some(total) if total > self.entries.len() => trf(
                "Оффлайн (кэш от {}): показано {} из {} — сетевая папка недоступна",
                &[&when, &self.entries.len(), &total],
            ),
            Some(_) => trf("Оффлайн (кэш от {}) — сетевая папка недоступна", &[&when]),
            None => trf("Оффлайн (кэш от {}, полнота неизвестна) — сетевая папка недоступна", &[&when]),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedEntry {
    name: String,
    ext: String,
    is_dir: bool,
    hidden: bool,
    size: u64,
    modified_unix: Option<u64>,
            link: bool,
    target: Option<String>,
    broken: bool,
    /// The real location of a virtual item (cloud, GVfs); entries need it to open.
    #[serde(default)]
    full: Option<String>,
}

impl CachedEntry {
    fn from_entry(e: &Entry) -> Self {
        Self {
            name: e.name.clone(),
            ext: e.ext.clone(),
            is_dir: e.is_dir,
            hidden: e.hidden,
            size: e.size,
            modified_unix: e
                .modified
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs()),
            link: e.link,
            target: e.target().map(|p| p.to_string_lossy().into_owned()),
            broken: e.broken,
            full: e.full().map(|p| p.to_string_lossy().into_owned()),
        }
    }

    fn into_entry(self) -> Entry {
        let mut entry = Entry {
            name_lower: self.name.to_lowercase(),
            name: self.name,
            ext: self.ext,
            is_dir: self.is_dir,
            hidden: self.hidden,
            system: false,
            link: self.link,
            broken: self.broken,
            encrypted: false,
            sync_state: crate::fs::CloudSyncState::None,
            size: self.size,
            modified: self
                .modified_unix
                .map(|s| UNIX_EPOCH + Duration::from_secs(s)),
            extra: None,
        };
        entry.set_target(self.target.map(PathBuf::from));
        entry.set_full(self.full.map(PathBuf::from));
        entry
    }
}

fn cache_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|d| d.join("FolderFox").join("netcache"))
}

fn path_key(path: &Path) -> String {
    let norm = normalize_key(path);
    let mut h: u64 = 0xcbf29ce484222325;
    for b in norm.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}.json")
}

fn normalize_key(path: &Path) -> String {
    let s = path.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
    if cfg!(windows) { s.to_ascii_lowercase() } else { s }
}

/// Saves a listing snapshot for a network/SMB/GVfs path.
pub fn save(dir: &Path, entries: &[Entry]) {
    let Some(root) = cache_dir() else { return };
    save_in(&root, dir, entries);
}

fn save_in(root: &Path, dir: &Path, entries: &[Entry]) {
    let _ = std::fs::create_dir_all(root);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let snap = Snapshot {
        path: normalize_key(dir),
        saved_unix: now,
        entries: entries
            .iter()
            .take(MAX_ENTRIES_PER_FOLDER)
            .map(CachedEntry::from_entry)
            .collect(),
        total: Some(entries.len()),
    };
    let file = root.join(path_key(dir));
    let _ = crate::util::write_json_atomic(&file, &snap, false);
    evict_old(root);
}

/// Loads the last known offline snapshot for `dir`.
pub fn load(dir: &Path) -> Option<Cached> {
    let root = cache_dir()?;
    load_from(&root, dir)
}

fn load_from(root: &Path, dir: &Path) -> Option<Cached> {
    let file = root.join(path_key(dir));
    let text = std::fs::read_to_string(file).ok()?;
    let snap: Snapshot = serde_json::from_str(&text).ok()?;
    if snap.path != normalize_key(dir) {
        return None;
    }
    let entries = snap.entries.into_iter().map(CachedEntry::into_entry).collect();
    Some(Cached { entries, saved_unix: snap.saved_unix, total: snap.total })
}

fn evict_old(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let mut files: Vec<(PathBuf, SystemTime)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                return None;
            }
            let mtime = e.metadata().ok()?.modified().ok().unwrap_or(UNIX_EPOCH);
            Some((p, mtime))
        })
        .collect();
    if files.len() <= MAX_CACHED_FOLDERS {
        return;
    }
    files.sort_by_key(|(_, t)| *t);
    let excess = files.len() - MAX_CACHED_FOLDERS;
    for (p, _) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

/// Formats a Unix timestamp into a local human-readable date & time.
pub fn format_cached_at(unix_secs: u64) -> String {
    let t = UNIX_EPOCH + Duration::from_secs(unix_secs);
    crate::fs::format_time(Some(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(name: &str, is_dir: bool, size: u64) -> Entry {
        Entry {
            name: name.into(),
            name_lower: name.to_lowercase(),
            ext: if is_dir { String::new() } else { "txt".into() },
            is_dir,
            hidden: false,
            system: false,
            link: false,
            broken: false,
            encrypted: false,
            sync_state: crate::fs::CloudSyncState::None,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            extra: None,
        }
    }

    #[test]
    fn roundtrip_save_and_load_offline_snapshot() {
        let tmp = std::env::temp_dir().join(format!("folderfox-netcache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let share = Path::new(r"\\nas.local\media\movies");
        let items = vec![
            sample_entry("2026", true, 0),
            sample_entry("readme.txt", false, 1234),
        ];
        save_in(&tmp, share, &items);
        let got = load_from(&tmp, share).expect("snapshot should load");
        let (loaded, saved_at) = (&got.entries, got.saved_unix);
        assert!(saved_at > 0);
        assert_eq!(got.total, Some(2));
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "2026");
        assert!(loaded[0].is_dir);
        assert_eq!(loaded[1].name, "readme.txt");
        assert_eq!(loaded[1].size, 1234);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_cut_snapshot_says_how_much_it_shows() {
        let tmp = std::env::temp_dir().join(format!("folderfox-netcache-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let share = Path::new(r"\\nas.local\big");
        for (n, cut) in [(MAX_ENTRIES_PER_FOLDER - 1, false), (MAX_ENTRIES_PER_FOLDER, false), (MAX_ENTRIES_PER_FOLDER + 1, true)] {
            let items: Vec<Entry> = (0..n).map(|i| sample_entry(&format!("f{i}"), false, 1)).collect();
            save_in(&tmp, share, &items);
            let got = load_from(&tmp, share).unwrap();
            assert_eq!(got.entries.len(), n.min(MAX_ENTRIES_PER_FOLDER));
            assert_eq!(got.total, Some(n));
            let (entries, banner) = got.into_listing();
            assert_eq!(entries.len(), n.min(MAX_ENTRIES_PER_FOLDER));
            assert_eq!(banner.contains(&n.to_string()), cut, "{banner}");
            // The shown number is that of the snapshot, never 0.
            if cut {
                assert!(banner.contains(&format!("{MAX_ENTRIES_PER_FOLDER} ")), "{banner}");
            }
        }
        // A snapshot from before: completeness unknown.
        let file = tmp.join(path_key(share));
        let mut snap: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        snap.as_object_mut().unwrap().remove("total");
        std::fs::write(&file, snap.to_string()).unwrap();
        let old = load_from(&tmp, share).unwrap();
        assert_eq!(old.total, None);
        let (entries, banner) = old.into_listing();
        assert_eq!(entries.len(), MAX_ENTRIES_PER_FOLDER);
        assert!(banner.contains("полнота неизвестна") || banner.contains("unknown"), "{banner}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
