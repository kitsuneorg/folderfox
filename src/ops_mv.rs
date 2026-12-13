//! Moves across file systems on Linux in three stages, with the system
//! `cp -a` for the copy: it keeps owners, permissions, times, extended
//! attributes and ACLs, and uses reflinks and server-side copies where the
//! file systems offer them. Used for an item whose target does not exist
//! yet; conflicts stay with FolderFox's own copy.
//!
//! 1. `cp -a` writes to a hidden part name next to the target. The source is
//!    not touched, so a cancel or an error here only drops the part.
//! 2. The whole part is renamed to the target, never replacing anything that
//!    appeared there meanwhile.
//! 3. The whole copy is read through first (every folder of it must be
//!    readable, or nothing is deleted). Then a source file is deleted only
//!    if it is unchanged since before the copy began (device, inode, ctime,
//!    size, time and mode recorded first; for hard links the change our own
//!    deleting makes is followed) AND its contents equal the copy's at that
//!    moment, read again from both; after the comparison (and any pause in
//!    it) both names are stamped again and must be as before. Folders go only
//!    while their copy is still a folder. A file another program made, replaced or
//!    changed meanwhile, on either side, stays, and the job reports it; the
//!    history then holds only what really moved. A cancel or pause stops
//!    this at once; a copy that goes away midway stops it too. Checking and
//!    deleting by path are still two steps: a write in between is not seen.
//!
//! The job's panel shows progress by the size written, pause stops `cp`
//! (SIGSTOP) and cancel kills it.

use super::Job;
use crate::i18n::tr;
use std::path::{Path, PathBuf};

/// What [`move_item`] did.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum Moved {
    /// Nothing (not Linux, no `cp`, or the target is taken): the caller
    /// copies on its own.
    NotDone,
    /// Moved: the copy is at the target, the source is gone.
    Moved,
    /// The whole copy is at the target, but some of the source stayed
    /// (changed or new meanwhile, cannot be deleted, cancelled, or the
    /// target could not be read): what was deleted from the source (paths
    /// relative to it, files and links: these really moved) and why.
    Partial { moved: Vec<PathBuf>, why: String },
}

/// What a file of the source was before the copy: if any of it differs
/// after, the file was changed or replaced meanwhile and is not deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Stamp {
    dev: u64,
    ino: u64,
    ctime: (i64, i64),
    mtime: (i64, i64),
    size: u64,
    mode: u32,
}

#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    Some(stamp_of(&std::fs::symlink_metadata(path).ok()?))
}

#[cfg(unix)]
fn stamp_of(m: &std::fs::Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt as _;
    Stamp {
        dev: m.dev(),
        ino: m.ino(),
        ctime: (m.ctime(), m.ctime_nsec()),
        mtime: (m.mtime(), m.mtime_nsec()),
        size: m.size(),
        mode: m.mode(),
    }
}

#[cfg(not(unix))]
fn stamp(_: &Path) -> Option<Stamp> {
    None
}

/// The stamps of every file and link under `src` (relative paths; the
/// empty path for `src` itself), with the totals; None when `stop` said so.
type Survey = ((u64, u64, u64), std::collections::HashMap<PathBuf, Stamp>);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn survey(src: &Path, stop: &dyn Fn() -> bool) -> Option<Survey> {
    let mut stamps = std::collections::HashMap::new();
    let (mut bytes, mut files, mut dirs) = (0u64, 0u64, 0u64);
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        if stop() {
            return None;
        }
        let p = if rel.as_os_str().is_empty() { src.to_path_buf() } else { src.join(&rel) };
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() {
            dirs += 1;
            if let Ok(rd) = std::fs::read_dir(&p) {
                for (n, e) in rd.flatten().enumerate() {
                    if n % 1024 == 1023 && stop() {
                        return None;
                    }
                    stack.push(rel.join(e.file_name()));
                }
            }
        } else {
            bytes += meta.len();
            files += 1;
            if let Some(st) = stamp(&p) {
                stamps.insert(rel, st);
            }
        }
    }
    Some(((bytes, files, dirs), stamps))
}

/// Bytes, files and folders under `path` (not following links).
#[cfg(all(test, target_os = "linux"))]
fn size(path: &Path) -> (u64, u64, u64) {
    walk(path, &|| false).0
}

/// [`size`], and whether every entry could be read. Stops early (and says
/// not all was read) when `stop` says so; it is asked for every folder and
/// every 1024 entries of one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn walk(path: &Path, stop: &dyn Fn() -> bool) -> ((u64, u64, u64), bool) {
    let mut stack = vec![path.to_path_buf()];
    let (mut bytes, mut files, mut dirs, mut all) = (0u64, 0u64, 0u64, true);
    while let Some(p) = stack.pop() {
        if stop() {
            return ((bytes, files, dirs), false);
        }
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                all = false;
                continue;
            }
        };
        if meta.is_dir() {
            dirs += 1;
            match std::fs::read_dir(&p) {
                Ok(rd) => {
                    for (n, e) in rd.enumerate() {
                        if n % 1024 == 1023 && stop() {
                            return ((bytes, files, dirs), false);
                        }
                        match e {
                            Ok(e) => stack.push(e.path()),
                            Err(_) => all = false,
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => all = false,
            }
        } else {
            bytes += meta.len();
            files += 1;
        }
    }
    ((bytes, files, dirs), all)
}

/// Removes a part `cp` left (stage 1 failed). It holds only what `cp`
/// wrote, never anything of the source.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn drop_part(part: &Path) {
    match std::fs::symlink_metadata(part) {
        Ok(m) if m.is_dir() => {
            // Make read-only copied directories writable so cleanup never leaves orphaned trees.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mut stack = vec![part.to_path_buf()];
                while let Some(d) = stack.pop() {
                    if let Ok(dm) = std::fs::symlink_metadata(&d)
                        && dm.is_dir()
                        && !dm.file_type().is_symlink()
                    {
                        let mode = dm.permissions().mode();
                        if mode & 0o700 != 0o700 {
                            let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode | 0o700));
                        }
                        if let Ok(rd) = std::fs::read_dir(&d) {
                            for e in rd.flatten() {
                                if e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
                                    stack.push(e.path());
                                }
                            }
                        }
                    }
                }
            }
            let _ = std::fs::remove_dir_all(part);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(part);
        }
        Err(_) => {}
    }
}

