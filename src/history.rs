//! Undo / Redo stack for reversible filesystem actions (rename, batch rename,
//! new folder, move, and copy). Conflicts are always checked beforehand so undo
//! never overwrites existing files, and copy undo moves items to Trash/Recycle
//! rather than permanently deleting them.

use std::collections::HashSet;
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
    #[allow(dead_code)]
    Copy(Vec<PathBuf>),
    /// Manifest of files and newly created directories from a Copy job:
    /// Undo only trashes files that are still unchanged and removes only empty dirs.
    CopyManifest {
        files: Vec<CopiedFile>,
        dirs: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiedFile {
    pub path: PathBuf,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
    pub sha256: Option<[u8; 32]>,
}

impl CopiedFile {
    pub fn from_disk(path: PathBuf, sha256: Option<[u8; 32]>) -> Self {
        let meta = std::fs::symlink_metadata(&path).ok();
        let len = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        Self { path, len, modified, sha256 }
    }

    pub fn unchanged_on_disk(&self) -> bool {
        use sha2::Digest as _;
        use std::io::Read as _;
        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return self.sha256.is_none();
        }
        if !meta.is_file() || meta.len() != self.len {
            return false;
        }
        if self.modified.is_some() && meta.modified().ok() != self.modified {
            return false;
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

#[derive(Default)]
struct Stacks {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
}

static STACKS: Mutex<Stacks> = Mutex::new(Stacks { undo: Vec::new(), redo: Vec::new() });
/// Serializes actual filesystem undo/redo I/O across threads and windows without blocking `record()`.
static APPLY_LOCK: Mutex<()> = Mutex::new(());

type HistoryJob = (bool, mpsc::SyncSender<Result<UndoResult, String>>);
static WORKER: OnceLock<mpsc::Sender<HistoryJob>> = OnceLock::new();

fn worker_tx() -> &'static mpsc::Sender<HistoryJob> {
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<HistoryJob>();
        let _ = std::thread::Builder::new()
            .name("folderfox-history".into())
            .spawn(move || {
                while let Ok((is_redo, reply)) = rx.recv() {
                    let res = if is_redo { redo() } else { undo() };
                    let _ = reply.send(res);
                }
            });
        tx
    })
}

/// Enqueues an undo operation into the single FIFO history worker so rapid
/// Ctrl+Z / Ctrl+Y presses never interleave or race on intermediate paths.
pub fn dispatch_undo() -> mpsc::Receiver<Result<UndoResult, String>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if worker_tx().send((false, reply_tx)).is_err() {
        let (fb_tx, fb_rx) = mpsc::sync_channel(1);
        let _ = fb_tx.send(Err(tr("Очередь отмены недоступна").to_string()));
        return fb_rx;
    }
    reply_rx
}

/// Enqueues a redo operation into the single FIFO history worker.
pub fn dispatch_redo() -> mpsc::Receiver<Result<UndoResult, String>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if worker_tx().send((true, reply_tx)).is_err() {
        let (fb_tx, fb_rx) = mpsc::sync_channel(1);
        let _ = fb_tx.send(Err(tr("Очередь отмены недоступна").to_string()));
        return fb_rx;
    }
    reply_rx
}

pub fn record(entry: UndoEntry) {
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    s.undo.push(entry);
    if s.undo.len() > MAX_STACK {
        let extra = s.undo.len() - MAX_STACK;
        s.undo.drain(..extra);
    }
    s.redo.clear();
}

#[allow(dead_code)]
pub fn can_undo() -> bool {
    !STACKS.lock().unwrap_or_else(|e| e.into_inner()).undo.is_empty()
}

#[allow(dead_code)]
pub fn can_redo() -> bool {
    !STACKS.lock().unwrap_or_else(|e| e.into_inner()).redo.is_empty()
}

pub fn undo() -> Result<UndoResult, String> {
    let _apply_guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entry = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.pop().ok_or_else(|| tr("Нечего отменять").to_string())?
    };
    let mut fixed = None;
    match apply_inverse(&entry, false, &mut fixed) {
        Ok((inv, res)) => {
            if let Some(inv) = inv {
                let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
                s.redo.push(inv);
                if s.redo.len() > MAX_STACK {
                    let extra = s.redo.len() - MAX_STACK;
                    s.redo.drain(..extra);
                }
            }
            Ok(res)
        }
        Err(e) => {
            // Keep failed entry on stack so user can inspect/resolve conflict;
            // where items now are elsewhere, the entry says so.
            STACKS.lock().unwrap_or_else(|e| e.into_inner()).undo.push(fixed.unwrap_or(entry));
            Err(e)
        }
    }
}

