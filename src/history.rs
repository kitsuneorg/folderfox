//! Undo / Redo stack for reversible filesystem actions (rename, batch rename,
//! new folder, move, and copy). Conflicts are always checked beforehand so undo
//! never overwrites existing files, and copy undo moves items to Trash/Recycle
//! rather than permanently deleting them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, mpsc};

use crate::i18n::{tr, trf};

const MAX_STACK: usize = 50;

#[derive(Clone, Debug)]
pub enum UndoEntry {
    Rename { from: PathBuf, to: PathBuf },
    BatchRename(Vec<(PathBuf, PathBuf)>),
    /// An interrupted rollback. Keep the requested names for the next
    /// inverse, even if some items currently have temporary names.
    BatchRenameBack { pairs: Vec<(PathBuf, PathBuf)>, current: Vec<PathBuf> },
    NewFolder(PathBuf),
    /// A file created from the menu with these contents.
    NewFile { path: PathBuf, bytes: Vec<u8> },
    /// An overwrite has no saved original. Never silently undo an older job.
    Partial { reversible: Option<Box<UndoEntry>>, replacements: usize },
    Move(Vec<(PathBuf, PathBuf)>),
    /// A move whose undo failed halfway: (where it came from, where the
    /// user put it, where it is now). Undo brings it from where it is now;
    /// redo puts it where the user put it, never in the hidden folder.
    MoveBack(Vec<(PathBuf, PathBuf, PathBuf)>),
    /// A folder-merge move that also created destination folders and/or pruned
    /// emptied source folders (including moving empty subdirectories).
    MoveMerge {
        moves: Vec<(PathBuf, PathBuf)>,
        /// Destination directories newly created by the forward move (shallowest first).
        created_dirs: Vec<PathBuf>,
        /// Source directories removed once empty by the forward move (shallowest first).
        pruned_dirs: Vec<PathBuf>,
    },
    /// A MoveMerge whose undo failed halfway: preserves current locations of
    /// moved items alongside both directory lists for retry and redo.
    MoveMergeBack {
        moves: Vec<(PathBuf, PathBuf, PathBuf)>,
        created_dirs: Vec<PathBuf>,
        pruned_dirs: Vec<PathBuf>,
    },
    #[allow(dead_code)]
    Copy(Vec<PathBuf>),
    /// Manifest of files and newly created directories from a Copy job:
    /// Undo only trashes files that are still unchanged and removes only empty dirs.
    CopyManifest {
        files: Vec<CopiedFile>,
        dirs: Vec<PathBuf>,
    },
    /// Renaming an entry inside a writable archive from `from` to `to`.
    ArchiveRename { archive: PathBuf, from: String, to: String },
    /// Top-level entries added into a writable archive; undo removes them again.
    ArchiveAdd { archive: PathBuf, entries: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiedFile {
    pub path: PathBuf,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
    pub sha256: Option<[u8; 32]>,
    /// Raw symlink target (`read_link`) when the copied item is a symlink.
    pub link_target: Option<PathBuf>,
    /// `(dev, ino, ctime, ctime_nsec)` on Unix: kernel-updated on any write,
    /// rename-over, or `utimensat` mtime spoof, protecting Undo even when
    /// `sha256` is omitted (e.g. `FICLONE` / `copy_file_range`).
    #[cfg(unix)]
    pub unix_identity: Option<(u64, u64, i64, i64)>,
}

impl CopiedFile {
    /// Builds a `CopiedFile` directly from the metadata of an already-open
    /// published file handle without re-reading the path from disk.
    pub fn from_open_file(path: PathBuf, meta: &std::fs::Metadata, sha256: Option<[u8; 32]>) -> Self {
        #[cfg(unix)]
        let unix_identity = {
            use std::os::unix::fs::MetadataExt as _;
            Some((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
        };
        Self {
            path,
            len: meta.len(),
            modified: meta.modified().ok(),
            sha256,
            link_target: None,
            #[cfg(unix)]
            unix_identity,
        }
    }

    pub fn from_disk(path: PathBuf, sha256: Option<[u8; 32]>) -> Self {
        let meta = std::fs::symlink_metadata(&path).ok();
        if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
            let link_target = std::fs::read_link(&path).ok();
            return Self {
                path,
                len: 0,
                modified: None,
                sha256: None,
                link_target,
                #[cfg(unix)]
                unix_identity: None,
            };
        }
        let len = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        #[cfg(unix)]
        let unix_identity = meta.as_ref().map(|m| {
            use std::os::unix::fs::MetadataExt as _;
            (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
        });
        Self {
            path,
            len,
            modified,
            sha256,
            link_target: None,
            #[cfg(unix)]
            unix_identity,
        }
    }

    #[cfg(unix)]
    pub fn from_link(path: PathBuf, target: PathBuf) -> Self {
        Self {
            path,
            len: 0,
            modified: None,
            sha256: None,
            link_target: Some(target),
            #[cfg(unix)]
            unix_identity: None,
        }
    }

    pub fn unchanged_on_disk(&self) -> bool {
        use sha2::Digest as _;
        use std::io::Read as _;
        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return false;
        };
        if let Some(expected_target) = &self.link_target {
            if !meta.file_type().is_symlink() {
                return false;
            }
            return std::fs::read_link(&self.path).ok().as_deref() == Some(expected_target.as_path());
        }
        if meta.file_type().is_symlink() {
            return false;
        }
        if !meta.is_file() || meta.len() != self.len {
            return false;
        }
        if self.modified.is_some() && meta.modified().ok() != self.modified {
            return false;
        }
        #[cfg(unix)]
        if let Some(expected_id) = self.unix_identity {
            use std::os::unix::fs::MetadataExt as _;
            let now_id = (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec());
            if now_id != expected_id {
                return false;
            }
        }
        if let Some(expected) = self.sha256 {
            let Ok(mut f) = std::fs::File::open(&self.path) else {
                return false;
            };
            let mut hasher = sha2::Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => hasher.update(&buf[..n]),
                    Err(_) => return false,
                }
            }
            if hasher.finalize().as_slice() != expected.as_slice() {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug)]
pub struct UndoResult {
    pub message: String,
    pub affected_dirs: Vec<PathBuf>,
}

static NEXT_ENTRY_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_entry_id() -> u64 {
    NEXT_ENTRY_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug)]
struct ScopedEntry {
    id: u64,
    window_id: u64,
    entry: UndoEntry,
}

#[derive(Default)]
struct Stacks {
    undo: Vec<ScopedEntry>,
    redo: Vec<ScopedEntry>,
    record_gen: u64,
    /// Per-window monotonic operation counter so activity in Window B never
    /// suppresses Redo creation or Redo retry preservation in Window A.
    window_gens: Option<HashMap<u64, u64>>,
    /// Window IDs already closed/released: late-finishing background ops from a
    /// closed window record under `0` so Ctrl+Z in a new window still sees them.
    closed_windows: Option<std::collections::HashSet<u64>>,
    in_flight: usize,
    in_flight_replaced: Vec<PathBuf>,
}

impl Stacks {
    fn window_gen(&self, window_id: u64) -> u64 {
        if window_id == 0 {
            self.record_gen
        } else {
            self.window_gens.as_ref().and_then(|m| m.get(&window_id).copied()).unwrap_or(0)
        }
    }

    fn resolve_window_id(&self, window_id: u64) -> u64 {
        if window_id != 0
            && self.closed_windows.as_ref().is_some_and(|c| c.contains(&window_id))
        {
            0
        } else {
            window_id
        }
    }

    fn bump_gen(&mut self, window_id: u64) {
        self.record_gen = self.record_gen.wrapping_add(1);
        if window_id != 0 {
            let map = self.window_gens.get_or_insert_with(HashMap::new);
            let slot = map.entry(window_id).or_insert(0);
            *slot = slot.wrapping_add(1);
        }
    }
}

static STACKS: Mutex<Stacks> = Mutex::new(Stacks {
    undo: Vec::new(),
    redo: Vec::new(),
    record_gen: 0,
    window_gens: None,
    closed_windows: None,
    in_flight: 0,
    in_flight_replaced: Vec::new(),
});
/// Serializes actual filesystem undo/redo I/O across threads and windows without blocking `record()`.
static APPLY_LOCK: Mutex<()> = Mutex::new(());

/// `(is_redo, window_id (0 = any window), reply)`
type HistoryJob = (bool, u64, mpsc::SyncSender<Result<UndoResult, String>>);
static WORKER: OnceLock<mpsc::Sender<HistoryJob>> = OnceLock::new();

fn worker_tx() -> &'static mpsc::Sender<HistoryJob> {
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<HistoryJob>();
        let spawned = std::thread::Builder::new()
            .name("folderfox-history".into())
            .spawn(move || {
                while let Ok((is_redo, win_id, reply)) = rx.recv() {
                    let _activity = crate::ops::acquire_activity();
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if is_redo {
                            redo_for_window(win_id)
                        } else {
                            undo_for_window(win_id)
                        }
                    }))
                    .unwrap_or_else(|payload| {
                        crate::debug_log!("history worker panicked: {}", panic_message(payload));
                        Err(tr("Операция прервана из-за внутренней ошибки").to_string())
                    });
                    let _ = reply.send(res);
                }
            });
        if let Err(e) = spawned {
            // The receiver is dropped with the failed closure, so enqueueing
            // fails cleanly into the unavailable-queue fallback.
            crate::debug_log!("history worker spawn failed: {e}");
        }
        tx
    })
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Enqueues an undo operation scoped to `window_id` so Ctrl+Z in Window B
/// never silently undoes a file operation performed in Window A.
pub fn dispatch_undo_for_window(window_id: u64) -> mpsc::Receiver<Result<UndoResult, String>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if worker_tx().send((false, window_id, reply_tx)).is_err() {
        let (fb_tx, fb_rx) = mpsc::sync_channel(1);
        let _ = fb_tx.send(Err(tr("Очередь отмены недоступна").to_string()));
        return fb_rx;
    }
    reply_rx
}