/// A sanity check on top of the stamps: the copy is of the same kind, a
/// file of the same size, a link to the same target.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn copy_matches(source: &Path, copy: &Path) -> bool {
    let (Ok(s), Ok(c)) = (std::fs::symlink_metadata(source), std::fs::symlink_metadata(copy)) else {
        return false;
    };
    if s.file_type() != c.file_type() {
        return false;
    }
    if s.file_type().is_symlink() {
        return matches!((std::fs::read_link(source), std::fs::read_link(copy)), (Ok(a), Ok(b)) if a == b);
    }
    s.len() == c.len()
}

/// Why stage 3 did not delete all of the source.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Cleanup {
    /// Deleted from the source (relative paths of files and links).
    moved: Vec<PathBuf>,
    /// Items of the source that stayed.
    left: usize,
    /// Stopped by a cancel.
    stopped: bool,
    /// The copy could not be read (gone, unreadable): nothing more deleted.
    target_unreadable: bool,
}

/// What became of one source file in stage 3.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Step {
    Removed,
    Kept,
    CopyGone,
    Stopped,
}

thread_local! {
    /// Bytes compared by [`same_contents`] on this thread (shown as the
    /// "checking the copy" progress of a move).
    static COMPARED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether the rest of `a` (an open file) holds exactly what `b` holds;
/// None once `stop` says so.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn same_contents(a: &mut std::fs::File, b: &mut std::fs::File, stop: &dyn Fn() -> bool) -> Option<bool> {
    use std::io::Read as _;
    let (mut x, mut y) = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    loop {
        if stop() {
            return None;
        }
        let n = match a.read(&mut x) {
            Ok(n) => n,
            Err(_) => return Some(false),
        };
        COMPARED.with(|c| c.set(c.get() + n as u64));
        // Fill the same length from b (short reads are allowed).
        let mut got = 0;
        while got < n {
            match b.read(&mut y[got..n]) {
                Ok(0) | Err(_) => return Some(false),
                Ok(k) => got += k,
            }
        }
        if x[..n] != y[..n] {
            return Some(false);
        }
        if n == 0 {
            // a is done: b must be too.
            return Some(matches!(b.read(&mut y[..1]), Ok(0)));
        }
    }
}

/// Deletes the source file `s` if it is still what was stamped before the
/// copy (`current` follows hard links whose other names we deleted) and
/// equals its copy `c`.
#[cfg(unix)]
fn remove_if_same(
    s: &Path,
    c: &Path,
    before: Option<&Stamp>,
    current: &mut std::collections::HashMap<(u64, u64), Stamp>,
    stop: &dyn Fn() -> bool,
) -> Step {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let Some(b) = before else { return Step::Kept };
    let expected = *current.get(&(b.dev, b.ino)).unwrap_or(b);
    let Ok(cm) = std::fs::symlink_metadata(c) else { return Step::CopyGone };
    if stamp(s) != Some(expected) || !copy_matches(s, c) {
        return Step::Kept;
    }
    if !cm.is_file() {
        // A link (its target is compared) or a special file: no contents.
        return if std::fs::remove_file(s).is_ok() { Step::Removed } else { Step::Kept };
    }
    // Compare through an open handle of the very file that was checked.
    let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(s) else {
        return Step::Kept;
    };
    if f.metadata().map(|m| stamp_of(&m)).ok() != Some(expected) {
        return Step::Kept;
    }
    let copy_stamp = stamp_of(&cm);
    let Ok(mut other) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(c) else {
        return Step::CopyGone;
    };
    if other.metadata().map(|m| stamp_of(&m)).ok() != Some(copy_stamp) {
        return Step::Kept;
    }
    match same_contents(&mut f, &mut other, stop) {
        None => return Step::Stopped,
        Some(false) => return Step::Kept,
        Some(true) => {}
    }
    // A save during a long read or pause can change an already compared
    // block or replace either path. Recheck both names after the last wait.
    // These checks and the unlink are still separate operations.
    if stop() {
        return Step::Stopped;
    }
    let Some(now) = stamp(c) else { return Step::CopyGone };
    if now != copy_stamp || stamp(s) != Some(expected) {
        return Step::Kept;
    }
    if std::fs::remove_file(s).is_err() {
        return Step::Kept;
    }
    // Our deleting changed the ctime (and link count) of a file with other
    // names: they are expected with the new ctime.
    if let Ok(m) = f.metadata()
        && m.nlink() > 0
    {
        current.insert((b.dev, b.ino), stamp_of(&m));
    }
    Step::Removed
}

#[cfg(not(unix))]
fn remove_if_same(
    _: &Path,
    _: &Path,
    _: Option<&Stamp>,
    _: &mut std::collections::HashMap<(u64, u64), Stamp>,
    _: &dyn Fn() -> bool,
) -> Step {
    Step::Kept
}

/// Stage 3: reads the whole copy first (any unreadable folder: nothing is
/// deleted), then deletes the source files `remove_if_same` allows and,
/// only if nothing went wrong, the folders that became empty. `stop` is
/// asked before every item and while comparing; once it says so nothing
/// more is deleted.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn remove_copied(
    src: &Path,
    copy: &Path,
    before: &std::collections::HashMap<PathBuf, Stamp>,
    stop: &dyn Fn() -> bool,
) -> Result<(), Cleanup> {
    let at = |root: &Path, rel: &Path| if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
    let mut out = Cleanup { moved: Vec::new(), left: 0, stopped: false, target_unreadable: false };
    // The plan: everything in the copy, read through before any deleting.
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        if stop() {
            out.stopped = true;
            return Err(out);
        }
        let c = at(copy, &rel);
        let Ok(cm) = std::fs::symlink_metadata(&c) else {
            out.target_unreadable = true;
            return Err(out);
        };
        if !cm.is_dir() {
            files.push(rel);
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&c) else {
            out.target_unreadable = true;
            return Err(out);
        };
        for (n, e) in rd.enumerate() {
            let Ok(e) = e else {
                out.target_unreadable = true;
                return Err(out);
            };
            if n % 1024 == 1023 && stop() {
                out.stopped = true;
                return Err(out);
            }
            stack.push(rel.join(e.file_name()));
        }
        dirs.push(rel);
    }
    let mut current = std::collections::HashMap::new();
    for rel in files {
        if stop() {
            out.stopped = true;
            break;
        }
        let s = at(src, &rel);
        match remove_if_same(&s, &at(copy, &rel), before.get(&rel), &mut current, stop) {
            Step::Removed => out.moved.push(rel),
            Step::Kept => {
                if std::fs::symlink_metadata(&s).is_ok() {
                    out.left += 1;
                }
            }
            Step::CopyGone => {
                out.target_unreadable = true;
                break;
            }
            Step::Stopped => {
                out.stopped = true;
                break;
            }
        }
    }
    if !out.stopped && !out.target_unreadable {
        // Deepest first; a folder that still holds something stays.
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for rel in dirs {
            if stop() {
                out.stopped = true;
                break;
            }
            // A directory may disappear after the initial walk.
            if !std::fs::symlink_metadata(at(copy, &rel)).is_ok_and(|m| m.is_dir()) {
                out.target_unreadable = true;
                break;
            }
            let s = at(src, &rel);
            if std::fs::symlink_metadata(&s).is_ok_and(|m| m.is_dir()) && std::fs::remove_dir(&s).is_err() {
                out.left += 1;
            }
        }
    }
    if out.left == 0 && !out.stopped && !out.target_unreadable { Ok(()) } else { Err(out) }
}

