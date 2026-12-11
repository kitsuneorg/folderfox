//! Multi-threaded permanent delete (`Shift+Del`) on Windows.
//!
//! Clears read-only attributes, removes leaf files across a bounded thread pool
//! (avoiding Shell bookkeeping overhead), then removes emptied directories
//! deepest-first.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, GetFileAttributesW, SetFileAttributesW,
};
use windows::core::PCWSTR;

use crate::wide::long_path;

#[derive(Default, Debug)]
pub struct DeleteOutcome {
    pub removed: usize,
    pub failed: Vec<(PathBuf, String)>,
}

/// Permanently deletes `roots` in parallel. Does NOT follow symlinks/junctions.
pub fn delete_many(roots: &[PathBuf], cancel: &AtomicBool) -> DeleteOutcome {
    delete_many_with(roots, &|| cancel.load(Ordering::Relaxed), None, None)
}

/// Like `delete_many`, with a `stop` check (true = abort; may block while a
/// job is paused) and progress counters: `total` gets the number of files and
/// folders once they are counted, `done` is bumped per removed entry.
pub fn delete_many_with(
    roots: &[PathBuf],
    stop: &(dyn Fn() -> bool + Sync),
    total: Option<&AtomicU64>,
    done: Option<&AtomicU64>,
) -> DeleteOutcome {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for root in roots {
        collect(root, &mut files, &mut dirs, stop);
    }
    if let Some(t) = total {
        t.store((files.len() + dirs.len()) as u64, Ordering::Relaxed);
    }

    let removed = AtomicUsize::new(0);
    let failed: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(2, 8)
        .min(files.len().max(1));

    std::thread::scope(|s| {
        for _ in 0..threads {
            let files_ref = &files;
            let next_ref = &next;
            let rem_ref = &removed;
            let fail_ref = &failed;
            s.spawn(move || loop {
                if stop() {
                    return;
                }
                let i = next_ref.fetch_add(1, Ordering::Relaxed);
                let Some(p) = files_ref.get(i) else { return };
                clear_readonly(p);
                match std::fs::remove_file(p) {
                    Ok(()) => {
                        rem_ref.fetch_add(1, Ordering::Relaxed);
                        if let Some(d) = done {
                            d.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(e) => fail_ref.lock().unwrap_or_else(|e| e.into_inner()).push((p.clone(), e.to_string())),
                }
            });
        }
    });

    // Remove directories deepest-first.
    for d in dirs.into_iter().rev() {
        if stop() {
            break;
        }
        clear_readonly(&d);
        match std::fs::remove_dir(&d) {
            Ok(()) => {
                removed.fetch_add(1, Ordering::Relaxed);
                if let Some(d) = done {
                    d.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(e) => failed.lock().unwrap_or_else(|e| e.into_inner()).push((d, e.to_string())),
        }
    }

    DeleteOutcome {
        removed: removed.load(Ordering::Relaxed),
        failed: failed.into_inner().unwrap(),
    }
}

fn collect(path: &Path, files: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>, stop: &dyn Fn() -> bool) {
    if stop() {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    // Reparse point (symlink/junction): remove the link itself, never recurse.
    if meta.file_type().is_symlink() {
        if meta.is_dir() {
            dirs.push(path.to_path_buf());
        } else {
            files.push(path.to_path_buf());
        }
        return;
    }
    if meta.is_dir() {
        dirs.push(path.to_path_buf());
        if let Ok(rd) = std::fs::read_dir(path) {
            for e in rd.flatten() {
                collect(&e.path(), files, dirs, stop);
            }
        }
    } else {
        files.push(path.to_path_buf());
    }
}

fn clear_readonly(path: &Path) {
    let w = long_path(path);
    let attrs = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    if attrs != u32::MAX && attrs & FILE_ATTRIBUTE_READONLY.0 != 0 {
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_NORMAL) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fastdelete_removes_nested_readonly_tree() {
        let root = std::env::temp_dir().join(format!("folderfox-fdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        let f = sub.join("ro.txt");
        std::fs::write(&f, b"data").unwrap();
        let mut perms = std::fs::metadata(&f).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&f, perms).unwrap();

        let out = delete_many(std::slice::from_ref(&root), &AtomicBool::new(false));
        assert!(out.failed.is_empty(), "{:?}", out.failed);
        assert!(!root.exists());
    }
}
