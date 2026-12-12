//! Moves across file systems on Linux with the system `mv`: it keeps owners,
//! permissions, times, extended attributes and ACLs, and uses reflinks and
//! server-side copies where the file systems offer them. Used for an item
//! whose target does not exist yet; conflicts stay with FolderFox's own copy.
//!
//! `mv` writes to a hidden part name next to the target, and only a whole
//! copy is renamed to the target, without replacing anything that appeared
//! there meanwhile. `mv` copies everything before it deletes the source, so
//! the state of the source tells what the part is: with the source intact it
//! is a partial copy to drop; with the source partly gone it is the whole
//! copy and is kept; with the source unreadable (a device that went away)
//! neither is touched and the part keeps its name. The job's panel shows progress by the size written,
//! pause stops the process (SIGSTOP) and cancel kills it.

use super::Job;
use crate::i18n::tr;
use std::path::Path;

/// Bytes, files and folders under `path` (not following links).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn size(path: &Path) -> (u64, u64, u64) {
    walk(path).0
}

/// [`size`], and whether every entry could be read: a device that went away
/// reads as less, not as deleted.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn walk(path: &Path) -> ((u64, u64, u64), bool) {
    let mut stack = vec![path.to_path_buf()];
    let (mut bytes, mut files, mut dirs, mut all) = (0u64, 0u64, 0u64, true);
    while let Some(p) = stack.pop() {
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            // Deleted meanwhile: that is what mv does.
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
                    for e in rd {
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

/// What is left of the source after `mv` ended.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Left {
    /// All of it: nothing was deleted, the part is at most a partial copy.
    Whole,
    /// Some or all of it was deleted, which mv does only after a whole copy.
    Deleted,
    /// It could not be read: the copy may be partial and the source intact.
    Unknown,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn left_of(src: &Path, before: (u64, u64, u64)) -> Left {
    match std::fs::symlink_metadata(src) {
        Ok(_) => match walk(src) {
            (now, true) if now == before => Left::Whole,
            (_, true) => Left::Deleted,
            (_, false) => Left::Unknown,
        },
        // Gone from a folder that can still be read: deleted.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = src.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            if std::fs::read_dir(parent).is_ok() { Left::Deleted } else { Left::Unknown }
        }
        Err(_) => Left::Unknown,
    }
}

/// Moves `src` to the free `target` with `mv`. `Ok(true)`: moved;
/// `Ok(false)`: not done (not Linux, no `mv`, or the target appeared
/// meanwhile), the caller copies instead; `Err`: failed or cancelled. On
/// `Err` nothing is lost: either `src` is intact, or the whole copy is at
/// `target` (or at the part name the message gives) with leftovers in `src`.
#[cfg(not(target_os = "linux"))]
pub fn move_item(_: &Job, _: &Path, _: &Path) -> Result<bool, String> {
    let _ = tr;
    Ok(false)
}

#[cfg(target_os = "linux")]
pub fn move_item(job: &Job, src: &Path, target: &Path) -> Result<bool, String> {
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
        return Ok(false);
    }
    let Some(dir) = target.parent() else { return Ok(false) };
    // Short: the name of the target may already be as long as names can be.
    let part = dir.join(format!(".folderfox-{}-{}.mv-part", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    if std::fs::symlink_metadata(&part).is_ok() {
        return Ok(false);
    }
    let before = size(src);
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
    // -n: never replace; -T: the part is the new name, not a folder to move into.
    let Ok(mut child) = Command::new("mv")
        .args(["-n", "-T", "--"])
        .arg(src)
        .arg(&part)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        undo_totals();
        return Ok(false);
    };
    // Drained on its own thread: a full pipe would block mv.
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
            Ok(Some(s)) => break Some(format!("mv: {s}")),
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
            let done = size(&part).0.min(bytes);
            job.done_bytes.store(base + done, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    let problem = problem.map(|p| if p.starts_with("mv:") && !err.trim().is_empty() { err.trim().to_string() } else { p });
    let result = finish(src, &part, target, before, problem);
    if result == Ok(true) {
        job.done_bytes.store(base + bytes, Ordering::Relaxed);
        job.done_files.fetch_add(files, Ordering::Relaxed);
    } else {
        undo_totals();
    }
    result
}

/// After `mv` to `part` ended (`problem`: why it did not finish), settles
/// the part from what is left of `src` (`before`: its size at the start).
#[cfg(target_os = "linux")]
fn finish(src: &Path, part: &Path, target: &Path, before: (u64, u64, u64), problem: Option<String>) -> Result<bool, String> {
    let left = left_of(src, before);
    if left == Left::Unknown
        && let Some(p) = &problem
    {
        // Neither side is touched: the part may be partial and the source
        // whole. Both stay for the user to compare.
        if std::fs::symlink_metadata(part).is_err() {
            return Err(p.clone());
        }
        return Err(format!(
            "{p}. {} {}",
            tr("Источник недоступен: неясно, полная ли копия. Она оставлена как"),
            part.display()
        ));
    }
    if left == Left::Whole {
        if problem.is_none() {
            // mv did nothing (`-n` found the part taken): not ours to remove.
            return Ok(false);
        }
        // Nothing of the source is gone: what is at the part is a partial copy.
        match std::fs::symlink_metadata(part) {
            Ok(m) if m.is_dir() => {
                let _ = std::fs::remove_dir_all(part);
            }
            Ok(_) => {
                let _ = std::fs::remove_file(part);
            }
            Err(_) => {}
        }
        return Err(problem.unwrap_or_default());
    }
    // The source is (partly) deleted, so the copy at the part is whole (or
    // mv said it is done).
    if let Err(e) = rename_noreplace(part, target) {
        return Err(format!("{}: {e}; {} {}", target.display(), tr("перемещено как"), part.display()));
    }
    match problem {
        None => Ok(true),
        Some(p) => Err(p),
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

    fn tmp(tag: &str) -> std::path::PathBuf {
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

    #[test]
    fn moves_a_folder_and_counts_it() {
        let d = tmp("a");
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("src/a.txt"), "hello").unwrap();
        std::fs::write(d.join("src/sub/b.txt"), "xy").unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.join("dst"));
        assert_eq!(move_item(&job, &d.join("src"), &d.join("dst")), Ok(true));
        assert!(!d.join("src").exists());
        assert_eq!(std::fs::read_to_string(d.join("dst/sub/b.txt")).unwrap(), "xy");
        assert_eq!(job.total_bytes.load(Ordering::Relaxed), 7);
        assert_eq!(job.done_files.load(Ordering::Relaxed), 2);
        assert_eq!(names(&d), vec!["dst"], "no part is left behind");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn leaves_an_existing_target_alone() {
        let d = tmp("b");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let job = super::super::queue::new_job(FileOp::Move, &[], d.clone());
        assert_eq!(move_item(&job, &d.join("a"), &d.join("b")), Ok(false));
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
        assert!(d.join("a").exists());
        assert_eq!(names(&d), vec!["a"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_partial_copy_is_dropped_while_the_source_is_whole() {
        let d = tmp("d");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a"), "AAAA").unwrap();
        let before = size(&d.join("src"));
        std::fs::create_dir_all(d.join(".part")).unwrap();
        std::fs::write(d.join(".part/a"), "AA").unwrap();
        let r = finish(&d.join("src"), &d.join(".part"), &d.join("dst"), before, Some("x".into()));
        assert_eq!(r, Err("x".into()));
        assert_eq!(names(&d), vec!["src"]);
    }

    #[test]
    fn cancel_while_deleting_the_source_keeps_the_copy() {
        let d = tmp("e");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a"), "A").unwrap();
        std::fs::write(d.join("src/b"), "B").unwrap();
        let before = size(&d.join("src"));
        // mv copied everything, then deleted `a` before it was killed.
        std::fs::create_dir_all(d.join(".part")).unwrap();
        std::fs::write(d.join(".part/a"), "A").unwrap();
        std::fs::write(d.join(".part/b"), "B").unwrap();
        std::fs::remove_file(d.join("src/a")).unwrap();
        let r = finish(&d.join("src"), &d.join(".part"), &d.join("dst"), before, Some("x".into()));
        assert_eq!(r, Err("x".into()));
        assert_eq!(names(&d.join("dst")), vec!["a", "b"]);
        assert!(!d.join(".part").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_unreadable_source_keeps_the_part_under_its_own_name() {
        let d = tmp("g");
        std::fs::create_dir_all(d.join("dev/src")).unwrap();
        std::fs::write(d.join("dev/src/a"), "AAAA").unwrap();
        let before = size(&d.join("dev/src"));
        std::fs::write(d.join(".part"), "AA").unwrap();
        // The device went away: its folder can no longer be read.
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(d.join("dev"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(d.join("dev")).is_ok();
        let r = finish(&d.join("dev/src"), &d.join(".part"), &d.join("dst"), before, Some("mv: exit 1".into()));
        std::fs::set_permissions(d.join("dev"), std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert!(r.as_ref().is_err_and(|e| e.contains(".part")), "{r:?}");
            assert!(!d.join("dst").exists(), "a copy of unknown state is not given the name");
            assert_eq!(std::fs::read_to_string(d.join(".part")).unwrap(), "AA");
        }
        assert_eq!(std::fs::read_to_string(d.join("dev/src/a")).unwrap(), "AAAA");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_source_folder_that_reads_partly_is_unknown() {
        let d = tmp("h");
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("src/sub/a"), "A").unwrap();
        let before = size(&d.join("src"));
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(d.join("src/sub"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(d.join("src/sub")).is_ok();
        let left = left_of(&d.join("src"), before);
        std::fs::set_permissions(d.join("src/sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root reads everything: nothing to check then.
        if !readable {
            assert_eq!(left, Left::Unknown);
        }
        assert_eq!(left_of(&d.join("src"), before), Left::Whole);
        std::fs::remove_file(d.join("src/sub/a")).unwrap();
        assert_eq!(left_of(&d.join("src"), before), Left::Deleted);
        assert_eq!(left_of(&d.join("nothing"), before), Left::Deleted);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_target_that_appeared_meanwhile_is_not_replaced() {
        let d = tmp("f");
        std::fs::write(d.join(".part"), "moved").unwrap();
        std::fs::write(d.join("dst"), "mine").unwrap();
        let r = finish(&d.join("gone"), &d.join(".part"), &d.join("dst"), (5, 1, 0), None);
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(d.join("dst")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(d.join(".part")).unwrap(), "moved");
        let _ = std::fs::remove_dir_all(&d);
    }
}
