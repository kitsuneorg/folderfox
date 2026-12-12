//! Undo / Redo stack for reversible filesystem actions (rename, batch rename,
//! new folder, move, and copy). Conflicts are always checked beforehand so undo
//! never overwrites existing files, and copy undo moves items to Trash/Recycle
//! rather than permanently deleting them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::i18n::{tr, trf};

const MAX_STACK: usize = 50;

#[derive(Clone, Debug)]
pub enum UndoEntry {
    Rename { from: PathBuf, to: PathBuf },
    BatchRename(Vec<(PathBuf, PathBuf)>),
    NewFolder(PathBuf),
    /// A file created from the menu with these contents.
    NewFile { path: PathBuf, bytes: Vec<u8> },
    Move(Vec<(PathBuf, PathBuf)>),
    Copy(Vec<PathBuf>),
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
    let entry = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.undo.pop().ok_or_else(|| tr("Нечего отменять").to_string())?
    };
    match apply_inverse(&entry, false) {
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
            // Keep failed entry on stack so user can inspect/resolve conflict.
            STACKS.lock().unwrap_or_else(|e| e.into_inner()).undo.push(entry);
            Err(e)
        }
    }
}

pub fn redo() -> Result<UndoResult, String> {
    let entry = {
        let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner());
        s.redo.pop().ok_or_else(|| tr("Нечего повторять").to_string())?
    };
    match apply_inverse(&entry, true) {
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
            STACKS.lock().unwrap_or_else(|e| e.into_inner()).redo.push(entry);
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

fn apply_inverse(entry: &UndoEntry, is_redo: bool) -> Result<(Option<UndoEntry>, UndoResult), String> {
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
        UndoEntry::BatchRename(pairs) => {
            let reversed: Vec<(PathBuf, PathBuf)> = pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
            rename_pairs(&reversed)?;
            crate::tags::queue_moves(&reversed);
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
            // Check every pair first, so a doomed undo changes nothing.
            for (orig, curr) in pairs {
                if std::fs::symlink_metadata(curr).is_err() {
                    return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(curr)]));
                }
                if std::fs::symlink_metadata(orig).is_ok() && !crate::util::path_eq(curr, orig) {
                    return Err(trf("Уже существует: {}", &[&crate::fs::display_name(orig)]));
                }
            }
            let mut moved: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());
            for (orig, curr) in pairs {
                let ok = orig.parent().is_none_or(|p| std::fs::create_dir_all(p).is_ok())
                    && std::fs::symlink_metadata(orig).is_err()
                    && relocate(curr, orig);
                if !ok {
                    // Put back what was already moved: the entry stays whole.
                    for (back_from, back_to) in moved.iter().rev() {
                        let _ = relocate(back_to, back_from);
                    }
                    return Err(trf("Не удалось вернуть {}", &[&crate::fs::display_name(curr)]));
                }
                moved.push((curr.clone(), orig.clone()));
            }
            crate::tags::queue_moves(&moved);
            let dirs = collect_dirs(moved.iter().flat_map(|(a, b)| [a.clone(), b.clone()]));
            let msg = if is_redo {
                trf("Повторено перемещение ({})", &[&moved.len()])
            } else {
                trf("Отменено перемещение ({})", &[&moved.len()])
            };
            Ok((Some(UndoEntry::Move(moved)), UndoResult { message: msg, affected_dirs: dirs }))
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
    }
}

/// A rename, or across file systems (where a rename fails) a real move.
fn relocate(from: &Path, to: &Path) -> bool {
    std::fs::rename(from, to).is_ok() || crate::ops::move_across(from, to).is_ok()
}

fn safe_rename(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(from).is_err() {
        return Err(trf("Не найден файл: {}", &[&crate::fs::display_name(from)]));
    }
    let same_ci = crate::util::path_eq(from, to) && from != to;
    if !same_ci && std::fs::symlink_metadata(to).is_ok() {
        return Err(trf("Уже существует: {}", &[&crate::fs::display_name(to)]));
    }
    std::fs::rename(from, to).map_err(|e| e.to_string())
}

/// Renames `[(src, dst)]` cleanly, staging through temp names if a cycle or
/// intermediate collision exists among the set itself.
fn rename_pairs(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let srcs: Vec<String> = pairs.iter().map(|(s, _)| crate::util::path_key(s)).collect();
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
    // Stage through short unique temporary names (a long name plus a prefix
    // could pass NAME_MAX) to avoid swaps/chains colliding. On failure,
    // everything not yet at its final name goes back to its source.
    let pid = std::process::id();
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());
    for (i, (src, dst)) in pairs.iter().enumerate() {
        let tmp = src.with_file_name(format!(".folderfox-undo-{pid}-{i}"));
        if let Err(e) = std::fs::rename(src, &tmp) {
            for (src, tmp, _) in staged.iter().rev() {
                let _ = std::fs::rename(tmp, src);
            }
            return Err(e.to_string());
        }
        staged.push((src.clone(), tmp, dst.clone()));
    }
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (_, tmp, dst) in &staged {
        if let Err(e) = std::fs::rename(tmp, dst) {
            for (dst, tmp) in done.iter().rev() {
                let _ = std::fs::rename(dst, tmp);
            }
            for (src, tmp, _) in &staged {
                let _ = std::fs::rename(tmp, src);
            }
            return Err(e.to_string());
        }
        done.push((dst.clone(), tmp.clone()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let (inv, _) = apply_inverse(&UndoEntry::Rename { from: a.clone(), to: b.clone() }, false).unwrap();
        assert!(a.exists() && !b.exists());
        let (_, _) = apply_inverse(&inv.unwrap(), true).unwrap();
        assert!(!a.exists() && b.exists());

        // New folder undo refuses non-empty folder.
        let nf = dir.join("sub");
        std::fs::create_dir(&nf).unwrap();
        std::fs::write(nf.join("keep.txt"), b"x").unwrap();
        assert!(apply_inverse(&UndoEntry::NewFolder(nf.clone()), false).is_err());
        std::fs::remove_file(nf.join("keep.txt")).unwrap();
        let (inv_nf, _) = apply_inverse(&UndoEntry::NewFolder(nf.clone()), false).unwrap();
        assert!(!nf.exists());
        let _ = apply_inverse(&inv_nf.unwrap(), true).unwrap();
        assert!(nf.exists());

        // Batch rename cycle undo (a <-> b).
        let x = dir.join("x.txt");
        let y = dir.join("y.txt");
        std::fs::write(&x, b"1").unwrap();
        std::fs::write(&y, b"2").unwrap();
        let (inv_b, _) = apply_inverse(
            &UndoEntry::BatchRename(vec![(x.clone(), y.clone()), (y.clone(), x.clone())]),
            false,
        )
        .unwrap();
        assert_eq!(std::fs::read(&x).unwrap(), b"2");
        assert_eq!(std::fs::read(&y).unwrap(), b"1");
        let _ = apply_inverse(&inv_b.unwrap(), true).unwrap();
        assert_eq!(std::fs::read(&x).unwrap(), b"1");
        assert_eq!(std::fs::read(&y).unwrap(), b"2");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
