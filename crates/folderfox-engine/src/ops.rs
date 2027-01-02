//! Shell integration: open with the default app, copy/move/delete through the
//! Windows shell (native progress, conflict dialogs, Recycle Bin), and the file
//! clipboard in Explorer's format (CF_HDROP + "Preferred DropEffect"), so
//! copy/paste works both ways between FolderFox and Explorer.

use crate::i18n::tr;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    Copy,
    Move,
    Recycle,
    DeletePermanently,
}

fn open_temp_dir(key_a: &str, key_b: &str) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key_a.as_bytes().iter().chain(b"\0").chain(key_b.as_bytes().iter()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let base = dirs::cache_dir()
        .map(|d| d.join("FolderFox").join("open"))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("folderfox-open-{}", std::process::id())));
    base.join(format!("{h:016x}"))
}

/// A new folder in `base` for the copy of a file from a phone. The copies of
/// earlier opens go, except those that were edited: they stay where they are,
/// a program may still have them open. So do those younger than `keep`.
#[cfg(any(windows, test))]
fn new_copy_dir(base: &Path, keep: std::time::Duration) -> std::io::Result<PathBuf> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    fn clear(dir: &Path) {
        for item in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let is_file = item.file_type().is_ok_and(|t| t.is_file());
            if is_file && !crate::cloud_vfs::is_stamp(&item.file_name().to_string_lossy()) {
                crate::cloud_vfs::discard_copy(&item.path());
            }
        }
    }
    // Older versions put the copy right here.
    clear(base);
    for item in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let young = item.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age < keep));
        if !young && item.file_type().is_ok_and(|t| t.is_dir()) {
            clear(&item.path());
            let _ = std::fs::remove_dir(item.path());
        }
    }
    std::fs::create_dir_all(base)?;
    loop {
        let dir = base.join(format!("{}-{}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            // Edits left by an earlier run that had the same process number.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Runs a shell file operation on a background thread. The shell shows its own
/// progress and conflict dialogs; the folder watcher picks up the result.
/// The returned receiver yields the outcome; a cancel in the shell's own
/// dialog counts as success.
pub fn run(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    run_for_window(folderfox_core::window_id::active_window(), op, sources, dest)
}

/// Copies one relative file path (`rel_path`, forward-slash separated) from
/// `src_root` into `dest_root` inside the disk queue worker, checking every
/// path component against symlinks/reparse points right before directory
/// creation and file write.
pub fn copy_relative_for_window(
    win: u64,
    src_root: PathBuf,
    dest_root: PathBuf,
    rel_path: std::ffi::OsString,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let (done_tx, done_rx) = futures::channel::oneshot::channel();
        if let Err(e) = queue::relative_copy_parts(&rel_path) {
            let _ = tx.send(Err(e));
            return;
        }
        let dest_dir = dest_root.join(Path::new(&rel_path).parent().unwrap_or(Path::new("")));
        queue::start_relative_copy_job(win, src_root, dest_root.clone(), rel_path, done_tx);
        let result = futures::executor::block_on(done_rx);
        let touched = Touched { dirs: vec![dest_root, dest_dir], ..Touched::default() };
        let touched = note_touched(touched);
        if let Ok(res) = result {
            let _ = tx.send(res);
        }
        crate::folder_sizes::after_operation(&touched.dirs, &touched.trees);
    });
    rx
}

/// Like [`run`], tagging the job and its resulting Undo record with an explicit
/// `window_id` instead of reading the process-global active window fallback.
pub fn run_for_window(
    win: u64,
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    run_for_window_guarded(win, op, sources, dest, ())
}

pub fn run_for_window_guarded(
    win: u64,
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
    guard: impl Send + 'static,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    // Debug trace on stderr: the operation, its paths and the outcome.
    let desc = std::env::var_os("FOLDERFOX_DEBUG").map(|_| format!("{op:?} {sources:?} -> {dest:?}"));
    if let Some(desc) = &desc {
        crate::debug_log!("op start: {desc}");
    }
    let count = sources.len();
    let (tx, rx) = futures::channel::oneshot::channel();
    // Move routing (archive/FS checks) and Touched deduplication off the GPUI thread.
    std::thread::spawn(move || {
        let touched = Touched::of(op, &sources, dest.as_deref());
        let inner = queue::with_window(win, || run_inner(op, sources, dest));
        let result = futures::executor::block_on(inner);
        drop(guard);
        // Also after an error or a cancel: part of the work may be done.
        let touched = note_touched(touched);
        if let Ok(result) = result {
            if let Some(desc) = &desc {
                crate::debug_log!("op done: {desc}: {result:?}");
            }
            folderfox_core::log::note(format!("{op:?}, {count} items: {}", result.as_ref().err().map_or("done".into(), |e| folderfox_core::log::cause(e))));
            let _ = tx.send(result);
        }
        crate::folder_sizes::after_operation(&touched.dirs, &touched.trees);
    });
    rx
}

/// What a finished operation changed, so that every pane showing it can read
/// it again: folder watchers do not see archives and are unreliable on
/// network drives.
#[derive(Debug, Default)]
pub struct Touched {
    /// Folders (also inside archives) whose direct items changed.
    dirs: Vec<PathBuf>,
    /// Items written into the destination: folders may have been merged.
    trees: Vec<PathBuf>,
    /// The last direct folder is a component prefix of every tree.
    has_common_dest: bool,
}

impl Touched {
    fn of(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Self {
        let mut t = Touched::default();
        if op != FileOp::Copy {
            let mut seen = std::collections::HashSet::with_capacity(sources.len().min(64));
            for p in sources.iter().filter_map(|s| s.parent()) {
                if seen.insert(p) {
                    t.dirs.push(p.to_path_buf());
                }
            }
        }
        if let Some(d) = dest {
            t.dirs.push(d.to_path_buf());
            t.trees.extend(sources.iter().filter_map(|s| s.file_name()).map(|n| d.join(n)));
            // Unix appends a single normal component. Windows joins can replace
            // a drive or normalize verbatim paths, so verify the prefix there.
            t.has_common_dest = !t.trees.is_empty()
                && (!cfg!(windows) || t.trees.iter().all(|tree| tree.starts_with(d)));
        }
        t
    }

    /// Every folder whose contents changed.
    pub fn folders(&self) -> impl Iterator<Item = &PathBuf> + Clone {
        self.dirs.iter().chain(&self.trees)
    }

    /// Whether a pane showing `dir` has to be read again.
    pub fn affects(&self, dir: &Path) -> bool {
        self.dirs.iter().any(|d| path_eq_aware(d, dir))
            || ((!self.has_common_dest || path_starts_with_aware(dir, self.dirs.last().unwrap()))
                && self.trees.iter().any(|t| path_starts_with_aware(dir, t)))
    }
}

/// Compares two paths case-sensitively when either is a cloud VFS URI, and
/// uses platform semantics (`path_eq`) for local paths.
pub(crate) fn path_eq_aware(a: &Path, b: &Path) -> bool {
    if crate::cloud_vfs::is_cloud(a) || crate::cloud_vfs::is_cloud(b) {
        a == b
    } else {
        crate::util::path_eq(a, b)
    }
}

/// Checks whether `path` is inside `base`, case-sensitively for cloud VFS URIs.
pub(crate) fn path_starts_with_aware(path: &Path, base: &Path) -> bool {
    if crate::cloud_vfs::is_cloud(path) || crate::cloud_vfs::is_cloud(base) {
        path.starts_with(base)
    } else {
        crate::util::path_starts_with(path, base)
    }
}

/// Finished operations by number; each window remembers the last one it saw.
static TOUCHED: std::sync::Mutex<(u64, std::collections::VecDeque<(u64, std::sync::Arc<Touched>)>)> =
    std::sync::Mutex::new((0, std::collections::VecDeque::new()));
const TOUCHED_KEEP: usize = 64;

/// Folders changed by something else than `run` (the Recycle Bin).
pub fn note_changed_dirs(dirs: Vec<PathBuf>) {
    note_touched(Touched { dirs, ..Touched::default() });
}

fn note_touched(t: Touched) -> std::sync::Arc<Touched> {
    let t = std::sync::Arc::new(t);
    let mut log = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    log.0 += 1;
    let n = log.0;
    log.1.push_back((n, t.clone()));
    if log.1.len() > TOUCHED_KEEP {
        let expired = log.1.pop_front();
        drop(log);
        drop(expired);
    }
    t
}

/// Operations finished after number `seen`, which is moved to the newest.
pub fn touched_since(seen: &mut u64) -> Vec<std::sync::Arc<Touched>> {
    let log = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    let from = std::mem::replace(seen, log.0);
    log.1.iter().filter(|(n, _)| *n > from).map(|(_, t)| t.clone()).collect()
}

fn run_inner(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    if sources.is_empty() {
        let _ = tx.send(Ok(()));
        return rx;
    }
    // Cloud accounts: copies and moves are jobs, deletes go to the service.
    if sources.iter().chain(dest.as_ref()).any(|p| crate::cloud_vfs::is_cloud(p)) {
        match crate::cloud_vfs::precheck(op, &sources, dest.as_deref()) {
            Err(e) => {
                let _ = tx.send(Err(e));
            }
            Ok(false) => {
                let _ = tx.send(Ok(()));
            }
            Ok(true) => match (op, dest) {
                (FileOp::Copy | FileOp::Move, Some(d)) => start_job(op, sources, d, tx),
                _ => return queue::start_cloud_delete_job(sources),
            },
        }
        return rx;
    }
    // Virtual app pages, Recent, Trash, and GVfs URIs are not real copy targets:
    // writing there would land relative to the working directory.
    let bad_endpoint = |p: &Path| {
        let loc = crate::location::Location::parse(p);
        loc.is_page()
            || matches!(
                loc,
                crate::location::Location::Trash
                    | crate::location::Location::Recent
                    | crate::location::Location::Gvfs { .. }
            )
    };
    if dest.as_ref().is_some_and(|d| bad_endpoint(d)) || sources.iter().any(|s| bad_endpoint(s)) {
        let _ = tx.send(Err(tr("сюда нельзя копировать: это не папка").into()));
        return rx;
    }
    // Archives: copying out extracts; copying in adds (zip and tar only),
    // also straight from another archive. A move in either direction is a
    // copy: putting a file into an archive keeps the original, and taking
    // one out never changes the archive. Only a delete inside rewrites it.
    let from_archive = sources.iter().any(|p| crate::fs::archive::is_inside(p));
    let into_archive = dest.as_ref().is_some_and(|d| crate::fs::archive::split(d).is_some() && !d.is_dir());
    let op = if (from_archive || into_archive) && op == FileOp::Move { FileOp::Copy } else { op };
    if into_archive {
        let Some((arc, _)) = dest.as_ref().and_then(|d| crate::fs::archive::split(d)) else {
            let _ = tx.send(Err(tr("сюда нельзя копировать: это не папка").into()));
            return rx;
        };
        if !crate::fs::archive::writable(&arc) {
            let _ = tx.send(Err(tr("в архив этого формата добавлять нельзя: только zip и tar").into()));
            return rx;
        }
        if crate::util::path_inside_any(&arc, &sources) {
            let _ = tx.send(Err(tr("нельзя добавить архив в самого себя").into()));
            return rx;
        }
        // A job of the progress panel: bytes, pause and cancel like any copy.
        start_archive_job(op, sources, dest.unwrap_or_default(), tx);
        return rx;
    }
    if from_archive {
        // Archive entries have no Recycle Bin; only explicit DeletePermanently
        // (confirmed by the user) may rewrite an archive to remove entries.
        if op == FileOp::Recycle {
            let _ = tx.send(Err(tr("Из архива нельзя удалить в корзину").into()));
            return rx;
        }
        // Deleting inside an archive rewrites it, which only zip and tar
        // allow; copying out works for every format.
        if op != FileOp::Copy
            && !sources.iter().all(|s| crate::fs::archive::split(s).is_some_and(|(arc, _)| crate::fs::archive::writable(&arc)))
        {
            let _ = tx.send(Err(tr("архив этого формата открыт только для чтения: из него можно лишь копировать").into()));
            return rx;
        }
        // A delete has no destination: the job is shown against the archive.
        let dest = dest.or_else(|| sources.first().and_then(|s| crate::fs::archive::split(s)).map(|(arc, _)| arc));
        start_archive_job(op, sources, dest.unwrap_or_default(), tx);
        return rx;
    }
    let shell = sources
        .iter()
        .chain(dest.as_ref())
        .any(|p| matches!(crate::location::Location::parse(p), crate::location::Location::Shell(_)));
    if let (FileOp::Copy | FileOp::Move, Some(d)) = (op, &dest) {
        // Fast lexical check on the UI thread; the full `(dev, ino)` ancestor
        // check runs off the UI thread in `ops_queue::start_job` so large
        // selections on network shares never stall the window.
        let lexical_self = sources.iter().any(|s| path_starts_with_aware(d, s));
        if lexical_self {
            let _ = tx.send(Err(tr("нельзя копировать или перемещать папку в саму себя").into()));
            return rx;
        }
        // Moving into the folder the items are already in does nothing.
        if op == FileOp::Move && sources.iter().all(|s| s.parent().is_some_and(|p| path_eq_aware(p, d))) {
            let _ = tx.send(Ok(()));
            return rx;
        }
    }
    // Copies and moves go through FolderFox's own progress panel; local paths
    // use the native copy worker, while phones (MTP) use IFileOperation with a
    // progress sink and preflight safety checks.
    if let (FileOp::Copy | FileOp::Move, Some(dest)) = (op, &dest) {
        if shell {
            queue::start_shell_transfer_job(op, sources, dest.clone(), tx);
        } else {
            start_job(op, sources, dest.clone(), tx);
        }
        return rx;
    }
    // Plain deletes and trashing are jobs too (progress, pause, cancel); the
    // shell path (phones) keeps the shell's own dialog. Protected-path validation
    // runs inside the background worker so mass deletes never stall the UI thread.
    if !shell && matches!(op, FileOp::Recycle | FileOp::DeletePermanently) {
        return queue::start_delete_job(op, sources);
    }
    std::thread::spawn(move || {
        if op == FileOp::DeletePermanently
            && let Some(bad) = sources.iter().find(|p| is_protected_delete_target(p))
        {
            let _ = tx.send(Err(crate::i18n::trf(
                "Запрещено безвозвратное удаление системного каталога: {}",
                &[&bad.display()],
            )));
            return;
        }
        let _watch_guard = if matches!(op, FileOp::Recycle | FileOp::DeletePermanently | FileOp::Move) {
            Some(crate::hooks::suspend_watches(&sources))
        } else {
            None
        };
        let result = if shell {
            imp::shell_op(op, &sources, dest.as_deref())
        } else {
            imp::file_op(op, &sources, dest.as_deref())
        };
        if let Err(e) = &result {
            crate::debug_log!("file operation {op:?} failed: {e:?}");
        }
        let _ = tx.send(result);
    });
    rx
}

/// Rejects filesystem roots, critical OS directories and the user's home root
/// from irreversible recursive deletion (`Shift+Del`).
pub(crate) fn is_protected_delete_target(path: &Path) -> bool {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if resolved.parent().is_none() {
        return true;
    }
    if let Some(home) = dirs::home_dir() {
        let home_c = std::fs::canonicalize(&home).unwrap_or(home);
        if crate::util::path_eq(&resolved, &home_c) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        if is_protected_windows_path(&s, &sys_drive) {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        const PROTECTED: &[&str] = &[
            "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib64",
            "/opt", "/proc", "/root", "/run", "/sbin", "/srv", "/sys", "/tmp", "/usr", "/var",
        ];
        #[cfg(target_os = "macos")]
        if is_protected_macos_path(&resolved) {
            return true;
        }
        if let Some(s) = resolved.to_str() {
            let trimmed = if s.len() > 1 { s.trim_end_matches('/') } else { s };
            if PROTECTED.contains(&trimmed) {
                return true;
            }
        }
    }
    false
}

#[cfg(any(target_os = "macos", test))]
fn is_protected_macos_path(path: &Path) -> bool {
    const SYSTEM: &[&str] = &[
        "/Applications", "/Library", "/System", "/Users", "/Volumes", "/cores", "/private",
        "/private/etc", "/private/tmp", "/private/var", "/System/Volumes/Data",
    ];
    let mut trimmed = path.as_os_str().as_encoded_bytes();
    while trimmed.len() > 1 && trimmed.ends_with(b"/") {
        trimmed = &trimmed[..trimmed.len() - 1];
    }
    path.parent().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(std::ffi::OsStr::new("/Volumes")))
        || SYSTEM.iter().any(|dir| trimmed.eq_ignore_ascii_case(dir.as_bytes()))
}

#[test]
fn macos_delete_guard_protects_volume_roots_and_firmlinks() {
    for path in ["/Volumes/Work", "/volumes/work", "/Volumes/Work/", "/System", "/System/", "/private/etc", "/Users", "/Applications", "/Applications/"] {
        assert!(is_protected_macos_path(Path::new(path)));
    }
    assert!(!is_protected_macos_path(Path::new("/Volumes/Work/photos")));
    assert!(!is_protected_macos_path(Path::new("/Users/test/file")));
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn is_protected_windows_path(raw: &str, sys_drive: &str) -> bool {
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let norm = stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if norm.len() <= 2 && norm.ends_with(':') {
        return true;
    }
    let drive = sys_drive.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    for sub in ["\\windows", "\\program files", "\\program files (x86)", "\\users", "\\programdata"] {
        if norm == format!("{drive}{sub}") {
            return true;
        }
    }
    false
}

/// Moves `paths` to the system Trash / Recycle Bin synchronously.
pub fn trash_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let _watch_guard = crate::hooks::suspend_watches(paths);
    imp::file_op(FileOp::Recycle, paths, None)
}

/// A free "name (копия).ext" next to `path`.
pub fn unique_sibling(path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or(Path::new(""));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (&name[..], ""),
    };
    (1..)
        .map(|n| {
            let suffix = crate::i18n::copy_suffix(n);
            dir.join(format!("{stem}{suffix}{ext}"))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// Renames an item that only exists in the shell namespace (MTP).
pub fn shell_rename(item: &Path, name: &str) -> std::io::Result<()> {
    imp::shell_rename(item, name).map_err(std::io::Error::other)
}

/// Creates a folder in a shell namespace folder (MTP).
pub fn shell_new_folder(parent: &Path, name: &str) -> std::io::Result<()> {
    imp::shell_new_folder(parent, name).map_err(std::io::Error::other)
}

const MTP_SCAN_MAX_ENTRIES: usize = 200_000;
const MTP_SCAN_MAX_DEPTH: usize = 64;

/// Checks whether an MTP destination reports enough free space for `required` bytes.
/// When the device does not report free space (`None`), the transfer is allowed to proceed.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn check_mtp_space(required: u64, free: Option<u64>) -> Result<(), String> {
    if let Some(avail) = free
        && required > avail
    {
        return Err(tr("Недостаточно места на устройстве").into());
    }
    Ok(())
}

/// Computes `(total_bytes, total_files)` for local (non-shell) source paths with a bounded
/// recursive walk, stopping early if `cancel` is set.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn scan_local_source_totals(
    sources: &[PathBuf],
    cancel: &std::sync::atomic::AtomicBool,
) -> (u64, u64) {
    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = sources
        .iter()
        .filter(|p| !matches!(crate::location::Location::parse(p), crate::location::Location::Shell(_)))
        .map(|p| (p.clone(), 0))
        .collect();
    while let Some((path, depth)) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) || visited >= MTP_SCAN_MAX_ENTRIES {
            break;
        }
        visited += 1;
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            total_bytes = total_bytes.saturating_add(meta.len());
            total_files = total_files.saturating_add(1);
        } else if meta.is_dir() && !meta.file_type().is_symlink() && depth < MTP_SCAN_MAX_DEPTH {
            if let Ok(rd) = std::fs::read_dir(&path) {
                for entry in rd.flatten() {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed)
                        || visited + stack.len() >= MTP_SCAN_MAX_ENTRIES
                    {
                        break;
                    }
                    stack.push((entry.path(), depth + 1));
                }
            }
        }
    }
    (total_bytes, total_files)
}

