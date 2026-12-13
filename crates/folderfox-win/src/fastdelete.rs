//! Multi-threaded permanent delete (`Shift+Del`) on Windows.
//!
//! Clears read-only attributes, removes leaf files across a bounded thread pool
//! (avoiding Shell bookkeeping overhead), then removes emptied directories
//! deepest-first.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use std::os::windows::fs::MetadataExt as _;

use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW,
    SetFileAttributesW,
};
use windows::core::PCWSTR;

use crate::wide::long_path;

fn is_protected_root(path: &Path) -> bool {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if resolved.parent().is_none() {
        return true;
    }
    let s = resolved.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let norm = stripped.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    if norm.len() <= 2 && norm.ends_with(':') {
        return true;
    }
    let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_lowercase();
    norm == format!("{sys_drive}\\windows")
        || norm == format!("{sys_drive}\\program files")
        || norm == format!("{sys_drive}\\program files (x86)")
        || norm == format!("{sys_drive}\\users")
        || norm == format!("{sys_drive}\\programdata")
}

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
    let mut pre_failed: Vec<(PathBuf, String)> = Vec::new();
    for root in roots {
        if is_protected_root(root) {
            pre_failed.push((root.clone(), "protected system directory".into()));
            continue;
        }
        collect(root, &mut files, &mut dirs, &mut pre_failed, stop);
    }
    if let Some(t) = total {
        t.store((files.len() + dirs.len()) as u64, Ordering::Relaxed);
    }

    let removed = AtomicUsize::new(0);
    let failed: Mutex<Vec<(PathBuf, String)>> = Mutex::new(pre_failed);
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

fn collect(
    root: &Path,
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
    failed: &mut Vec<(PathBuf, String)>,
    stop: &dyn Fn() -> bool,
) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if stop() {
            return;
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                failed.push((path, e.to_string()));
                continue;
            }
        };
        let attrs = meta.file_attributes();
        let is_reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || meta.file_type().is_symlink();
        let is_dir_attr = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        // Reparse point (symlink, NTFS junction, mount point): remove only the link itself, never recurse.
        // Note: on Windows std's `meta.is_dir()` returns false for directory symlinks/junctions,
        // so we inspect FILE_ATTRIBUTE_DIRECTORY directly so junctions are removed via `remove_dir`.
        if is_reparse {
            if is_dir_attr {
                dirs.push(path);
            } else {
                files.push(path);
            }
            continue;
        }
        if is_dir_attr {
            dirs.push(path.clone());
            match std::fs::read_dir(&path) {
                Ok(rd) => {
                    for e in rd.flatten() {
                        stack.push(e.path());
                    }
                }
                Err(e) => failed.push((path, e.to_string())),
            }
        } else {
            files.push(path);
        }
    }
}

fn clear_readonly(path: &Path) {
    let w = long_path(path);
    let attrs = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    if attrs != u32::MAX && attrs & FILE_ATTRIBUTE_READONLY.0 != 0 {
        let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
        let next = if cleared == 0 { FILE_ATTRIBUTE_NORMAL } else { FILE_FLAGS_AND_ATTRIBUTES(cleared) };
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), next) };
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