/// Enqueues a redo operation scoped to `window_id`.
pub fn dispatch_redo_for_window(window_id: u64) -> mpsc::Receiver<Result<UndoResult, String>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if worker_tx().send((true, window_id, reply_tx)).is_err() {
        let (fb_tx, fb_rx) = mpsc::sync_channel(1);
        let _ = fb_tx.send(Err(tr("Очередь отмены недоступна").to_string()));
        return fb_rx;
    }
    reply_rx
}

/// Re-homes a closing window's undo/redo entries to the shared scope (`0`) so
/// Ctrl+Z in a newly opened window (e.g. after hiding to tray) can still undo
/// operations performed before the previous window closed.
pub fn release_window(window_id: u64) {
    if window_id == 0 {
        return;
    }
    let mut guard = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let s = &mut *guard;
    for entry in s.undo.iter_mut().chain(s.redo.iter_mut()) {
        if entry.window_id == window_id {
            entry.window_id = 0;
        }
    }
    if let Some(map) = s.window_gens.as_mut() {
        map.remove(&window_id);
    }
    let closed = s.closed_windows.get_or_insert_with(std::collections::HashSet::new);
    if closed.len() >= 256 {
        closed.clear();
    }
    closed.insert(window_id);
}

fn trim_stack(stack: &mut Vec<ScopedEntry>) {
    if stack.len() > MAX_STACK {
        let extra = stack.len() - MAX_STACK;
        stack.drain(..extra);
    }
}

fn pop_for_window(stack: &mut Vec<ScopedEntry>, window_id: u64) -> Option<ScopedEntry> {
    if window_id == 0 {
        return stack.pop();
    }
    let idx = stack
        .iter()
        .rposition(|s| s.window_id == window_id || s.window_id == 0)?;
    Some(stack.remove(idx))
}

/// True if `entry_path` collides with any replaced destination (same path,
/// ancestor, or descendant).
fn path_collides(entry_path: &Path, replaced: &[PathBuf]) -> bool {
    let ek = crate::util::path_key(entry_path);
    replaced.iter().any(|r| {
        let rk = crate::util::path_key(r);
        ek == rk || entry_path.starts_with(r) || r.starts_with(entry_path)
    })
}

fn strip_replaced(entry: UndoEntry, replaced: &[PathBuf]) -> Option<UndoEntry> {
    if replaced.is_empty() {
        return Some(entry);
    }
    match entry {
        UndoEntry::Rename { ref to, .. } if path_collides(to, replaced) => None,
        UndoEntry::NewFile { ref path, .. } if path_collides(path, replaced) => None,
        UndoEntry::BatchRename(mut pairs) => {
            pairs.retain(|(_, to)| !path_collides(to, replaced));
            (!pairs.is_empty()).then_some(UndoEntry::BatchRename(pairs))
        }
        UndoEntry::BatchRenameBack { pairs, current } => {
            let mut kept_pairs = Vec::with_capacity(pairs.len());
            let mut kept_cur = Vec::with_capacity(current.len());
            for (p, c) in pairs.into_iter().zip(current.into_iter()) {
                if !path_collides(&p.1, replaced) && !path_collides(&c, replaced) {
                    kept_pairs.push(p);
                    kept_cur.push(c);
                }
            }
            (!kept_pairs.is_empty()).then_some(UndoEntry::BatchRenameBack { pairs: kept_pairs, current: kept_cur })
        }
        UndoEntry::Move(mut pairs) => {
            pairs.retain(|(_, dst)| !path_collides(dst, replaced));
            (!pairs.is_empty()).then_some(UndoEntry::Move(pairs))
        }
        UndoEntry::MoveBack(mut triples) => {
            triples.retain(|(_, dst, now)| !path_collides(dst, replaced) && !path_collides(now, replaced));
            (!triples.is_empty()).then_some(UndoEntry::MoveBack(triples))
        }
        UndoEntry::MoveMerge { mut moves, created_dirs, pruned_dirs } => {
            moves.retain(|(_, dst)| !path_collides(dst, replaced));
            (!moves.is_empty() || !created_dirs.is_empty() || !pruned_dirs.is_empty())
                .then_some(UndoEntry::MoveMerge { moves, created_dirs, pruned_dirs })
        }
        UndoEntry::MoveMergeBack { mut moves, created_dirs, pruned_dirs } => {
            moves.retain(|(_, dst, now)| !path_collides(dst, replaced) && !path_collides(now, replaced));
            (!moves.is_empty() || !created_dirs.is_empty() || !pruned_dirs.is_empty())
                .then_some(UndoEntry::MoveMergeBack { moves, created_dirs, pruned_dirs })
        }
        UndoEntry::CopyManifest { mut files, dirs } => {
            files.retain(|f| !path_collides(&f.path, replaced));
            (!files.is_empty() || !dirs.is_empty()).then_some(UndoEntry::CopyManifest { files, dirs })
        }
        UndoEntry::Partial { reversible, replacements } => Some(UndoEntry::Partial {
            reversible: reversible.and_then(|inner| strip_replaced(*inner, replaced).map(Box::new)),
            replacements,
        }),
        other => Some(other),
    }
}

/// Invalidates older undo and redo entries across all windows whose targets
/// were overwritten by a later job so neither Ctrl+Z nor Ctrl+Y can move a
/// newly replaced file from another window back to an earlier path.
pub fn invalidate_replaced(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let old_undo = std::mem::take(&mut s.undo);
    s.undo = old_undo
        .into_iter()
        .filter_map(|se| {
            strip_replaced(se.entry, paths).map(|entry| ScopedEntry {
                id: se.id,
                window_id: se.window_id,
                entry,
            })
        })
        .collect();
    let old_redo = std::mem::take(&mut s.redo);
    s.redo = old_redo
        .into_iter()
        .filter_map(|se| {
            strip_replaced(se.entry, paths).map(|entry| ScopedEntry {
                id: se.id,
                window_id: se.window_id,
                entry,
            })
        })
        .collect();
    if s.in_flight > 0 {
        s.in_flight_replaced.extend(paths.iter().cloned());
    }
}

/// Identity of an archive file at the moment entries were added to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    dev_ino: Option<(u64, u64)>,
}

#[derive(Clone, Debug)]
struct ArchiveStampRecord {
    entry_id: u64,
    /// `None` marks a non-undoable barrier (e.g. ArchiveRename or broken continuity).
    stamp: Option<ArchiveStamp>,
    /// True only when this add observed the exact `stamp` left by the immediately
    /// preceding ArchiveAdd under the archive lock (proving no external edit occurred
    /// between them). Only then may undoing this add refresh the predecessor's stamp.
    contiguous_with_prev: bool,
}

pub(crate) fn archive_stamp_of(path: &Path) -> Option<ArchiveStamp> {
    archive_stamp(path)
}

fn archive_stamp(path: &Path) -> Option<ArchiveStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    let dev_ino = {
        use std::os::unix::fs::MetadataExt as _;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let dev_ino = None;
    Some(ArchiveStamp { len: meta.len(), modified: meta.modified().ok(), dev_ino })
}

fn archive_stamps() -> &'static Mutex<HashMap<PathBuf, Vec<ArchiveStampRecord>>> {
    static STAMPS: OnceLock<Mutex<HashMap<PathBuf, Vec<ArchiveStampRecord>>>> = OnceLock::new();
    STAMPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn archive_key(archive: &Path) -> PathBuf {
    crate::fs::archive::canonical_archive_key(archive)
}