/// Maps `IFileOperationProgressSink::UpdateProgress(work_total, work_sofar)` into
/// `(done_bytes, total_bytes)` for `Job`, scaling against `known_total_bytes` when known.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn map_shell_progress(
    known_total_bytes: u64,
    work_total: u32,
    work_sofar: u32,
) -> Option<(u64, u64)> {
    if work_total == 0 {
        return None;
    }
    let clamped = work_sofar.min(work_total) as u128;
    let total_u = work_total as u128;
    if known_total_bytes > 0 {
        let done = ((known_total_bytes as u128) * clamped / total_u) as u64;
        Some((done.min(known_total_bytes), known_total_bytes))
    } else {
        Some((clamped as u64, work_total as u64))
    }
}

/// Tracks the item currently being written during a shell/MTP transfer so that
/// newly created partial items can be cleaned up on abort/failure without ever
/// deleting pre-existing destination files.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct MtpPartialTracker<T> {
    in_flight: Option<(T, bool)>,
    cleanup: Vec<T>,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl<T> Default for MtpPartialTracker<T> {
    fn default() -> Self {
        Self { in_flight: None, cleanup: Vec::new() }
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl<T> MtpPartialTracker<T> {
    /// Records the start of a copy/move item. `existed_before` must be `true`
    /// whenever the destination item already existed or its existence could not be confirmed.
    pub(crate) fn on_pre_item(&mut self, target: T, existed_before: bool) {
        self.in_flight = Some((target, existed_before));
    }

    /// Records completion of the current item. When `!succeeded` and the item did not
    /// exist beforehand, queues `newly_created` (or the pre-recorded target) for cleanup.
    pub(crate) fn on_post_item(&mut self, succeeded: bool, newly_created: Option<T>) {
        if let Some((fallback, existed_before)) = self.in_flight.take()
            && !succeeded
            && !existed_before
        {
            self.cleanup.push(newly_created.unwrap_or(fallback));
        }
    }

    /// Finishes tracking after `PerformOperations()` returns. When `aborted` is true and
    /// an item was still in flight without pre-existing, it is also queued for cleanup.
    pub(crate) fn finish(&mut self, aborted: bool) -> Vec<T> {
        if aborted
            && let Some((fallback, existed_before)) = self.in_flight.take()
            && !existed_before
        {
            self.cleanup.push(fallback);
        } else {
            self.in_flight = None;
        }
        std::mem::take(&mut self.cleanup)
    }
}

/// What a drop does, Explorer style: Shift moves, Ctrl copies, otherwise move
/// within the same drive and copy across drives. None when nothing would
/// happen (dropping into the folder the items are already in, or a folder
/// into itself). Delegates to [`crate::location::transfer_plan`] so hints and
/// execution can never disagree.
#[allow(dead_code)]
pub fn drop_op(sources: &[PathBuf], dest: &Path, shift: bool, ctrl: bool) -> Option<FileOp> {
    let dest_loc = crate::location::Location::parse(dest);
    let dest_is_archive_row = matches!(dest_loc, crate::location::Location::Local(_))
        && crate::fs::archive::is_archive_name(&crate::fs::display_name(dest).to_lowercase());
    crate::location::transfer_plan(
        None,
        sources,
        dest,
        &dest_loc,
        crate::location::TransferMods { shift, ctrl },
        dest_is_archive_row,
    )
    .ok()
    .map(crate::location::TransferPlan::to_file_op)
}

/// Unix: same `st_dev` (one stat each); an unreadable path counts as another volume.
/// Drag-move planning uses cached mount lookups (`location::same_drive_fast`) instead.
#[cfg(unix)]
#[allow(dead_code)]
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::symlink_metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
#[allow(dead_code)]
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| {
        p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase())
    };
    root(a) == root(b)
}

