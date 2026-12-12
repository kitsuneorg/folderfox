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
//! 3. From the source only what was copied and is unchanged since (same kind,
//!    size and time; a link with the same target) is deleted. A file another
//!    program made or changed meanwhile stays, and the job reports it.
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
    /// (changed or new meanwhile, cannot be deleted, or cancelled): why.
    Copied(String),
}

/// Bytes, files and folders under `path` (not following links).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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
            let _ = std::fs::remove_dir_all(part);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(part);
        }
        Err(_) => {}
    }
}

/// Whether `source` is still what was copied to `copy`: the same kind; for
/// a file the same size and modification time (`cp -a` keeps it); for a
/// link the same target. Anything unreadable: no.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn same_as_copied(source: &Path, copy: &Path) -> bool {
    let (Ok(s), Ok(c)) = (std::fs::symlink_metadata(source), std::fs::symlink_metadata(copy)) else {
        return false;
    };
    if s.file_type() != c.file_type() {
        return false;
    }
    if s.file_type().is_symlink() {
        return matches!((std::fs::read_link(source), std::fs::read_link(copy)), (Ok(a), Ok(b)) if a == b);
    }
    s.len() == c.len() && matches!((s.modified(), c.modified()), (Ok(a), Ok(b)) if a == b)
}

/// Stage 3: deletes from `src` what was copied to `copy` and is unchanged
/// since, then the folders that became empty. `Err(n)`: n items of the
/// source stayed (changed or new, not deletable, or `stop` said so).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn remove_copied(src: &Path, copy: &Path, stop: &dyn Fn() -> bool) -> Result<(), usize> {
    let at = |root: &Path, rel: &Path| if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut stack = vec![PathBuf::new()];
    let mut left = 0usize;
    let mut stopped = false;
    while let Some(rel) = stack.pop() {
        if !stopped && stop() {
            stopped = true;
        }
        let (s, c) = (at(src, &rel), at(copy, &rel));
        let Ok(cm) = std::fs::symlink_metadata(&c) else { continue };
        if cm.is_dir() {
            dirs.push(rel.clone());
            if let Ok(rd) = std::fs::read_dir(&c) {
                stack.extend(rd.flatten().map(|e| rel.join(e.file_name())));
            }
            continue;
        }
        if (stopped || !same_as_copied(&s, &c) || std::fs::remove_file(&s).is_err()) && std::fs::symlink_metadata(&s).is_ok() {
            left += 1;
        }
    }
    // Deepest first; a folder that still holds something stays.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for rel in dirs {
        let s = at(src, &rel);
        if std::fs::symlink_metadata(&s).is_ok_and(|m| m.is_dir()) && std::fs::remove_dir(&s).is_err() {
            left += 1;
        }
    }
    if left == 0 { Ok(()) } else { Err(left) }
}

/// Moves `src` to the free `target` (see the module). `Err`: nothing is
/// done (stage 1 or 2 failed or was cancelled); the source is as it was.
#[cfg(not(target_os = "linux"))]
pub fn move_item(_: &Job, _: &Path, _: &Path) -> Result<Moved, String> {
    let _ = tr;
    Ok(Moved::NotDone)
}

#[cfg(target_os = "linux")]
pub fn move_item(job: &Job, src: &Path, target: &Path) -> Result<Moved, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    fn signal(pid: u32, sig: i32) {
        // SAFETY: plain kill(2) on our own child process.
        unsafe {
            libc::kill(pid as i32, sig);
        }
    }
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
    let (before, _) = walk(src, &|| !job.proceed());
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
    // -a: keep everything; -T: the part is the new name, not a folder to copy into.
    let Ok(mut child) = Command::new("cp")
        .args(["-a", "-T", "--"])
        .arg(src)
        .arg(&part)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        undo_totals();
        return Ok(Moved::NotDone);
    };
    // Drained on its own thread: a full pipe would block cp.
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
        // Progress by what is written so far, once a second (it is a walk).
        if !stopped && measured.elapsed() >= Duration::from_secs(1) {
            measured = Instant::now();
            // Back to the loop at once on pause or cancel: it signals cp.
            let stop = || job.cancel.load(Ordering::Relaxed) || job.paused.load(Ordering::Relaxed);
            let (now, all) = walk(&part, &stop);
            if !all && stop() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            job.done_bytes.store(base + now.0.min(bytes), Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    // Stage 1 failed or was cancelled: the source is untouched.
    if let Some(p) = problem {
        drop_part(&part);
        undo_totals();
        let text = err.trim();
        return Err(if p.starts_with("cp:") && !text.is_empty() { text.to_string() } else { p });
    }
    // Stage 2.
    if let Err(e) = rename_noreplace(&part, target) {
        drop_part(&part);
        undo_totals();
        return Err(format!("{}: {e}", target.display()));
    }
    job.done_bytes.store(base + bytes, Ordering::Relaxed);
    job.done_files.fetch_add(files, Ordering::Relaxed);
    // Stage 3: a cancel now only stops the deleting.
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("удаление источника…").to_string();
    match remove_copied(src, target, &|| job.cancel.load(Ordering::Relaxed)) {
        Ok(()) => Ok(Moved::Moved),
        Err(left) => Ok(Moved::Copied(crate::i18n::trf(
            "Скопировано в «{}», но в источнике осталось объектов: {} (изменены или новые, не удалились или отменено)",
            &[&crate::fs::display_name(target), &left],
        ))),
    }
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
        std::fs::remove_file(src.join("a")).unwrap();
        put(&src.join("c"), b"gamma", 2_000);
        assert_eq!(remove_copied(&src, &dst, &|| false), Err(1), "the folder holding c stays");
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
        std::fs::remove_file(src.join("app.log")).unwrap();
        put(&src.join("app.log"), b"newer", 3_000);
        assert!(remove_copied(&src, &dst, &|| false).is_err());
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
        assert_eq!(remove_copied(&src, &dst, &|| false), Ok(()));
        assert!(dst.join("sub").is_dir());
        assert!(!src.exists());
        // A source already gone: nothing to delete, the copy stays.
        assert_eq!(remove_copied(&src, &dst, &|| false), Ok(()));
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
        assert!(remove_copied(&src, &dst, &|| true).is_err());
        assert_eq!(std::fs::read(src.join("a")).unwrap(), b"A");
        assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"A");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_changed_link_stays() {
        let d = tmp("link");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::os::unix::fs::symlink("one", src.join("l")).unwrap();
        std::os::unix::fs::symlink("two", dst.join("l")).unwrap();
        assert!(remove_copied(&src, &dst, &|| false).is_err());
        assert_eq!(std::fs::read_link(src.join("l")).unwrap(), Path::new("one"));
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
