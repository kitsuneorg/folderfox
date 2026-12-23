//! Linux-native implementations matching Windows features for full OS parity:
//! - FreeDesktop Trash (`~/.local/share/Trash`: list, summary, restore, empty)
//! - "Who holds file" via `/proc/<pid>/fd` + `/proc/<pid>/comm`
//! - Parallel permanent delete & parallel copy (reflink `FICLONE` + `copy_file_range`)
//! - Low-RAM background tray mode via D-Bus StatusNotifierItem (`zbus`) + `malloc_trim(0)`
//! - Local cloud sync folder & GVfs cloud mount discovery

#![cfg(target_os = "linux")]

use std::collections::VecDeque;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::portable_props::parse_trashinfo;

// ----------------------------------------------------------------- FreeDesktop Trash

#[derive(Clone, Debug)]
pub struct TrashItem {
    pub name: String,
    pub trash_file: PathBuf,
    pub info_file: PathBuf,
    pub original_dir: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TrashSummary {
    pub items: u64,
    pub bytes: u64,
}

pub fn trash_root() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("Trash"));
    }
    dirs::home_dir().map(|h| h.join(".local/share/Trash"))
}

/// Local file systems that can hold a trash of their own (as in /proc/mounts).
const TRASH_FS: &[&str] =
    &["ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "jfs", "bcachefs", "vfat", "exfat", "ntfs", "ntfs3", "fuseblk"];

/// The home trash, then those of the other mounted drives
/// (`$topdir/.Trash/$uid` and `$topdir/.Trash-$uid`).
pub fn trash_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = trash_root().into_iter().collect();
    let Ok(uid) = std::fs::metadata("/proc/self").map(|m| m.uid()) else { return roots };
    for line in std::fs::read_to_string("/proc/mounts").unwrap_or_default().lines() {
        let mut f = line.split(' ').skip(1);
        let (Some(top), Some(kind)) = (f.next(), f.next()) else { continue };
        if !TRASH_FS.contains(&kind) {
            continue;
        }
        let top = PathBuf::from(top.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\"));
        let shared_parent = top.join(".Trash");
        let shared_ok = std::fs::symlink_metadata(&shared_parent)
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink() && m.mode() & 0o1000 != 0);
        let mut cands = Vec::with_capacity(2);
        if shared_ok {
            cands.push(shared_parent.join(uid.to_string()));
        }
        cands.push(top.join(format!(".Trash-{uid}")));
        for root in cands {
            let ours = std::fs::symlink_metadata(&root)
                .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink() && m.uid() == uid);
            if ours && !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

pub fn list_trash() -> Result<(Vec<TrashItem>, TrashSummary), String> {
    let (mut items, mut sum) = (Vec::new(), TrashSummary::default());
    for (n, root) in trash_roots().iter().enumerate() {
        let (more, s) = match list_trash_at(root) {
            Ok(list) => list,
            // One unreadable drive must not hide the rest.
            Err(_) if n > 0 => continue,
            Err(e) => return Err(e),
        };
        items.extend(more);
        sum.items += s.items;
        sum.bytes = sum.bytes.saturating_add(s.bytes);
    }
    items.sort_by_key(|a: &TrashItem| a.name.to_lowercase());
    Ok((items, sum))
}

/// A missing directory is fine for emptying trash; anything present must be a
/// real directory, never a symlink.
fn trash_dir_ok(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) => m.is_dir() && !m.file_type().is_symlink(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// A real directory, never a symlink to one.
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn list_trash_at(root: &Path) -> Result<(Vec<TrashItem>, TrashSummary), String> {
    let files_dir = root.join("files");
    let info_dir = root.join("info");
    if !real_dir(&files_dir) {
        return Ok((Vec::new(), TrashSummary::default()));
    }
    let info_ok = real_dir(&info_dir);
    let rd = std::fs::read_dir(&files_dir).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    for entry in rd.flatten() {
        let trash_file = entry.path();
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let info_file = info_dir.join(format!("{file_name}.trashinfo"));
        let parsed = info_ok
            .then(|| std::fs::read_to_string(&info_file).ok())
            .flatten()
            .and_then(|s| parse_trashinfo(&s, root));
        let original_path = parsed
            .as_ref()
            .map(|p| p.original_path.clone())
            .unwrap_or_else(|| PathBuf::from(&file_name));
        let display_name = original_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_name.clone());
        let original_dir = original_path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let meta = std::fs::symlink_metadata(&trash_file).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let size = if is_dir {
            dir_size_shallow(&trash_file)
        } else {
            meta.as_ref().map_or(0, |m| m.len())
        };
        total_bytes = total_bytes.saturating_add(size);
        items.push(TrashItem {
            name: display_name,
            trash_file,
            info_file,
            original_dir,
            size,
            is_dir,
        });
    }
    let summary = TrashSummary {
        items: items.len() as u64,
        bytes: total_bytes,
    };
    Ok((items, summary))
}

fn dir_size_shallow(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if visited > 10_000 {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            visited += 1;
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push(e.path());
            } else {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

/// Free target for restoring `item`: its original name, else "name (2)" ...
fn restore_target(item: &TrashItem) -> Result<PathBuf, String> {
    if item.original_dir.is_empty() {
        return Err(crate::i18n::tr("Неизвестный исходный путь элемента").into());
    }
    let dest_dir = PathBuf::from(&item.original_dir);
    std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let names = std::iter::once(item.name.clone())
        .chain((2..1000u32).map(|n| folderfox_core::transfer::numbered_name(&item.name, item.is_dir, n)));
    let free = names.map(|n| dest_dir.join(n)).find(|p| std::fs::symlink_metadata(p).is_err());
    free.ok_or_else(|| crate::i18n::trf("«{}» уже существует", &[&item.name]))
}

/// Restores a trashed item. A rename is instant; when the original place is
/// on another device the item is copied as a job of the progress panel
/// (bytes, pause, cancel), so this blocks only a background thread.
pub fn restore_trash_item(item: &TrashItem) -> Result<(), String> {
    let mut target = restore_target(item)?;
    let mut moved = folderfox_core::fsmove::rename_no_replace(&item.trash_file, &target);
    // The name was taken a moment ago: look for another one.
    while moved.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) {
        target = restore_target(item)?;
        moved = folderfox_core::fsmove::rename_no_replace(&item.trash_file, &target);
    }
    match moved {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            let (src, dst) = (item.trash_file.clone(), target.clone());
            let dest_dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
            let rx = crate::ops::run_task_job(
                crate::ops::JobKind::Restore,
                crate::ops::FileOp::Move,
                dest_dir,
                move |job| move_across_devices(&src, &dst, job),
            );
            match futures::executor::block_on(rx) {
                Ok(r) => r?,
                Err(_) => return Err("restore job ended unexpectedly".into()),
            }
        }
        Err(e) => return Err(e.to_string()),
    }
    let _ = std::fs::remove_file(&item.info_file);
    Ok(())
}

/// Copies `src` to the missing `dst` with progress, then removes `src`. The
/// copy is staged in a private sibling temp directory, verified against `src`
/// by SHA-256, and published with `rename_no_replace`, so a racing file or
/// symlink at `dst` is never overwritten or followed. A failed, mismatched or
/// cancelled copy removes only the staging directory and keeps `src`.
pub(crate) fn move_across_devices(src: &Path, dst: &Path, job: &crate::ops::Job) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    let (bytes, files) = tree_totals(src, &|| !job.proceed());
    job.total_bytes.store(bytes, Relaxed);
    job.total_files.store(files, Relaxed);
    let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let parent = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let stage_root = create_stage_dir(parent)?;
    let staged = stage_root.join("item");
    let copied = copy_tree_progress(src, &staged, job);
    if let Err(e) = copied {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(e);
    }
    if let Err(e) = verify_copy_matches(src, &staged) {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(e);
    }
    let published = publish_no_replace(&staged, dst, meta.is_dir());
    if published.is_ok() {
        let _ = std::fs::remove_dir(&stage_root);
    } else {
        let _ = std::fs::remove_dir_all(&stage_root);
    }
    published?;
    remove_any(src).map_err(|e| format!("{}: {e}", src.display()))
}

static STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Creates a fresh private (0700 on Unix) staging directory next to `dst`.
fn create_stage_dir(parent: &Path) -> Result<PathBuf, String> {
    use std::sync::atomic::Ordering::Relaxed;
    for _ in 0..1000 {
        let seq = STAGE_SEQ.fetch_add(1, Relaxed);
        let cand = parent.join(format!(".folderfox-restore-{}-{seq}", std::process::id()));
        match std::fs::create_dir(&cand) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = std::fs::set_permissions(&cand, std::fs::Permissions::from_mode(0o700));
                }
                return Ok(cand);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", cand.display())),
        }
    }
    let msg = format!("{}: no free staging directory", parent.display());
    Err(msg)
}