/// Puts files on the system clipboard. `cut` marks them to be moved on paste.
pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    // Cloud items live in FolderFox's own clipboard: the system one cannot carry them.
    if paths.iter().any(|p| crate::cloud_vfs::is_cloud(p)) {
        crate::cloud_vfs::clip_set(paths, cut);
        return Ok(());
    }
    crate::cloud_vfs::clip_clear();
    imp::clipboard_set(paths, cut)
}

/// `file:///a%20b` URI of a path (used by the Linux clipboard helper).
#[cfg(target_os = "linux")]
pub(crate) fn uri_encode(path: &Path) -> String {
    freedesktop::uri_encode(path)
}

/// Test-only clipboard override so headless tests never depend on the host
/// clipboard or its helper tools.
#[cfg(any(test, feature = "test-util"))]
static TEST_CLIPBOARD: std::sync::Mutex<Option<(Vec<PathBuf>, bool)>> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-util"))]
pub fn set_clipboard_for_test(paths: &[PathBuf], cut: bool) {
    *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some((paths.to_vec(), cut));
}

#[cfg(any(test, feature = "test-util"))]
pub fn clear_clipboard_for_test() {
    *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Drops the in-process clipboard state (after a cut was pasted).
pub fn clipboard_forget() {
    #[cfg(any(test, feature = "test-util"))]
    {
        *TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    crate::cloud_vfs::clip_clear();
    imp::clipboard_forget()
}

/// Reads files from the system clipboard; the flag is true for a cut.
pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
    #[cfg(any(test, feature = "test-util"))]
    if let Some(entry) = TEST_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(entry);
    }
    imp::clipboard_get()
}