pub fn redo() -> Result<UndoResult, String> {
    let _apply_guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entry = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.redo.pop().ok_or_else(|| tr("Нечего повторять").to_string())?
    };
    let mut fixed = None;
    match apply_inverse(&entry, true, &mut fixed) {
        Ok((inv, res)) => {
            if let Some(inv) = inv {
                let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
                s.undo.push(inv);
                if s.undo.len() > MAX_STACK {
                    let extra = s.undo.len() - MAX_STACK;
                    s.undo.drain(..extra);
                }
            }
            Ok(res)
        }
        Err(e) => {
            STACKS.lock().unwrap_or_else(|e| e.into_inner()).redo.push(fixed.unwrap_or(entry));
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

/// `fixed`: on an error, the entry as it is now (items that moved to other
/// places than it said), to keep instead of `entry`.
fn apply_inverse(entry: &UndoEntry, is_redo: bool, fixed: &mut Option<UndoEntry>) -> Result<(Option<UndoEntry>, UndoResult), String> {
    apply_inverse_with(entry, is_redo, fixed, &relocate)
}

/// [`apply_inverse`] with the way items are moved back (tests force the
/// way across disks).
type Relocate<'a> = &'a dyn Fn(&Path, &Path) -> Result<(), crate::ops::Across>;

fn apply_inverse_with(
    entry: &UndoEntry,
    is_redo: bool,
    fixed: &mut Option<UndoEntry>,
    relocate: Relocate,
) -> Result<(Option<UndoEntry>, UndoResult), String> {
    match entry {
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
            // 1. Recreate pruned source directories top-down, tracking newly created ones for Redo.
            let mut recreated = Vec::new();
            for d in pruned_dirs {
                let existed = std::fs::symlink_metadata(d).is_ok();
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
                if !existed {
                    recreated.push(d.clone());
                }
            }
            // 2. Move files back if any were moved.
            let (inv_moves, mut res) = if !moves.is_empty() {
                let triples = moves.iter().map(|(orig, curr)| (orig.clone(), curr.clone(), curr.clone())).collect();
                match move_back(triples, is_redo, fixed, relocate) {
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
            for d in dir_affected {
                if !res.affected_dirs.contains(&d) {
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
    // (from, to) as moved now, and the inverse for redo.
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(triples.len());
    let mut inverse: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(triples.len());
    for (k, (orig, dest, now)) in triples.iter().enumerate() {
        let result = if orig.parent().is_some_and(|p| std::fs::create_dir_all(p).is_err()) {
            Err(crate::ops::Across { message: trf("Не удалось создать папку для {}", &[&crate::fs::display_name(orig)]), now_at: None })
        } else if std::fs::symlink_metadata(orig).is_ok() && !crate::util::path_eq(now, orig) {
            Err(crate::ops::Across { message: trf("Уже существует: {}", &[&crate::fs::display_name(orig)]), now_at: None })
        } else {
            relocate(now, orig)
        };
        let Err(failed) = result else {
            moved.push((now.clone(), orig.clone()));
            inverse.push((dest.clone(), orig.clone()));
            continue;
        };
        // Where each item is now, for the entry kept on the stack.
        let mut places = triples.clone();
        if let Some(at) = &failed.now_at {
            places[k].2 = at.clone();
        }
        // Put back what was already moved: the entry stays whole.
        for (i, (back_to, back_from)) in moved.iter().enumerate().rev() {
            if let Err(e) = relocate(back_from, back_to) {
                places[i].2 = e.now_at.unwrap_or_else(|| back_from.clone());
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
    crate::tags::queue_moves(&moved);
    let dirs = collect_dirs(moved.iter().chain(&inverse).flat_map(|(a, b)| [a.clone(), b.clone()]));
    let msg = if is_redo {
        trf("Повторено перемещение ({})", &[&moved.len()])
    } else {
        trf("Отменено перемещение ({})", &[&moved.len()])
    };
    Ok((Some(UndoEntry::Move(inverse)), UndoResult { message: msg, affected_dirs: dirs }))
}

/// A rename, or across file systems (where a rename fails) a real move.
fn relocate(from: &Path, to: &Path) -> Result<(), crate::ops::Across> {
    match folderfox_core::fsmove::rename_no_replace(from, to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(crate::ops::Across { message: trf("Уже существует: {}", &[&crate::fs::display_name(to)]), now_at: None }),
        Err(_) => crate::ops::move_across(from, to)?,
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
mod tests {
    use super::*;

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
        let r = super::apply_inverse_with(&entry, false, &mut fixed, &|from, to| crate::ops::move_across(from, to));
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
            s.undo.push(UndoEntry::Rename { from: a.clone(), to: b.clone() });
            s.undo.push(UndoEntry::Rename { from: b.clone(), to: c.clone() });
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
        let r1 = dispatch_redo();
        let r2 = dispatch_redo();
        assert!(r1.recv().unwrap().is_ok());
        assert!(r2.recv().unwrap().is_ok());
        assert!(c.exists() && !a.exists() && !b.exists());

        let _ = std::fs::remove_dir_all(&d);
    }

}