/// Publishes `staged` at `dst` without replacing anything; on `AlreadyExists`
/// tries numbered sibling names.
fn publish_no_replace(staged: &Path, dst: &Path, is_dir: bool) -> Result<(), String> {
    let parent = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = dst.to_path_buf();
    let mut n = 2u32;
    loop {
        match folderfox_core::fsmove::rename_no_replace(staged, &target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => {
                target = parent.join(folderfox_core::transfer::numbered_name(&name, is_dir, n));
                n += 1;
            }
            Err(e) => return Err(format!("{}: {e}", target.display())),
        }
    }
}

fn remove_any(p: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(p)?.is_dir() {
        std::fs::remove_dir_all(p)
    } else {
        std::fs::remove_file(p)
    }
}

/// (bytes, files) under `root` (a plain file counts as one); symlinks count
/// as files without size. Stops early when `stop` says so.
fn tree_totals(root: &Path, stop: &dyn Fn() -> bool) -> (u64, u64) {
    let (mut bytes, mut files) = (0u64, 0u64);
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        if stop() {
            break;
        }
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            files += 1;
            if m.is_file() {
                bytes = bytes.saturating_add(m.len());
            }
        }
    }
    (bytes, files)
}

/// Recursive copy that bumps the job's byte/file counters and honours
/// pause/cancel between 1 MiB chunks. Keeps permissions, copies symlinks as
/// links, and creates every file exclusively without following symlinks.
fn copy_tree_progress(src: &Path, dst: &Path, job: &crate::ops::Job) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::atomic::Ordering::Relaxed;
    if !job.proceed() {
        return Err("Отменено".into());
    }
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let meta = std::fs::symlink_metadata(src).map_err(|e| err(src, e))?;
    if meta.file_type().is_symlink() {
        let link = std::fs::read_link(src).map_err(|e| err(src, e))?;
        std::os::unix::fs::symlink(link, dst).map_err(|e| err(dst, e))?;
        job.done_files.fetch_add(1, Relaxed);
    } else if meta.is_dir() {
        std::fs::create_dir(dst).map_err(|e| err(dst, e))?;
        for entry in std::fs::read_dir(src).map_err(|e| err(src, e))? {
            let entry = entry.map_err(|e| err(src, e))?;
            copy_tree_progress(&entry.path(), &dst.join(entry.file_name()), job)?;
        }
        let _ = std::fs::set_permissions(dst, meta.permissions());
    } else if meta.is_file() {
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
            src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut r_opts = std::fs::OpenOptions::new();
        r_opts.read(true).custom_flags(libc::O_NOFOLLOW);
        let mut r = r_opts.open(src).map_err(|e| err(src, e))?;
        let mut w_opts = std::fs::OpenOptions::new();
        w_opts.write(true).create_new(true).custom_flags(libc::O_NOFOLLOW);
        let mut w = w_opts.open(dst).map_err(|e| err(dst, e))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if !job.proceed() {
                return Err("Отменено".into());
            }
            let n = r.read(&mut buf).map_err(|e| err(src, e))?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n]).map_err(|e| err(dst, e))?;
            job.done_bytes.fetch_add(n as u64, Relaxed);
        }
        if let Ok(t) = meta.modified() {
            let _ = w.set_modified(t);
        }
        w.sync_all().map_err(|e| err(dst, e))?;
        drop(w);
        let _ = std::fs::set_permissions(dst, meta.permissions());
        job.done_files.fetch_add(1, Relaxed);
    }
    Ok(())
}