/// Pastes virtual clipboard files (Outlook, WinZip, RDP) or clipboard text/image
/// directly into `dest` when no regular `CF_HDROP` files are on the clipboard.
/// Gives what was written and an error per file that was not.
pub fn paste_virtual_or_content(dest: &Path) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    // Text and images are not uploaded to a cloud from the clipboard.
    if crate::cloud_vfs::is_cloud(dest) {
        return Ok(Default::default());
    }
    #[cfg(windows)]
    {
        if folderfox_win::vfiles::has_virtual_files() {
            return folderfox_win::vfiles::paste_virtual_files(dest);
        }
        folderfox_win::vfiles::paste_text_or_image_as_file(dest, tr("Изображение из буфера"), tr("Текст из буфера"))
            .map(|opt| (opt.into_iter().collect(), Vec::new()))
    }
    #[cfg(not(windows))]
    {
        imp::paste_content_as_file(dest).map(|written| (written, Vec::new()))
    }
}

#[path = "ops_open.rs"]
mod opening;
#[path = "ops_links.rs"]
mod links;
pub use opening::{open, open_batch, open_failures_message_with_count};
#[cfg(not(windows))]
use opening::OpenOutcome;
#[cfg(test)]
use opening::*;
pub use links::{
    LinkKind, ShortcutError, create_shortcut, link_kinds, location_of, make_links, open_terminal, resolve_shortcut,
    share, shell_verb,
};
pub use links::split_command;