/// Moves `src` to the free `target` (see the module). `Err`: nothing is
/// done (stage 1 or 2 failed or was cancelled); the source is as it was.
#[cfg(not(target_os = "linux"))]
pub fn move_item(_: &Job, _: &Path, _: &Path) -> Result<Moved, String> {
    let _ = tr;
    Ok(Moved::NotDone)
}

#[cfg(target_os = "linux")]
fn signal(pid: u32, sig: i32) {
    // SAFETY: plain kill(2) on our own child process.
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

#[cfg(target_os = "linux")]
pub fn move_item(job: &Job, src: &Path, target: &Path) -> Result<Moved, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    if job.cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    if std::fs::symlink_metadata(target).is_ok() {
        return Ok(Moved::NotDone);
    }
    let Some(dir) = target.parent() else { return Ok(Moved::NotDone) };
    // Short: the name of the target may already be as long as names can be.
    let part = dir.join(format!(".folderfox-{}-{}.mv-part", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    if std::fs::symlink_metadata(&part).is_ok() {
        return Ok(Moved::NotDone);
    }
    // Pause waits here, cancel stops (`proceed`), also inside a big folder.
    // The stamps tell later what did not change while it was copied.
    let Some((before, stamps)) = survey(src, &|| !job.proceed()) else {
        return Err(tr("отменено").into());
    };
    // And once more right before cp starts.
    if !job.proceed() {
        return Err(tr("отменено").into());
    }
    let (bytes, files, _) = before;
    job.total_bytes.fetch_add(bytes, Ordering::Relaxed);
    job.total_files.fetch_add(files, Ordering::Relaxed);
    let base = job.done_bytes.load(Ordering::Relaxed);
    let undo_totals = || {
        job.total_bytes.fetch_sub(bytes, Ordering::Relaxed);
        job.total_files.fetch_sub(files, Ordering::Relaxed);
        job.done_bytes.store(base, Ordering::Relaxed);
    };
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::fs::display_name(src);
    // Non-POSIX targets (FAT32/exFAT/NTFS/SMB) reject chown/chmod/xattr preservation in `cp -a`.
    let preserve_all = {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let dst_dir = target.parent().unwrap_or(target);
            std::ffi::CString::new(dst_dir.as_os_str().as_bytes()).ok().is_none_or(|cs| {
                let mut st: libc::statfs = unsafe { std::mem::zeroed() };
                if unsafe { libc::statfs(cs.as_ptr(), &mut st) } != 0 {
                    return true;
                }
                !matches!(
                    st.f_type as u64,
                    0x4d44 | 0x2011_bab0 | 0x5346_544e | 0x7366_746e | 0x6573_5546 | 0xfe53_4d42 | 0xff53_4d42
                )
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    };
    // On non-POSIX targets (FAT32/exFAT/NTFS/SMB), preserve timestamps first and
    // fall back to plain `-r -P -T --` if the mount rejects `utimensat`.
    let primary_args: &[&str] = if preserve_all {
        &["-a", "-T", "--"]
    } else {
        &["-r", "-P", "--preserve=timestamps", "-T", "--"]
    };
    let mut stage1 = run_cp(primary_args, src, &part, job, base, bytes);
    if !preserve_all
        && let Err(Some(ref msg)) = stage1
        && !job.cancel.load(Ordering::Relaxed)
        && (msg.contains("preserving times") || msg.contains("Operation not permitted"))
    {
        drop_part(&part);
        job.done_bytes.store(base, Ordering::Relaxed);
        stage1 = run_cp(&["-r", "-P", "-T", "--"], src, &part, job, base, bytes);
    }
    match stage1 {
        Ok(()) => {}
        Err(None) => {
            undo_totals();
            return Ok(Moved::NotDone);
        }
        Err(Some(msg)) => {
            drop_part(&part);
            undo_totals();
            return Err(msg);
        }
    }
    publish_and_remove_source(
        job,
        src,
        &part,
        target,
        &stamps,
        base,
        bytes,
        files,
        &undo_totals,
        &|p| sync_copied_tree(p, &|| job.proceed()),
        &sync_parent_dir,
    )
}

/// Stage 2 (durable sync + atomic expose) and Stage 3 (verified source removal).
/// Guarantees `src` is left untouched if either tree sync, rename, or parent dir sync fails.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn publish_and_remove_source(
    job: &Job,
    src: &Path,
    part: &Path,
    target: &Path,
    stamps: &std::collections::HashMap<PathBuf, Stamp>,
    base: u64,
    bytes: u64,
    files: u64,
    undo_totals: &dyn Fn(),
    sync_tree: &dyn Fn(&Path) -> std::io::Result<()>,
    sync_parent: &dyn Fn(&Path) -> std::io::Result<()>,
) -> Result<Moved, String> {
    use std::sync::atomic::Ordering;
    if let Err(e) = sync_tree(part) {
        drop_part(part);
        undo_totals();
        if e.kind() == std::io::ErrorKind::Interrupted || job.cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        return Err(format!("{}: {e}", target.display()));
    }
    if let Err(e) = rename_noreplace(part, target) {
        drop_part(part);
        undo_totals();
        return Err(format!("{}: {e}", target.display()));
    }
    if let Some(parent) = target.parent()
        && let Err(e) = sync_parent(parent)
    {
        // Keep the original source intact if the target directory entry cannot be synced.
        undo_totals();
        return Err(format!("{}: {e}", target.display()));
    }
    job.done_bytes.store(base + bytes, Ordering::Relaxed);
    job.done_files.fetch_add(files, Ordering::Relaxed);
    // Stage 3: a cancel now only stops the deleting; pause waits. Shown as
    // its own stage, "checking the copy", with the bytes compared.
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("проверка копии и удаление источника…").to_string();
    COMPARED.with(|c| c.set(0));
    job.verified.store(0, Ordering::Relaxed);
    job.verify_total.store(bytes, Ordering::Relaxed);
    job.verifying.store(true, Ordering::Relaxed);
    let result = remove_copied(src, target, stamps, &|| {
        job.verified.store(COMPARED.with(|c| c.get()), Ordering::Relaxed);
        !job.proceed()
    });
    job.verifying.store(false, Ordering::Relaxed);
    match result {
        Ok(()) => Ok(Moved::Moved),
        Err(c) => {
            let name = crate::fs::display_name(target);
            let why = if c.target_unreadable {
                crate::i18n::trf("«{}» не читается после копирования: источник удаляется не дальше этого места", &[&name])
            } else if c.stopped {
                crate::i18n::trf("отменено: «{}» скопировано полностью, из источника удалена часть", &[&name])
            } else {
                crate::i18n::trf(
                    "Скопировано в «{}», но в источнике осталось объектов: {} (изменены, новые или не удаляются)",
                    &[&name, &c.left],
                )
            };
            Ok(Moved::Partial { moved: c.moved, why })
        }
    }
}

/// Runs `cp <args> <src> <part>` with pause/cancel and progress tracking.
/// Returns `Ok(())` on success, `Err(None)` if `cp` could not spawn, or `Err(Some(msg))` on failure.
#[cfg(target_os = "linux")]
fn run_cp(
    cp_args: &[&str],
    src: &Path,
    part: &Path,
    job: &Job,
    base: u64,
    bytes: u64,
) -> Result<(), Option<String>> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let Ok(mut child) = Command::new("cp")
        .args(cp_args)
        .arg(src)
        .arg(part)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Err(None);
    };
    let stderr = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            s
        })
    });
    let pid = child.id();
    let mut stopped = false;
    let mut measured = Instant::now();
    let problem: Option<String> = loop {
        if job.cancel.load(Ordering::Relaxed) {
            if stopped {
                signal(pid, libc::SIGCONT);
            }
            let _ = child.kill();
            let _ = child.wait();
            break Some(tr("отменено").into());
        }
        let paused = job.paused.load(Ordering::Relaxed);
        if paused != stopped {
            signal(pid, if paused { libc::SIGSTOP } else { libc::SIGCONT });
            stopped = paused;
        }
        match child.try_wait() {
            Ok(Some(s)) if s.success() => break None,
            Ok(Some(s)) => break Some(format!("cp: {s}")),
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Some(e.to_string());
            }
        }
        if !stopped && measured.elapsed() >= Duration::from_secs(1) {
            measured = Instant::now();
            let stop = || job.cancel.load(Ordering::Relaxed) || job.paused.load(Ordering::Relaxed);
            let (now, all) = walk(part, &stop);
            if !all && stop() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            job.done_bytes.store(base + now.0.min(bytes), Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    if let Some(p) = problem {
        let text = err.trim();
        return Err(Some(if p.starts_with("cp:") && !text.is_empty() { text.to_string() } else { p }));
    }
    Ok(())
}

/// Flushes a copied file or directory tree to durable storage without following symlinks,
/// honoring pause and cancellation via `proceed`.
#[cfg(target_os = "linux")]
fn sync_copied_tree(root: &Path, proceed: &dyn Fn() -> bool) -> std::io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    let mut dirs_to_sync = Vec::new();
    while let Some(path) = stack.pop() {
        if !proceed() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("отменено")));
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            dirs_to_sync.push(path.clone());
            for (n, entry) in std::fs::read_dir(&path)?.enumerate() {
                if n % 64 == 63 && !proceed() {
                    return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("отменено")));
                }
                stack.push(entry?.path());
            }
        } else if meta.is_file() {
            use std::os::unix::fs::OpenOptionsExt as _;
            let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path)?;
            f.sync_all()?;
        }
    }
    for dir in dirs_to_sync.into_iter().rev() {
        if !proceed() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("отменено")));
        }
        sync_dir_flags(&dir, libc::O_NOFOLLOW | libc::O_DIRECTORY)?;
    }
    Ok(())
}