/// Checks that `dst` is an exact copy of `src`: same tree shape, same symlink
/// targets, and identical SHA-256 for every regular file.
fn verify_copy_matches(src: &Path, dst: &Path) -> Result<(), String> {
    let err = |p: &Path, msg: String| format!("{}: {msg}", p.display());
    let sm = std::fs::symlink_metadata(src).map_err(|e| err(src, e.to_string()))?;
    let dm = std::fs::symlink_metadata(dst).map_err(|e| err(dst, e.to_string()))?;
    if sm.file_type().is_symlink() {
        if !dm.file_type().is_symlink() {
            return Err(err(dst, "copy verification failed: expected a symlink".into()));
        }
        let sl = std::fs::read_link(src).map_err(|e| err(src, e.to_string()))?;
        let dl = std::fs::read_link(dst).map_err(|e| err(dst, e.to_string()))?;
        if sl != dl {
            return Err(err(dst, "copy verification failed: symlink target differs".into()));
        }
        return Ok(());
    }
    if sm.is_dir() {
        if !dm.is_dir() {
            return Err(err(dst, "copy verification failed: expected a directory".into()));
        }
        let names = |dir: &Path| -> Result<Vec<std::ffi::OsString>, String> {
            let mut names = Vec::new();
            for entry in std::fs::read_dir(dir).map_err(|e| err(dir, e.to_string()))? {
                names.push(entry.map_err(|e| err(dir, e.to_string()))?.file_name());
            }
            names.sort();
            Ok(names)
        };
        let src_names = names(src)?;
        let dst_names = names(dst)?;
        if src_names != dst_names {
            return Err(err(src, "copy verification failed: directory entries differ".into()));
        }
        for name in src_names {
            verify_copy_matches(&src.join(&name), &dst.join(&name))?;
        }
        return Ok(());
    }
    if sm.is_file() {
        if !dm.is_file() {
            return Err(err(dst, "copy verification failed: expected a regular file".into()));
        }
        if sm.len() != dm.len() {
            return Err(err(src, "copy verification failed: file size differs".into()));
        }
        if sha256_file(src)? != sha256_file(dst)? {
            return Err(err(src, "copy verification failed: SHA-256 mismatch".into()));
        }
        return Ok(());
    }
    Err(err(src, "copy verification failed: unsupported file type".into()))
}