/// Remembers the archive state right after an "add to archive" job, bound to
/// the owning history `entry_id` so Undo refuses both external edits AND later
/// operations performed on the same archive from another window.
///
/// When `before_stamp` is supplied (captured under the per-archive lock),
/// continuity with the prior `ArchiveAdd` is verified: if an external edit
/// modified the archive between two adds, the older add's stamp is permanently
/// invalidated so undoing the newer add can never grant trust to the older one.
fn remember_archive_stamp_for(
    archive: &Path,
    entry_id: u64,
    before_stamp: Option<Option<ArchiveStamp>>,
    after_stamp: Option<ArchiveStamp>,
) {
    let key = archive_key(archive);
    let mut stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
    let entry = stamps.entry(key).or_default();
    let contiguous_with_prev = match (before_stamp, entry.last_mut()) {
        (Some(before), Some(prev)) => {
            if prev.stamp.is_some() && prev.stamp == before {
                true
            } else {
                // External edit broke continuity: older entry can never be safely undone.
                prev.stamp = None;
                false
            }
        }
        _ => false,
    };
    if entry.len() >= MAX_STACK {
        let drop = entry.len() + 1 - MAX_STACK;
        entry.drain(..drop);
    }
    entry.push(ArchiveStampRecord {
        entry_id,
        stamp: after_stamp,
        contiguous_with_prev,
    });
}

#[cfg(test)]
fn remember_archive_stamp(archive: &Path) {
    remember_archive_stamp_for(archive, 0, None, archive_stamp(archive));
}

fn remember_entry_stamp(entry_id: u64, entry: &UndoEntry) {
    match entry {
        UndoEntry::ArchiveAdd { archive, .. } => {
            remember_archive_stamp_for(archive, entry_id, None, archive_stamp(archive));
        }
        UndoEntry::ArchiveRename { archive, .. } => {
            // Barrier: an earlier ArchiveAdd must not undo across a later rename.
            remember_archive_stamp_for(archive, entry_id, None, None);
        }
        UndoEntry::Partial { reversible: Some(inner), .. } => remember_entry_stamp(entry_id, inner),
        _ => {}
    }
}