/// Only virtual/network filesystems that do not implement directory fsync return EINVAL/EOPNOTSUPP.
/// EROFS MUST fail: a volume that remounted read-only on I/O error must never delete the source.
#[cfg(unix)]
pub(crate) fn is_tolerable_dir_sync_err(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EINVAL) | Some(libc::EOPNOTSUPP))
}

#[cfg(unix)]
fn sync_dir_flags(dir: &Path, flags: i32) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(dir)?;
    match f.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if is_tolerable_dir_sync_err(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Syncs a destination parent directory after `rename`. Follows symlinks to directories
/// (unlike copied subtree syncing) because moving into a symlinked directory is valid
/// and `rename` already resolved that symlink.
#[cfg(unix)]
pub(crate) fn sync_parent_dir(dir: &Path) -> std::io::Result<()> {
    sync_dir_flags(dir, libc::O_DIRECTORY)
}

/// rename(2) that fails instead of replacing an existing `to`.
#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let f = CString::new(from.as_os_str().as_bytes())?;
    let t = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid NUL-terminated strings for the call.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        // File systems without the flag: check, then a plain rename.
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        _ => Err(e),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::ops::FileOp;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, SystemTime};

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-mv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// The stamps of `src` as stage 1 takes them, before the copy.
    fn stamps(src: &Path) -> std::collections::HashMap<PathBuf, Stamp> {
        survey(src, &|| false).unwrap().1
    }

    /// A file with contents and a set time, as `cp -a` leaves its copy.
    fn put(path: &Path, data: &[u8], secs: u64) {
        std::fs::write(path, data).unwrap();
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    #[test]
    fn moves_a_folder_and_counts_it() {
        let d = tmp("a");
        std::fs::create_dir_all(d.join("src/sub/empty")).unwrap();
        std::fs::write(d.join("src/a.txt"), "hello").unwrap();
        std::fs::write(d.join("src/sub/b.txt"), "xy").unwrap();
        std::os::unix::fs::symlink("a.txt", d.join("src/link")).unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.join("dst"));
        assert_eq!(move_item(&job, &d.join("src"), &d.join("dst")), Ok(Moved::Moved));
        assert!(!d.join("src").exists());
        assert_eq!(std::fs::read_to_string(d.join("dst/sub/b.txt")).unwrap(), "xy");
        assert!(d.join("dst/sub/empty").is_dir());
        assert_eq!(std::fs::read_link(d.join("dst/link")).unwrap(), Path::new("a.txt"));
        assert_eq!(names(&d), vec!["dst"], "no part is left behind");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn moves_a_file() {
        let d = tmp("file");
        put(&d.join("a"), b"A", 1_000_000);
        let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
        assert_eq!(move_item(&job, &d.join("a"), &d.join("b")), Ok(Moved::Moved));
        assert_eq!(names(&d), vec!["b"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn leaves_an_existing_target_alone() {
        let d = tmp("b");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
        assert_eq!(move_item(&job, &d.join("a"), &d.join("b")), Ok(Moved::NotDone));
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
        assert!(d.join("a").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_keeps_the_source() {
        let d = tmp("c");
        std::fs::write(d.join("a"), "A").unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
        job.cancel.store(true, Ordering::Relaxed);
        assert!(move_item(&job, &d.join("a"), &d.join("z")).is_err());
        assert_eq!(names(&d), vec!["a"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_copy_drops_its_part_and_keeps_the_source() {
        // An unreadable file stops cp; nothing of the source is touched.
        let d = tmp("fail");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/ok"), "A").unwrap();
        std::fs::write(d.join("src/locked"), "B").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(d.join("src/locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read(d.join("src/locked")).is_ok();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
        let r = move_item(&job, &d.join("src"), &d.join("dst"));
        std::fs::set_permissions(d.join("src/locked"), std::fs::Permissions::from_mode(0o644)).unwrap();
        // Root reads everything: nothing to check then.
        if !readable {
            assert!(r.is_err(), "{r:?}");
            assert_eq!(names(&d), vec!["src"], "no part, no target");
            assert_eq!(names(&d.join("src")), vec!["locked", "ok"]);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_target_that_appeared_meanwhile_is_not_replaced() {
        let d = tmp("f");
        std::fs::write(d.join(".part"), "moved").unwrap();
        std::fs::write(d.join("dst"), "mine").unwrap();
        assert!(rename_noreplace(&d.join(".part"), &d.join("dst")).is_err());
        assert_eq!(std::fs::read_to_string(d.join("dst")).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancellation_keeps_missing_files_when_source_totals_match() {
        // (From a review, moved to the stages.) The copy is at the target;
        // the source lost a (deleted elsewhere) and got c of the same size.
        let d = tmp("same-totals");
        let (src, dst) = (d.join("src"), d.join("dst"));
        for root in [&src, &dst] {
            std::fs::create_dir(root).unwrap();
            put(&root.join("a"), b"alpha", 1_000);
            put(&root.join("b"), b"beta", 1_000);
        }
        let st = stamps(&src);
        std::fs::remove_file(src.join("a")).unwrap();
        put(&src.join("c"), b"gamma", 2_000);
        let r = remove_copied(&src, &dst, &st, &|| false).unwrap_err();
        assert_eq!((r.moved, r.left), (vec![PathBuf::from("b")], 1), "only b moved; the folder holding c stays");
        assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(src.join("c")).unwrap(), b"gamma");
        assert_eq!(names(&src), vec!["c"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancellation_keeps_original_when_log_is_recreated() {
        // (From a review, moved to the stages.) After the copy an
        // application wrote a new app.log of the same size: both stay.
        let d = tmp("log-recreated");
        let (src, dst) = (d.join("src"), d.join("dst"));
        for root in [&src, &dst] {
            std::fs::create_dir(root).unwrap();
            put(&root.join("app.log"), b"older", 1_000);
            put(&root.join("keep.txt"), b"B", 1_000);
        }
        let st = stamps(&src);
        std::fs::remove_file(src.join("app.log")).unwrap();
        put(&src.join("app.log"), b"newer", 3_000);
        assert!(remove_copied(&src, &dst, &st, &|| false).is_err());
        assert_eq!(std::fs::read(src.join("app.log")).unwrap(), b"newer");
        assert_eq!(std::fs::read(dst.join("app.log")).unwrap(), b"older", "the original log survives");
        assert!(!src.join("keep.txt").exists(), "what is unchanged goes");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancellation_preserves_the_only_copy_of_an_empty_tree() {
        // (From a review, moved to the stages.) Folders are deleted from the
        // source only, and only once the copy holds them.
        let d = tmp("empty-tree");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        let st = stamps(&src);
        assert_eq!(remove_copied(&src, &dst, &st, &|| false), Ok(()));
        assert!(dst.join("sub").is_dir());
        assert!(!src.exists());
        // A source already gone: nothing to delete, the copy stays.
        assert_eq!(remove_copied(&src, &dst, &st, &|| false), Ok(()));
        assert!(dst.join("sub").is_dir());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_stop_during_deleting_keeps_the_rest() {
        let d = tmp("stop");
        let (src, dst) = (d.join("src"), d.join("dst"));
        for root in [&src, &dst] {
            std::fs::create_dir(root).unwrap();
            put(&root.join("a"), b"A", 1_000);
        }
        let st = stamps(&src);
        assert!(remove_copied(&src, &dst, &st, &|| true).is_err());
        assert_eq!(std::fs::read(src.join("a")).unwrap(), b"A");
        assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"A");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn sync_failure_and_erofs_preserve_source_via_production_stage2() {
        assert!(!is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EROFS)));
        assert!(!is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EIO)));
        assert!(is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EINVAL)));
        assert!(is_tolerable_dir_sync_err(&std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)));

        // 1) Tree sync EIO fails via real publish_and_remove_source: cleans part, preserves source, hides target.
        let d = tmp("sync-fail");
        let src = d.join("orig.bin");
        let part = d.join(".part");
        let target = d.join("dst.bin");
        std::fs::write(&src, b"precious").unwrap();
        std::fs::write(&part, b"precious").unwrap();
        let st = stamps(&src);
        let job = super::super::queue::new_job(super::super::FileOp::Move, std::slice::from_ref(&src), d.clone());
        let err = publish_and_remove_source(
            &job,
            &src,
            &part,
            &target,
            &st,
            0,
            8,
            1,
            &|| {},
            &|_| Err(std::io::Error::from_raw_os_error(libc::EIO)),
            &sync_parent_dir,
        );
        assert!(err.is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"precious", "source must survive tree sync failure");
        assert!(!part.exists(), "staged part must be cleaned up");
        assert!(!target.exists(), "target must not be exposed after tree sync failure");

        // 2) Parent dir sync EROFS fails via real publish_and_remove_source: source MUST NOT be deleted.
        let part2 = d.join(".part2");
        let target2 = d.join("dst2.bin");
        std::fs::write(&part2, b"precious").unwrap();
        let err2 = publish_and_remove_source(
            &job,
            &src,
            &part2,
            &target2,
            &st,
            0,
            8,
            1,
            &|| {},
            &|p| sync_copied_tree(p, &|| job.proceed()),
            &|_| Err(std::io::Error::from_raw_os_error(libc::EROFS)),
        );
        assert!(err2.is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"precious", "source must survive EROFS parent dir sync failure");

        // 3) Cancellation during sync_copied_tree aborts promptly and preserves source.
        let part3 = d.join(".part3");
        let target3 = d.join("dst3.bin");
        std::fs::write(&part3, b"precious").unwrap();
        job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let err3 = publish_and_remove_source(
            &job,
            &src,
            &part3,
            &target3,
            &st,
            0,
            8,
            1,
            &|| {},
            &|p| sync_copied_tree(p, &|| job.proceed()),
            &sync_parent_dir,
        );
        assert!(err3.is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"precious", "source must survive cancel during sync");
        assert!(!part3.exists(), "staged part must be cleaned up on cancel");
        assert!(!target3.exists(), "target must not be exposed on cancel");

        // 4) Moving into a symlinked destination directory succeeds via real publish_and_remove_source + sync_parent_dir.
        let real_dst = d.join("real_dst");
        let link_dst = d.join("link_dst");
        std::fs::create_dir(&real_dst).unwrap();
        std::os::unix::fs::symlink(&real_dst, &link_dst).unwrap();
        let src4 = d.join("move_me.bin");
        let part4 = link_dst.join(".part4");
        let target4 = link_dst.join("moved.bin");
        std::fs::write(&src4, b"via-symlink").unwrap();
        std::fs::write(&part4, b"via-symlink").unwrap();
        let st4 = stamps(&src4);
        let job4 = super::super::queue::new_job(super::super::FileOp::Move, std::slice::from_ref(&src4), link_dst.clone());
        let res4 = publish_and_remove_source(
            &job4,
            &src4,
            &part4,
            &target4,
            &st4,
            0,
            11,
            1,
            &|| {},
            &|p| sync_copied_tree(p, &|| job4.proceed()),
            &sync_parent_dir,
        );
        assert!(matches!(res4, Ok(Moved::Moved)), "move into symlinked dir must succeed: {res4:?}");
        assert!(!src4.exists(), "source must be removed after synced move into symlinked dir");
        assert_eq!(std::fs::read(real_dst.join("moved.bin")).unwrap(), b"via-symlink");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sync_copied_tree_and_preserve_timestamps() {
        let d = tmp("sync-mtime");
        let src = d.join("photo.jpg");
        let part = d.join("copy.jpg");
        std::fs::write(&src, b"jpeg-bytes").unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();
        let status = std::process::Command::new("cp")
            .args(["-r", "-P", "--preserve=timestamps", "-T", "--"])
            .arg(&src)
            .arg(&part)
            .status()
            .unwrap();
        assert!(status.success());
        sync_copied_tree(&part, &|| true).unwrap();
        let got = std::fs::metadata(&part).unwrap().modified().unwrap();
        assert_eq!(
            got.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            1_700_000_000
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_changed_link_stays() {
        let d = tmp("link");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::os::unix::fs::symlink("one", src.join("l")).unwrap();
        std::os::unix::fs::symlink("two", dst.join("l")).unwrap();
        let st = stamps(&src);
        assert!(remove_copied(&src, &dst, &st, &|| false).is_err());
        assert_eq!(std::fs::read_link(src.join("l")).unwrap(), Path::new("one"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn same_length_and_timestamp_do_not_prove_same_contents() {
        let d = tmp("same-metadata");
        let (src, dst) = (d.join("src"), d.join("dst"));
        // (Review test, given the stamps stage 1 takes.) Copied as "older"...
        put(&src, b"older", 1_000);
        put(&dst, b"older", 1_000);
        let st = stamps(&src);
        // ...then a restore or sync put a different version with the same
        // length and time in its place.
        std::fs::remove_file(&src).unwrap();
        put(&src, b"newer", 1_000);
        let result = remove_copied(&src, &dst, &st, &|| false);
        assert_eq!(std::fs::read(&src).ok().as_deref(), Some(&b"newer"[..]), "{result:?}");
        assert_eq!(std::fs::read(&dst).unwrap(), b"older");
        assert!(result.is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancellation_before_cleanup_keeps_empty_source_folders() {
        let d = tmp("stop-empty");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        let result = remove_copied(&src, &dst, &stamps(&src), &|| true);
        assert!(src.join("sub").is_dir(), "cancelled cleanup still removed directories: {result:?}");
        assert!(dst.join("sub").is_dir());
        assert!(result.is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_disappeared_target_cannot_mean_move_completed() {
        let d = tmp("target-gone");
        let (src, dst) = (d.join("src"), d.join("dst"));
        put(&src, b"original", 1_000);
        // The destination volume went away just after publication.
        let result = remove_copied(&src, &dst, &stamps(&src), &|| false);
        assert!(result.is_err(), "reported a completed move with an intact source and no target");
        assert_eq!(std::fs::read(&src).unwrap(), b"original");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn undo_of_partial_move_must_not_trash_the_only_copy() {
        use super::super::queue;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // Exercise the real cross-device branch without touching the user's trash.
        let d = tmp("mixed-undo");
        let shm = Path::new("/dev/shm");
        let Ok(meta) = shm.metadata() else { return };
        if meta.dev() == d.metadata().unwrap().dev() || unsafe { libc::geteuid() } == 0 {
            return;
        }
        let out = shm.join(format!("folderfox-mixed-undo-{}", std::process::id()));
        std::fs::create_dir(&out).unwrap();
        let src = d.join("src");
        let dst = out.join("src");
        std::fs::create_dir_all(src.join("locked")).unwrap();
        put(&src.join("locked/b"), b"B", 1_000);
        put(&src.join("a"), b"A", 1_000);
        let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        mode(&src.join("locked"), 0o555);
        let sources = [src.clone()];
        let job = queue::new_job(FileOp::Move, &sources, out.clone());
        let mut done = queue::Done::default();
        let result = queue::run_job_undo_into(&job, &sources, &out, &mut done);
        mode(&src.join("locked"), 0o755);
        mode(&dst.join("locked"), 0o755);
        let only_at_dst = !src.join("a").exists() && std::fs::read(dst.join("a")).unwrap() == b"A";
        let entries = done.entries();
        let trashes_only_copy = entries.iter().any(|e| match e {
            crate::history::UndoEntry::Copy(paths) => paths.iter().any(|p| dst.join("a").starts_with(p)),
            _ => false,
        });
        let both_b = src.join("locked/b").exists() && dst.join("locked/b").exists();
        std::fs::remove_dir_all(out).unwrap();
        std::fs::remove_dir_all(d).unwrap();
        assert!(result.is_err() && both_b, "expected a partial move: {result:?}");
        assert!(only_at_dst);
        assert!(matches!(entries.as_slice(), [crate::history::UndoEntry::Move(pairs)]
            if pairs == &vec![(src.join("a"), dst.join("a"))]), "unexpected history: {entries:?}");
        assert!(!(only_at_dst && trashes_only_copy), "Undo would trash the only copy of a: {entries:?}");
    }

    #[test]
    fn a_file_written_in_place_stays() {
        // Same inode, same length, time set back: ctime still tells.
        let d = tmp("in-place");
        let (src, dst) = (d.join("src"), d.join("dst"));
        put(&src, b"older", 1_000);
        put(&dst, b"older", 1_000);
        let st = stamps(&src);
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&src, b"newer", 1_000);
        assert!(remove_copied(&src, &dst, &st, &|| false).is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"newer");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn destination_rewritten_after_publication_keeps_original() {
        let d = tmp("dst-rewritten");
        let (src, dst) = (d.join("src"), d.join("dst"));
        put(&src, b"alpha", 1_000);
        let before = stamps(&src);
        put(&dst, b"alpha", 1_000);
        // A sync client updates the published file before cleanup reaches it.
        put(&dst, b"bravo", 2_000);
        let result = remove_copied(&src, &dst, &before, &|| false);
        let original = std::fs::read(&src).ok();
        let other = std::fs::read(&dst).unwrap();
        std::fs::remove_dir_all(d).unwrap();
        assert_eq!(original.as_deref(), Some(&b"alpha"[..]), "{result:?}");
        assert_eq!(other, b"bravo");
        assert!(result.is_err());
    }

    #[test]
    fn rapid_rewrite_preserving_mtime_keeps_new_source() {
        let d = tmp("rapid-write");
        let (src, dst) = (d.join("src"), d.join("dst"));
        put(&src, b"older", 1_000);
        let before = stamps(&src);
        let copied = std::fs::read(&src).unwrap();
        // No sleep: ctime can stay the same over successive writes.
        put(&src, b"newer", 1_000);
        let equal = before == stamps(&src);
        put(&dst, &copied, 1_000);
        let result = remove_copied(&src, &dst, &before, &|| false);
        let kept = std::fs::read(&src).ok();
        std::fs::remove_dir_all(d).unwrap();
        assert_eq!(kept.as_deref(), Some(&b"newer"[..]), "equal stamps: {equal}, {result:?}");
        assert!(result.is_err());
    }

    #[test]
    fn moving_two_hard_links_does_not_leave_one_behind() {
        use std::os::unix::fs::MetadataExt;
        let d = tmp("hard-links");
        let shm = Path::new("/dev/shm");
        let out = if shm.metadata().is_ok_and(|m| m.dev() != d.metadata().unwrap().dev()) {
            shm.join(format!("folderfox-hardlinks-{}", std::process::id()))
        } else {
            d.join("out")
        };
        std::fs::create_dir(&out).unwrap();
        let (src, dst) = (d.join("src"), out.join("dst"));
        std::fs::create_dir(&src).unwrap();
        put(&src.join("a"), b"same", 1_000);
        std::fs::hard_link(src.join("a"), src.join("b")).unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], out.clone());
        let result = move_item(&job, &src, &dst);
        let remaining = src.exists().then(|| names(&src));
        let linked = dst.join("a").metadata().unwrap().ino() == dst.join("b").metadata().unwrap().ino();
        std::fs::remove_dir_all(out).unwrap();
        std::fs::remove_dir_all(d).unwrap();
        assert_eq!(result, Ok(Moved::Moved), "left behind: {remaining:?}");
        assert!(remaining.is_none() && linked);
    }

    #[test]
    fn unreadable_subtree_is_detected_before_source_deletion() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("unreadable-subtree");
        let (src, dst) = (d.join("src"), d.join("dst"));
        for root in [&src, &dst] {
            for sub in ["one", "two"] {
                std::fs::create_dir_all(root.join(sub)).unwrap();
                put(&root.join(sub).join("a"), b"A", 1_000);
            }
        }
        // Stack traversal visits the first directory entry last.
        let last = std::fs::read_dir(&dst).unwrap().next().unwrap().unwrap().path();
        std::fs::set_permissions(&last, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&last).is_err();
        let result = remove_copied(&src, &dst, &stamps(&src), &|| false);
        std::fs::set_permissions(&last, std::fs::Permissions::from_mode(0o755)).unwrap();
        let intact = src.join("one/a").exists() && src.join("two/a").exists();
        std::fs::remove_dir_all(d).unwrap();
        if unreadable {
            assert!(intact, "source deletion started before preflight completed: {result:?}");
            assert!(result.unwrap_err().target_unreadable);
        }
    }

    fn save_during_comparison(tag: &str, save_source: bool, replace: bool) {
        use std::cell::Cell;
        use std::io::Write as _;
        let d = tmp(tag);
        let (src, dst) = (d.join("src"), d.join("dst"));
        let data = vec![b'A'; 512 * 1024];
        put(&src, &data, 1_000);
        put(&dst, &data, 1_000);
        let before = stamp(&src).unwrap();
        let calls = Cell::new(0);
        let step = remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
            calls.set(calls.get() + 1);
            // The first 256 KiB have been compared. Model a save during a pause.
            if calls.get() == 2 {
                let edited = if save_source { &src } else { &dst };
                if replace {
                    put(&d.join("save"), b"new document", 2_000);
                    std::fs::rename(d.join("save"), edited).unwrap();
                } else {
                    let mut file = std::fs::OpenOptions::new().write(true).open(edited).unwrap();
                    file.write_all(b"B").unwrap();
                }
            }
            false
        });
        let original = std::fs::read(&src).ok();
        let destination = std::fs::read(&dst).unwrap();
        std::fs::remove_dir_all(d).unwrap();
        assert!(calls.get() >= 2, "save did not run");
        assert!(original.is_some(), "source removed despite a save during comparison");
        assert!(matches!(step, Step::Kept));
        if replace {
            assert_eq!(original.unwrap(), b"new document");
        } else {
            assert_eq!(original.unwrap()[0], if save_source { b'B' } else { b'A' });
            assert_eq!(destination[0], if save_source { b'A' } else { b'B' });
        }
    }

    #[test]
    fn in_place_save_to_compared_source_block_keeps_the_edit() {
        save_during_comparison("source-edit", true, false);
    }

    #[test]
    fn in_place_save_to_compared_destination_block_keeps_the_original() {
        save_during_comparison("destination-edit", false, false);
    }

    #[test]
    fn editor_save_during_comparison_keeps_the_new_document() {
        save_during_comparison("editor-save", true, true);
    }

    #[test]
    fn empty_directory_stays_if_destination_disappears_after_walk() {
        let d = tmp("empty-after-walk");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        let calls = std::cell::Cell::new(0);
        let result = remove_copied(&src, &dst, &stamps(&src), &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                std::fs::remove_dir(&dst).unwrap();
            }
            false
        });
        let kept = src.is_dir();
        std::fs::remove_dir_all(d).unwrap();
        assert!(calls.get() >= 2);
        assert!(kept, "removed the last directory after destination went away: {result:?}");
        assert!(result.unwrap_err().target_unreadable);
    }

    #[test]
    fn paused_comparison_allows_an_editor_to_save_from_another_thread() {
        let d = tmp("paused-editor");
        let (src, dst) = (d.join("src"), d.join("dst"));
        let data = vec![b'A'; 512 * 1024];
        put(&src, &data, 1_000);
        put(&dst, &data, 1_000);
        put(&d.join("save"), b"new document", 2_000);
        let before = stamp(&src).unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let checks = std::cell::Cell::new(0);
                remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
                    checks.set(checks.get() + 1);
                    if checks.get() == 2 {
                        job.set_paused(true);
                        tx.send(()).unwrap();
                    }
                    !job.proceed()
                })
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            let paused = !worker.is_finished();
            let saved = std::fs::rename(d.join("save"), &src);
            job.set_paused(false);
            saved.unwrap();
            assert!(paused);
            assert!(matches!(worker.join().unwrap(), Step::Kept));
        });
        assert_eq!(std::fs::read(&src).unwrap(), b"new document");
        assert_eq!(std::fs::read(&dst).unwrap(), data);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancellation_after_eof_preserves_both_files() {
        let d = tmp("after-eof");
        let (src, dst) = (d.join("src"), d.join("dst"));
        put(&src, b"", 1_000);
        put(&dst, b"", 1_000);
        let before = stamp(&src).unwrap();
        let calls = std::cell::Cell::new(0);
        let step = remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
            calls.set(calls.get() + 1);
            // Empty files: the first check precedes EOF, the second is after it.
            calls.get() == 2
        });
        assert!(matches!(step, Step::Stopped));
        assert!(src.is_file() && dst.is_file());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn destination_disappearing_during_comparison_stops_cleanup() {
        let d = tmp("copy-gone-during-read");
        let (src, dst) = (d.join("src"), d.join("dst"));
        let data = vec![b'A'; 512 * 1024];
        put(&src, &data, 1_000);
        put(&dst, &data, 1_000);
        let before = stamp(&src).unwrap();
        let calls = std::cell::Cell::new(0);
        let step = remove_if_same(&src, &dst, Some(&before), &mut Default::default(), &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                std::fs::remove_file(&dst).unwrap();
            }
            false
        });
        assert!(matches!(step, Step::CopyGone));
        assert_eq!(std::fs::read(src).unwrap(), data);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn comparison_covers_eof_and_block_boundaries() {
        use std::fs::File;
        let d = tmp("compare-edges");
        let (src, dst) = (d.join("src"), d.join("dst"));
        let compare = || same_contents(&mut File::open(&src).unwrap(), &mut File::open(&dst).unwrap(), &|| false);
        for n in [0, 1, 262143, 262144, 262145, 524288, 524289] {
            let mut data = vec![b'x'; n];
            put(&src, &data, 1_000);
            put(&dst, &data, 1_000);
            assert_eq!(compare(), Some(true));
            data.push(b'y');
            put(&dst, &data, 1_000);
            assert_eq!(compare(), Some(false));
            put(&src, &data, 1_000);
            data[n] = b'z';
            put(&dst, &data, 1_000);
            assert_eq!(compare(), Some(false));
            data.pop();
            put(&dst, &data, 1_000);
            assert_eq!(compare(), Some(false));
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn sizes_count_what_is_there() {
        let d = tmp("size");
        std::fs::create_dir_all(d.join("x/y")).unwrap();
        std::fs::write(d.join("x/y/f"), "abc").unwrap();
        assert_eq!(size(&d.join("x")), (3, 1, 2));
        let _ = std::fs::remove_dir_all(&d);
    }
}