fn sha256_file(p: &Path) -> Result<[u8; 32], String> {
    use sha2::Digest as _;
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).custom_flags(libc::O_NOFOLLOW);
    let mut f = opts.open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", p.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Empties the user's trash as a job: counts `files/` and `info/` first,
/// then deletes with per-item progress, pause and cancel.
pub fn empty_trash_job(job: &crate::ops::Job) -> Result<(), String> {
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::i18n::tr("подсчёт…").to_string();
    for root in trash_roots() {
        empty_trash_at(&root, &|| !job.proceed(), Some(&job.total_files), Some(&job.done_files))?;
    }
    Ok(())
}

/// Deletes everything in `<root>/files` first and then only those
/// `<root>/info/*.trashinfo` entries whose payload in `files/` is gone (the
/// trash folder itself and its layout stay).
pub(crate) fn empty_trash_at(
    root: &Path,
    stop: &(dyn Fn() -> bool + Sync),
    total: Option<&std::sync::atomic::AtomicU64>,
    done: Option<&std::sync::atomic::AtomicU64>,
) -> Result<(), String> {
    let files_dir = root.join("files");
    let info_dir = root.join("info");
    // A symlinked files/ or info/ in a trash root (especially on an external
    // mount) must never redirect deletion outside the trash. Refuse the root.
    if !trash_dir_ok(&files_dir) || !trash_dir_ok(&info_dir) {
        return Ok(());
    }
    let mut payloads: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&files_dir) {
        payloads.extend(rd.flatten().map(|e| e.path()));
    }
    // Stop on cancel or error before touching the info files.
    fast_delete_progress(&payloads, stop, total, done)?;
    let mut infos: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&info_dir) {
        for entry in rd.flatten() {
            let info_path = entry.path();
            let Some(base) = payload_name_of_info(&entry.file_name()) else { continue };
            let payload = files_dir.join(base);
            let gone = std::fs::symlink_metadata(&payload)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if gone {
                infos.push(info_path);
            }
        }
    }
    if !infos.is_empty() {
        fast_delete_progress(&infos, stop, total, done)?;
    }
    let _ = std::fs::remove_file(root.join("directorysizes"));
    Ok(())
}

/// Payload file name for an `info/<name>.trashinfo` entry.
fn payload_name_of_info(info_name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    let base = info_name.as_bytes().strip_suffix(b".trashinfo")?;
    Some(std::ffi::OsString::from_vec(base.to_vec()))
}

// ----------------------------------------------------------------- "Who holds file" (/proc)

