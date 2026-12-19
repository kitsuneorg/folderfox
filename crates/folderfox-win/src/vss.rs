//! Windows Volume Shadow Copy (VSS) discovery for Folder Time Machine.
//!
//! Shadow copies are discovered without elevation by probing the GLOBALROOT
//! device namespace (`\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`) and
//! matching the source drive by its volume serial number. The pure diff and
//! the safe restore helper live here too, so both are unit-tested on every
//! platform.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Shadow copy device indices probed by [`discover_snapshots`].
pub const MAX_SHADOW_COPIES: u32 = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix: Option<i64>,
    pub full_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowSnapshot {
    pub id: String,
    pub created_unix: Option<i64>,
    pub shadow_dir: PathBuf,
    pub entries: Vec<SnapshotEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Added,
    Removed,
    Modified,
    Same,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow {
    pub name: String,
    pub kind: DiffKind,
    pub then: Option<SnapshotEntry>,
    pub now: Option<SnapshotEntry>,
}

/// Compares a folder listing taken from a shadow snapshot (`then`) with the
/// current folder (`now`).
///
/// Rows are sorted by name. A name present on both sides is `Modified` when
/// its kind, size or whole-second modification time differs, otherwise `Same`.
pub fn diff_folder(then: &[SnapshotEntry], now: &[SnapshotEntry]) -> Vec<DiffRow> {
    let mut old: BTreeMap<&str, &SnapshotEntry> = BTreeMap::new();
    for entry in then {
        old.entry(entry.name.as_str()).or_insert(entry);
    }
    let mut cur: BTreeMap<&str, &SnapshotEntry> = BTreeMap::new();
    for entry in now {
        cur.entry(entry.name.as_str()).or_insert(entry);
    }
    let mut names: Vec<&str> = old.keys().chain(cur.keys()).copied().collect();
    names.sort_unstable();
    names.dedup();

    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        match (old.get(name).copied(), cur.get(name).copied()) {
            (Some(a), Some(b)) => {
                let kind = if a.is_dir == b.is_dir && a.size == b.size && a.modified_unix == b.modified_unix {
                    DiffKind::Same
                } else {
                    DiffKind::Modified
                };
                rows.push(DiffRow {
                    name: name.to_string(),
                    kind,
                    then: Some(a.clone()),
                    now: Some(b.clone()),
                });
            }
            (Some(a), None) => rows.push(DiffRow {
                name: name.to_string(),
                kind: DiffKind::Removed,
                then: Some(a.clone()),
                now: None,
            }),
            (None, Some(b)) => rows.push(DiffRow {
                name: name.to_string(),
                kind: DiffKind::Added,
                then: None,
                now: Some(b.clone()),
            }),
            (None, None) => {}
        }
    }
    rows
}

fn system_time_to_unix(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|secs| -secs),
    }
}

