//! Per-volume / removable-drive persistent file index.
//!
//! Each indexed volume is saved atomically as `volumes/<safe_id>.json` under a
//! caller-chosen base directory, alongside a lightweight `manifest.json` index
//! for fast listing. Entries store folded names so searches across online and
//! offline drives reuse `crate::fold` without re-folding on every query.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fold::{flip_en_ru_layout, fold_for_search};

const STORE_VERSION: u32 = 1;
const VOLUMES_DIR: &str = "volumes";
const MANIFEST_FILE: &str = "manifest.json";
const MAX_VOLUME_FILE_BYTES: u64 = 128 << 20;
const MAX_MANIFEST_BYTES: u64 = 16 << 20;

/// Metadata describing an indexed volume or removable drive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMeta {
    pub id: String,
    pub label: String,
    pub mount_root: PathBuf,
    pub last_indexed_unix: u64,
    pub entry_count: usize,
}

/// Whether a volume's recorded `mount_root` is currently accessible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeStatus {
    Online,
    Offline,
}

/// Search hit returned from a per-volume index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeHit {
    pub volume_id: String,
    pub volume_label: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub status: VolumeStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredVolume {
    version: u32,
    meta: VolumeMeta,
    entries: Vec<StoredEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredEntry {
    /// Forward-slash relative path under `meta.mount_root`.
    rel_path: String,
    folded_name: String,
    is_dir: bool,
    size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    volumes: Vec<VolumeMeta>,
}

fn volumes_dir(base_dir: &Path) -> PathBuf {
    base_dir.join(VOLUMES_DIR)
}

fn manifest_path(base_dir: &Path) -> PathBuf {
    base_dir.join(MANIFEST_FILE)
}

fn volume_path(base_dir: &Path, volume_id: &str) -> PathBuf {
    volumes_dir(base_dir).join(format!("{}.json", safe_volume_id(volume_id)))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Converts an arbitrary volume identifier into a filesystem-safe filename stem.
///
/// Whenever characters are sanitized or truncated, a 64-bit FNV-1a suffix is
/// appended so distinct raw IDs (such as `E:\` and `E:/`) do not collide.
pub(crate) fn safe_volume_id(id: &str) -> String {
    const MAX_STEM_LEN: usize = 64;
    let mut sanitized = String::with_capacity(id.len().min(MAX_STEM_LEN));
    let mut altered = false;

    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            if sanitized.len() < MAX_STEM_LEN {
                sanitized.push(ch);
            } else {
                altered = true;
            }
        } else {
            altered = true;
            if sanitized.len() < MAX_STEM_LEN && !sanitized.ends_with('_') {
                sanitized.push('_');
            }
        }
    }

    let trimmed = sanitized.trim_matches('_');
    if trimmed.len() != sanitized.len() {
        altered = true;
    }

    if trimmed.is_empty() {
        format!("vol-{:016x}", fnv1a_64(id.as_bytes()))
    } else if altered {
        format!("{trimmed}-{:016x}", fnv1a_64(id.as_bytes()))
    } else {
        trimmed.to_string()
    }
}

fn read_json_bounded<T: serde::de::DeserializeOwned>(path: &Path, max_bytes: u64) -> io::Result<T> {
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("volume index file exceeds {max_bytes} bytes"),
        ));
    }
    serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    crate::util::write_bytes_atomic(path, &bytes, false)
}

fn path_to_rel_string(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut out = String::new();
    for comp in rel.components() {
        if let std::path::Component::Normal(part) = comp {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(&part.to_string_lossy());
        }
    }
    (!out.is_empty()).then_some(out)
}