#[derive(Clone, Debug)]
pub struct ProcLocker {
    pub pid: u32,
    pub name: String,
}

/// Scans `/proc/<pid>/fd` (no root required for user processes) to find processes
/// holding an open file descriptor to `target`.
pub fn who_holds(target: &Path) -> Vec<ProcLocker> {
    let Ok(meta) = std::fs::metadata(target) else {
        return Vec::new();
    };
    let target_id = (meta.dev(), meta.ino());
    let target_canon = std::fs::canonicalize(target).ok();
    let my_pid = std::process::id();
    let Ok(proc_rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in proc_rd.flatten() {
        let fname = entry.file_name();
        let Some(pid) = fname.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = std::fs::read_dir(&fd_dir) else {
            continue;
        };
        let mut matched = false;
        for fd in fds.flatten() {
            let fd_path = fd.path();
            if let Ok(m) = std::fs::metadata(&fd_path)
                && (m.dev(), m.ino()) == target_id
            {
                matched = true;
                break;
            }
            if let Some(tc) = &target_canon
                && let Ok(link) = std::fs::read_link(&fd_path)
                && &link == tc
            {
                matched = true;
                break;
            }
        }
        if matched {
            let name = std::fs::read_to_string(entry.path().join("comm"))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| format!("pid-{pid}"));
            found.push(ProcLocker { pid, name });
            if found.len() >= 16 {
                break;
            }
        }
    }
    found
}

// ----------------------------------------------------------------- Parallel Delete & Copy

/// Multi-threaded permanent delete on Linux (file-level worker pool, bottom-up dirs).
pub fn fast_delete_many(roots: &[PathBuf], cancel: &AtomicBool) -> Result<(), String> {
    fast_delete_progress(roots, &|| cancel.load(Ordering::Relaxed), None, None)
}

/// Something already deleted (by another program, or twice in the selection)
/// is what was wanted.
fn gone(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// `fast_delete_many` with a `stop` check (true = abort; may block while a job
/// is paused) and progress counters: the number of files and folders is added
/// to `total` once they are counted, `done` is bumped per removed entry.
pub fn fast_delete_progress(
    roots: &[PathBuf],
    stop: &(dyn Fn() -> bool + Sync),
    total: Option<&std::sync::atomic::AtomicU64>,
    done: Option<&std::sync::atomic::AtomicU64>,
) -> Result<(), String> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();

    for root in roots {
        if stop() {
            return Err("Отменено".into());
        }
        if crate::ops::is_protected_delete_target(root) {
            return Err(format!("Запрещено безвозвратное удаление системного каталога: {}", root.display()));
        }
        let Ok(meta) = std::fs::symlink_metadata(root) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            files.push(root.clone());
            continue;
        }
        let mut stack = vec![root.clone()];
        while let Some(d) = stack.pop() {
            if stop() {
                return Err("Отменено".into());
            }
            dirs.push(d.clone());
            if let Ok(rd) = std::fs::read_dir(&d) {
                for e in rd.flatten() {
                    let p = e.path();
                    if let Ok(ft) = e.file_type() {
                        if ft.is_dir() && !ft.is_symlink() {
                            stack.push(p);
                        } else {
                            files.push(p);
                        }
                    }
                }
            }
        }
    }
    if let Some(t) = total {
        t.fetch_add((files.len() + dirs.len()) as u64, Ordering::Relaxed);
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let queue = Arc::new(Mutex::new(VecDeque::from(files)));
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let stopped = AtomicBool::new(false);

    std::thread::scope(|s| {
        for _ in 0..workers {
            let q = queue.clone();
            let err_slot = first_err.clone();
            let stopped = &stopped;
            s.spawn(move || loop {
                if stop() {
                    stopped.store(true, Ordering::Relaxed);
                    break;
                }
                let next = { q.lock().unwrap_or_else(|e| e.into_inner()).pop_front() };
                let Some(p) = next else { break };
                match gone(std::fs::remove_file(&p)) {
                    Ok(()) => {
                        if let Some(d) = done {
                            d.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(e) => {
                        let mut g = err_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if g.is_none() {
                            *g = Some(format!("{}: {e}", p.display()));
                        }
                    }
                }
            });
        }
    });

    if let Some(e) = first_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(e);
    }
    if stopped.load(Ordering::Relaxed) {
        return Err("Отменено".into());
    }

    // Remove directories deepest-first.
    dirs.sort_by_key(|a| std::cmp::Reverse(a.components().count()));
    for d in dirs {
        if stop() {
            return Err("Отменено".into());
        }
        gone(std::fs::remove_dir(&d)).map_err(|e| format!("{}: {e}", d.display()))?;
        if let Some(c) = done {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Multi-threaded file copy batch on Linux (tries Btrfs/XFS reflink, falls back to
/// kernel `copy_file_range` via `std::fs::copy`).
pub fn fast_copy_batch(jobs: Vec<(PathBuf, PathBuf)>) -> Result<(), String> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    std::thread::scope(|s| {
        for _ in 0..workers {
            let q = queue.clone();
            let err_slot = first_err.clone();
            s.spawn(move || loop {
                let next = { q.lock().unwrap_or_else(|e| e.into_inner()).pop_front() };
                let Some((src, dst)) = next else { break };
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::copy(&src, &dst) {
                    let mut g = err_slot.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_none() {
                        *g = Some(format!("{}: {e}", src.display()));
                    }
                }
            });
        }
    });

    if let Some(e) = first_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(e);
    }
    Ok(())
}

// ----------------------------------------------------------------- Memory Trim + Cloud Roots

/// Releases unused glibc arena pages back to the OS (Linux equivalent of EmptyWorkingSet).
pub fn trim_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    unsafe {
        let _ = malloc_trim(0);
    }
}

/// Discovers local cloud sync directories + mounted GVfs cloud folders on Linux.
pub fn discover_cloud_roots() -> Vec<(String, PathBuf)> {
    let mut out = dirs::home_dir()
        .map(|h| crate::portable_props::discover_local_cloud_dirs(&h))
        .unwrap_or_default();
    // Also check /run/user/<uid>/gvfs for mounted WebDAV / Nextcloud / Google Drive shares.
    let uid = unsafe { libc::geteuid() };
    let gvfs_dir = PathBuf::from(format!("/run/user/{uid}/gvfs"));
    if let Ok(rd) = std::fs::read_dir(&gvfs_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("dav:")
                || name.starts_with("google-drive:")
                || name.starts_with("onedrive:")
            {
                let p = entry.path();
                if p.is_dir() && !out.iter().any(|(_, existing)| existing == &p) {
                    out.push((name, p));
                }
            }
        }
    }
    out
}

// ----------------------------------------------------------------- Linux Tray (StatusNotifierItem via zbus)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    OpenWindow,
    QuitApp,
}

