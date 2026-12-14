//! File part of an install and uninstall, on plain `std::fs`: stage, swap in
//! with backups, roll back on failure. Platform steps (registry, shortcuts,
//! processes) live behind `Platform`; this module is testable on any system.

use std::path::{Path, PathBuf};

use crate::options::Options;
use crate::payload;
use crate::plan::{self, KNOWN_FILES, Plan, SETUP_EXE};
use crate::safety::is_stage_dir_name;

/// Reports `(fraction 0..1, text)`; returns `false` to cancel (only honoured before files are swapped in).
pub type Sink<'a> = &'a mut dyn FnMut(f32, &str) -> bool;

/// Steps that touch the system outside the install folder.
pub trait Platform {
    /// Stops FolderFox processes whose image lies inside `dir`.
    fn close_running(&self, dir: &Path);
    fn apply(&self, plan: &Plan) -> Result<(), String>;
    /// Removes what `apply` wrote for a mode.
    fn remove(&self, all_users: bool, dir: &str) -> Result<(), String>;
}

const BACKUP_EXT: &str = "folderfox-old";
const STAGE_PREFIX: &str = ".stage-";

/// Files swapped into the folder; undone by `rollback`, made final by `finish`.
pub struct Transaction {
    stage: PathBuf,
    /// `(target, backup of the file it replaced)`.
    placed: Vec<(PathBuf, Option<PathBuf>)>,
}

impl Transaction {
    /// Undoes placed files in reverse order and reports every failure instead of
    /// swallowing errors. If a target cannot be removed, its `.folderfox-old`
    /// backup is left intact on disk so recovery remains possible.
    pub fn rollback(self) -> Vec<String> {
        let mut errors = Vec::new();
        for (target, backup) in self.placed.iter().rev() {
            let mut target_removed = true;
            if let Err(e) = std::fs::remove_file(target)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                target_removed = false;
                errors.push(format!("{}: {e}", target.display()));
            }
            if let Some(b) = backup {
                if target_removed {
                    if let Err(e) = std::fs::rename(b, target) {
                        errors.push(format!("{} -> {}: {e}", b.display(), target.display()));
                    }
                } else {
                    errors.push(format!("backup kept: {}", b.display()));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.stage);
        errors
    }

    pub fn finish(self) {
        for (_, backup) in &self.placed {
            if let Some(b) = backup {
                let _ = std::fs::remove_file(b);
            }
        }
        let _ = std::fs::remove_dir_all(&self.stage);
    }
}

/// Puts back files a crashed install left as `X.folderfox-old` while `X` is missing (the swap
/// died between "move X away" and "move the new X in"). A backup whose target exists is left
/// alone; one whose target is missing is never deleted. `rename` replaces like `MoveFileExW`.
pub fn recover_leftovers(dir: &Path) {
    let suffix = format!(".{BACKUP_EXT}");
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(base) = name.strip_suffix(&suffix).filter(|b| !b.is_empty()) else { continue };
        let target = dir.join(base);
        if !target.exists() && e.path().is_file() {
            let _ = std::fs::rename(e.path(), &target);
        }
    }
}

fn with_rollback_errors(primary: String, rb: &[String]) -> String {
    if rb.is_empty() {
        primary
    } else {
        format!("{primary}; rollback failed: {}", rb.join("; "))
    }
}

fn backup_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{BACKUP_EXT}"));
    target.with_file_name(name)
}