fn join_rel(mount_root: &Path, rel_path: &str) -> PathBuf {
    let mut out = mount_root.to_path_buf();
    for comp in Path::new(rel_path).components() {
        if let std::path::Component::Normal(c) = comp {
            out.push(c);
        }
    }
    out
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        return meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(unix)]
fn dir_identity(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

fn collect_entries(root: &Path, max_entries: usize) -> io::Result<Vec<StoredEntry>> {
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "volume index root is not a directory",
        ));
    }
    if max_entries == 0 {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut seen_dirs: HashSet<(u64, u64)> = HashSet::new();
    if let Some(id) = dir_identity(&root_meta) {
        seen_dirs.insert(id);
    }

    'walk: while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd {
            if entries.len() >= max_entries {
                break 'walk;
            }
            let Ok(entry) = item else {
                continue;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            let is_dir = meta.is_dir();
            if is_dir {
                if let Some(id) = dir_identity(&meta)
                    && !seen_dirs.insert(id)
                {
                    continue;
                }
            }
            let Some(rel_path) = path_to_rel_string(root, &path) else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let folded_name = fold_for_search(&name);
            let size = if is_dir { 0 } else { meta.len() };
            entries.push(StoredEntry {
                rel_path,
                folded_name,
                is_dir,
                size,
            });
            if is_dir {
                stack.push(path);
            }
        }
    }

    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(entries)
}

fn scan_volume_metas(base_dir: &Path) -> io::Result<Vec<VolumeMeta>> {
    let dir = volumes_dir(base_dir);
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let mut metas = Vec::new();
    for item in rd {
        let Ok(entry) = item else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match read_json_bounded::<StoredVolume>(&path, MAX_VOLUME_FILE_BYTES) {
            Ok(vol) => metas.push(vol.meta),
            Err(e) => {
                crate::debug_log!("removable volume index read failed {}: {e}", path.display());
            }
        }
    }
    metas.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(metas)
}

fn save_manifest(base_dir: &Path, volumes: Vec<VolumeMeta>) -> io::Result<()> {
    let manifest = Manifest {
        version: STORE_VERSION,
        volumes,
    };
    write_json_atomic(&manifest_path(base_dir), &manifest)
}

/// Walks `root`, builds a folded snapshot, and stores it atomically under `base_dir`.
///
/// Symlinks, Windows reparse points, and directory loops (by `(dev, ino)` on
/// Unix) are skipped. Returns the persisted [`VolumeMeta`] with updated
/// `entry_count`.
pub fn index_volume(
    base_dir: &Path,
    mut meta: VolumeMeta,
    root: &Path,
    max_entries: usize,
) -> io::Result<VolumeMeta> {
    let entries = collect_entries(root, max_entries)?;
    meta.entry_count = entries.len();

    let vol = StoredVolume {
        version: STORE_VERSION,
        meta: meta.clone(),
        entries,
    };
    write_json_atomic(&volume_path(base_dir, &meta.id), &vol)?;

    let mut metas = list_volumes(base_dir)?;
    if let Some(slot) = metas.iter_mut().find(|m| m.id == meta.id) {
        *slot = meta.clone();
    } else {
        metas.push(meta.clone());
    }
    metas.sort_by(|a, b| a.id.cmp(&b.id));
    save_manifest(base_dir, metas)?;

    Ok(meta)
}

/// Lists metadata for all persisted volumes under `base_dir`.
pub fn list_volumes(base_dir: &Path) -> io::Result<Vec<VolumeMeta>> {
    let mp = manifest_path(base_dir);
    if mp.exists() {
        match read_json_bounded::<Manifest>(&mp, MAX_MANIFEST_BYTES) {
            Ok(m) if m.version == STORE_VERSION => return Ok(m.volumes),
            Ok(_) | Err(_) => {
                crate::debug_log!("removable volume manifest invalid, rescanning volumes dir");
            }
        }
    }
    scan_volume_metas(base_dir)
}

/// Removes the persisted index for `volume_id`, returning `true` if a file existed.
pub fn remove_volume(base_dir: &Path, volume_id: &str) -> io::Result<bool> {
    let path = volume_path(base_dir, volume_id);
    let removed = match fs::remove_file(&path) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };

    let mut metas = list_volumes(base_dir)?;
    let before = metas.len();
    metas.retain(|m| m.id != volume_id);
    let manifest_changed = metas.len() != before;
    if (removed || manifest_changed) && base_dir.exists() {
        save_manifest(base_dir, metas)?;
    }

    Ok(removed || manifest_changed)
}