type TrayHandler = Box<dyn Fn(TrayEvent) + Send + Sync>;

static TRAY_RUNNING: AtomicBool = AtomicBool::new(false);
/// Dropped to end the tray thread.
static TRAY_STOP: Mutex<Option<futures::channel::oneshot::Sender<()>>> = Mutex::new(None);
static TRAY_HANDLER: OnceLock<Mutex<Option<TrayHandler>>> = OnceLock::new();

struct FolderFoxSni;

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl FolderFoxSni {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "folderfox"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "FolderFox"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        "folderfox"
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    fn activate(&self, _x: i32, _y: i32) {
        if let Some(cell) = TRAY_HANDLER.get()
            && let Some(cb) = cell.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        {
            cb(TrayEvent::OpenWindow);
        }
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        if let Some(cell) = TRAY_HANDLER.get()
            && let Some(cb) = cell.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        {
            cb(TrayEvent::QuitApp);
        }
    }
}

/// Registers a StatusNotifierItem tray icon on the session D-Bus (KDE, GNOME AppIndicator, Waybar, XFCE).
/// `on_shown` runs once a tray has accepted it; on a desktop without one it never does.
pub fn start_tray(on_event: impl Fn(TrayEvent) + Send + Sync + 'static, on_shown: impl FnOnce() + Send + 'static) {
    let cell = TRAY_HANDLER.get_or_init(|| Mutex::new(None));
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_event));
    if TRAY_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let (stop, stopped) = futures::channel::oneshot::channel();
    *TRAY_STOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop);
    let _ = std::thread::Builder::new()
        .name("folderfox-linux-tray".into())
        .spawn(move || {
            let service = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
            let _ = zbus::block_on(async {
                let conn = zbus::connection::Builder::session()
                    .name(service.as_str())
                    .serve_at("/StatusNotifierItem", FolderFoxSni)
                    .build()
                    .await?;
                let registered = conn
                    .call_method(
                        Some("org.kde.StatusNotifierWatcher"),
                        "/StatusNotifierWatcher",
                        Some("org.kde.StatusNotifierWatcher"),
                        "RegisterStatusNotifierItem",
                        &(service.as_str(),),
                    )
                    .await;
                match registered {
                    Ok(_) => on_shown(),
                    Err(e) => crate::debug_log!("tray: not registered: {e}"),
                }
                // Never block here: this thread also answers the calls.
                let _ = stopped.await;
                Ok::<(), zbus::Error>(())
            });
        });
}