/// Invalidates pending `ArchiveAdd` undo stamps for `archive` after a
/// destructive/replacing edit so an earlier `ArchiveAdd` can never roll back
/// across a replacement.
pub(crate) fn invalidate_archive_undo(archive: &Path) {
    let key = archive_key(archive);
    archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

/// Records an `ArchiveAdd` together with its pre-write archive stamp (must be
/// called while holding the per-archive lock so stamp recording and undo checks
/// are strictly serialized).
pub(crate) fn record_archive_add(
    window_id: u64,
    archive: &Path,
    before_stamp: Option<ArchiveStamp>,
    entries: Vec<String>,
) {
    let id = next_entry_id();
    let key = archive_key(archive);
    remember_archive_stamp_for(&key, id, Some(before_stamp), archive_stamp(&key));
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let window_id = s.resolve_window_id(window_id);
    s.bump_gen(window_id);
    s.undo.push(ScopedEntry {
        id,
        window_id,
        entry: UndoEntry::ArchiveAdd { archive: key, entries },
    });
    trim_stack(&mut s.undo);
    if window_id == 0 {
        s.redo.clear();
    } else {
        s.redo.retain(|r| r.window_id != window_id && r.window_id != 0);
    }
}

fn check_archive_unchanged(archive: &Path, entry_id: u64) -> Result<(), String> {
    let key = archive_key(archive);
    let stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
    let last = stamps.get(&key).and_then(|v| v.last()).cloned();
    let Some(rec) = last else {
        return Err(tr("Не удалось проверить состояние архива: записи не удалены").to_string());
    };
    if entry_id != 0 && rec.entry_id != entry_id {
        return Err(tr("Архив изменён после добавления: отмена остановлена, записи не удалены").to_string());
    }
    if rec.stamp.is_none() || archive_stamp(&key) != rec.stamp {
        return Err(tr("Архив изменён после добавления: отмена остановлена, записи не удалены").to_string());
    }
    Ok(())
}

fn pop_archive_stamp(archive: &Path, entry_id: u64) {
    let key = archive_key(archive);
    let mut stamps = archive_stamps().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = stamps.get_mut(&key) {
        let popped = if v.last().is_some_and(|r| entry_id == 0 || r.entry_id == entry_id) {
            v.pop()
        } else {
            None
        };
        if let Some(prev) = v.last_mut() {
            // Only refresh the older ArchiveAdd stamp when we proved continuity
            // (no external edit occurred between the two adds).
            if popped.as_ref().is_some_and(|r| r.contiguous_with_prev) && prev.stamp.is_some() {
                prev.stamp = archive_stamp(&key);
            }
        } else {
            stamps.remove(&key);
        }
    }
}

#[cfg(test)]
pub fn record(entry: UndoEntry) {
    record_for_window(crate::ui::active_window(), entry);
}

pub fn record_for_window(window_id: u64, entry: UndoEntry) {
    let id = next_entry_id();
    remember_entry_stamp(id, &entry);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let window_id = s.resolve_window_id(window_id);
    s.bump_gen(window_id);
    s.undo.push(ScopedEntry { id, window_id, entry });
    trim_stack(&mut s.undo);
    if window_id == 0 {
        s.redo.clear();
    } else {
        s.redo.retain(|r| r.window_id != window_id && r.window_id != 0);
    }
}

/// A copy of the current undo stack, oldest first, for read-only views such as
/// Folder Time Machine.
pub fn undo_snapshot() -> Vec<UndoEntry> {
    STACKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .undo
        .iter()
        .map(|s| s.entry.clone())
        .collect()
}

#[cfg(test)]
pub fn undo() -> Result<UndoResult, String> {
    undo_for_window(0)
}

/// RAII guard ensuring `Stacks::in_flight` and `in_flight_replaced` are always
/// cleaned up even if `apply_inverse_entry` panics during unwind.
struct InFlightGuard {
    active: bool,
}

impl InFlightGuard {
    fn new() -> Self {
        Self { active: true }
    }

    fn finish(mut self, s: &mut Stacks) -> Vec<PathBuf> {
        self.active = false;
        let replaced = std::mem::take(&mut s.in_flight_replaced);
        s.in_flight = s.in_flight.saturating_sub(1);
        replaced
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.active {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.in_flight = s.in_flight.saturating_sub(1);
            if s.in_flight == 0 {
                s.in_flight_replaced.clear();
            }
        }
    }
}

pub fn undo_for_window(window_id: u64) -> Result<UndoResult, String> {
    let _apply_guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (scoped, global_gen_before, win_gen_before) = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        let had_other = window_id != 0 && !s.undo.is_empty();
        let e = pop_for_window(&mut s.undo, window_id).ok_or_else(|| {
            if had_other {
                tr("В этом окне нечего отменять").to_string()
            } else {
                tr("Нечего отменять").to_string()
            }
        })?;
        let win_gen = s.window_gen(e.window_id);
        s.in_flight += 1;
        (e, s.record_gen, win_gen)
    };
    let in_flight_guard = InFlightGuard::new();
    let entry_id = scoped.id;
    let owner_win = scoped.window_id;
    let entry = scoped.entry;
    let mut fixed = None;
    // Consume this marker exactly once. Retrying cannot restore an overwritten file.
    if let UndoEntry::Partial { reversible: None, replacements } = &entry {
        drop(in_flight_guard);
        return Err(trf("Замены нельзя отменить ({}). Файлы оставлены в назначении.", &[replacements]));
    }
    let outcome = apply_inverse_entry(entry_id, &entry, false, &mut fixed);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let replaced_during = in_flight_guard.finish(&mut s);
    match outcome {
        Ok((inv, res)) => {
            if let Some(inv) = inv
                && let Some(inv) = strip_replaced(inv, &replaced_during)
            {
                // Only push to redo if no new operation was recorded in THIS window while Undo ran.
                if s.window_gen(owner_win) == win_gen_before {
                    s.redo.push(ScopedEntry { id: next_entry_id(), window_id: owner_win, entry: inv });
                    trim_stack(&mut s.redo);
                }
            }
            Ok(res)
        }
        Err(e) => {
            // Keep failed entry below any newer entries recorded during I/O,
            // stripped of any paths replaced while Undo was running.
            if let Some(reinsert) = strip_replaced(fixed.unwrap_or(entry), &replaced_during) {
                let added = s.record_gen.wrapping_sub(global_gen_before) as usize;
                let pos = s.undo.len().saturating_sub(added);
                s.undo.insert(pos, ScopedEntry { id: entry_id, window_id: owner_win, entry: reinsert });
                trim_stack(&mut s.undo);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
pub fn redo() -> Result<UndoResult, String> {
    redo_for_window(0)
}

pub fn redo_for_window(window_id: u64) -> Result<UndoResult, String> {
    let _apply_guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (scoped, global_gen_before, win_gen_before) = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        let had_other = window_id != 0 && !s.redo.is_empty();
        let e = pop_for_window(&mut s.redo, window_id).ok_or_else(|| {
            if had_other {
                tr("В этом окне нечего повторять").to_string()
            } else {
                tr("Нечего повторять").to_string()
            }
        })?;
        let win_gen = s.window_gen(e.window_id);
        s.in_flight += 1;
        (e, s.record_gen, win_gen)
    };
    let in_flight_guard = InFlightGuard::new();
    let entry_id = scoped.id;
    let owner_win = scoped.window_id;
    let entry = scoped.entry;
    let mut fixed = None;
    let outcome = apply_inverse_entry(entry_id, &entry, true, &mut fixed);
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let replaced_during = in_flight_guard.finish(&mut s);
    match outcome {
        Ok((inv, res)) => {
            if let Some(inv) = inv
                && let Some(inv) = strip_replaced(inv, &replaced_during)
            {
                let added = s.record_gen.wrapping_sub(global_gen_before) as usize;
                let pos = s.undo.len().saturating_sub(added);
                let new_id = next_entry_id();
                remember_entry_stamp(new_id, &inv);
                s.undo.insert(pos, ScopedEntry { id: new_id, window_id: owner_win, entry: inv });
                trim_stack(&mut s.undo);
            }
            Ok(res)
        }
        Err(e) => {
            // Do not resurrect cleared redo if a new operation was recorded in THIS window.
            if s.window_gen(owner_win) == win_gen_before
                && let Some(reinsert) = strip_replaced(fixed.unwrap_or(entry), &replaced_during)
            {
                s.redo.push(ScopedEntry { id: entry_id, window_id: owner_win, entry: reinsert });
                trim_stack(&mut s.redo);
            }
            Err(e)
        }
    }
}

fn collect_dirs(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for p in paths {
        if let Some(parent) = p.parent() {
            let pb = parent.to_path_buf();
            if seen.insert(pb.clone()) {
                dirs.push(pb);
            }
        }
    }
    dirs
}

/// Folders to refresh after an edit inside `archive`: the archive file and its
/// parent folder on disk, plus the archive-joined paths and parent folders of
/// the touched entries (panes browse an archive by joining its path and inner path).
fn archive_dirs<'a>(archive: &Path, inners: impl IntoIterator<Item = &'a str>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    let mut add = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };
    add(archive.to_path_buf());
    if let Some(parent) = archive.parent() {
        add(parent.to_path_buf());
    }
    for inner in inners {
        let inner = inner.trim_matches('/');
        if inner.is_empty() {
            continue;
        }
        add(archive.join(inner));
        if let Some((parent, _)) = inner.rsplit_once('/')
            && !parent.is_empty()
        {
            add(archive.join(parent));
        }
    }
    dirs
}

/// Track even newly created ancestors so a failed merge can unwind them.
fn recreate_dir(path: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    use std::io::ErrorKind;
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    match std::fs::create_dir(path) {
        Ok(()) => created.push(path.to_owned()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && std::fs::symlink_metadata(path)?.is_dir() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let Some(parent) = path.parent() else { return Err(e) };
            recreate_dir(parent, created)?;
            std::fs::create_dir(path)?;
            created.push(path.to_owned());
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// On failure, fixed holds the retry entry if any items changed location.
#[cfg(test)]
fn apply_inverse(entry: &UndoEntry, is_redo: bool, fixed: &mut Option<UndoEntry>) -> Result<(Option<UndoEntry>, UndoResult), String> {
    apply_inverse_with(0, entry, is_redo, fixed, &relocate)
}

fn apply_inverse_entry(
    entry_id: u64,
    entry: &UndoEntry,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    apply_inverse_with(entry_id, entry, is_redo, fixed, &relocate)
}

/// [`apply_inverse`] with the way items are moved back (tests force the
/// way across disks).
type Relocate<'a> = &'a dyn Fn(&Path, &Path) -> Result<(), crate::ops::Across>;

fn apply_inverse_with(
    entry_id: u64,
    entry: &UndoEntry,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    match entry {
        UndoEntry::Partial { reversible, replacements } => {
            let Some(inner) = reversible else {
                return Err(trf("Замены нельзя отменить ({}). Файлы оставлены в назначении.", &[replacements]));
            };
            let result = apply_inverse_with(entry_id, inner, is_redo, fixed, relocate);
            if let Some(retry) = fixed.take() {
                *fixed = Some(UndoEntry::Partial {
                    reversible: Some(Box::new(retry)),
                    replacements: *replacements,
                });
            }
            let (inverse, mut res) = result?;
            res.message = trf("Отменено частично. Замены оставлены в назначении ({}). {}", &[replacements, &res.message]);
            Ok((inverse, res))
        }
        UndoEntry::Rename { from, to } => {
            safe_rename(to, from)?;
            crate::tags::queue_moves(&[(to.clone(), from.clone())]);
            let dirs = collect_dirs([from.clone(), to.clone()].into_iter());
            let msg = if is_redo {
                trf("Повторено переименование: {}", &[&crate::fs::display_name(from)])
            } else {
                trf("Отменено переименование: {}", &[&crate::fs::display_name(from)])
            };
            Ok((Some(UndoEntry::Rename { from: to.clone(), to: from.clone() }), UndoResult { message: msg, affected_dirs: dirs }))
        }
        UndoEntry::BatchRename(pairs) | UndoEntry::BatchRenameBack { pairs, .. } => {
            let reversed: Vec<_> = pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
            let mut moves = reversed.clone();
            if let UndoEntry::BatchRenameBack { current, .. } = entry {
                for ((src, _), path) in moves.iter_mut().zip(current) {
                    src.clone_from(path);
                }
            }
            let mut current: Vec<_> = moves.iter().map(|(src, _)| src.clone()).collect();
            if let Err(e) = rename_pairs(&moves, &mut current) {
                let changed: Vec<_> = moves.iter().zip(&current)
                    .filter(|((src, _), now)| src != *now)
                    .map(|((src, _), now)| (src.clone(), now.clone()))
                    .collect();
                if changed.is_empty() {
                    return Err(e);
                }
                crate::tags::queue_moves(&changed);
                let paths = changed.iter().map(|(_, p)| p.display().to_string()).collect::<Vec<_>>();
                *fixed = Some(UndoEntry::BatchRenameBack { pairs: pairs.clone(), current });
                return Err(format!("{e}. {} {}", tr("остались временные имена:"), paths.join(", ")));
            }
            crate::tags::queue_moves(&moves);
            let dirs = collect_dirs(reversed.iter().flat_map(|(a, b)| [a.clone(), b.clone()]));
            let msg = if is_redo {
                trf("Повторено переименование ({})", &[&reversed.len()])
            } else {
                trf("Отменено переименование ({})", &[&reversed.len()])
            };
            Ok((Some(UndoEntry::BatchRename(reversed)), UndoResult { message: msg, affected_dirs: dirs }))
        }
        UndoEntry::NewFolder(path) => {
            if is_redo {
                if std::fs::symlink_metadata(path).is_ok() {
                    return Err(tr("Папка уже существует").to_string());
                }
                std::fs::create_dir(path).map_err(|e| e.to_string())?;
                let dirs = collect_dirs([path.clone()].into_iter());
                Ok((
                    Some(UndoEntry::NewFolder(path.clone())),
                    UndoResult { message: trf("Создана папка: {}", &[&crate::fs::display_name(path)]), affected_dirs: dirs },
                ))
            } else {
                if std::fs::symlink_metadata(path).is_err() {
                    return Err(tr("Папка не найдена").to_string());
                }
                std::fs::remove_dir(path).map_err(|_| tr("Папка не пуста или занята").to_string())?;
                let dirs = collect_dirs([path.clone()].into_iter());
                Ok((
                    Some(UndoEntry::NewFolder(path.clone())),
                    UndoResult { message: trf("Удалена новая папка: {}", &[&crate::fs::display_name(path)]), affected_dirs: dirs },
                ))
            }
        }
        UndoEntry::NewFile { path, bytes } => {
            let name = crate::fs::display_name(path);
            let entry = Some(UndoEntry::NewFile { path: path.clone(), bytes: bytes.clone() });
            let dirs = collect_dirs([path.clone()].into_iter());
            if is_redo {
                crate::new_file::write_new(path, bytes).map_err(|e| e.to_string())?;
                Ok((entry, UndoResult { message: trf("Создан файл: {}", &[&name]), affected_dirs: dirs }))
            } else {
                // Only a file nobody has written to yet is removed.
                match std::fs::metadata(path) {
                    Ok(m) if m.len() != bytes.len() as u64 => return Err(tr("Файл уже изменён").to_string()),
                    Ok(_) => {}
                    Err(_) => return Err(tr("Файл не найден").to_string()),
                }
                match std::fs::read(path) {
                    Ok(now) if now == *bytes => {}
                    Ok(_) => return Err(tr("Файл уже изменён").to_string()),
                    Err(_) => return Err(tr("Файл не найден").to_string()),
                }
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
                Ok((entry, UndoResult { message: trf("Удалён новый файл: {}", &[&name]), affected_dirs: dirs }))
            }
        }
        UndoEntry::Move(pairs) => {
            let triples = pairs.iter().map(|(orig, curr)| (orig.clone(), curr.clone(), curr.clone())).collect();
            move_back(triples, is_redo, fixed, relocate)
        }
        UndoEntry::MoveBack(triples) => move_back(triples.clone(), is_redo, fixed, relocate),
        UndoEntry::MoveMerge { moves, created_dirs, pruned_dirs } => {
            let triples = moves.iter().map(|(orig, curr)| (orig.clone(), curr.clone(), curr.clone())).collect();
            apply_move_merge(triples, created_dirs, pruned_dirs, is_redo, fixed, relocate)
        }
        UndoEntry::MoveMergeBack { moves, created_dirs, pruned_dirs } => {
            apply_move_merge(moves.clone(), created_dirs, pruned_dirs, is_redo, fixed, relocate)
        }
        UndoEntry::ArchiveRename { archive, from, to } => {
            let from_name = from.rsplit('/').next().unwrap_or(from.as_str());
            crate::fs::archive::rename_inner_no_record(archive, to, from_name, &folderfox_archive::NoObserver)?;
            let dirs = archive_dirs(archive, [from.as_str(), to.as_str()]);
            crate::ops::note_changed_dirs(dirs.clone());
            let msg = if is_redo {
                trf("Повторено переименование: {}", &[from])
            } else {
                trf("Отменено переименование: {}", &[from])
            };
            Ok((
                Some(UndoEntry::ArchiveRename { archive: archive.clone(), from: to.clone(), to: from.clone() }),
                UndoResult { message: msg, affected_dirs: dirs },
            ))
        }
        UndoEntry::ArchiveAdd { archive, entries } => {
            // Execute owner + stamp check, entry removal, and stamp pop inside
            // the same per-archive lock so a concurrent add/rename in another
            // window can never slip between validation and archive rewrite.
            crate::fs::archive::remove_observed_checked(
                archive,
                entries,
                &folderfox_archive::NoObserver,
                &|arc| check_archive_unchanged(arc, entry_id),
                &|arc| pop_archive_stamp(arc, entry_id),
            )?;
            let dirs = archive_dirs(archive, entries.iter().map(String::as_str));
            crate::ops::note_changed_dirs(dirs.clone());
            let msg = trf("Удалено: {}", &[&entries.join(", ")]);
            Ok((None, UndoResult { message: msg, affected_dirs: dirs }))
        }
        UndoEntry::Copy(created) => {
            let existing: Vec<PathBuf> = created.iter().filter(|p| std::fs::symlink_metadata(p).is_ok()).cloned().collect();
            if existing.is_empty() {
                return Err(tr("Скопированные файлы не найдены").to_string());
            }
            crate::ops::trash_paths(&existing)?;
            let dirs = collect_dirs(existing.iter().cloned());
            Ok((None, UndoResult { message: trf("Копии отправлены в корзину ({})", &[&existing.len()]), affected_dirs: dirs }))
        }
        UndoEntry::CopyManifest { files, dirs } => {
            let mut to_trash = Vec::new();
            let mut kept_modified = 0usize;
            for f in files {
                if std::fs::symlink_metadata(&f.path).is_err() {
                    continue;
                }
                if f.unchanged_on_disk() {
                    to_trash.push(f.path.clone());
                } else {
                    kept_modified += 1;
                }
            }
            if !to_trash.is_empty() {
                crate::ops::trash_paths(&to_trash)?;
            }
            let mut removed_dirs = 0usize;
            let mut kept_dirs = 0usize;
            for d in dirs.iter().rev() {
                if std::fs::symlink_metadata(d).is_err() {
                    continue;
                }
                if std::fs::remove_dir(d).is_ok() {
                    removed_dirs += 1;
                } else {
                    kept_dirs += 1;
                }
            }
            let removed_total = to_trash.len() + removed_dirs;
            let affected = collect_dirs(to_trash.iter().cloned().chain(dirs.iter().cloned()));
            if removed_total == 0 && kept_modified == 0 && kept_dirs == 0 {
                return Err(tr("Скопированные файлы не найдены").to_string());
            }
            let msg = if kept_modified > 0 || kept_dirs > 0 {
                trf(
                    "Копии отправлены в корзину ({}); изменённые или новые элементы сохранены",
                    &[&removed_total],
                )
            } else {
                trf("Копии отправлены в корзину ({})", &[&removed_total])
            };
            Ok((None, UndoResult { message: msg, affected_dirs: affected }))
        }
    }
}

fn apply_move_merge(
    triples: Vec<(PathBuf, PathBuf, PathBuf)>,
    created_dirs: &[PathBuf],
    pruned_dirs: &[PathBuf],
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    // 1. Recreate pruned source directories top-down, tracking newly created ones for Redo.
    let mut recreated = Vec::new();
    for d in pruned_dirs {
        if let Err(e) = recreate_dir(d, &mut recreated) {
            for path in recreated.iter().rev() {
                let _ = std::fs::remove_dir(path);
            }
            return Err(format!("{}: {e}", d.display()));
        }
    }
    // 2. Move files back if any were moved.
    let (inv_moves, mut res) = if !triples.is_empty() {
        let mut inner_fixed = None;
        match move_back(triples, is_redo, &mut inner_fixed, relocate) {
            Ok((inv, res)) => {
                let inv_pairs = match inv {
                    Some(UndoEntry::Move(p)) => p,
                    _ => Vec::new(),
                };
                (inv_pairs, res)
            }
            Err(e) => {
                // Roll back any empty directories we just recreated before returning error.
                for d in recreated.iter().rev() {
                    let _ = std::fs::remove_dir(d);
                }
                if let Some(UndoEntry::MoveBack(places)) = inner_fixed {
                    *fixed = Some(UndoEntry::MoveMergeBack {
                        moves: places,
                        created_dirs: created_dirs.to_vec(),
                        pruned_dirs: pruned_dirs.to_vec(),
                    });
                }
                return Err(e);
            }
        }
    } else {
        let n = created_dirs.len().max(pruned_dirs.len());
        let msg = if is_redo {
            trf("Повторено перемещение ({})", &[&n])
        } else {
            trf("Отменено перемещение ({})", &[&n])
        };
        (Vec::new(), UndoResult { message: msg, affected_dirs: Vec::new() })
    };
    // 3. Remove only newly created destination directories that are STILL empty
    // (deepest first), preserving any foreign/user files inside them.
    let mut pruned_for_redo = Vec::new();
    for d in created_dirs.iter().rev() {
        if std::fs::symlink_metadata(d).is_ok() && std::fs::remove_dir(d).is_ok() {
            pruned_for_redo.push(d.clone());
        }
    }
    pruned_for_redo.reverse();
    let dir_affected = collect_dirs(created_dirs.iter().chain(pruned_dirs.iter()).cloned());
    let mut seen_dirs: HashSet<PathBuf> = res.affected_dirs.iter().cloned().collect();
    for d in dir_affected {
        if seen_dirs.insert(d.clone()) {
            res.affected_dirs.push(d);
        }
    }
    let inv = (!inv_moves.is_empty() || !recreated.is_empty() || !pruned_for_redo.is_empty()).then_some(
        UndoEntry::MoveMerge {
            moves: inv_moves,
            created_dirs: recreated,
            pruned_dirs: pruned_for_redo,
        },
    );
    Ok((inv, res))
}

/// Brings each item from where it is now back to where it came from
/// (`(orig, dest, now)`); the inverse moves it to `dest` again. On an error
/// what moved goes back, and `fixed` gets the entry with the real places.
fn move_back(
    triples: Vec<(PathBuf, PathBuf, PathBuf)>,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    // Check every item first, so a doomed undo changes nothing.
    for (orig, _, now) in &triples {
        if std::fs::symlink_metadata(now).is_err() {
            return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(now)]));
        }
        if std::fs::symlink_metadata(orig).is_ok() && !crate::util::path_eq(now, orig) {
            return Err(trf("Уже существует: {}", &[&crate::fs::display_name(orig)]));
        }
    }
    // (original_index, from, to) as moved during this attempt, and the inverse for redo.
    let mut moved: Vec<(usize, PathBuf, PathBuf)> = Vec::with_capacity(triples.len());
    let mut inverse: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(triples.len());
    for (k, (orig, dest, now)) in triples.iter().enumerate() {
        // Already at `orig` from an earlier partial rollback: keep it there.
        if crate::util::path_eq(now, orig) {
            inverse.push((dest.clone(), orig.clone()));
            continue;
        }
        let result = if orig.parent().is_some_and(|p| std::fs::create_dir_all(p).is_err()) {
            Err(crate::ops::Across { message: trf("Не удалось создать папку для {}", &[&crate::fs::display_name(orig)]), now_at: None })
        } else if std::fs::symlink_metadata(orig).is_ok() && !crate::util::path_eq(now, orig) {
            Err(crate::ops::Across { message: trf("Уже существует: {}", &[&crate::fs::display_name(orig)]), now_at: None })
        } else {
            relocate(now, orig)
        };
        let Err(failed) = result else {
            moved.push((k, now.clone(), orig.clone()));
            inverse.push((dest.clone(), orig.clone()));
            continue;
        };
        // Where each item is now, for the entry kept on the stack.
        let mut places = triples.clone();
        if let Some(at) = &failed.now_at {
            places[k].2 = at.clone();
        }
        // Put back what was already moved in this attempt: the entry stays whole.
        for (idx, back_to, back_from) in moved.iter().rev() {
            if let Err(e) = relocate(back_from, back_to) {
                places[*idx].2 = e.now_at.unwrap_or_else(|| back_from.clone());
            }
        }
        let mut message = trf("Не удалось вернуть {}: {}", &[&crate::fs::display_name(now), &failed.message]);
        if let Some(at) = &failed.now_at {
            message = trf("{}. Сейчас он в {}", &[&message, &at.display()]);
        }
        if places != triples {
            *fixed = Some(UndoEntry::MoveBack(places));
        }
        return Err(message);
    }
    let tag_moves: Vec<(PathBuf, PathBuf)> = moved.iter().map(|(_, a, b)| (a.clone(), b.clone())).collect();
    crate::tags::queue_moves(&tag_moves);
    let dirs = collect_dirs(tag_moves.iter().chain(&inverse).flat_map(|(a, b)| [a.clone(), b.clone()]));
    let msg = if is_redo {
        trf("Повторено перемещение ({})", &[&inverse.len()])
    } else {
        trf("Отменено перемещение ({})", &[&inverse.len()])
    };
    Ok((Some(UndoEntry::Move(inverse)), UndoResult { message: msg, affected_dirs: dirs }))
}

/// A rename, or across file systems (where a rename fails with CrossesDevices) a real move.
fn relocate(from: &Path, to: &Path) -> Result<(), crate::ops::Across> {
    match folderfox_core::fsmove::rename_no_replace(from, to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(crate::ops::Across { message: trf("Уже существует: {}", &[&crate::fs::display_name(to)]), now_at: None }),
        Err(e) if folderfox_core::fsmove::is_cross_device(&e) => crate::ops::move_across(from, to)?,
        Err(e) => return Err(crate::ops::Across { message: format!("{}: {e}", to.display()), now_at: None }),
    }
    // Brought out of the hidden folder a failed undo left it in: it goes too.
    if let Some(stage) = from.parent()
        && stage.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".folderfox-undo-"))
    {
        let _ = std::fs::remove_dir(stage);
    }
    Ok(())
}

