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

pub fn list_trash() -> Result<(Vec<TrashItem>, TrashSummary), String> {
    let Some(root) = trash_root() else {
        return Ok((Vec::new(), TrashSummary::default()));
    };
    let files_dir = root.join("files");
    let info_dir = root.join("info");
    if !files_dir.is_dir() {
        return Ok((Vec::new(), TrashSummary::default()));
    }
    let rd = std::fs::read_dir(&files_dir).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    for entry in rd.flatten() {
        let trash_file = entry.path();
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let info_file = info_dir.join(format!("{file_name}.trashinfo"));
        let parsed = std::fs::read_to_string(&info_file)
            .ok()
            .and_then(|s| parse_trashinfo(&s, &root));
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
    items.sort_by_key(|a| a.name.to_lowercase());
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
        return Err("Неизвестный исходный путь элемента".into());
    }
    let dest_dir = PathBuf::from(&item.original_dir);
    std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let mut target = dest_dir.join(&item.name);
    if std::fs::symlink_metadata(&target).is_ok() {
        for n in 2..1000u32 {
            let cand = dest_dir.join(folderfox_core::transfer::numbered_name(&item.name, item.is_dir, n));
            if std::fs::symlink_metadata(&cand).is_err() {
                target = cand;
                break;
            }
        }
    }
    Ok(target)
}

/// Restores a trashed item. A rename is instant; when the original place is
/// on another device the item is copied as a job of the progress panel
/// (bytes, pause, cancel), so this blocks only a background thread.
pub fn restore_trash_item(item: &TrashItem) -> Result<(), String> {
    let target = restore_target(item)?;
    match std::fs::rename(&item.trash_file, &target) {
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

/// Copies `src` to the missing `dst` with progress, then removes `src`. A
/// failed or cancelled copy removes the partial `dst` and keeps `src`.
pub(crate) fn move_across_devices(src: &Path, dst: &Path, job: &crate::ops::Job) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    let (bytes, files) = tree_totals(src, &|| !job.proceed());
    job.total_bytes.store(bytes, Relaxed);
    job.total_files.store(files, Relaxed);
    let copied = copy_tree_progress(src, dst, job);
    if let Err(e) = copied {
        let _ = remove_any(dst);
        return Err(e);
    }
    remove_any(src).map_err(|e| format!("{}: {e}", src.display()))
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
/// pause/cancel between 1 MiB chunks. Keeps permissions, copies symlinks as links.
fn copy_tree_progress(src: &Path, dst: &Path, job: &crate::ops::Job) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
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
        std::fs::create_dir_all(dst).map_err(|e| err(dst, e))?;
        for entry in std::fs::read_dir(src).map_err(|e| err(src, e))? {
            let entry = entry.map_err(|e| err(src, e))?;
            copy_tree_progress(&entry.path(), &dst.join(entry.file_name()), job)?;
        }
        let _ = std::fs::set_permissions(dst, meta.permissions());
    } else if meta.is_file() {
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
            src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut r = std::fs::File::open(src).map_err(|e| err(src, e))?;
        let mut w = std::fs::File::create(dst).map_err(|e| err(dst, e))?;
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
        drop(w);
        let _ = std::fs::set_permissions(dst, meta.permissions());
        job.done_files.fetch_add(1, Relaxed);
    }
    Ok(())
}

/// Empties the user's trash as a job: counts `files/` and `info/` first,
/// then deletes with per-item progress, pause and cancel.
pub fn empty_trash_job(job: &crate::ops::Job) -> Result<(), String> {
    let Some(root) = trash_root() else {
        return Ok(());
    };
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::i18n::tr("подсчёт…").to_string();
    empty_trash_at(&root, &|| !job.proceed(), Some(&job.total_files), Some(&job.done_files))
}

/// Deletes everything in `<root>/files` and `<root>/info` (the trash folder
/// itself and its layout stay).
pub(crate) fn empty_trash_at(
    root: &Path,
    stop: &(dyn Fn() -> bool + Sync),
    total: Option<&std::sync::atomic::AtomicU64>,
    done: Option<&std::sync::atomic::AtomicU64>,
) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = Vec::new();
    // Files first, so a cancelled run leaves the info of what remains.
    for sub in ["files", "info"] {
        if let Ok(rd) = std::fs::read_dir(root.join(sub)) {
            entries.extend(rd.flatten().map(|e| e.path()));
        }
    }
    fast_delete_progress(&entries, stop, total, done)?;
    let _ = std::fs::remove_file(root.join("directorysizes"));
    Ok(())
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

/// `fast_delete_many` with a `stop` check (true = abort; may block while a job
/// is paused) and progress counters: `total` gets the number of files and
/// folders once they are counted, `done` is bumped per removed entry.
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
        t.store((files.len() + dirs.len()) as u64, Ordering::Relaxed);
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
                let next = { q.lock().unwrap().pop_front() };
                let Some(p) = next else { break };
                match std::fs::remove_file(&p) {
                    Ok(()) => {
                        if let Some(d) = done {
                            d.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(e) => {
                        let mut g = err_slot.lock().unwrap();
                        if g.is_none() {
                            *g = Some(format!("{}: {e}", p.display()));
                        }
                    }
                }
            });
        }
    });

    if let Some(e) = first_err.lock().unwrap().take() {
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
        std::fs::remove_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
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
                let next = { q.lock().unwrap().pop_front() };
                let Some((src, dst)) = next else { break };
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::copy(&src, &dst) {
                    let mut g = err_slot.lock().unwrap();
                    if g.is_none() {
                        *g = Some(format!("{}: {e}", src.display()));
                    }
                }
            });
        }
    });

    if let Some(e) = first_err.lock().unwrap().take() {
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
            && let Some(cb) = cell.lock().unwrap().as_ref()
        {
            cb(TrayEvent::OpenWindow);
        }
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        if let Some(cell) = TRAY_HANDLER.get()
            && let Some(cb) = cell.lock().unwrap().as_ref()
        {
            cb(TrayEvent::QuitApp);
        }
    }
}

/// Registers a StatusNotifierItem tray icon on the session D-Bus (KDE, GNOME AppIndicator, Waybar, XFCE).
pub fn start_tray(on_event: impl Fn(TrayEvent) + Send + Sync + 'static) {
    let cell = TRAY_HANDLER.get_or_init(|| Mutex::new(None));
    *cell.lock().unwrap() = Some(Box::new(on_event));
    if TRAY_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("folderfox-linux-tray".into())
        .spawn(|| {
            let service = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
            let _ = zbus::block_on(async {
                let conn = zbus::connection::Builder::session()?
                    .name(service.as_str())?
                    .serve_at("/StatusNotifierItem", FolderFoxSni)?
                    .build()
                    .await?;
                let _ = conn
                    .call_method(
                        Some("org.kde.StatusNotifierWatcher"),
                        "/StatusNotifierWatcher",
                        Some("org.kde.StatusNotifierWatcher"),
                        "RegisterStatusNotifierItem",
                        &(service.as_str(),),
                    )
                    .await;
                while TRAY_RUNNING.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                }
                Ok::<(), zbus::Error>(())
            });
        });
}

pub fn stop_tray() {
    TRAY_RUNNING.store(false, Ordering::SeqCst);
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
