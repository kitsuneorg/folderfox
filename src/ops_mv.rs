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
    walk(path, &|| false).0
}

/// [`size`], and whether every entry could be read: a device that went away
/// reads as less, not as deleted.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
/// Stops early (and says not all was read) when `stop` says so; it is
/// asked for every folder and every 1024 entries of one.
fn walk(path: &Path, stop: &dyn Fn() -> bool) -> ((u64, u64, u64), bool) {
    let mut stack = vec![path.to_path_buf()];
    let (mut bytes, mut files, mut dirs, mut all) = (0u64, 0u64, 0u64, true);
    while let Some(p) = stack.pop() {
        if stop() {
            return ((bytes, files, dirs), false);
        }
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

/// Whether the part may go: every file in it still has its own at the
/// same place under `src`, so removing the part loses nothing. Sizes and
/// totals prove nothing (a file deleted by mv and another one added
/// meanwhile can add up to the same). Anything unreadable: no.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn part_is_redundant(part: &Path, src: &Path) -> bool {
    let has = |rel: &Path| {
        let p = if rel.as_os_str().is_empty() { src.to_path_buf() } else { src.join(rel) };
        std::fs::symlink_metadata(p).is_ok()
    };
    let mut stack = vec![std::path::PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let here = if rel.as_os_str().is_empty() { part.to_path_buf() } else { part.join(&rel) };
        let Ok(meta) = std::fs::symlink_metadata(&here) else { return false };
        if !meta.is_dir() {
            if !has(&rel) {
                return false;
            }
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&here) else { return false };
        for e in rd {
            let Ok(e) = e else { return false };
            stack.push(rel.join(e.file_name()));
        }
    }
    true
}

/// How `mv` ended, from its own report.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Outcome {
    /// Exit 0: moved.
    Done,
    /// Only "cannot remove" errors: GNU mv deletes the source only after
    /// the whole copy is made, so the copy is whole and some of the source
    /// stayed.
    CopiedNotRemoved(String),
    /// Anything else, a cancel included: the copy may be partial.
    Failed(String),
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn outcome(problem: Option<String>, stderr: &str) -> Outcome {
    let Some(problem) = problem else { return Outcome::Done };
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if problem.starts_with("mv:") && !lines.is_empty() {
        let text = lines.join("\n");
        if lines.iter().all(|l| l.starts_with("mv: cannot remove")) {
            return Outcome::CopiedNotRemoved(text);
        }
        return Outcome::Failed(text);
    }
    Outcome::Failed(problem)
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
    // Pause waits here, cancel stops (`proceed`), also inside a big folder.
    let (before, _) = walk(src, &|| !job.proceed());
    // And once more right before mv starts.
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
            // Back to the loop at once on pause or cancel: it signals mv.
            let stop = || job.cancel.load(Ordering::Relaxed) || job.paused.load(Ordering::Relaxed);
            let (now, all) = walk(&part, &stop);
            let done = now.0.min(bytes);
            if !all && stop() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            job.done_bytes.store(base + done, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    let result = finish(src, &part, target, outcome(problem, &err));
    if result == Ok(true) {
        job.done_bytes.store(base + bytes, Ordering::Relaxed);
        job.done_files.fetch_add(files, Ordering::Relaxed);
    } else {
        undo_totals();
    }
    result
}

/// After `mv` to `part` ended, settles the part. It gets the final name
/// only when mv itself says the copy is whole; it is removed only when
/// every file in it is still in the source ([`part_is_redundant`]);
/// otherwise both stay, and the error names the part.
#[cfg(target_os = "linux")]
fn finish(src: &Path, part: &Path, target: &Path, outcome: Outcome) -> Result<bool, String> {
    let publish = |problem: Option<String>| {
        if let Err(e) = rename_noreplace(part, target) {
            return Err(format!("{}: {e}; {} {}", target.display(), tr("перемещено как"), part.display()));
        }
        match problem {
            None => Ok(true),
            Some(p) => Err(format!("{p}. {}", tr("Копия полная, часть источника осталась"))),
        }
    };
    let problem = match outcome {
        Outcome::Done => return publish(None),
        Outcome::CopiedNotRemoved(p) => return publish(Some(p)),
        Outcome::Failed(p) => p,
    };
    let Ok(meta) = std::fs::symlink_metadata(part) else {
        return Err(problem);
    };
    if part_is_redundant(part, src) {
        // Every file of it is still in the source: a partial copy only.
        let _ = if meta.is_dir() { std::fs::remove_dir_all(part) } else { std::fs::remove_file(part) };
        return Err(problem);
    }
    Err(format!("{problem}. {} {}", tr("Неясно, полная ли копия: части источника уже нет или она недоступна. Копия оставлена как"), part.display()))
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
        std::fs::create_dir_all(d.join(".part")).unwrap();
        std::fs::write(d.join(".part/a"), "AA").unwrap();
        let r = finish(&d.join("src"), &d.join(".part"), &d.join("dst"), Outcome::Failed("x".into()));
        assert_eq!(r, Err("x".into()));
        assert_eq!(names(&d), vec!["src"]);
    }

    #[test]
    fn cancel_while_deleting_the_source_keeps_the_copy_under_its_own_name() {
        let d = tmp("e");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a"), "A").unwrap();
        std::fs::write(d.join("src/b"), "B").unwrap();
        // mv copied everything, then deleted `a` before it was killed: from
        // outside that looks like a copy that stopped, so nothing is named.
        std::fs::create_dir_all(d.join(".part")).unwrap();
        std::fs::write(d.join(".part/a"), "A").unwrap();
        std::fs::write(d.join(".part/b"), "B").unwrap();
        std::fs::remove_file(d.join("src/a")).unwrap();
        let r = finish(&d.join("src"), &d.join(".part"), &d.join("dst"), Outcome::Failed("x".into()));
        assert!(r.as_ref().is_err_and(|e| e.contains(".part")), "{r:?}");
        assert!(!d.join("dst").exists());
        assert_eq!(names(&d.join(".part")), vec!["a", "b"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancellation_keeps_missing_files_when_source_totals_match() {
        let d = tmp("same-totals");
        let src = d.join("src");
        let part = d.join(".part");
        let dst = d.join("dst");
        for root in [&src, &part] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("a"), b"alpha").unwrap();
            std::fs::write(root.join("b"), b"beta").unwrap();
        }
        let before = size(&src);
        // mv has already removed a. Another writer adds c of the same size.
        std::fs::remove_file(src.join("a")).unwrap();
        std::fs::write(src.join("c"), b"gamma").unwrap();
        assert_eq!(size(&src), before);

        let result = finish(&src, &part, &dst, Outcome::Failed("cancelled".into()));
        assert!(result.is_err());
        assert!(!dst.exists());
        assert_eq!(std::fs::read(part.join("a")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(src.join("c")).unwrap(), b"gamma");
        assert!(result.unwrap_err().contains(".part"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_source_that_grew_is_no_sign_of_a_whole_copy() {
        let d = tmp("i");
        std::fs::write(d.join(".part"), "A").unwrap();
        std::fs::write(d.join("log"), "AB").unwrap();
        let r = finish(&d.join("log"), &d.join(".part"), &d.join("dst"), Outcome::Failed("x".into()));
        // Not named; and as the source still has it, the part may go.
        assert_eq!(r, Err("x".into()));
        assert!(!d.join("dst").exists());
        assert!(!d.join(".part").exists());
        assert_eq!(std::fs::read_to_string(d.join("log")).unwrap(), "AB");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_source_gone_with_its_disk_keeps_the_part() {
        // An unmounted disk leaves its empty, readable mount point.
        let d = tmp("j");
        std::fs::create_dir_all(d.join("mnt")).unwrap();
        std::fs::write(d.join(".part"), "AA").unwrap();
        let r = finish(&d.join("mnt/src"), &d.join(".part"), &d.join("dst"), Outcome::Failed("mv: read error".into()));
        assert!(r.as_ref().is_err_and(|e| e.contains(".part")), "{r:?}");
        assert!(!d.join("dst").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_cannot_remove_means_the_copy_is_whole() {
        let d = tmp("k");
        std::fs::create_dir_all(d.join(".part")).unwrap();
        std::fs::write(d.join(".part/a"), "A").unwrap();
        let o = outcome(Some("mv: exit status: 1".into()), "mv: cannot remove 'src/a': Permission denied\n");
        assert!(matches!(o, Outcome::CopiedNotRemoved(_)));
        let r = finish(&d.join("src"), &d.join(".part"), &d.join("dst"), o);
        assert!(r.is_err());
        assert_eq!(names(&d.join("dst")), vec!["a"]);
        let mixed = "mv: cannot remove 'a': Permission denied\nmv: error reading 'b': Input/output error";
        assert!(matches!(outcome(Some("mv: exit status: 1".into()), mixed), Outcome::Failed(_)));
        assert!(matches!(outcome(Some("отменено".into()), ""), Outcome::Failed(_)));
        assert_eq!(outcome(None, ""), Outcome::Done);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_unreadable_source_keeps_the_part_under_its_own_name() {
        let d = tmp("g");
        std::fs::create_dir_all(d.join("dev/src")).unwrap();
        std::fs::write(d.join("dev/src/a"), "AAAA").unwrap();
        std::fs::write(d.join(".part"), "AA").unwrap();
        // The device went away: its folder can no longer be read.
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(d.join("dev"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(d.join("dev")).is_ok();
        let r = finish(&d.join("dev/src"), &d.join(".part"), &d.join("dst"), Outcome::Failed("mv: exit 1".into()));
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
    fn a_part_goes_only_when_the_source_has_every_file_of_it() {
        let d = tmp("h");
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("src/sub/a"), "A").unwrap();
        std::fs::create_dir_all(d.join(".part/sub")).unwrap();
        std::fs::create_dir_all(d.join(".part/empty")).unwrap();
        std::fs::write(d.join(".part/sub/a"), "").unwrap();
        assert!(part_is_redundant(&d.join(".part"), &d.join("src")));
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(d.join("src/sub"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(d.join("src/sub")).is_ok();
        let gone = part_is_redundant(&d.join(".part"), &d.join("src"));
        std::fs::set_permissions(d.join("src/sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root reads everything: nothing to check then.
        if !readable {
            assert!(!gone, "what cannot be read is not counted as there");
        }
        std::fs::remove_file(d.join("src/sub/a")).unwrap();
        assert!(!part_is_redundant(&d.join(".part"), &d.join("src")));
        assert!(!part_is_redundant(&d.join(".part"), &d.join("nothing")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_target_that_appeared_meanwhile_is_not_replaced() {
        let d = tmp("f");
        std::fs::write(d.join(".part"), "moved").unwrap();
        std::fs::write(d.join("dst"), "mine").unwrap();
        let r = finish(&d.join("gone"), &d.join(".part"), &d.join("dst"), Outcome::Done);
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(d.join("dst")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(d.join(".part")).unwrap(), "moved");
        let _ = std::fs::remove_dir_all(&d);
    }
}