/// Searches all persisted volume indices under `base_dir` for `query`.
///
/// Uses diacritic/case folding and EN<->RU keyboard layout fallback via
/// `crate::fold`. Each hit is tagged [`VolumeStatus::Online`] if its recorded
/// `mount_root` currently exists, or [`VolumeStatus::Offline`] otherwise.
pub fn search_volumes(
    base_dir: &Path,
    query: &str,
    limit: usize,
) -> io::Result<Vec<VolumeHit>> {
    let query = query.trim();
    if query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }

    let needle = fold_for_search(query);
    let needle_terms: Vec<&str> = needle.split_whitespace().collect();
    if needle_terms.is_empty() {
        return Ok(Vec::new());
    }
    let alt = flip_en_ru_layout(query)
        .map(|flipped| fold_for_search(&flipped))
        .filter(|flipped| flipped != &needle);
    let alt_terms: Option<Vec<&str>> = alt
        .as_deref()
        .map(|a| a.split_whitespace().collect::<Vec<_>>())
        .filter(|v| !v.is_empty());

    let dir = volumes_dir(base_dir);
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let mut files: Vec<PathBuf> = rd
        .filter_map(|item| item.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();

    let mut hits = Vec::new();
    for path in files {
        if hits.len() >= limit {
            break;
        }
        let vol = match read_json_bounded::<StoredVolume>(&path, MAX_VOLUME_FILE_BYTES) {
            Ok(vol) => vol,
            Err(e) => {
                crate::debug_log!("removable volume search skipped {}: {e}", path.display());
                continue;
            }
        };
        let status = if vol.meta.mount_root.exists() {
            VolumeStatus::Online
        } else {
            VolumeStatus::Offline
        };
        for entry in vol.entries {
            let matched = needle_terms.iter().all(|t| entry.folded_name.contains(t))
                || alt_terms
                    .as_ref()
                    .is_some_and(|terms| terms.iter().all(|t| entry.folded_name.contains(t)));
            if !matched {
                continue;
            }
            hits.push(VolumeHit {
                volume_id: vol.meta.id.clone(),
                volume_label: vol.meta.label.clone(),
                path: join_rel(&vol.meta.mount_root, &entry.rel_path),
                is_dir: entry.is_dir,
                size: entry.size,
                status,
            });
            if hits.len() >= limit {
                break;
            }
        }
    }

    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("create temp dir")
    }

    #[test]
    fn safe_volume_id_sanitizes_and_avoids_collisions() {
        assert_eq!(safe_volume_id("backup-drive_01"), "backup-drive_01");
        let a = safe_volume_id("E:\\");
        let b = safe_volume_id("E:/");
        assert_ne!(a, b);
        assert!(!a.contains('\\') && !a.contains(':') && !a.contains('/'));
        assert!(!b.contains('\\') && !b.contains(':') && !b.contains('/'));
        let traversal = safe_volume_id("../etc/passwd");
        assert!(!traversal.contains("..") && !traversal.contains('/'));
        assert!(safe_volume_id("///").starts_with("vol-"));
    }

    #[test]
    fn index_list_search_and_remove_round_trip() {
        let store = temp_dir();
        let drive = temp_dir();
        fs::create_dir_all(drive.path().join("docs")).unwrap();
        fs::write(drive.path().join("docs/Café-Résumé.txt"), b"hello").unwrap();
        fs::write(drive.path().join("Отчёт-2026.pdf"), b"0123456789").unwrap();

        let meta = VolumeMeta {
            id: "usb-main".to_string(),
            label: "USB Main".to_string(),
            mount_root: drive.path().to_path_buf(),
            last_indexed_unix: 1_700_000_000,
            entry_count: 0,
        };
        let saved = index_volume(store.path(), meta, drive.path(), 1000).unwrap();
        assert_eq!(saved.entry_count, 3);

        let listed = list_volumes(store.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "usb-main");
        assert_eq!(listed[0].entry_count, 3);

        // Diacritic-insensitive search
        let hits = search_volumes(store.path(), "cafe resume", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].volume_id, "usb-main");
        assert_eq!(hits[0].volume_label, "USB Main");
        assert_eq!(hits[0].status, VolumeStatus::Online);
        assert_eq!(hits[0].size, 5);
        assert!(!hits[0].is_dir);

        // EN->RU keyboard layout flip (`jnxtn` -> `отчет`, matching `Отчёт`)
        let ru_hits = search_volumes(store.path(), "jnxtn", 10).unwrap();
        assert_eq!(ru_hits.len(), 1);
        assert!(ru_hits[0].path.ends_with("Отчёт-2026.pdf"));
        assert_eq!(ru_hits[0].size, 10);

        // Respects limit
        let limited = search_volumes(store.path(), "e", 1).unwrap();
        assert_eq!(limited.len(), 1);

        // Remove volume
        assert!(remove_volume(store.path(), "usb-main").unwrap());
        assert!(!remove_volume(store.path(), "usb-main").unwrap());
        assert!(list_volumes(store.path()).unwrap().is_empty());
        assert!(search_volumes(store.path(), "cafe", 10).unwrap().is_empty());
    }

    #[test]
    fn search_marks_missing_mount_root_as_offline() {
        let store = temp_dir();
        let drive = temp_dir();
        let missing_root = drive.path().to_path_buf();
        fs::write(drive.path().join("archive.tar.zst"), b"xyz").unwrap();

        let meta = VolumeMeta {
            id: "ext-hdd".to_string(),
            label: "Cold Archive".to_string(),
            mount_root: missing_root.clone(),
            last_indexed_unix: 1_700_000_100,
            entry_count: 0,
        };
        index_volume(store.path(), meta, &missing_root, 100).unwrap();

        // Simulate unmounting/removing the drive.
        drop(drive);
        assert!(!missing_root.exists());

        let hits = search_volumes(store.path(), "archive", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].volume_id, "ext-hdd");
        assert_eq!(hits[0].status, VolumeStatus::Offline);
        assert_eq!(hits[0].path, missing_root.join("archive.tar.zst"));
    }

    #[test]
    fn index_volume_respects_max_entries_and_skips_symlinks() {
        let store = temp_dir();
        let drive = temp_dir();
        fs::write(drive.path().join("a.txt"), b"1").unwrap();
        fs::write(drive.path().join("b.txt"), b"2").unwrap();
        fs::write(drive.path().join("c.txt"), b"3").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(drive.path(), drive.path().join("loop")).unwrap();
        }

        let meta = VolumeMeta {
            id: "cap-test".to_string(),
            label: "Cap".to_string(),
            mount_root: drive.path().to_path_buf(),
            last_indexed_unix: 1,
            entry_count: 0,
        };
        let saved = index_volume(store.path(), meta, drive.path(), 2).unwrap();
        assert_eq!(saved.entry_count, 2);

        let all = index_volume(
            store.path(),
            VolumeMeta {
                id: "cap-test-all".to_string(),
                label: "CapAll".to_string(),
                mount_root: drive.path().to_path_buf(),
                last_indexed_unix: 1,
                entry_count: 0,
            },
            drive.path(),
            100,
        )
        .unwrap();
        assert_eq!(all.entry_count, 3);
    }

    #[test]
    fn missing_base_dir_returns_empty_results() {
        let root = temp_dir();
        let nonexistent = root.path().join("does-not-exist");
        assert!(list_volumes(&nonexistent).unwrap().is_empty());
        assert!(search_volumes(&nonexistent, "anything", 10).unwrap().is_empty());
        assert!(!remove_volume(&nonexistent, "vol-1").unwrap());
    }
}