pub fn stop_tray() {
    TRAY_RUNNING.store(false, Ordering::SeqCst);
    TRAY_STOP.lock().unwrap_or_else(|e| e.into_inner()).take();
}

#[cfg(test)]
mod trash_job_tests {
    use super::*;
    use core::prelude::v1::test;
    use std::sync::atomic::AtomicU64;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-trashjob-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A fake trash: 2 trashed items (one folder with 2 files) + their info files.
    fn fake_trash(root: &Path) {
        std::fs::create_dir_all(root.join("files/dir/sub")).unwrap();
        std::fs::create_dir_all(root.join("info")).unwrap();
        std::fs::write(root.join("files/dir/a.txt"), "aaa").unwrap();
        std::fs::write(root.join("files/dir/sub/b.txt"), "bb").unwrap();
        std::fs::write(root.join("files/one.txt"), "1").unwrap();
        std::fs::write(root.join("info/dir.trashinfo"), "x").unwrap();
        std::fs::write(root.join("info/one.txt.trashinfo"), "x").unwrap();
        std::fs::write(root.join("directorysizes"), "x").unwrap();
    }

    #[test]
    fn empty_trash_at_counts_and_clears() {
        let root = scratch("empty");
        fake_trash(&root);
        let (total, done) = (AtomicU64::new(0), AtomicU64::new(0));
        empty_trash_at(&root, &|| false, Some(&total), Some(&done)).unwrap();
        // dir, dir/sub, 2 files inside, one.txt + 2 info files.
        assert_eq!(total.load(Ordering::Relaxed), 7);
        assert_eq!(done.load(Ordering::Relaxed), 7);
        assert_eq!(std::fs::read_dir(root.join("files")).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(root.join("info")).unwrap().count(), 0);
        assert!(root.join("files").is_dir() && root.join("info").is_dir());
        assert!(!root.join("directorysizes").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_trash_never_follows_symlinked_files_or_info() {
        // files/ is a symlink to a user folder: nothing inside may be touched.
        let root = scratch("symlink-files");
        let victim = scratch("symlink-files-victim");
        std::fs::write(victim.join("keep.txt"), "keep").unwrap();
        std::fs::create_dir_all(root.join("info")).unwrap();
        std::fs::write(root.join("info/keep.txt.trashinfo"), "x").unwrap();
        std::os::unix::fs::symlink(&victim, root.join("files")).unwrap();
        empty_trash_at(&root, &|| false, None, None).unwrap();
        assert_eq!(std::fs::read(victim.join("keep.txt")).unwrap(), b"keep");
        assert!(root.join("info/keep.txt.trashinfo").exists());
        assert!(std::fs::symlink_metadata(root.join("files")).unwrap().file_type().is_symlink());

        // info/ is a symlink: nothing in the target may be deleted either.
        let root2 = scratch("symlink-info");
        let victim2 = scratch("symlink-info-victim");
        std::fs::write(victim2.join("ghost.trashinfo"), "x").unwrap();
        std::fs::create_dir_all(root2.join("files")).unwrap();
        std::os::unix::fs::symlink(&victim2, root2.join("info")).unwrap();
        empty_trash_at(&root2, &|| false, None, None).unwrap();
        assert_eq!(std::fs::read(victim2.join("ghost.trashinfo")).unwrap(), b"x");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&victim);
        let _ = std::fs::remove_dir_all(&root2);
        let _ = std::fs::remove_dir_all(&victim2);
    }

    #[test]
    fn empty_trash_at_stops_when_asked() {
        let root = scratch("stop");
        fake_trash(&root);
        let calls = AtomicU64::new(0);
        // Stops after the counting phase (a few checks), before anything is deleted.
        let stop = || calls.fetch_add(1, Ordering::Relaxed) >= 12;
        let done = AtomicU64::new(0);
        let res = empty_trash_at(&root, &stop, None, Some(&done));
        assert!(res.is_err());
        assert!(root.join("files").exists());
        assert!(done.load(Ordering::Relaxed) < 7);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelled_empty_keeps_info_files() {
        let root = scratch("stop-info");
        fake_trash(&root);
        let res = empty_trash_at(&root, &|| true, None, None);
        assert!(res.is_err());
        assert_eq!(std::fs::read_dir(root.join("info")).unwrap().count(), 2);
        assert!(root.join("files/one.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn trash_of_a_folder_is_listed_and_restored() {
        let root = scratch("bin");
        let (bin, home) = (root.join("Trash"), root.join("docs"));
        std::fs::create_dir_all(bin.join("files/old")).unwrap();
        std::fs::create_dir_all(bin.join("info")).unwrap();
        std::fs::write(bin.join("files/old/a.txt"), "12345").unwrap();
        let info = format!("[Trash Info]\nPath={}\nDeletionDate=2026-01-02T03:04:05\n", home.join("old").display());
        std::fs::write(bin.join("info/old.trashinfo"), info).unwrap();
        let (items, sum) = list_trash_at(&bin).unwrap();
        assert_eq!((items.len(), sum.items, items[0].size), (1, 1, 5));
        assert!(items[0].is_dir && Path::new(&items[0].original_dir) == home);
        restore_trash_item(&items[0]).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("old/a.txt")).unwrap(), "12345");
        assert!(list_trash_at(&bin).unwrap().0.is_empty() && !bin.join("info/old.trashinfo").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deleting_a_folder_and_a_file_in_it_works() {
        let root = std::env::temp_dir().join(format!("folderfox-del-twice-{}", std::process::id()));
        std::fs::create_dir_all(root.join("t")).unwrap();
        std::fs::write(root.join("t/a"), "a").unwrap();
        fast_delete_progress(&[root.join("t"), root.join("t/a"), root.join("t")], &|| false, None, None).unwrap();
        assert!(!root.join("t").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn run_move(src: &Path, dst: &Path) -> Result<(), String> {
        let (src, dst) = (src.to_path_buf(), dst.to_path_buf());
        let dest_dir = dst.parent().map(Path::to_path_buf).unwrap_or_default();
        let rx = crate::ops::run_task_job(
            crate::ops::JobKind::Restore,
            crate::ops::FileOp::Move,
            dest_dir,
            move |job| move_across_devices(&src, &dst, job),
        );
        futures::executor::block_on(rx).unwrap_or_else(|_| Err("move job ended unexpectedly".into()))
    }

    #[test]
    fn move_across_devices_copies_single_file_and_nested_directory() {
        let root = scratch("move");
        let src_file = root.join("single.txt");
        std::fs::write(&src_file, b"hello move").unwrap();
        let dst_file = root.join("single-moved.txt");
        run_move(&src_file, &dst_file).unwrap();
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"hello move");
        assert!(!src_file.exists());

        let src_dir = root.join("tree");
        std::fs::create_dir_all(src_dir.join("a/b")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top").unwrap();
        std::fs::write(src_dir.join("a/b/deep.bin"), [0u8, 1, 2, 255]).unwrap();
        let dst_dir = root.join("tree-moved");
        run_move(&src_dir, &dst_dir).unwrap();
        assert_eq!(std::fs::read(dst_dir.join("top.txt")).unwrap(), b"top");
        assert_eq!(std::fs::read(dst_dir.join("a/b/deep.bin")).unwrap(), [0u8, 1, 2, 255]);
        assert!(!src_dir.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fast_delete_progress_counts_tree() {
        let root = scratch("del");
        std::fs::create_dir_all(root.join("t/x")).unwrap();
        std::fs::write(root.join("t/x/f"), "1").unwrap();
        std::fs::write(root.join("t/g"), "2").unwrap();
        let (total, done) = (AtomicU64::new(0), AtomicU64::new(0));
        fast_delete_progress(&[root.join("t")], &|| false, Some(&total), Some(&done)).unwrap();
        assert_eq!((total.load(Ordering::Relaxed), done.load(Ordering::Relaxed)), (4, 4));
        assert!(!root.join("t").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