fn read_folder_entries_checked(dir: &Path) -> Option<Vec<SnapshotEntry>> {
    let read = std::fs::read_dir(dir).ok()?;
    let mut out = Vec::new();
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        let is_dir = meta.is_dir();
        out.push(SnapshotEntry {
            name,
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            modified_unix: meta.modified().ok().and_then(system_time_to_unix),
            full_path: path,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Some(out)
}

/// Reads the direct children of a folder in the same shape as snapshot entries.
pub fn read_folder_entries(dir: &Path) -> Vec<SnapshotEntry> {
    read_folder_entries_checked(dir).unwrap_or_default()
}

/// Lists readable shadow copies of the volume containing `dir`, newest first.
/// On non-Windows platforms returns an empty list.
pub fn discover_snapshots(dir: &Path) -> Vec<ShadowSnapshot> {
    #[cfg(windows)]
    {
        platform::discover(dir)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        Vec::new()
    }
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn valid_restore_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') || name.contains(':') {
        return false;
    }
    if name.ends_with('.') || name.ends_with(' ') || name.chars().any(char::is_control) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn restored_candidate(name: &str, attempt: u32) -> String {
    if attempt == 1 {
        return numbered_name(name, "(restored)");
    }
    numbered_name(name, &format!("(restored {attempt})"))
}

fn numbered_name(name: &str, suffix: &str) -> String {
    let path = Path::new(name);
    match (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|s| s.to_str())) {
        (Some(stem), Some(ext)) if !ext.is_empty() => format!("{stem} {suffix}.{ext}"),
        _ => format!("{name} {suffix}"),
    }
}

/// Restores a regular file `src` from a snapshot into `dest_dir` under `name`.
///
/// Never overwrites an existing file: the destination is created with
/// `create_new(true)`, and on collision a numbered name such as
/// `file (restored).ext` or `file (restored 2).ext` is used. Rejects links,
/// directories and any traversal in `name`.
pub fn restore_from_snapshot(src: &Path, dest_dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !valid_restore_name(name) {
        return Err("Недопустимое имя файла для восстановления".to_string());
    }
    let meta = std::fs::symlink_metadata(src).map_err(|e| format!("Источник недоступен: {e}"))?;
    if is_link(&meta) {
        return Err("Нельзя восстановить ссылку из снимка".to_string());
    }
    if !meta.is_file() {
        return Err("Из снимка можно восстановить только обычный файл".to_string());
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("Папка восстановления недоступна: {e}"))?;
    let dest_meta = std::fs::symlink_metadata(dest_dir).map_err(|e| format!("Папка восстановления недоступна: {e}"))?;
    if is_link(&dest_meta) || !dest_meta.is_dir() {
        return Err("Папка восстановления недоступна".to_string());
    }

    const MAX_ATTEMPTS: u32 = 10_000;
    for attempt in 0..MAX_ATTEMPTS {
        let candidate = if attempt == 0 { name.to_string() } else { restored_candidate(name, attempt) };
        let target = dest_dir.join(&candidate);
        let mut out = match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Не удалось создать файл: {e}")),
        };
        let copied = (|| -> std::io::Result<()> {
            let mut input = std::fs::File::open(src)?;
            std::io::copy(&mut input, &mut out)?;
            out.flush()?;
            Ok(())
        })();
        match copied {
            Ok(()) => return Ok(target),
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&target);
                return Err(format!("Не удалось скопировать файл: {e}"));
            }
        }
    }
    Err("Не удалось подобрать свободное имя для восстановления".to_string())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::collections::HashMap;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
    use windows::core::PCWSTR;

    use crate::wide::wide;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    /// Seconds between 1601-01-01 (FILETIME epoch) and 1970-01-01 (Unix epoch).
    const FILETIME_UNIX_EPOCH_SECS: u64 = 11_644_473_600;

    fn shadow_id(n: u32) -> String {
        format!("HarddiskVolumeShadowCopy{n}")
    }

    fn shadow_root_path(n: u32) -> PathBuf {
        PathBuf::from(format!(r"\\?\GLOBALROOT\Device\{}", shadow_id(n)))
    }

    fn split_local_path(dir: &Path) -> Option<(char, PathBuf)> {
        let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let text = canon.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        let bytes = text.as_bytes();
        if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
            return None;
        }
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let rest = text[2..].trim_start_matches(['\\', '/']);
        let mut rel = PathBuf::new();
        for part in rest.split(['\\', '/']) {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                return None;
            }
            rel.push(part);
        }
        Some((drive, rel))
    }

    fn volume_serial(root: &str) -> Option<u32> {
        let w = wide(root);
        let mut serial: u32 = 0;
        unsafe {
            GetVolumeInformationW(
                PCWSTR(w.as_ptr()),
                None,
                Some(&mut serial as *mut u32),
                None,
                None,
                None,
            )
        }
        .ok()?;
        Some(serial)
    }

    /// Best-effort snapshot timestamps from Win32_ShadowCopy. Querying it may
    /// need elevation, so failures are ignored and the directory timestamp is
    /// used instead.
    fn query_shadow_timestamps() -> HashMap<String, i64> {
        let script = "Get-CimInstance -ClassName Win32_ShadowCopy -ErrorAction SilentlyContinue | ForEach-Object { $d = [string]$_.DeviceObject; $t = 0; if ($_.InstallDate) { try { $t = $_.InstallDate.ToFileTimeUtc() } catch { try { $t = [DateTime]::Parse([string]$_.InstallDate).ToFileTimeUtc() } catch { $t = 0 } } }; if ($d -and $t -gt 0) { Write-Output ($d + '|' + $t) } }";
        let Ok(output) = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return HashMap::new();
        };
        if !output.status.success() {
            return HashMap::new();
        }
        let mut map = HashMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut parts = line.trim().split('|');
            let (Some(device), Some(ticks)) = (parts.next(), parts.next()) else { continue };
            let Some(id) = device.rsplit('\\').next() else { continue };
            let Ok(ticks) = ticks.trim().parse::<u64>() else { continue };
            let epoch_ticks = FILETIME_UNIX_EPOCH_SECS * 10_000_000;
            if ticks < epoch_ticks {
                continue;
            }
            let unix = ((ticks - epoch_ticks) / 10_000_000) as i64;
            map.insert(id.to_ascii_lowercase(), unix);
        }
        map
    }

    pub fn discover(dir: &Path) -> Vec<ShadowSnapshot> {
        let Some((drive, rel)) = split_local_path(dir) else {
            return Vec::new();
        };
        let drive_root = format!("{drive}:\\");
        let expected_serial = volume_serial(&drive_root);
        let mut out = Vec::new();
        for n in 1..=MAX_SHADOW_COPIES {
            let root = shadow_root_path(n);
            let root_text = root.to_string_lossy().into_owned();
            let root_with_slash = format!("{root_text}\\");
            if let (Some(want), Some(got)) = (expected_serial, volume_serial(&root_with_slash))
                && want != got
            {
                continue;
            }
            let shadow_dir = if rel.as_os_str().is_empty() { root.clone() } else { root.join(&rel) };
            let Ok(meta) = std::fs::symlink_metadata(&shadow_dir) else { continue };
            if !meta.is_dir() {
                continue;
            }
            let Some(entries) = read_folder_entries_checked(&shadow_dir) else { continue };
            let created_unix = meta
                .created()
                .or_else(|_| meta.modified())
                .ok()
                .and_then(system_time_to_unix);
            out.push(ShadowSnapshot {
                id: shadow_id(n),
                created_unix,
                shadow_dir,
                entries,
            });
        }
        if out.is_empty() {
            return out;
        }
        let stamps = query_shadow_timestamps();
        for snap in &mut out {
            if let Some(ts) = stamps.get(&snap.id.to_ascii_lowercase()) {
                snap.created_unix = Some(*ts);
            }
        }
        // Newest first; snapshots without a timestamp go last.
        out.sort_by(|a, b| b.created_unix.cmp(&a.created_unix).then_with(|| a.id.cmp(&b.id)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("folderfox-vss-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(name: &str, is_dir: bool, size: u64, modified_unix: Option<i64>) -> SnapshotEntry {
        SnapshotEntry {
            name: name.to_string(),
            is_dir,
            size,
            modified_unix,
            full_path: PathBuf::from("/snap").join(name),
        }
    }

    #[test]
    fn diff_folder_classifies_added_removed_modified_and_same() {
        let then = vec![
            entry("deleted.txt", false, 10, Some(100)),
            entry("changed-size.txt", false, 10, Some(100)),
            entry("changed-time.txt", false, 10, Some(100)),
            entry("changed-kind", false, 0, Some(100)),
            entry("same.txt", false, 20, Some(200)),
            entry("folder", true, 0, Some(300)),
        ];
        let now = vec![
            entry("changed-size.txt", false, 11, Some(100)),
            entry("changed-time.txt", false, 10, Some(101)),
            entry("changed-kind", true, 0, Some(100)),
            entry("same.txt", false, 20, Some(200)),
            entry("new.txt", false, 5, Some(400)),
            entry("folder", true, 0, Some(300)),
        ];
        let rows = diff_folder(&then, &now);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "changed-kind",
                "changed-size.txt",
                "changed-time.txt",
                "deleted.txt",
                "folder",
                "new.txt",
                "same.txt"
            ]
        );
        let kind = |name: &str| rows.iter().find(|r| r.name == name).unwrap().kind;
        assert_eq!(kind("deleted.txt"), DiffKind::Removed);
        assert_eq!(kind("new.txt"), DiffKind::Added);
        assert_eq!(kind("changed-size.txt"), DiffKind::Modified);
        assert_eq!(kind("changed-time.txt"), DiffKind::Modified);
        assert_eq!(kind("changed-kind"), DiffKind::Modified);
        assert_eq!(kind("same.txt"), DiffKind::Same);
        assert_eq!(kind("folder"), DiffKind::Same);
        let removed = rows.iter().find(|r| r.name == "deleted.txt").unwrap();
        assert!(removed.then.is_some() && removed.now.is_none());
        let added = rows.iter().find(|r| r.name == "new.txt").unwrap();
        assert!(added.then.is_none() && added.now.is_some());
    }

    #[test]
    fn restore_never_overwrites_and_numbers_collisions() {
        let root = temp_dir("restore");
        let snap = root.join("snap");
        let dest = root.join("dest");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let src = snap.join("report.txt");
        std::fs::write(&src, b"from snapshot").unwrap();

        let first = restore_from_snapshot(&src, &dest, "report.txt").unwrap();
        assert_eq!(first, dest.join("report.txt"));
        assert_eq!(std::fs::read(&first).unwrap(), b"from snapshot");

        // Something else now occupies the original name: keep it untouched.
        std::fs::write(dest.join("report.txt"), b"current version").unwrap();
        let second = restore_from_snapshot(&src, &dest, "report.txt").unwrap();
        assert_eq!(second, dest.join("report (restored).txt"));
        assert_eq!(std::fs::read(&second).unwrap(), b"from snapshot");
        assert_eq!(std::fs::read(dest.join("report.txt")).unwrap(), b"current version");

        let third = restore_from_snapshot(&src, &dest, "report.txt").unwrap();
        assert_eq!(third, dest.join("report (restored 2).txt"));
        assert_eq!(std::fs::read(&third).unwrap(), b"from snapshot");
        assert_eq!(std::fs::read(dest.join("report.txt")).unwrap(), b"current version");

        // Names without an extension get the suffix at the end.
        std::fs::write(dest.join("README"), b"old").unwrap();
        let no_ext = restore_from_snapshot(&src, &dest, "README").unwrap();
        assert_eq!(no_ext, dest.join("README (restored)"));
        assert_eq!(std::fs::read(dest.join("README")).unwrap(), b"old");

        // A missing destination folder is created.
        let fresh = root.join("fresh/nested");
        let created = restore_from_snapshot(&src, &fresh, "report.txt").unwrap();
        assert_eq!(created, fresh.join("report.txt"));
        assert_eq!(std::fs::read(&created).unwrap(), b"from snapshot");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_rejects_traversal_links_and_directories() {
        let root = temp_dir("reject");
        let snap = root.join("snap");
        let dest = root.join("dest");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let src = snap.join("a.txt");
        std::fs::write(&src, b"data").unwrap();

        for bad in ["", ".", "..", "../escape.txt", "sub/file.txt", "sub\\file.txt", "C:evil.txt", "a\0b"] {
            assert!(restore_from_snapshot(&src, &dest, bad).is_err(), "must reject {bad:?}");
        }
        assert!(!root.join("escape.txt").exists());
        assert!(!dest.join("sub").exists());

        // Directories and links cannot be restored as files.
        let dir_src = snap.join("dir");
        std::fs::create_dir_all(&dir_src).unwrap();
        assert!(restore_from_snapshot(&dir_src, &dest, "dir").is_err());

        #[cfg(unix)]
        {
            let link_src = snap.join("link.txt");
            std::os::unix::fs::symlink(&src, &link_src).unwrap();
            assert!(restore_from_snapshot(&link_src, &dest, "link.txt").is_err());
            // An existing symlink in the destination is never followed or replaced.
            let outside = root.join("outside.txt");
            std::fs::write(&outside, b"outside").unwrap();
            std::os::unix::fs::symlink(&outside, dest.join("a.txt")).unwrap();
            let restored = restore_from_snapshot(&src, &dest, "a.txt").unwrap();
            assert_eq!(restored, dest.join("a (restored).txt"));
            assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
            assert_eq!(std::fs::read(dest.join("a (restored).txt")).unwrap(), b"data");
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