/// Extracts the plan's files (and a copy of `self_exe` as the uninstaller)
/// into a staging folder inside `plan.dir`, then moves them in, keeping a
/// backup of every file it replaces.
pub fn install_files(
    payload_bytes: &[u8],
    plan: &Plan,
    self_exe: Option<&Path>,
    sink: Sink,
) -> Result<Transaction, String> {
    let dir = PathBuf::from(&plan.dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    recover_leftovers(&dir);
    let stage = dir.join(format!("{STAGE_PREFIX}{}", std::process::id()));
    debug_assert!(is_stage_dir_name(&format!("{STAGE_PREFIX}{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let fail = |stage: &Path, e: String| {
        let _ = std::fs::remove_dir_all(stage);
        Err(e)
    };

    let sizes = payload::list(payload_bytes)?;
    let total: u64 = sizes.iter().filter(|(n, _)| plan.files.contains(n)).map(|(_, s)| *s).sum::<u64>().max(1);
    let mut finished = 0u64;
    let mut last_name = String::new();
    let mut current = 0u64;
    let res = payload::extract(payload_bytes, &stage, &|n| plan.files.iter().any(|f| f == n), &mut |name, done| {
        if name != last_name {
            finished += current;
            last_name = name.to_string();
        }
        current = done;
        sink(0.7 * ((finished + done) as f32 / total as f32).min(1.0), name)
    });
    if let Err(e) = res {
        return fail(&stage, e);
    }
    let mut staged: Vec<String> = plan.files.iter().filter(|f| stage.join(f).is_file()).cloned().collect();
    if let Some(me) = self_exe {
        let target = dir.join(SETUP_EXE);
        if me != target {
            sink(0.72, SETUP_EXE);
            if let Err(e) = std::fs::copy(me, stage.join(SETUP_EXE)) {
                return fail(&stage, format!("{SETUP_EXE}: {e}"));
            }
            staged.push(SETUP_EXE.to_string());
        }
    }
    if let Some(missing) = plan.files.iter().find(|f| !staged.contains(f)) {
        return fail(&stage, format!("{missing}: not in the installer"));
    }
    if !sink(0.75, "") {
        return fail(&stage, "cancelled".into());
    }

    let mut tx = Transaction { stage: stage.clone(), placed: Vec::new() };
    for (i, name) in staged.iter().enumerate() {
        let target = dir.join(name);
        let mut backup = None;
        if target.exists() {
            let b = backup_path(&target);
            let _ = std::fs::remove_file(&b);
            if let Err(e) = std::fs::rename(&target, &b) {
                let rb = tx.rollback();
                return Err(with_rollback_errors(format!("{name}: {e}"), &rb));
            }
            backup = Some(b);
        }
        if let Err(e) = std::fs::rename(stage.join(name), &target) {
            let mut rb = Vec::new();
            if let Some(b) = &backup
                && let Err(re) = std::fs::rename(b, &target)
            {
                rb.push(format!("{} -> {}: {re}", b.display(), target.display()));
            }
            rb.extend(tx.rollback());
            return Err(with_rollback_errors(format!("{name}: {e}"), &rb));
        }
        tx.placed.push((target, backup));
        sink(0.75 + 0.15 * ((i + 1) as f32 / staged.len() as f32), name);
    }
    Ok(tx)
}

/// Whole install: close FolderFox, files, system steps; undoes the files when a later step fails.
pub fn run_install(
    payload_bytes: &[u8],
    opts: &Options,
    version: &str,
    menu_label: &str,
    self_exe: Option<&Path>,
    platform: &dyn Platform,
    sink: Sink,
) -> Result<Plan, String> {
    let list = payload::list(payload_bytes)?;
    let plan = plan::build_plan(opts, &list, version, menu_label);
    sink(0.02, "");
    platform.close_running(Path::new(&plan.dir));
    let tx = install_files(payload_bytes, &plan, self_exe, sink)?;
    sink(0.93, "");
    if let Err(e) = platform.apply(&plan) {
        let rb = tx.rollback();
        return Err(with_rollback_errors(e, &rb));
    }
    tx.finish();
    sink(1.0, "");
    Ok(plan)
}

/// Deletes the files of a release (and leftovers of an interrupted install), then the
/// folder when nothing else is in it. Files that cannot be deleted are reported at the end.
fn is_self_exe(path: &Path) -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\");
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
    };
    norm(&me) == norm(path)
}

pub fn remove_files(dir: &Path, sink: Sink) -> Result<(), String> {
    let mut failed = Vec::new();
    let mut names: Vec<String> = KNOWN_FILES.iter().map(|s| s.to_string()).collect();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let is_backup = n
                .strip_suffix(&format!(".{BACKUP_EXT}"))
                .is_some_and(|base| KNOWN_FILES.iter().any(|k| k.eq_ignore_ascii_case(base)));
            if is_backup {
                names.push(n);
            } else if is_stage_dir_name(&n) && e.path().is_dir() {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    for (i, n) in names.iter().enumerate() {
        let p = dir.join(n);
        if p.exists() {
            // A silent uninstall invoked directly from `<install_dir>\folderfox-setup.exe`
            // cannot unlink itself on Windows while running; `schedule_self_delete` cleans it up
            // immediately after exit.
            if is_self_exe(&p) {
                continue;
            }
            sink(i as f32 / names.len() as f32, n);
            if let Err(e) = std::fs::remove_file(&p) {
                failed.push(format!("{n}: {e}"));
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
    if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::Env;
    use std::cell::RefCell;
    use std::io::{Cursor, Write};

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (n, c) in files {
            w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(c.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-setup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    struct Fake {
        fail: bool,
        calls: RefCell<Vec<&'static str>>,
    }
    impl Platform for Fake {
        fn close_running(&self, _: &Path) {
            self.calls.borrow_mut().push("close");
        }
        fn apply(&self, _: &Plan) -> Result<(), String> {
            self.calls.borrow_mut().push("apply");
            if self.fail { Err("registry".into()) } else { Ok(()) }
        }
        fn remove(&self, _: bool, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn opts_in(dir: &Path) -> Options {
        let mut o = Options::defaults(&Env::default());
        o.dir = dir.to_string_lossy().into_owned();
        o
    }

    #[test]
    fn installs_replaces_and_cleans_up() {
        let d = temp("ok");
        let target = d.join("app");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("folderfox.exe"), "old").unwrap();
        let me = d.join("self.exe");
        std::fs::write(&me, "setup").unwrap();
        let payload = zip_of(&[("folderfox.exe", "new"), ("README.md", "r"), ("libmpv-2.dll", "m")]);
        let fake = Fake { fail: false, calls: RefCell::new(Vec::new()) };
        let mut fractions = Vec::new();
        let plan = run_install(&payload, &opts_in(&target), "1", "x", Some(&me), &fake, &mut |f, _| {
            fractions.push(f);
            true
        })
        .unwrap();
        assert_eq!(plan.files, ["folderfox.exe", "README.md"]);
        assert_eq!(std::fs::read(target.join("folderfox.exe")).unwrap(), b"new");
        assert_eq!(std::fs::read(target.join(SETUP_EXE)).unwrap(), b"setup");
        assert!(!target.join("libmpv-2.dll").exists());
        let left: Vec<_> = std::fs::read_dir(&target).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 3, "{left:?}");
        assert_eq!(*fake.calls.borrow(), ["close", "apply"]);
        assert!(fractions.windows(2).all(|w| w[0] <= w[1]) && fractions.last() == Some(&1.0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_system_step_restores_old_files() {
        let d = temp("rollback");
        let target = d.join("app");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("folderfox.exe"), "old").unwrap();
        let payload = zip_of(&[("folderfox.exe", "new"), ("README.md", "r")]);
        let fake = Fake { fail: true, calls: RefCell::new(Vec::new()) };
        let err = run_install(&payload, &opts_in(&target), "1", "x", None, &fake, &mut |_, _| true).unwrap_err();
        assert_eq!(err, "registry");
        assert_eq!(std::fs::read(target.join("folderfox.exe")).unwrap(), b"old");
        assert!(!target.join("README.md").exists());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_leaves_nothing_behind() {
        let d = temp("cancel");
        let target = d.join("app");
        let payload = zip_of(&[("folderfox.exe", "new")]);
        let fake = Fake { fail: false, calls: RefCell::new(Vec::new()) };
        let r = run_install(&payload, &opts_in(&target), "1", "x", None, &fake, &mut |f, _| f < 0.05);
        assert!(r.is_err());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(!fake.calls.borrow().contains(&"apply"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn crashed_swap_is_recovered_before_installing() {
        let d = temp("recover");
        let target = d.join("app");
        std::fs::create_dir_all(&target).unwrap();
        // Crash left the old exe only as a backup; README exists with a stale backup (kept as is).
        std::fs::write(target.join("folderfox.exe.folderfox-old"), "old").unwrap();
        std::fs::write(target.join("README.md"), "cur").unwrap();
        std::fs::write(target.join("README.md.folderfox-old"), "stale").unwrap();
        recover_leftovers(&target);
        assert_eq!(std::fs::read(target.join("folderfox.exe")).unwrap(), b"old");
        assert_eq!(std::fs::read(target.join("README.md")).unwrap(), b"cur");
        assert!(target.join("README.md.folderfox-old").exists());
        // A failed install after that restores the recovered file.
        let payload = zip_of(&[("folderfox.exe", "new")]);
        let fake = Fake { fail: true, calls: RefCell::new(Vec::new()) };
        run_install(&payload, &opts_in(&target), "1", "x", None, &fake, &mut |_, _| true).unwrap_err();
        assert_eq!(std::fs::read(target.join("folderfox.exe")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn remove_leaves_foreign_stage_like_dirs_and_backups() {
        let d = temp("foreign");
        let dir = d.join("app");
        std::fs::create_dir_all(dir.join(".stage-notes")).unwrap();
        std::fs::create_dir_all(dir.join(".stage-77")).unwrap();
        std::fs::write(dir.join(".stage-notes").join("keep.txt"), "x").unwrap();
        std::fs::write(dir.join("photo.jpg.folderfox-old"), "mine").unwrap();
        std::fs::write(dir.join("folderfox.exe"), "x").unwrap();
        remove_files(&dir, &mut |_, _| true).unwrap();
        assert!(dir.join(".stage-notes").join("keep.txt").exists());
        assert!(dir.join("photo.jpg.folderfox-old").exists());
        assert!(!dir.join(".stage-77").exists() && !dir.join("folderfox.exe").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn remove_deletes_known_files_and_empty_folder_only() {
        let d = temp("remove");
        let dir = d.join("app");
        std::fs::create_dir_all(dir.join(".stage-1")).unwrap();
        for n in ["folderfox.exe", "README.md", "folderfox.exe.folderfox-old"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        remove_files(&dir, &mut |_, _| true).unwrap();
        assert!(!dir.exists());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("folderfox.exe"), "x").unwrap();
        std::fs::write(dir.join("mine.txt"), "keep").unwrap();
        remove_files(&dir, &mut |_, _| true).unwrap();
        assert!(dir.join("mine.txt").exists() && !dir.join("folderfox.exe").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rollback_reports_errors_and_preserves_backup_when_target_unremovable() {
        let d = temp("rb-err");
        let dir = d.join("app");
        let stage = dir.join(".stage-test");
        std::fs::create_dir_all(&stage).unwrap();
        let target = dir.join("folderfox.exe");
        let backup = backup_path(&target);
        std::fs::write(&backup, b"old-version").unwrap();
        // Make target a directory so remove_file(target) fails deterministically on Unix and Windows.
        std::fs::create_dir_all(target.join("nested")).unwrap();

        let tx = Transaction {
            stage,
            placed: vec![(target.clone(), Some(backup.clone()))],
        };
        let errors = tx.rollback();
        assert!(!errors.is_empty(), "rollback must report failed restore");
        assert!(errors.iter().any(|e| e.contains("folderfox.exe")), "{errors:?}");
        assert!(backup.exists(), "backup must remain on disk when target cannot be removed");
        assert_eq!(std::fs::read(&backup).unwrap(), b"old-version");
        let _ = std::fs::remove_dir_all(&d);
    }
}