// ---------------------------------------------------------------- copy queue

#[path = "ops_queue.rs"]
mod queue;
#[path = "ops_mv.rs"]
mod mv;
pub use queue::{
    Conflict, ExtractOutcome, JOBS, Job, JobKind, configure_queue, empty_trash_job,
    finish_plugin_job, has_active_jobs, has_waiting_user_job, plugin_job, run_task_job,
};
pub use queue::{acquire_activity, has_background_activity};
#[cfg(windows)]
pub(crate) use queue::delete_bin_items;
use queue::{start_archive_job, start_fetch_job, start_job};

#[cfg(test)]
thread_local! {
    /// Tests: the last rename of [`move_across`] fails as if the name was taken.
    pub(crate) static FAIL_FINAL_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why [`move_across`] failed, and where the item is now when it is no
/// longer at `from` (left in its hidden folder, or at the target).
#[derive(Debug, PartialEq)]
pub struct Across {
    pub message: String,
    pub now_at: Option<PathBuf>,
}

impl Across {
    fn just(message: impl Into<String>) -> Self {
        Self { message: message.into(), now_at: None }
    }
}

/// Moves `from` to the free path `to` on another file system: copy, then
/// delete, as a move job does, without a panel. For undo, where a rename
/// cannot cross volumes. A job keeps the name, so for another one ("keep
/// both" gave it "a (2)") it moves into a hidden folder next to `to` first
/// and is renamed there; if that rename fails, the error says where it is.
pub fn move_across(from: &Path, to: &Path) -> Result<(), Across> {
    let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else {
        return Err(Across::just(tr("плохое имя")));
    };
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(Across::just(crate::i18n::trf("Уже существует: {}", &[&crate::fs::display_name(to)])));
    }
    if from.file_name() != Some(name) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stage = dir.join(format!(
            ".folderfox-undo-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let Some(own) = from.file_name() else {
            return Err(Across::just(tr("плохое имя")));
        };
        std::fs::create_dir(&stage).map_err(|e| Across::just(format!("{}: {e}", stage.display())))?;
        let staged = stage.join(own);
        if let Err(e) = move_across(from, &staged) {
            let _ = std::fs::remove_dir(&stage);
            return Err(e);
        }
        // Same file system now: atomic no-replace rename so a file created
        // concurrently at `to` is never overwritten.
        #[cfg(test)]
        let forced_fail = FAIL_FINAL_RENAME.with(|f| f.get());
        #[cfg(not(test))]
        let forced_fail = false;
        let renamed = if forced_fail {
            Err(crate::i18n::trf("Уже существует: {}", &[&crate::fs::display_name(to)]))
        } else {
            folderfox_core::fsmove::rename_no_replace(&staged, to).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    crate::i18n::trf("Уже существует: {}", &[&crate::fs::display_name(to)])
                } else {
                    format!("{}: {e}", to.display())
                }
            })
        };
        if let Err(message) = renamed {
            return Err(Across { message, now_at: Some(staged) });
        }
        let _ = std::fs::remove_dir(&stage);
        return Ok(());
    }
    let sources = [from.to_path_buf()];
    let job = queue::new_job(FileOp::Move, &sources, dir.to_path_buf());
    // Nothing may ask: no one sees this job.
    *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Skip);
    let moved = queue::run_job_undo_into(&job, &sources, dir, &mut Default::default());
    // Only NotFound proves the source actually moved away (PermissionDenied etc. do not).
    let gone = matches!(std::fs::symlink_metadata(from), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let now_at = (gone && std::fs::symlink_metadata(to).is_ok()).then(|| to.to_path_buf());
    match moved {
        Err(message) => Err(Across { message, now_at }),
        Ok(_) if !gone => Err(Across::just(crate::i18n::trf("Не удалось вернуть {}", &[&crate::fs::display_name(from)]))),
        Ok(_) => Ok(()),
    }
}