fn safe_rename(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(from).is_err() {
        return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(from)]));
    }
    let same_ci = crate::util::path_eq(from, to) && from != to;
    if same_ci {
        return std::fs::rename(from, to).map_err(|e| e.to_string());
    }
    folderfox_core::fsmove::rename_no_replace(from, to).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            trf("Уже существует: {}", &[&crate::fs::display_name(to)])
        } else {
            e.to_string()
        }
    })
}

/// Renames `[(src, dst)]` cleanly, staging through temp names if a cycle or
/// intermediate collision exists among the set itself.
fn rename_pairs(pairs: &[(PathBuf, PathBuf)], current: &mut [PathBuf]) -> Result<(), String> {
    use folderfox_core::fsmove::rename_no_replace;
    let srcs: HashSet<_> = pairs.iter().map(|(s, _)| crate::util::path_key(s)).collect();
    for (src, dst) in pairs {
        if std::fs::symlink_metadata(src).is_err() {
            return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(src)]));
        }
        let dk = crate::util::path_key(dst);
        let sk = crate::util::path_key(src);
        if dk != sk && !srcs.contains(&dk) && std::fs::symlink_metadata(dst).is_ok() {
            return Err(trf("Уже существует: {}", &[&crate::fs::display_name(dst)]));
        }
    }
    // Reserve all endpoints, including names freed during staging. Other
    // files can appear after validation, so every move must refuse replacement.
    let mut reserved = srcs;
    reserved.extend(pairs.iter().map(|(_, dst)| crate::util::path_key(dst)));
    let pid = std::process::id();
    let mut seq = 0u64;
    let mut staged = Vec::with_capacity(pairs.len());
    let mut done = 0;
    let result = (|| -> std::io::Result<()> {
        for (i, (src, _)) in pairs.iter().enumerate() {
            loop {
                let tmp = src.with_file_name(format!(".folderfox-undo-{pid}-{seq}"));
                seq += 1;
                if reserved.contains(&crate::util::path_key(&tmp)) {
                    continue;
                }
                match rename_no_replace(src, &tmp) {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    other => other?,
                }
                current[i].clone_from(&tmp);
                staged.push(tmp);
                break;
            }
        }
        for (i, (_, dst)) in pairs.iter().enumerate() {
            rename_no_replace(&staged[i], dst)?;
            current[i].clone_from(dst);
            done += 1;
        }
        Ok(())
    })();
    if let Err(e) = result {
        // Only roll back paths we actually moved. A failed rollback must
        // never cause a different file at a temporary path to be moved.
        for i in (0..done).rev() {
            if rename_no_replace(&current[i], &staged[i]).is_ok() {
                current[i].clone_from(&staged[i]);
            }
        }
        for i in 0..staged.len() {
            let src = &pairs[i].0;
            if rename_no_replace(&current[i], src).is_ok() {
                current[i].clone_from(src);
            }
        }
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) static TEST_HISTORY: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit9_failed_merge_undo_restores_initial_tree() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("audit9-merge-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let first = d.join("new/a");
        let taken = d.join("b");
        std::fs::write(&taken, "keep").unwrap();
        let entry = UndoEntry::MoveMerge {
            moves: Vec::new(),
            created_dirs: Vec::new(),
            pruned_dirs: vec![first.clone(), taken.clone()],
        };
        let res = apply_inverse(&entry, false, &mut None);
        let left_over = first.exists() || d.join("new").exists();
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "keep");
        let _ = std::fs::remove_dir_all(&d);
        assert!(res.is_err());
        assert!(!left_over, "failed Undo left a newly created source directory");
    }


    #[test]
    fn batch_undo_redo_preserves_occupied_staging_name() {
        let pid = std::process::id();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ff-undo-{pid}-{stamp}"));
        std::fs::create_dir(&dir).unwrap();
        let (a, b, copy) = (dir.join("a"), dir.join("b"), dir.join("kept"));
        let occupied = dir.join(format!(".folderfox-undo-{pid}-0"));
        std::fs::write(&occupied, b"keep").unwrap();
        std::fs::write(&b, b"A").unwrap();
        std::fs::write(&copy, b"B").unwrap();
        let entry = UndoEntry::BatchRename(vec![(a.clone(), b.clone()), (b.clone(), copy.clone())]);
        let (redo, _) = apply_inverse(&entry, false, &mut None).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), b"A");
        assert_eq!(std::fs::read(&b).unwrap(), b"B");
        assert!(!copy.exists());
        assert_eq!(std::fs::read(&occupied).unwrap(), b"keep");
        apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&b).unwrap(), b"A");
        assert_eq!(std::fs::read(&copy).unwrap(), b"B");
        assert_eq!(std::fs::read(&occupied).unwrap(), b"keep");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_batch_undo_rolls_back_and_retry_keeps_redo_names() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ff-retry-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        let (x, y) = (dir.join("x"), dir.join("y"));
        std::fs::write(&x, b"A").unwrap();
        std::fs::write(&y, b"B").unwrap();
        // A missing parent makes the second placement fail after the first succeeded.
        let bad = UndoEntry::BatchRename(vec![(a.clone(), x.clone()), (dir.join("missing/b"), y.clone())]);
        let mut fixed = None;
        assert!(apply_inverse(&bad, false, &mut fixed).is_err());
        assert!(fixed.is_none());
        assert!(!a.exists());
        assert_eq!(std::fs::read(&x).unwrap(), b"A");
        assert_eq!(std::fs::read(&y).unwrap(), b"B");

        // Simulate an interrupted rollback where x could not be restored.
        let tmp = dir.join("retained");
        std::fs::rename(&x, &tmp).unwrap();
        let retry = UndoEntry::BatchRenameBack {
            pairs: vec![(a.clone(), x.clone()), (b.clone(), y.clone())],
            current: vec![tmp.clone(), y.clone()],
        };
        let (redo, _) = apply_inverse(&retry, false, &mut None).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), b"A");
        assert_eq!(std::fs::read(&b).unwrap(), b"B");
        apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
        assert_eq!(std::fs::read(&x).unwrap(), b"A");
        assert_eq!(std::fs::read(&y).unwrap(), b"B");
        assert!(!tmp.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rename_and_new_folder_undo_redo() {
        // Isolate from concurrent tests by grabbing STACKS lock or just testing apply_inverse directly.
        let dir = std::env::temp_dir().join(format!("folderfox-history-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"hi").unwrap();
        std::fs::rename(&a, &b).unwrap();

        let (inv, _) = apply_inverse(&UndoEntry::Rename { from: a.clone(), to: b.clone() }, false, &mut None).unwrap();
        assert!(a.exists() && !b.exists());
        let (_, _) = apply_inverse(&inv.unwrap(), true, &mut None).unwrap();
        assert!(!a.exists() && b.exists());

        // New folder undo refuses non-empty folder.
        let nf = dir.join("sub");
        std::fs::create_dir(&nf).unwrap();
        std::fs::write(nf.join("keep.txt"), b"x").unwrap();
        assert!(apply_inverse(&UndoEntry::NewFolder(nf.clone()), false, &mut None).is_err());
        std::fs::remove_file(nf.join("keep.txt")).unwrap();
        let (inv_nf, _) = apply_inverse(&UndoEntry::NewFolder(nf.clone()), false, &mut None).unwrap();
        assert!(!nf.exists());
        let _ = apply_inverse(&inv_nf.unwrap(), true, &mut None).unwrap();
        assert!(nf.exists());

        // Batch rename cycle undo (a <-> b).
        let x = dir.join("x.txt");
        let y = dir.join("y.txt");
        std::fs::write(&x, b"1").unwrap();
        std::fs::write(&y, b"2").unwrap();
        let (inv_b, _) = apply_inverse(
            &UndoEntry::BatchRename(vec![(x.clone(), y.clone()), (y.clone(), x.clone())]),
            false, &mut None)
        .unwrap();
        assert_eq!(std::fs::read(&x).unwrap(), b"2");
        assert_eq!(std::fs::read(&y).unwrap(), b"1");
        let _ = apply_inverse(&inv_b.unwrap(), true, &mut None).unwrap();
        assert_eq!(std::fs::read(&x).unwrap(), b"1");
        assert_eq!(std::fs::read(&y).unwrap(), b"2");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_undo_remembers_where_the_item_is_now() {
        let d = std::env::temp_dir().join(format!("folderfox-undo-stuck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a")).unwrap();
        std::fs::create_dir_all(d.join("b")).unwrap();
        // "Keep both" moved a/x to b/x (2); its undo must bring it back as a/x.
        std::fs::write(d.join("b/x (2)"), "2").unwrap();
        let entry = UndoEntry::Move(vec![(d.join("a/x"), d.join("b/x (2)"))]);
        crate::ops::FAIL_FINAL_RENAME.with(|f| f.set(true));
        // A rename within one disk does not go through the hidden folder:
        // force the way across.
        let mut fixed = None;
        let r = super::apply_inverse_with(0, &entry, false, &mut fixed, &|from, to| crate::ops::move_across(from, to));
        crate::ops::FAIL_FINAL_RENAME.with(|f| f.set(false));
        let err = r.unwrap_err();
        let Some(UndoEntry::MoveBack(now)) = fixed else { panic!("the entry is fixed: {err}") };
        let at = &now[0].2;
        assert_eq!(now[0].1, d.join("b/x (2)"), "where the user put it is kept");
        assert!(at.to_string_lossy().contains(".folderfox-undo-"), "{at:?}");
        assert_eq!(std::fs::read_to_string(at).unwrap(), "2");
        assert!(err.contains(&at.display().to_string()), "{err}");
        // The next undo finds it there.
        let (redo, _) = super::apply_inverse(&UndoEntry::MoveBack(now), false, &mut None).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a/x")).unwrap(), "2");
        let mut left: Vec<_> = std::fs::read_dir(d.join("a")).unwrap().flatten().map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, vec![std::ffi::OsString::from("x")], "no hidden folder is left");
        // Redo must use the user's original destination, never the temporary folder.
        super::apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
        assert_eq!(std::fs::read(d.join("b/x (2)")).ok().as_deref(), Some(&b"2"[..]));
        assert!(!d.join("a/x").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn concurrent_undo_is_serialized_on_chain() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let _test_lock = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("folderfox-undo-serial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let a = d.join("a.txt");
        let b = d.join("b.txt");
        let c = d.join("c.txt");
        std::fs::write(&c, b"payload").unwrap();

        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
            s.undo.push(ScopedEntry { id: next_entry_id(), window_id: 0, entry: UndoEntry::Rename { from: a.clone(), to: b.clone() } });
            s.undo.push(ScopedEntry { id: next_entry_id(), window_id: 0, entry: UndoEntry::Rename { from: b.clone(), to: c.clone() } });
        }
        drop(_test_lock);

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let b_ref = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b_ref.wait();
                undo()
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(results.iter().all(|r| r.is_ok()), "both undos must succeed in order: {results:?}");
        assert!(a.exists() && !b.exists() && !c.exists());
        assert_eq!(std::fs::read(&a).unwrap(), b"payload");

        // Now verify FIFO dispatch: redo -> redo returns to C deterministically.
        let r1 = dispatch_redo_for_window(0);
        let r2 = dispatch_redo_for_window(0);
        assert!(r1.recv().unwrap().is_ok());
        assert!(r2.recv().unwrap().is_ok());
        assert!(c.exists() && !a.exists() && !b.exists());

        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn copied_symlink_with_changed_target_is_not_trashed() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-link-undo-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let link = d.join("l");
        std::os::unix::fs::symlink("target_a", &link).unwrap();
        let cf = CopiedFile::from_link(link.clone(), PathBuf::from("target_a"));
        assert!(cf.unchanged_on_disk());
        // Retarget symlink: must now be treated as changed.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("target_b", &link).unwrap();
        assert!(!cf.unchanged_on_disk());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn archive_rename_undo_redo_renames_back_and_forward() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ff-arc-rename-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("r.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("top.txt", b"t"), ("d/a.txt", b"a")]).unwrap();
        let names = || -> Vec<String> {
            let mut v: Vec<String> =
                folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
            v.sort();
            v
        };

        // Simulate the forward rename of a nested file inside the archive.
        crate::fs::archive::rename_inner_no_record(&zip, "d/a.txt", "b.txt", &folderfox_archive::NoObserver).unwrap();
        assert_eq!(names(), ["d/b.txt", "top.txt"]);
        let entry = UndoEntry::ArchiveRename {
            archive: zip.clone(),
            from: "d/a.txt".into(),
            to: "d/b.txt".into(),
        };
        let (redo, res) = apply_inverse(&entry, false, &mut None).unwrap();
        assert!(res.affected_dirs.iter().any(|p| p == &dir), "{:?}", res.affected_dirs);
        assert_eq!(names(), ["d/a.txt", "top.txt"]);
        let Some(UndoEntry::ArchiveRename { archive, from, to }) = redo else {
            panic!("undo must return the inverse ArchiveRename");
        };
        assert_eq!(archive, zip);
        assert_eq!(from, "d/b.txt");
        assert_eq!(to, "d/a.txt");
        let (back, _) = apply_inverse(&UndoEntry::ArchiveRename { archive, from, to }, true, &mut None).unwrap();
        assert!(back.is_some());
        assert_eq!(names(), ["d/b.txt", "top.txt"]);

        // Folder rename: undo moves the whole subtree back, redo forward again.
        crate::fs::archive::rename_inner_no_record(&zip, "d", "e", &folderfox_archive::NoObserver).unwrap();
        let entry = UndoEntry::ArchiveRename { archive: zip.clone(), from: "d".into(), to: "e".into() };
        let (redo, _) = apply_inverse(&entry, false, &mut None).unwrap();
        assert_eq!(names(), ["d/b.txt", "top.txt"]);
        apply_inverse(&redo.unwrap(), true, &mut None).unwrap();
        assert_eq!(names(), ["e/b.txt", "top.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_add_undo_removes_added_entries_and_keeps_existing() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ff-arc-add-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder/sub")).unwrap();
        std::fs::write(dir.join("added.txt"), "new").unwrap();
        std::fs::write(dir.join("folder/sub/inner.txt"), "inside").unwrap();
        let zip = dir.join("add.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("keep.txt", b"keep")]).unwrap();
        let sources = [dir.join("added.txt"), dir.join("folder")];
        let entries = crate::fs::archive::add_observed(&zip, "in", &sources, &folderfox_archive::NoObserver).unwrap();
        assert_eq!(entries, ["in/added.txt", "in/folder"]);
        let all_names = || -> Vec<String> {
            let mut v: Vec<String> =
                folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
            v.sort();
            v
        };
        let before = all_names();
        assert!(before.contains(&"keep.txt".to_string()));
        assert!(before.contains(&"in/added.txt".to_string()));
        assert!(before.contains(&"in/folder/sub/inner.txt".to_string()));
        remember_archive_stamp(&zip);
        let entry = UndoEntry::ArchiveAdd { archive: zip.clone(), entries };
        let (redo, res) = apply_inverse(&entry, false, &mut None).unwrap();
        assert!(redo.is_none(), "archive add has no redo");
        assert!(res.affected_dirs.iter().any(|p| p == &dir), "{:?}", res.affected_dirs);
        assert_eq!(all_names(), ["keep.txt"]);
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let kept = crate::fs::archive::extract(&zip, "keep.txt", &out).unwrap();
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "keep");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_add_undo_refuses_when_archive_changed_externally() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ff-arc-add-changed-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("added.txt"), "new").unwrap();
        let zip = dir.join("add.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("keep.txt", b"keep")]).unwrap();
        let entries =
            crate::fs::archive::add_observed(&zip, "in", &[dir.join("added.txt")], &folderfox_archive::NoObserver).unwrap();
        let entry = UndoEntry::ArchiveAdd { archive: zip.clone(), entries };
        record(entry.clone());
        // Isolate this test from the global undo stack.
        STACKS.lock().unwrap_or_else(|e| e.into_inner()).undo.pop();
        // Another program rewrites the archive after the add operation.
        folderfox_archive::zip_arc::write_memory_entries(
            &zip,
            &[("keep.txt", b"keep"), ("in/added.txt", b"new"), ("external.txt", b"changed")],
        )
        .unwrap();
        let err = apply_inverse(&entry, false, &mut None).unwrap_err();
        assert!(err.contains("Архив изменён"), "{err}");
        let mut names: Vec<String> = folderfox_archive::zip_arc::list(&zip)
            .unwrap()
            .into_iter()
            .map(|i| i.path)
            .collect();
        names.sort();
        assert!(names.contains(&"in/added.txt".to_string()), "entries must not be deleted: {names:?}");
        assert!(names.contains(&"external.txt".to_string()), "external edit must survive: {names:?}");
        pop_archive_stamp(&zip, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalidate_replaced_strips_older_destination_owners() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-inv-rep-{}-{stamp}", std::process::id()));
        let (a, dst, keep_src, keep_dst) = (d.join("a/x"), d.join("d/x"), d.join("a/y"), d.join("d/y"));
        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
            s.undo.push(ScopedEntry {
                id: next_entry_id(),
                window_id: 0,
                entry: UndoEntry::Move(vec![(a.clone(), dst.clone()), (keep_src.clone(), keep_dst.clone())]),
            });
        }
        invalidate_replaced(std::slice::from_ref(&dst));
        let s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(s.undo.len(), 1);
        match &s.undo[0].entry {
            UndoEntry::Move(pairs) => assert_eq!(pairs, &vec![(keep_src, keep_dst)]),
            other => panic!("unexpected entry: {other:?}"),
        }
    }

    #[test]
    fn undo_for_window_isolates_entries_between_windows() {
        let _serial = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&b, b"window-a").unwrap();
        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
        }
        record_for_window(101, UndoEntry::Rename { from: a.clone(), to: b.clone() });
        // Window 202 must NOT undo Window 101's rename.
        let err = undo_for_window(202).unwrap_err();
        assert!(err.contains("этом окне") || err.contains("this window"), "unexpected err: {err}");
        assert!(b.exists() && !a.exists());
        // Window 101 undoes its own rename cleanly.
        assert!(undo_for_window(101).is_ok());
        assert!(a.exists() && !b.exists());
        // Window 202 cannot redo Window 101's entry either.
        assert!(redo_for_window(202).is_err());
        assert!(redo_for_window(101).is_ok());
        assert!(b.exists() && !a.exists());
    }

    #[cfg(unix)]
    #[test]
    fn copied_file_detects_same_size_same_mtime_replacement_without_sha256() {
        let dir = std::env::temp_dir().join(format!("ff-hist-ctime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("copy.txt");
        std::fs::write(&file, b"hello!").unwrap();
        let orig_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        let snap = CopiedFile::from_disk(file.clone(), None);
        assert!(snap.unchanged_on_disk());
        // Atomic replace with identical length and restored mtime changes inode/ctime.
        let tmp = dir.join("copy.tmp");
        std::fs::write(&tmp, b"WORLD!").unwrap();
        std::fs::File::options().write(true).open(&tmp).unwrap().set_modified(orig_mtime).unwrap();
        std::fs::rename(&tmp, &file).unwrap();
        assert!(!snap.unchanged_on_disk(), "replaced file must not be treated as unchanged");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_add_undo_refuses_when_another_window_added_later() {
        let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("shared.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("docs/orig.txt", b"from-a")]).unwrap();

        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
            archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        // Window A adds `docs`, then Window B adds `docs/new.txt` to the same archive.
        record_for_window(
            101,
            UndoEntry::ArchiveAdd { archive: zip.clone(), entries: vec!["docs".into()] },
        );
        let new_file = dir.path().join("new.txt");
        std::fs::write(&new_file, b"from-b").unwrap();
        let added_b = crate::fs::archive::add_observed(&zip, "docs", &[new_file], &folderfox_archive::NoObserver).unwrap();
        record_for_window(202, UndoEntry::ArchiveAdd { archive: zip.clone(), entries: added_b });

        // Ctrl+Z in Window A must refuse instead of deleting `docs` together with Window B's `new.txt`.
        let err = undo_for_window(101).unwrap_err();
        assert!(err.contains("Архив изменён"), "expected refusal, got: {err}");
        let names: Vec<String> = folderfox_archive::zip_arc::list(&zip)
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert!(names.iter().any(|n| n.ends_with("new.txt")), "Window B's file must remain: {names:?}");
    }

    #[test]
    fn invalidate_replaced_strips_redo_stack_across_windows() {
        let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&b, b"original-a").unwrap();
        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
        }
        // Window A moved a -> b, then undid it (file is back at `a`, Redo holds `b -> a` inverse).
        record_for_window(101, UndoEntry::Move(vec![(a.clone(), b.clone())]));
        assert!(undo_for_window(101).is_ok());
        assert!(a.exists() && !b.exists());

        // Window B overwrites `a` with new content and notifies `invalidate_replaced(&[a])`.
        std::fs::write(&a, b"replaced-by-b").unwrap();
        invalidate_replaced(&[a.clone()]);

        // Ctrl+Y in Window A must NOT move Window B's replacement file to `b`.
        assert!(redo_for_window(101).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"replaced-by-b");
        assert!(!b.exists());
    }

    #[test]
    fn per_window_record_gen_keeps_other_window_redo_independent() {
        let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let a1 = dir.path().join("a1.txt");
        let a2 = dir.path().join("a2.txt");
        let b1 = dir.path().join("b1.txt");
        let b2 = dir.path().join("b2.txt");
        std::fs::write(&a2, b"A").unwrap();
        std::fs::write(&b2, b"B").unwrap();
        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
        }
        record_for_window(101, UndoEntry::Rename { from: a1.clone(), to: a2.clone() });
        assert!(undo_for_window(101).is_ok());
        // Window B records an unrelated op; Window A's Redo must remain intact.
        record_for_window(202, UndoEntry::Rename { from: b1, to: b2 });
        assert!(redo_for_window(101).is_ok());
        assert!(a2.exists() && !a1.exists());
    }

    #[test]
    fn archive_add_undo_does_not_restore_trust_across_external_edit() {
        let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("cont.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("base.txt", b"base")]).unwrap();
        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
            archive_stamps().lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        // Add #1 (records stamp under archive lock).
        let f1 = dir.path().join("one.txt");
        std::fs::write(&f1, b"1").unwrap();
        let _ = crate::fs::archive::add_observed_and_record(
            101,
            &zip,
            "docs",
            &[f1],
            &folderfox_archive::NoObserver,
        )
        .unwrap();

        // External program modifies the archive (adds docs/external.txt) without history.
        let ext = dir.path().join("external.txt");
        std::fs::write(&ext, b"external-data-longer").unwrap();
        let _ = crate::fs::archive::add_observed(&zip, "docs", &[ext], &folderfox_archive::NoObserver).unwrap();

        // Add #2 observes changed before_stamp -> breaks continuity with Add #1.
        let f2 = dir.path().join("two.txt");
        std::fs::write(&f2, b"2").unwrap();
        let _ = crate::fs::archive::add_observed_and_record(
            101,
            &zip,
            "other",
            &[f2],
            &folderfox_archive::NoObserver,
        )
        .unwrap();

        // Undoing Add #2 succeeds (its own stamp matches).
        assert!(undo_for_window(101).is_ok());
        // Undoing Add #1 MUST still refuse because an external edit happened after Add #1.
        let err = undo_for_window(101).unwrap_err();
        assert!(err.contains("Архив изменён"), "expected refusal for Add #1, got: {err}");
        let names: Vec<String> = folderfox_archive::zip_arc::list(&zip)
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert!(names.iter().any(|n| n.ends_with("external.txt")), "external file must survive: {names:?}");
    }

    #[test]
    fn archive_extract_replacement_invalidates_redo_stack() {
        let _guard = TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&b, b"orig-a").unwrap();
        {
            let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
            s.undo.clear();
            s.redo.clear();
        }
        // Window A moves a -> b, then undoes so `a` is back and Redo holds move a -> b.
        record_for_window(101, UndoEntry::Move(vec![(a.clone(), b.clone())]));
        assert!(undo_for_window(101).is_ok());
        assert!(a.exists() && !b.exists());

        // Another window extracts an archive overwriting `a.txt` with Replace.
        let zip = dir.path().join("pack.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("a.txt", b"extracted-replacement")]).unwrap();
        let replace = |_: &str, _: &Path| crate::fs::archive::ExtractConflict::Replace;
        crate::fs::archive::extract_all_interactive(
            &zip,
            dir.path(),
            false,
            None,
            &folderfox_archive::NoObserver,
            Some(&replace),
        )
        .unwrap();

        // Window A's Redo must have been invalidated so Ctrl+Y cannot move the extracted file.
        assert!(redo_for_window(101).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"extracted-replacement");
        assert!(!b.exists());
    }

}