/// Downloads a cloud file into the cache as a progress-panel job; the
/// receiver yields the local copy.
pub fn cloud_fetch_job(path: PathBuf) -> futures::channel::oneshot::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    start_fetch_job(path, tx);
    rx
}

/// Unpacks `archives` into `dest` as a progress-panel job with pause and cancel.
/// `subfolder`: each into a folder of its own; `tidy`: only those with several
/// items at the top.
pub fn extract_job(
    archives: Vec<PathBuf>,
    dest: PathBuf,
    subfolder: bool,
    tidy: bool,
    password: Option<String>,
) -> futures::channel::oneshot::Receiver<ExtractOutcome> {
    let (tx, rx) = futures::channel::oneshot::channel();
    queue::start_extract_job(archives, dest, subfolder, tidy, password, tx);
    rx
}

/// Packs `sources` into the archive `arc` as a progress-panel job (cancel stops it).
pub fn pack_job(
    arc: PathBuf,
    sources: Vec<PathBuf>,
    how: crate::fs::archive::Packing,
) -> futures::channel::oneshot::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    queue::start_pack_job(arc, sources, how, tx);
    rx
}
#[cfg(windows)]
use queue::FAST_RECYCLE;
#[cfg(test)]
use queue::{DiskScheduler, new_job, run_job_undo};

#[cfg(windows)]
#[path = "ops_win.rs"]
mod imp;

#[cfg(not(windows))]
#[path = "ops_unix.rs"]
mod imp;

#[cfg(all(not(windows), not(target_os = "macos")))]
#[path = "ops_freedesktop.rs"]
mod freedesktop;

#[cfg(test)]
#[path = "ops_tests.rs"]
mod tests;

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "ops_bench.rs"]
mod bench;
