//! Per-disk operation queue, `Job` progress state machine, conflict resolution, and copy worker.

use super::*;
use crate::i18n::{tr, trf};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Global toggles synced from `settings::General`.
pub(super) static FAST_RECYCLE: AtomicBool = AtomicBool::new(true);
static DISK_QUEUE_ENABLED: AtomicBool = AtomicBool::new(true);
static DISK_QUEUE_MAX_PER_DISK: AtomicUsize = AtomicUsize::new(1);

/// Updates fast Recycle Bin and per-disk operation queue parameters from settings.
pub fn configure_queue(fast_recycle: bool, disk_queue_enabled: bool, max_per_disk: usize) {
    FAST_RECYCLE.store(fast_recycle, Ordering::Relaxed);
    DISK_QUEUE_ENABLED.store(disk_queue_enabled, Ordering::Relaxed);
    DISK_QUEUE_MAX_PER_DISK.store(max_per_disk.clamp(1, 16), Ordering::Relaxed);
    disk_scheduler().notify_all();
}

static ACTIVE_BACKGROUND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RAII guard for non-queue background write work (Undo/Redo, Git writes, etc.)
/// so app quit and updater restart wait for it to finish cleanly.
pub(crate) struct ActivityGuard;

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        ACTIVE_BACKGROUND.fetch_sub(1, Ordering::Release);
    }
}

pub(crate) fn acquire_activity() -> ActivityGuard {
    ACTIVE_BACKGROUND.fetch_add(1, Ordering::Acquire);
    ActivityGuard
}

pub(crate) fn has_background_activity() -> bool {
    ACTIVE_BACKGROUND.load(Ordering::Acquire) > 0
}

/// Returns true if any copy/move job is currently active (running or queued).
pub fn has_active_jobs() -> bool {
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|j| !j.finished.load(Ordering::Relaxed))
}

/// Returns true if any unfinished job is paused or waiting for a conflict
/// decision from the user (which requires a visible window to answer).
pub fn has_waiting_user_job() -> bool {
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|j| {
            !j.finished.load(Ordering::Relaxed)
                && (j.paused.load(Ordering::Relaxed)
                    || j.asking.lock().unwrap_or_else(|e| e.into_inner()).is_some())
        })
}

/// Physical disk / volume / network host identifier used to serialize transfers
/// targeting the same storage device while letting different disks run in parallel.
pub fn disk_key(path: &Path) -> String {
    // One slot per cloud account: its link is the bottleneck.
    if let Some((acc, _)) = crate::cloud_vfs::parse(path) {
        return format!("cloud:{acc}");
    }
    #[cfg(windows)]
    {
        let s = path.to_string_lossy().replace('/', "\\");
        let clean = s
            .strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
            .unwrap_or(s);
        let b = clean.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return format!("drive:{}", (b[0] as char).to_ascii_uppercase());
        }
        if let Some(rest) = clean.strip_prefix(r"\\") {
            let host = rest.split('\\').next().unwrap_or("").to_ascii_lowercase();
            if !host.is_empty() {
                return format!("net:{host}");
            }
        }
        "other".into()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let mut cur = Some(path);
        while let Some(p) = cur {
            if let Ok(m) = std::fs::metadata(p) {
                return format!("dev:{}", m.dev());
            }
            cur = p.parent();
        }
        "other".into()
    }
}

pub(super) struct DiskScheduler {
    active: Mutex<HashMap<String, usize>>,
    cv: Condvar,
}

impl DiskScheduler {
    pub(super) fn new() -> Self {
        Self { active: Mutex::new(HashMap::new()), cv: Condvar::new() }
    }

    fn notify_all(&self) {
        self.cv.notify_all();
    }

    pub(super) fn acquire<'a>(&'a self, keys: Vec<String>, job: &Job) -> Option<DiskSlotGuard<'a>> {
        if !DISK_QUEUE_ENABLED.load(Ordering::Relaxed) || keys.is_empty() {
            return Some(DiskSlotGuard { sched: self, keys: Vec::new() });
        }
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if job.cancel.load(Ordering::Relaxed) {
                job.queued.store(false, Ordering::Relaxed);
                return None;
            }
            if !DISK_QUEUE_ENABLED.load(Ordering::Relaxed) {
                job.queued.store(false, Ordering::Relaxed);
                return Some(DiskSlotGuard { sched: self, keys: Vec::new() });
            }
            let limit = DISK_QUEUE_MAX_PER_DISK.load(Ordering::Relaxed).max(1);
            let can_run = keys.iter().all(|k| active.get(k).copied().unwrap_or(0) < limit);
            if can_run {
                for k in &keys {
                    *active.entry(k.clone()).or_insert(0) += 1;
                }
                job.queued.store(false, Ordering::Relaxed);
                return Some(DiskSlotGuard { sched: self, keys });
            }
            job.queued.store(true, Ordering::Relaxed);
            active = self
                .cv
                .wait_timeout(active, std::time::Duration::from_millis(150))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn release(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        for k in keys {
            if let Some(count) = active.get_mut(k) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    active.remove(k);
                }
            }
        }
        self.cv.notify_all();
    }
}

pub(super) struct DiskSlotGuard<'a> {
    sched: &'a DiskScheduler,
    keys: Vec<String>,
}

impl Drop for DiskSlotGuard<'_> {
    fn drop(&mut self) {
        self.sched.release(&self.keys);
    }
}

fn disk_scheduler() -> &'static DiskScheduler {
    static SCHED: OnceLock<DiskScheduler> = OnceLock::new();
    SCHED.get_or_init(DiskScheduler::new)
}

pub(super) fn involved_disks(sources: &[PathBuf], dest: &Path) -> Vec<String> {
    let mut keys = Vec::with_capacity(2);
    keys.push(disk_key(dest));
    for s in sources {
        let k = disk_key(s);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.sort();
    keys
}

/// What to do with a file that already exists at the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    Replace,
    Skip,
    Rename,
}

/// What a job in the progress panel does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    /// Copy or move (`Job::op` tells which).
    Transfer,
    Extract,
    Pack,
    /// Delete / move to the trash (`Job::op` tells which), also in the cloud.
    Delete,
    /// Emptying the trash / Recycle Bin.
    EmptyTrash,
    /// Restoring an item from the trash by copying it across devices
    /// (Linux; a Windows restore is a same-drive rename).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Restore,
    /// Rotating image files.
    Rotate,
    /// Converting files to another format.
    Convert,
    /// A job of a plugin; `Job::title` says what it is.
    Plugin,
}

/// A running or finished copy/move, shown in the progress panel.
/// Both sides of a conflict: size and time of the new file and of the one
/// already there.
#[derive(Clone)]
pub struct Versions {
    pub from: PathBuf,
    pub to: PathBuf,
    pub new: Option<(u64, Option<std::time::SystemTime>)>,
    pub old: Option<(u64, Option<std::time::SystemTime>)>,
    /// The name "keep both" would give (at the time of asking).
    pub both: PathBuf,
}

/// A duration for the operations panel: milliseconds under a second,
/// tenths of a second under a minute, then minutes and seconds.
pub fn format_elapsed(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        trf("{} мс", &[&ms])
    } else if d.as_secs() < 60 {
        trf("{} с", &[&format!("{:.1}", d.as_secs_f64())])
    } else {
        let secs = d.as_secs();
        trf("{} м {} с", &[&(secs / 60), &(secs % 60)])
    }
}

pub struct Job {
    /// The window that started it ([`crate::ui::active_window`] then; 0:
    /// unknown), whose taskbar button shows its progress (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub window: u64,
    pub id: u64,
    pub kind: JobKind,
    pub op: FileOp,
    pub dest: PathBuf,
    /// Compact source summary for the operation card ("a.txt", "Downloads (3)").
    pub source_label: String,
    /// Destination folder display name; empty for delete/recycle jobs.
    pub dest_label: String,
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub done_files: AtomicU64,
    pub queued: AtomicBool,
    pub paused: AtomicBool,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    /// When the job was created, for the duration of a finished one.
    pub started_at: Instant,
    pub finished_at: Mutex<Option<Instant>>,
    pub error: Mutex<Option<String>>,
    /// What the user should know although the job went on: "path: what".
    pub warnings: Mutex<Vec<String>>,
    pub current: Mutex<String>,
    /// A move to another drive checks its copy before deleting the source:
    /// on while it does, with the bytes checked of `verify_total`.
    pub verifying: AtomicBool,
    pub verified: AtomicU64,
    pub verify_total: AtomicU64,
    /// What a plugin works on.
    pub title: Mutex<String>,
    /// A file name waiting for a conflict decision, and the answer.
    pub asking: Mutex<Option<String>>,
    /// The two files of the question, when both are on disk, read by the
    /// job's thread (never the window's: a slow share would stop it).
    pub asking_versions: Mutex<Option<Versions>>,
    answer: Mutex<Option<(Conflict, bool)>>,
    answered: Condvar,
    pause_lock: Mutex<()>,
    pause_cv: Condvar,
    /// Decision applied to all further conflicts of this job.
    pub(super) policy: Mutex<Option<Conflict>>,
    /// What could not be copied or moved at all (links on Windows, pipes).
    pub(super) skipped: Mutex<Vec<PathBuf>>,
    /// Total items skipped due to conflicts or technical constraints (e.g. TAR symlinks).
    pub skipped_count: std::sync::atomic::AtomicUsize,
    /// Capped list of skipped item labels for the finished operation card.
    pub skipped_names: Mutex<Vec<String>>,
    /// Exact output path produced by this job (e.g. created archive, extracted
    /// root, or first transferred target after any conflict rename).
    pub result_path: Mutex<Option<PathBuf>>,
    /// For the speed shown: the last look (when, bytes done) and the speed
    /// then, so that waiting in the queue or a pause does not count.
    pub rate: Mutex<Option<(Instant, u64, f64)>>,
}

impl Job {
    pub(super) fn record_result(&self, path: PathBuf) {
        let mut slot = self.result_path.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(path);
        }
    }

    pub(super) fn record_skipped(&self, label: String) {
        self.skipped_count.fetch_add(1, Ordering::Relaxed);
        let mut list = self.skipped_names.lock().unwrap_or_else(|e| e.into_inner());
        if list.len() < 50 {
            list.push(label);
        }
    }
    /// How long the job ran: `finished_at - started_at` once it finished.
    pub fn elapsed(&self) -> Option<Duration> {
        let finished = *self.finished_at.lock().unwrap_or_else(|e| e.into_inner());
        finished.map(|at| at.saturating_duration_since(self.started_at))
    }

    /// [`Job::elapsed`] as text for the operations panel.
    pub fn elapsed_text(&self) -> Option<String> {
        self.elapsed().map(format_elapsed)
    }

    /// Answers the pending conflict question.
    pub fn answer(&self, choice: Conflict, for_all: bool) {
        *self.asking.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = Some((choice, for_all));
        self.answered.notify_all();
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
        if !paused {
            self.pause_cv.notify_all();
        }
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.answered.notify_all();
        self.pause_cv.notify_all();
        disk_scheduler().notify_all();
    }

    /// [`Job::decide`] for `from` that would land on the existing `to`.
    pub(crate) fn decide_between(&self, from: &Path, to: &Path) -> Conflict {
        let read = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
        self.decide_with_versions(from, to, read(to), super::imp::unique_name(to))
    }

    pub(crate) fn decide_with_versions(
        &self,
        from: &Path,
        to: &Path,
        old: Option<(u64, Option<std::time::SystemTime>)>,
        both: PathBuf,
    ) -> Conflict {
        if let Some(p) = *self.policy.lock().unwrap_or_else(|e| e.into_inner()) {
            return p;
        }
        let read = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
        let versions = Versions {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            new: read(from),
            old,
            both,
        };
        *self.asking_versions.lock().unwrap_or_else(|e| e.into_inner()) = Some(versions);
        let choice = self.decide(&crate::fs::display_name(to));
        *self.asking_versions.lock().unwrap_or_else(|e| e.into_inner()) = None;
        choice
    }

    pub(crate) fn decide(&self, name: &str) -> Conflict {
        if let Some(p) = *self.policy.lock().unwrap_or_else(|e| e.into_inner()) {
            return p;
        }
        // An answer left over from a double click must not decide this one.
        *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.asking.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.to_string());
        let mut answer = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((choice, all)) = answer.take() {
                if all {
                    *self.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(choice);
                }
                return choice;
            }
            if self.cancel.load(Ordering::Relaxed) {
                *self.asking.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Conflict::Skip;
            }
            answer = self
                .answered
                .wait_timeout(answer, std::time::Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits while paused; false once cancelled.
    pub(crate) fn proceed(&self) -> bool {
        if self.paused.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) {
            let mut guard = self.pause_lock.lock().unwrap_or_else(|e| e.into_inner());
            while self.paused.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) {
                guard = self
                    .pause_cv
                    .wait_timeout(guard, std::time::Duration::from_millis(250))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        !self.cancel.load(Ordering::Relaxed)
    }
}

/// All jobs; finished ones are removed by the UI after a moment.
pub static JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
static PART_SEQ: AtomicU64 = AtomicU64::new(1);

/// Largest single file that may take part in parallel small-file copy batching.
const PARALLEL_COPY_MAX_SIZE: u64 = 4 * 1024 * 1024;
/// Minimum number of independent new targets before parallel copy workers are used.
const PARALLEL_COPY_MIN_FILES: usize = 8;

#[cfg(test)]
static TEST_PARALLEL_HOOK_LOCK: Mutex<()> = Mutex::new(());
#[cfg(test)]
static TEST_CANCEL_JOB_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_CANCEL_REMAINING: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static TEST_FORCE_PARALLEL_JOB_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_AFTER_COPY: Mutex<Option<(u64, Box<dyn FnMut(&Path) + Send>)>> = Mutex::new(None);

#[cfg(test)]
fn maybe_test_after_copy(job: &Job, to: &Path) {
    let mut g = TEST_AFTER_COPY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((id, hook)) = g.as_mut()
        && *id == job.id
    {
        hook(to);
    }
}

#[cfg(test)]
fn maybe_test_cancel_after_copy(job: &Job) {
    if TEST_CANCEL_JOB_ID.load(Ordering::Relaxed) != job.id {
        return;
    }
    let mut fired = false;
    let _ = TEST_CANCEL_REMAINING.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        if n == 0 {
            None
        } else {
            if n == 1 {
                fired = true;
            }
            Some(n - 1)
        }
    });
    if fired {
        job.request_cancel();
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_rotational_sysfs(raw: &str) -> bool {
    raw.trim() == "1"
}

/// True when any source or destination directory lies on a rotational (HDD)
/// volume. Fails open (`false`) when the device cannot be determined.
#[cfg(target_os = "linux")]
fn has_rotational_drive(files: &[(PathBuf, PathBuf, u64)]) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // Deduplicate directories before calling `metadata()` so copying thousands
    // of files from one folder performs only a handful of `stat` syscalls.
    let mut dirs = std::collections::HashSet::new();
    for (from, to, _) in files {
        dirs.insert(from.parent().unwrap_or(from.as_path()));
        dirs.insert(to.parent().unwrap_or(to.as_path()));
    }
    let mut devs = std::collections::HashSet::new();
    for dir in dirs {
        if let Ok(meta) = std::fs::metadata(dir) {
            devs.insert(meta.dev());
        }
    }
    devs.into_iter().any(|dev| {
        let major = libc::major(dev as libc::dev_t);
        let minor = libc::minor(dev as libc::dev_t);
        let base = format!("/sys/dev/block/{major}:{minor}");
        let raw = std::fs::read_to_string(format!("{base}/queue/rotational"))
            .or_else(|_| std::fs::read_to_string(format!("{base}/../queue/rotational")));
        raw.is_ok_and(|s| parse_rotational_sysfs(&s))
    })
}

#[cfg(windows)]
fn has_rotational_drive(files: &[(PathBuf, PathBuf, u64)]) -> bool {
    use std::path::{Component, Prefix};
    let mut checked = std::collections::HashSet::new();
    for (from, to, _) in files {
        for path in [from, to] {
            let letter = match path.components().next() {
                Some(Component::Prefix(prefix)) => match prefix.kind() {
                    Prefix::Disk(c) | Prefix::VerbatimDisk(c) => char::from(c.to_ascii_uppercase()),
                    _ => continue,
                },
                _ => continue,
            };
            if !checked.insert(letter) {
                continue;
            }
            if folderfox_win::fastcopy::is_rotational_path(path) {
                return true;
            }
        }
    }
    false
}

#[cfg(not(any(target_os = "linux", windows)))]
fn has_rotational_drive(_files: &[(PathBuf, PathBuf, u64)]) -> bool {
    false
}

/// Number of worker threads safe for copying `files` in parallel.
/// Small batches, network shares and rotational drives always stay sequential.
fn parallel_copy_workers(files: &[(PathBuf, PathBuf, u64)]) -> usize {
    if files.len() < PARALLEL_COPY_MIN_FILES {
        return 1;
    }
    if files.iter().any(|(from, to, _)| crate::fs::is_network(from) || crate::fs::is_network(to)) {
        return 1;
    }
    if has_rotational_drive(files) {
        return 1;
    }
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4))
}

pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    crate::util::path_eq(a, b)
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(ca), Ok(cb)) if ca == cb)
}

thread_local! {
    static JOB_WINDOW_OVERRIDE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

pub(super) fn with_window<R>(win: u64, f: impl FnOnce() -> R) -> R {
    JOB_WINDOW_OVERRIDE.with(|c| {
        let prev = c.replace(Some(win));
        let out = f();
        c.set(prev);
        out
    })
}

/// Leaf name of `path`, or its full display name for roots.
fn job_path_label(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    match path.file_name() {
        Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
        _ => crate::fs::display_name(path),
    }
}

/// Compact source summary: one file/folder name, shared parent + count, or
/// just the item count when the sources come from different places.
fn job_source_label(sources: &[PathBuf]) -> String {
    match sources {
        [] => String::new(),
        [one] => match one.file_name() {
            Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
            _ => match one.parent().filter(|p| !p.as_os_str().is_empty()) {
                Some(parent) => job_path_label(parent),
                None => job_path_label(one),
            },
        },
        many => {
            if let Some(parent) = many[0].parent().filter(|p| !p.as_os_str().is_empty())
                && many.iter().all(|p| p.parent() == Some(parent))
            {
                format!("{} ({})", job_path_label(parent), many.len())
            } else {
                crate::i18n::trf("{} эл.", &[&many.len()])
            }
        }
    }
}

fn job_dest_label(dest: &Path) -> String {
    if dest.as_os_str().is_empty() {
        String::new()
    } else {
        crate::fs::display_name(dest)
    }
}

pub(super) fn new_job(op: FileOp, sources: &[PathBuf], dest: PathBuf) -> Job {
    let window = JOB_WINDOW_OVERRIDE.with(|c| c.get()).unwrap_or_else(crate::ui::active_window);
    let source_label = job_source_label(sources);
    let dest_label = if matches!(op, FileOp::Recycle | FileOp::DeletePermanently) {
        String::new()
    } else {
        job_dest_label(&dest)
    };
    Job {
        id: NEXT_JOB.fetch_add(1, Ordering::Relaxed),
        window,
        kind: JobKind::Transfer,
        op,
        dest: dest.clone(),
        source_label,
        dest_label,
        total_bytes: AtomicU64::new(0),
        done_bytes: AtomicU64::new(0),
        total_files: AtomicU64::new(0),
        done_files: AtomicU64::new(0),
        queued: AtomicBool::new(false),
        paused: AtomicBool::new(false),
        cancel: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        started_at: Instant::now(),
        finished_at: Mutex::new(None),
        error: Mutex::new(None),
        warnings: Mutex::new(Vec::new()),
        current: Mutex::new(String::new()),
        verifying: AtomicBool::new(false),
        verified: AtomicU64::new(0),
        verify_total: AtomicU64::new(0),
        title: Mutex::new(String::new()),
        asking: Mutex::new(None),
        asking_versions: Mutex::new(None),
        answer: Mutex::new(None),
        answered: Condvar::new(),
        skipped: Mutex::new(Vec::new()),
        skipped_count: std::sync::atomic::AtomicUsize::new(0),
        skipped_names: Mutex::new(Vec::new()),
        result_path: Mutex::new(None),
        rate: Mutex::new(None),
        pause_lock: Mutex::new(()),
        pause_cv: Condvar::new(),
        // A copy into its own folder makes "name (копия)", as Explorer does.
        policy: Mutex::new(
            (op == FileOp::Copy
                && sources
                    .iter()
                    .any(|s| s.parent().is_some_and(|p| crate::util::path_eq(p, &dest))))
                .then_some(Conflict::Rename),
        ),
    }
}

struct FinishGuard(Arc<Job>);
impl Drop for FinishGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut err = self.0.error.lock().unwrap_or_else(|e| e.into_inner());
            if err.is_none() {
                *err = Some(crate::i18n::tr("Операция прервана из-за внутренней ошибки").to_string());
            }
        }
        *self.0.finished_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.0.finished.store(true, Ordering::Relaxed);
        // The taskbar button is cleared by the window's own look at the jobs.
    }
}

/// Runs `work` on its own thread as a job of the progress panel and returns
/// the receiver of its outcome. `work` sets the totals, bumps the done
/// counters and calls `Job::proceed()` between steps (pause/cancel); an
/// error it returns is shown on the job, a cancel yields "отменено".
pub fn run_task_job<F>(
    kind: JobKind,
    op: FileOp,
    dest: PathBuf,
    work: F,
) -> futures::channel::oneshot::Receiver<Result<(), String>>
where
    F: FnOnce(&Job) -> Result<(), String> + Send + 'static,
{
    run_task_job_labeled(kind, op, dest, None, None, work)
}

fn run_task_job_labeled<F>(
    kind: JobKind,
    op: FileOp,
    dest: PathBuf,
    source_label: Option<String>,
    dest_label: Option<String>,
    work: F,
) -> futures::channel::oneshot::Receiver<Result<(), String>>
where
    F: FnOnce(&Job) -> Result<(), String> + Send + 'static,
{
    let mut job = new_job(op, &[], dest);
    job.kind = kind;
    if let Some(label) = source_label {
        job.source_label = label;
    }
    if let Some(label) = dest_label {
        job.dest_label = label;
    }
    let job = Arc::new(job);
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let result = work(&job);
        let result = if job.cancel.load(Ordering::Relaxed) {
            Err(tr("отменено").to_string())
        } else {
            if let Err(e) = &result {
                *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
            }
            result
        };
        let _ = tx.send(result);
    });
    rx
}

/// A job of a plugin: it is done elsewhere, only its state is kept here.
pub fn plugin_job(dest: PathBuf) -> Arc<Job> {
    let mut job = new_job(FileOp::Copy, &[], dest);
    job.kind = JobKind::Plugin;
    let job = Arc::new(job);
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    job
}

pub fn finish_plugin_job(job: &Arc<Job>, error: Option<String>) {
    *job.error.lock().unwrap_or_else(|e| e.into_inner()) = error;
    drop(FinishGuard(job.clone()));
}

/// Delete or move to the trash as a job (progress by files, pause, cancel).
/// The job is shown against the folder of the first item.
pub(super) fn start_delete_job(
    op: FileOp,
    sources: Vec<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let dest = sources
        .first()
        .and_then(|s| s.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let source_label = job_source_label(&sources);
    run_task_job_labeled(JobKind::Delete, op, dest.clone(), Some(source_label), Some(String::new()), move |job| {
        if op == FileOp::DeletePermanently
            && let Some(bad) = sources.iter().find(|p| super::is_protected_delete_target(p))
        {
            return Err(crate::i18n::trf(
                "Запрещено безвозвратное удаление системного каталога: {}",
                &[&bad.display()],
            ));
        }
        let Some(_slot) = disk_scheduler().acquire(involved_disks(&sources, &dest), job) else {
            return Err(tr("отменено").into());
        };
        // Release any FolderFox tab/split directory watchers inside `sources` so
        // Windows `MoveFileExW`/`IFileOperation` never fail with ERROR_ACCESS_DENIED,
        // and restore them automatically if the delete is cancelled or fails.
        let _watch_guard = crate::pane::suspend_watches_under(&sources);
        super::imp::delete_job(job, op, &sources)
    })
}

/// Deletes cloud items as a job: progress per item, cancel between items.
pub(super) fn start_cloud_delete_job(
    sources: Vec<PathBuf>,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let dest = sources.first().and_then(|s| crate::cloud_vfs::parent(s)).unwrap_or_default();
    let source_label = job_source_label(&sources);
    run_task_job_labeled(JobKind::Delete, FileOp::DeletePermanently, dest, Some(source_label), Some(String::new()), move |job| {
        job.total_files.store(sources.len() as u64, Ordering::Relaxed);
        crate::cloud_vfs::delete_paths_with(&sources, &|name| match name {
            Some(n) => {
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = n.to_string();
                job.proceed()
            }
            None => {
                job.done_files.fetch_add(1, Ordering::Relaxed);
                true
            }
        })
    })
}

/// Empties the trash / Recycle Bin as a job. Linux: counts and deletes the
/// trash folders; Windows: deletes the items FolderFox lists, then lets the
/// shell finish and refresh. The receiver yields once it is done.
pub fn empty_trash_job() -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let dest = {
        #[cfg(target_os = "linux")]
        {
            crate::linux_ext::trash_root().unwrap_or_default()
        }
        #[cfg(not(target_os = "linux"))]
        {
            PathBuf::from(tr("Корзина"))
        }
    };
    run_task_job(JobKind::EmptyTrash, FileOp::DeletePermanently, dest, |job| {
        #[cfg(target_os = "linux")]
        {
            crate::linux_ext::empty_trash_job(job)
        }
        #[cfg(windows)]
        {
            empty_recycle_bin(job)
        }
        #[cfg(all(not(windows), not(target_os = "linux")))]
        {
            let _ = job;
            Ok(())
        }
    })
}

/// Windows: the `$R` item and its `$I` metadata file of a Recycle Bin item,
/// only when the path really is inside a `$Recycle.Bin` folder.
#[cfg(windows)]
pub(crate) fn bin_item_paths(bin_path: &Path) -> Vec<PathBuf> {
    let in_bin = bin_path
        .components()
        .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("$Recycle.Bin"));
    let name = bin_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match name.strip_prefix("$R") {
        Some(rest) if in_bin => vec![bin_path.to_path_buf(), bin_path.with_file_name(format!("$I{rest}"))],
        _ => Vec::new(),
    }
}

/// Windows: deletes every listed Recycle Bin item with progress, then asks
/// the shell once to empty what is left (and refresh its views).
#[cfg(windows)]
fn empty_recycle_bin(job: &Job) -> Result<(), String> {
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
    let items = folderfox_win::recycle::list_items()?;
    let roots: Vec<PathBuf> = items.iter().flat_map(|i| bin_item_paths(&i.bin_path)).collect();
    let out = folderfox_win::fastdelete::delete_many_with(
        &roots,
        &|| !job.proceed(),
        Some(&job.total_files),
        Some(&job.done_files),
    );
    if job.cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").to_string());
    }
    *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("завершение…").to_string();
    match folderfox_win::recycle::empty_all() {
        Ok(()) => Ok(()),
        // An already empty bin may answer with an error: fine when nothing failed.
        Err(_) if out.failed.is_empty() => Ok(()),
        Err(e) => Err(e),
    }
}

/// Downloads a cloud file to the cache as a job of the progress panel (so
/// it shows bytes and can be cancelled); `done` gets the local path.
pub(super) fn start_fetch_job(path: PathBuf, done: futures::channel::oneshot::Sender<Result<PathBuf, String>>) {
    let dest = path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone());
    let source_label = job_source_label(std::slice::from_ref(&path));
    let mut job = new_job(FileOp::Copy, &[], dest);
    job.source_label = source_label;
    let job = Arc::new(job);
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let result = crate::cloud_vfs::run_fetch(&job, &path);
        if let Err(e) = &result
            && e != &tr("отменено")
        {
            *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a copy or move on its own thread and returns it right away.
pub(super) fn start_job(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let job = Arc::new(new_job(op, &sources, dest.clone()));
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let disks = involved_disks(&sources, &dest);
        let result = match disk_scheduler().acquire(disks, &job) {
            Some(_slot) => {
                let _watch_guard = if op == FileOp::Move {
                    Some(crate::pane::suspend_watches_under(&sources))
                } else {
                    None
                };
                run_job(&job, &sources, &dest)
            }
            None => Err(tr("отменено").into()),
        };
        if let Err(e) = &result {
            *job.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a shell/MTP copy or move inside FolderFox's Job panel with live
/// progress, cancellation, and preflight safety checks.
pub(super) fn start_shell_transfer_job(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let job = Arc::new(new_job(op, &sources, dest.clone()));
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let disks = involved_disks(&sources, &dest);
        let result = match disk_scheduler().acquire(disks, &job) {
            Some(_slot) => {
                let _watch_guard = if op == FileOp::Move {
                    Some(crate::pane::suspend_watches_under(&sources))
                } else {
                    None
                };
                super::imp::shell_transfer_job(&job, op, &sources, &dest)
            }
            None => Err(tr("отменено").into()),
        };
        let result = if job.cancel.load(Ordering::Relaxed) {
            Err(tr("отменено").to_string())
        } else {
            if let Err(e) = &result {
                crate::debug_log!("shell transfer {op:?} failed: {e:?}");
                *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
            }
            result
        };
        let _ = done.send(result);
    });
}

impl folderfox_archive::Observer for Job {
    /// True once cancelled; blocks while the job is paused.
    fn cancelled(&self) -> bool {
        !self.proceed()
    }
    fn set_total(&self, bytes: u64, files: u64) {
        self.total_bytes.store(bytes, Ordering::Relaxed);
        self.total_files.store(files, Ordering::Relaxed);
    }
    fn begin_file(&self, name: &str) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
    }
    fn bytes(&self, n: u64) {
        self.done_bytes.fetch_add(n, Ordering::Relaxed);
    }
    fn file_done(&self) {
        self.done_files.fetch_add(1, Ordering::Relaxed);
    }
    fn warning(&self, message: &str) {
        self.warnings.lock().unwrap_or_else(|e| e.into_inner()).push(message.to_string());
    }
}

/// How an extraction job ended: the folders made so far, how many conflicting
/// entries were skipped, and on failure the index of the archive that failed.
pub struct ExtractOutcome {
    pub made: Vec<PathBuf>,
    pub skipped: usize,
    pub failed: Option<(usize, String)>,
}

/// Starts unpacking `archives` into `dest` as a job of the progress panel
/// (progress, pause, cancel). Files finished before a cancel stay.
pub(super) fn start_extract_job(
    archives: Vec<PathBuf>,
    dest: PathBuf,
    subfolder: bool,
    tidy: bool,
    password: Option<String>,
    done: futures::channel::oneshot::Sender<ExtractOutcome>,
) {
    let mut job = new_job(FileOp::Copy, &[], dest.clone());
    job.kind = JobKind::Extract;
    job.source_label = job_source_label(&archives);
    let job = Arc::new(job);
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let mut outcome = ExtractOutcome { made: Vec::new(), skipped: 0, failed: None };
        let disks = involved_disks(&archives, &dest);
        let Some(_slot) = disk_scheduler().acquire(disks, &job) else {
            outcome.failed = Some((0, folderfox_archive::CANCELLED.into()));
            let _ = done.send(outcome);
            return;
        };
        // Totals of all archives first, so the bar does not restart per archive.
        let (mut bytes, mut files) = (0u64, 0u64);
        for arc in &archives {
            if let Some((b, f)) = crate::fs::archive::declared_totals(arc) {
                bytes = bytes.saturating_add(b);
                files += f;
            }
        }
        job.total_bytes.store(bytes, Ordering::Relaxed);
        job.total_files.store(files, Ordering::Relaxed);
        let skipped = std::sync::atomic::AtomicUsize::new(0);
        let job_for_conflict = job.clone();
        let on_conflict = |name: &str, _target: &Path| -> crate::fs::archive::ExtractConflict {
            use crate::fs::archive::ExtractConflict;
            match job_for_conflict.decide(name) {
                // Cancelling while asking (or after "Skip for all") ends the job as cancelled.
                Conflict::Skip if job_for_conflict.cancel.load(Ordering::Relaxed) => ExtractConflict::Cancel,
                Conflict::Skip => {
                    skipped.fetch_add(1, Ordering::Relaxed);
                    job_for_conflict.record_skipped(name.to_string());
                    ExtractConflict::Skip
                }
                Conflict::Replace => ExtractConflict::Replace,
                Conflict::Rename => ExtractConflict::Rename,
            }
        };
        let warnings_before = job.warnings.lock().unwrap_or_else(|e| e.into_inner()).len();
        for (i, arc) in archives.iter().enumerate() {
            let subfolder = subfolder || (tidy && crate::fs::archive::many_tops(arc));
            match crate::fs::archive::extract_all_interactive(
                arc,
                &dest,
                subfolder,
                password.as_deref(),
                &*job,
                Some(&on_conflict),
            ) {
                Ok(got) => {
                    job.record_result(got.clone());
                    outcome.made.push(got);
                }
                Err(e) => {
                    let e = if folderfox_archive::is_cancelled(&e) {
                        e
                    } else {
                        format!("{}: {e}", crate::fs::display_name(arc))
                    };
                    // A password question is not an error of the job panel.
                    if crate::fs::archive::is_password_error(&e) {
                        JOBS.lock().unwrap_or_else(|x| x.into_inner()).retain(|j| j.id != job.id);
                    } else if !folderfox_archive::is_cancelled(&e) {
                        *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                    }
                    outcome.failed = Some((i, e));
                    break;
                }
            }
        }
        let new_warnings: Vec<String> = {
            let guard = job.warnings.lock().unwrap_or_else(|e| e.into_inner());
            guard.iter().skip(warnings_before).cloned().collect()
        };
        for w in &new_warnings {
            job.record_skipped(w.clone());
        }
        outcome.skipped = skipped.load(Ordering::Relaxed).saturating_add(new_warnings.len());
        let _ = done.send(outcome);
    });
}

/// Starts packing `sources` into the archive `arc` as a job (used for rar,
/// which runs an external program that cancel can kill).
pub(super) fn start_pack_job(
    arc: PathBuf,
    sources: Vec<PathBuf>,
    how: crate::fs::archive::Packing,
    done: futures::channel::oneshot::Sender<Result<PathBuf, String>>,
) {
    let dest = arc.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut job = new_job(FileOp::Copy, &[], dest.clone());
    job.kind = JobKind::Pack;
    job.source_label = job_source_label(&sources);
    job.dest_label = job_dest_label(&dest);
    let job = Arc::new(job);
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
            arc.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let result = match disk_scheduler().acquire(involved_disks(&sources, &dest), &job) {
            Some(_slot) => crate::fs::archive::create_with(&arc, &sources, &how, &*job),
            None => Err(folderfox_archive::CANCELLED.into()),
        };
        if let Ok(ref created) = result {
            job.record_result(created.clone());
        }
        if let Err(e) = &result
            && !folderfox_archive::is_cancelled(e)
        {
            *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
        }
        let _ = done.send(result);
    });
}

/// Starts a copy into or out of an archive, a move out of one, or a delete
/// inside one as a job of the progress panel (bytes, files, pause, cancel);
/// see `ops::run`. Moves and deletes rewrite the archive (zip and tar only).
pub(super) fn start_archive_job(
    op: FileOp,
    sources: Vec<PathBuf>,
    dest: PathBuf,
    done: futures::channel::oneshot::Sender<Result<(), String>>,
) {
    let job = Arc::new(new_job(op, &sources, dest.clone()));
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job.clone());
    std::thread::spawn(move || {
        let _guard = FinishGuard(job.clone());
        let result = match disk_scheduler().acquire(involved_disks(&sources, &dest), &job) {
            Some(_slot) => run_archive_job(&job, &sources, &dest),
            None => Err(folderfox_archive::CANCELLED.into()),
        };
        let result = result.map_err(|e| {
            if folderfox_archive::is_cancelled(&e) {
                tr("отменено").to_string()
            } else {
                *job.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                e
            }
        });
        let _ = done.send(result);
    });
}

fn run_archive_job(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    if matches!(job.op, FileOp::Recycle | FileOp::DeletePermanently) {
        return archive_delete(job, sources);
    }
    match crate::fs::archive::split(dest).filter(|_| !dest.is_dir()) {
        Some((arc, inner)) => archive_into(job, sources, &arc, &inner),
        None => archive_out(job, sources, dest),
    }
}

/// Extracts `inner` of `arc` into `dest`, counting bytes the format did not
/// report itself (iso) so the totals of several items stay consistent.
fn extract_counted(job: &Job, arc: &Path, inner: &str, dest: &Path) -> Result<PathBuf, String> {
    let before = job.done_bytes.load(Ordering::Relaxed);
    let got = crate::fs::archive::extract_observed(arc, inner, dest, job)?;
    let expected = crate::fs::archive::inner_totals(arc, inner).map_or(0, |t| t.0);
    let counted = job.done_bytes.load(Ordering::Relaxed).saturating_sub(before);
    job.done_bytes.fetch_add(expected.saturating_sub(counted), Ordering::Relaxed);
    Ok(got)
}

/// (archive, entries inside it) groups of `parts`, in order of first use.
fn group_by_archive(parts: &[(PathBuf, String)]) -> Vec<(PathBuf, Vec<String>)> {
    let mut groups: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for (arc, inner) in parts {
        match groups.iter_mut().find(|(a, _)| a == arc) {
            Some((_, v)) => v.push(inner.clone()),
            None => groups.push((arc.clone(), vec![inner.clone()])),
        }
    }
    groups
}

/// Work of rewriting each archive of `groups` without its entries.
fn rewrite_totals(groups: &[(PathBuf, Vec<String>)]) -> (u64, u64) {
    groups.iter().fold((0u64, 0u64), |(b, f), (arc, inners)| {
        let (rb, rf) = crate::fs::archive::remove_totals(arc, inners);
        (b.saturating_add(rb), f + rf)
    })
}

/// Copy out of archives: every source is extracted into the folder `dest`.
/// Taking files out never changes the archive (a move is a copy here too).
fn archive_out(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    let mut parts = Vec::with_capacity(sources.len());
    let (mut bytes, mut files) = (0u64, 0u64);
    for src in sources {
        let (arc, inner) = crate::fs::archive::split(src).ok_or_else(|| tr("не архив").to_string())?;
        if let Some((b, f)) = crate::fs::archive::inner_totals(&arc, &inner) {
            bytes = bytes.saturating_add(b);
            files += f;
        }
        parts.push((arc, inner));
    }
    job.total_bytes.store(bytes, Ordering::Relaxed);
    job.total_files.store(files, Ordering::Relaxed);
    for (arc, inner) in &parts {
        extract_counted(job, arc, inner, dest)?;
    }
    Ok(())
}

/// Delete inside archives: the entries are removed by rewriting each archive.
fn archive_delete(job: &Job, sources: &[PathBuf]) -> Result<(), String> {
    let mut parts = Vec::with_capacity(sources.len());
    for src in sources {
        parts.push(crate::fs::archive::split(src).ok_or_else(|| tr("не архив").to_string())?);
    }
    let groups = group_by_archive(&parts);
    let (bytes, files) = rewrite_totals(&groups);
    job.total_bytes.store(bytes, Ordering::Relaxed);
    job.total_files.store(files, Ordering::Relaxed);
    for (arc, inners) in groups {
        crate::fs::archive::remove_observed(&arc, &inners, job)?;
    }
    Ok(())
}

/// Next free `stem (2).ext`, `stem (3).ext`... not in `taken` (exact archive
/// member names, which are case-sensitive on every platform). Folders keep dots
/// intact (`v1.0` → `v1.0 (2)`).
fn unique_archive_name(name: &str, is_dir: bool, taken: &HashSet<String>) -> String {
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        }
    };
    let mut n = 2usize;
    loop {
        let candidate = format!("{stem} ({n}){ext}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

fn archive_inner_path(inner: &str, name: &str) -> String {
    let base = inner.trim_matches(['/', '\\']);
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

/// Copy into the folder `inner` of the writable archive `arc`. Sources inside
/// other archives are unpacked to a staging folder in the user cache first
/// (not /tmp: often in RAM); that work counts as progress too.
fn archive_into(job: &Job, sources: &[PathBuf], arc: &Path, inner: &str) -> Result<(), String> {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let split_src: Vec<Option<(PathBuf, String)>> =
        sources.iter().map(|s| crate::fs::archive::split(s).filter(|(_, i)| !i.is_empty())).collect();
    let (totals_bytes, totals_files) = archive_into_totals(sources, &split_src);
    job.total_bytes.store(totals_bytes, Ordering::Relaxed);
    job.total_files.store(totals_files, Ordering::Relaxed);
    let mut staging: Option<PathBuf> = None;
    let result = (|| {
        let mut paths = Vec::with_capacity(sources.len());
        for (src, from) in sources.iter().zip(&split_src) {
            match from {
                Some((from, from_inner)) => {
                    let dir = match &staging {
                        Some(d) => d.clone(),
                        None => {
                            let n = SEQ.fetch_add(1, Ordering::Relaxed);
                            let d = dirs::cache_dir()
                                .unwrap_or_else(std::env::temp_dir)
                                .join("FolderFox")
                                .join("staging")
                                .join(format!("{}-{n}", std::process::id()));
                            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
                            staging = Some(d.clone());
                            d
                        }
                    };
                    paths.push(extract_counted(job, from, from_inner, &dir)?);
                }
                None => paths.push(src.clone()),
            }
        }
        let existing = if arc.exists() {
            crate::fs::archive::list(arc, inner).map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        // Archive member paths are exact and case-sensitive even on Windows,
        // so `Readme.txt` and `README.txt` stay distinct and replacing one
        // never deletes the other.
        let mut existing_meta: HashMap<String, (u64, Option<std::time::SystemTime>)> = HashMap::new();
        for entry in existing {
            existing_meta.entry(entry.name).or_insert((entry.size, entry.modified));
        }
        let mut taken: HashSet<String> = existing_meta.keys().cloned().collect();
        let mut planned: Vec<Option<(PathBuf, String)>> = Vec::new();
        let mut planned_by_name: HashMap<String, usize> = HashMap::new();
        let mut replaces: Vec<String> = Vec::new();
        let mut replaced_paths: HashSet<String> = HashSet::new();
        let base_dir = inner.trim_matches(['/', '\\']);
        let virtual_path = |name: &str| {
            if base_dir.is_empty() {
                arc.join(name)
            } else {
                arc.join(base_dir).join(name)
            }
        };
        for path in &paths {
            let orig = match path.file_name() {
                Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
                _ => return Err(tr("не архив").to_string()),
            };
            if job.cancel.load(Ordering::Relaxed) {
                return Err(folderfox_archive::CANCELLED.into());
            }
            if !taken.contains(&orig) {
                taken.insert(orig.clone());
                let ix = planned.len();
                planned.push(Some((path.clone(), orig.clone())));
                planned_by_name.insert(orig, ix);
                continue;
            }
            let is_dir = path.is_dir();
            let preview_candidate = unique_archive_name(&orig, is_dir, &taken);
            let old_meta = existing_meta.get(&orig).copied().or_else(|| {
                planned_by_name
                    .get(&orig)
                    .and_then(|&ix| planned.get(ix))
                    .and_then(|slot| slot.as_ref())
                    .and_then(|(p, _)| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok())))
            });
            let decision = job.decide_with_versions(
                path,
                &virtual_path(&orig),
                old_meta,
                virtual_path(&preview_candidate),
            );
            if job.cancel.load(Ordering::Relaxed) {
                return Err(folderfox_archive::CANCELLED.into());
            }
            match decision {
                Conflict::Skip => job.record_skipped(orig),
                Conflict::Replace => {
                    if existing_meta.contains_key(&orig) {
                        let target = archive_inner_path(inner, &orig);
                        if replaced_paths.insert(target.clone()) {
                            replaces.push(target);
                        }
                    }
                    if let Some(prev) = planned_by_name.remove(&orig)
                        && let Some(slot) = planned.get_mut(prev)
                    {
                        *slot = Some((path.clone(), orig.clone()));
                        planned_by_name.insert(orig, prev);
                    } else {
                        let ix = planned.len();
                        planned.push(Some((path.clone(), orig.clone())));
                        planned_by_name.insert(orig, ix);
                    }
                }
                Conflict::Rename => {
                    let candidate = unique_archive_name(&orig, is_dir, &taken);
                    taken.insert(candidate.clone());
                    let ix = planned.len();
                    planned.push(Some((path.clone(), candidate.clone())));
                    planned_by_name.insert(candidate, ix);
                }
            }
        }
        let planned: Vec<(PathBuf, String)> = planned.into_iter().flatten().collect();
        if planned.is_empty() {
            return Ok(());
        }
        let _added = crate::fs::archive::add_observed_with_names_and_record(
            job.window,
            arc,
            inner,
            &planned,
            &replaces,
            job,
        )?;
        Ok(())
    })();
    if let Some(d) = staging {
        let _ = std::fs::remove_dir_all(d);
    }
    result
}

/// Work of `archive_into`: files on disk are written once; files taken from
/// another archive are unpacked and then written, so they count twice.
fn archive_into_totals(sources: &[PathBuf], split_src: &[Option<(PathBuf, String)>]) -> (u64, u64) {
    let (mut bytes, mut files) = (0u64, 0u64);
    for (src, from) in sources.iter().zip(split_src) {
        let (b, f, times) = match from {
            Some((arc, inner)) => {
                let (b, f) = crate::fs::archive::inner_totals(arc, inner).unwrap_or((0, 0));
                (b, f, 2)
            }
            None => {
                let (b, f) = crate::fs::archive::tree_totals(std::slice::from_ref(src));
                (b, f, 1)
            }
        };
        bytes = bytes.saturating_add(b.saturating_mul(times));
        files += f * times;
    }
    (bytes, files)
}

pub(super) fn run_job(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<(), String> {
    if crate::cloud_vfs::involves_cloud(sources, dest) {
        return crate::cloud_vfs::run_transfer(job, sources, dest);
    }
    let mut done = Done::default();
    let result = run_job_undo_into(job, sources, dest, &mut done);
    // Invalidate older undo entries whose destinations were replaced by this job.
    crate::history::invalidate_replaced(&done.replaced_targets);
    // Record the first concrete destination path produced by this transfer
    // (including any conflict-renamed name) for the finished operation card.
    if let Some(first_dst) = done.first_result() {
        job.record_result(first_dst);
    }
    // A job that stopped halfway still leaves what it did undoable.
    let entry = match result {
        Ok(entry) => entry,
        Err(e) => {
            for entry in done.entries() {
                record_transfer(job.window, entry);
            }
            return Err(e);
        }
    };
    if let Some(entry) = entry {
        record_transfer(job.window, entry);
    }
    let skipped = std::mem::take(&mut *job.skipped.lock().unwrap_or_else(|e| e.into_inner()));
    match skipped.first() {
        // The rest is done, but a copy that lacks something must say so.
        Some(first) => Err(trf(
            "Ссылки и особые файлы не перенесены: {}. Первый: {}",
            &[&skipped.len() as &dyn std::fmt::Display, &first.display()],
        )),
        None => Ok(()),
    }
}

fn record_transfer(window_id: u64, entry: crate::history::UndoEntry) {
    use crate::history::UndoEntry;
    let inner = match &entry {
        UndoEntry::Partial { reversible: Some(inner), .. } => inner.as_ref(),
        other => other,
    };
    if let UndoEntry::Move(pairs) | UndoEntry::MoveMerge { moves: pairs, .. } = inner {
        crate::tags::queue_moves(pairs);
    }
    #[cfg(test)]
    let _history_guard = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    crate::history::record_for_window(window_id, entry);
}

impl Job {
    fn skip(&self, what: PathBuf) {
        self.record_skipped(crate::fs::display_name(&what));
        self.skipped.lock().unwrap_or_else(|e| e.into_inner()).push(what);
    }
}

/// Neither file, folder nor link: opening a pipe would wait forever.
fn is_special(kind: std::fs::FileType) -> bool {
    !kind.is_file() && !kind.is_dir() && !kind.is_symlink()
}

/// What a job has finished so far, for undo when it stops halfway or finishes:
/// single source of truth for moves, copies, created dirs and replacements,
/// indexed by destination path for O(1) revocation on intra-job replacement.
#[derive(Default, Debug)]
pub(super) struct Done {
    moves: Vec<Option<(PathBuf, PathBuf)>>,
    move_by_dst: HashMap<String, usize>,
    copied_files: Vec<Option<crate::history::CopiedFile>>,
    copy_by_dst: HashMap<String, usize>,
    pub(super) copied_dirs: Vec<PathBuf>,
    moved_dirs: Vec<PathBuf>,
    /// First concrete destination path created or overwritten by this job;
    /// preserved across undo extraction (which drains `moves`/`copied_files`).
    first_output: Option<PathBuf>,
    /// First directory destination ensured/created by this job; preserved
    /// across undo extraction (which drains `copied_dirs`/`moved_dirs`) so
    /// copying or moving an empty directory still records its exact path.
    first_created_dir: Option<PathBuf>,
    replacements: usize,
    replaced_parents: std::collections::HashSet<PathBuf>,
    replaced_targets: Vec<PathBuf>,
}

fn with_replacements(entry: Option<crate::history::UndoEntry>, replacements: usize) -> Option<crate::history::UndoEntry> {
    if replacements == 0 {
        return entry;
    }
    Some(crate::history::UndoEntry::Partial { reversible: entry.map(Box::new), replacements })
}

impl Done {
    fn note_output(&mut self, path: &Path) {
        if self.first_output.is_none() {
            self.first_output = Some(path.to_path_buf());
        }
    }

    fn record_move(&mut self, from: PathBuf, to: PathBuf) {
        self.note_output(&to);
        let key = crate::util::path_key(&to);
        let idx = self.moves.len();
        self.moves.push(Some((from, to)));
        self.move_by_dst.insert(key, idx);
    }

    fn record_copy(&mut self, cf: crate::history::CopiedFile) {
        self.note_output(&cf.path);
        let key = crate::util::path_key(&cf.path);
        let idx = self.copied_files.len();
        self.copied_files.push(Some(cf));
        self.copy_by_dst.insert(key, idx);
    }

    fn mark_parent_replaced(&mut self, from: &Path) {
        for parent in from.ancestors().skip(1) {
            if !self.replaced_parents.insert(parent.to_owned()) {
                break;
            }
        }
    }

    /// Notes that `to` was overwritten by `from` and revokes any earlier undo
    /// ownership of `to` within this same job so Undo never moves the new
    /// contents back to an earlier item's source.
    fn replaced(&mut self, from: &Path, to: &Path) {
        self.note_output(to);
        self.replacements += 1;
        self.replaced_targets.push(to.to_owned());
        self.mark_parent_replaced(from);
        let key = crate::util::path_key(to);
        if let Some(idx) = self.move_by_dst.remove(&key)
            && let Some((prev_from, _)) = self.moves[idx].take()
        {
            self.mark_parent_replaced(&prev_from);
        }
        if let Some(idx) = self.copy_by_dst.remove(&key) {
            self.copied_files[idx].take();
        }
    }

    fn live_moves(&self) -> impl Iterator<Item = &(PathBuf, PathBuf)> {
        self.moves.iter().flatten()
    }

    fn first_result(&self) -> Option<PathBuf> {
        self.first_output
            .clone()
            .or_else(|| self.moves.iter().flatten().map(|(_, to)| to.clone()).next())
            .or_else(|| self.copied_files.iter().flatten().map(|cf| cf.path.clone()).next())
            .or_else(|| self.replaced_targets.first().cloned())
            .or_else(|| self.first_created_dir.clone())
            .or_else(|| self.copied_dirs.first().cloned())
            .or_else(|| self.moved_dirs.first().cloned())
    }

    pub(super) fn entries(self) -> Vec<crate::history::UndoEntry> {
        let mut out = Vec::new();
        let copied_files: Vec<_> = self.copied_files.into_iter().flatten().collect();
        let moves: Vec<_> = self.moves.into_iter().flatten().collect();
        if !copied_files.is_empty() || !self.copied_dirs.is_empty() {
            out.push(crate::history::UndoEntry::CopyManifest {
                files: copied_files,
                dirs: self.copied_dirs,
            });
        }
        // Last on the stack: undone first.
        if !self.moved_dirs.is_empty() {
            out.push(crate::history::UndoEntry::MoveMerge {
                moves,
                created_dirs: self.moved_dirs,
                pruned_dirs: Vec::new(),
            });
        } else if !moves.is_empty() {
            out.push(crate::history::UndoEntry::Move(moves));
        }
        if self.replacements > 0 {
            let last = out.pop();
            out.extend(with_replacements(last, self.replacements));
        }
        out
    }
}

/// Creates `dir` (which must be `base` or below it) and any missing ancestors
/// via `create_dir`, refusing to traverse symlinks or junctions *inside*
/// `base`. `base` itself and its ancestors may be symlinks (for example a
/// destination folder that links to another drive). Records only newly
/// created dirs.
fn ensure_dir_no_symlink(base: &Path, dir: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    use std::io::ErrorKind;
    if dir.as_os_str().is_empty() || dir == base {
        return Ok(());
    }
    let rel = dir.strip_prefix(base).map_err(|_| {
        std::io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing to create directory outside destination: {}", dir.display()),
        )
    })?;
    std::fs::create_dir_all(base).map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", base.display())))?;
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let std::path::Component::Normal(seg) = comp else {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("unsafe path component in {}", dir.display()),
            ));
        };
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err(std::io::Error::new(
                        ErrorKind::AlreadyExists,
                        format!("{}: существует не папка", cur.display()),
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                Ok(()) => created.push(cur.clone()),
                Err(ce) if ce.kind() == ErrorKind::AlreadyExists => {
                    let m = std::fs::symlink_metadata(&cur)?;
                    if m.file_type().is_symlink() || !m.is_dir() {
                        return Err(std::io::Error::new(
                            ErrorKind::AlreadyExists,
                            format!("{}: существует не папка", cur.display()),
                        ));
                    }
                }
                Err(ce) => return Err(ce),
            },
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Runs the job; returns what undo should reverse.
#[cfg(test)]
pub(super) fn run_job_undo(job: &Job, sources: &[PathBuf], dest: &Path) -> Result<Option<crate::history::UndoEntry>, String> {
    run_job_undo_into(job, sources, dest, &mut Done::default())
}

/// [`run_job_undo`], noting in `done` what is finished as it goes.
pub(super) fn run_job_undo_into(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    done: &mut Done,
) -> Result<Option<crate::history::UndoEntry>, String> {
    let entry = run_planned_job(job, sources, dest, done)?;
    Ok(with_replacements(entry, done.replacements))
}

fn run_planned_job(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    done: &mut Done,
) -> Result<Option<crate::history::UndoEntry>, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    // Plan: every file with its target, and the folders to create.
    let mut files: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    // Top-level folders: (source, target, target existed before the job).
    let mut root_dirs: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    // Exact source directories that entered the plan (so skipped dirs and
    // newly created external empty dirs are never pruned on Move cleanup).
    let mut src_dirs_to_prune: Vec<PathBuf> = Vec::new();
    // Detect multiple sources targeting the same destination root before the
    // first rename: colliding roots must go item-by-item so Undo never moves
    // files from source B back into source A.
    let mut target_counts: HashMap<String, usize> = HashMap::with_capacity(sources.len());
    for src in sources {
        if let Some(name) = src.file_name() {
            let key = crate::util::path_key(&dest.join(name));
            *target_counts.entry(key).or_insert(0) += 1;
        }
    }

    for src in sources {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        let name = src.file_name().ok_or(tr("плохое имя"))?;
        let mut target = dest.join(name);
        let colliding = target_counts.get(&crate::util::path_key(&target)).copied().unwrap_or(0) > 1;
        if job.op == FileOp::Move && same_path(src, &target) {
            continue;
        }
        if job.op == FileOp::Move
            && !colliding
            && std::fs::symlink_metadata(&target).is_err()
            && folderfox_core::fsmove::rename_no_replace(src, &target).is_ok()
        {
            // Same volume: a rename is the whole move.
            done.record_move(src.clone(), target);
            continue;
        }
        // Another file system: the system `cp -a` keeps owners, xattrs and
        // ACLs; the source goes only once the copy is whole.
        if job.op == FileOp::Move && !colliding {
            match super::mv::move_item(job, src, &target)? {
                super::mv::Moved::NotDone => {}
                super::mv::Moved::Moved => {
                    done.record_move(src.clone(), target);
                    continue;
                }
                // The whole copy is there, some of the source stayed: undo
                // brings back only what really moved (never a Copy entry:
                // the copy may hold the only version of what moved).
                super::mv::Moved::Partial { moved, why } => {
                    let at = |root: &Path, rel: &Path| if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
                    for rel in &moved {
                        done.record_move(at(src, rel), at(&target, rel));
                    }
                    return Err(why);
                }
            }
        }
        let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
        if meta.file_type().is_symlink() {
            if same_path(src, &target) {
                if job.op == FileOp::Move {
                    continue;
                }
                target = imp::unique_name(&target);
            }
            links.push((src.clone(), target));
        } else if meta.is_dir() {
            let mut root_colliding = colliding;
            if same_path(src, &target) {
                // Copying a folder into its own parent makes "foo (копия)/" instead of writing inside `foo/`.
                target = imp::unique_name(&target);
                let cnt = target_counts.entry(crate::util::path_key(&target)).or_insert(0);
                *cnt += 1;
                if *cnt > 1 {
                    root_colliding = true;
                }
            } else if job.op == FileOp::Move && std::fs::symlink_metadata(&target).is_ok_and(|m| !m.is_dir()) {
                match job.decide_between(src, &target) {
                    Conflict::Skip => {
                        job.record_skipped(crate::fs::display_name(src));
                        continue;
                    }
                    Conflict::Rename => {
                        target = imp::unique_name(&target);
                        let cnt = target_counts.entry(crate::util::path_key(&target)).or_insert(0);
                        *cnt += 1;
                        if *cnt > 1 {
                            root_colliding = true;
                        }
                    }
                    Conflict::Replace => return Err(format!("{}: существует файл с таким именем", target.display())),
                }
            }
            if !root_colliding {
                root_dirs.push((src.clone(), target.clone(), std::fs::symlink_metadata(&target).is_ok()));
            }
            let mut stack = vec![(src.clone(), target)];
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
            while let Some((from, to)) = stack.pop() {
                // A big tree takes long to list: pause and cancel work here too.
                if !job.proceed() {
                    return Err(tr("отменено").into());
                }
                dirs.push(to.clone());
                src_dirs_to_prune.push(from.clone());
                for (n, item) in std::fs::read_dir(&from).map_err(|e| format!("{}: {e}", from.display()))?.enumerate() {
                    // One folder of a million files: checked inside it too.
                    if n % 1024 == 1023 && !job.proceed() {
                        return Err(tr("отменено").into());
                    }
                    let item = item.map_err(|e| e.to_string())?;
                    let ft = item.file_type().map_err(|e| e.to_string())?;
                    let (f, t) = (item.path(), to.join(item.file_name()));
                    // Links and junctions are not followed (a move would
                    // otherwise empty their targets).
                    if ft.is_symlink() {
                        links.push((f, t));
                    } else if ft.is_dir() {
                        stack.push((f, t));
                    } else if is_special(ft) {
                        job.skip(f);
                    } else {
                        let m = item.metadata().map_err(|e| e.to_string())?;
                        files.push((f, t, m.len()));
                    }
                }
            }
        } else if is_special(meta.file_type()) {
            job.skip(src.clone());
        } else {
            files.push((src.clone(), target, meta.len()));
        }
    }
    // Plus what `mv` already moved whole.
    let (moved_files, moved_bytes) = (job.done_files.load(Ordering::Relaxed), job.done_bytes.load(Ordering::Relaxed));
    job.total_files.store(files.len() as u64 + moved_files, Ordering::Relaxed);
    job.total_bytes.store(files.iter().map(|f| f.2).sum::<u64>() + moved_bytes, Ordering::Relaxed);

    for d in &dirs {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        let target_vec = if job.op == FileOp::Copy { &mut done.copied_dirs } else { &mut done.moved_dirs };
        let before = target_vec.len();
        ensure_dir_no_symlink(dest, d, target_vec).map_err(|e| format!("{}: {e}", d.display()))?;
        let created = target_vec.get(before).cloned();
        if done.first_created_dir.is_none() {
            done.first_created_dir = created.or_else(|| Some(d.clone()));
        }
    }
    #[allow(unused_mut)]
    for (from, mut to) in links {
        #[cfg(unix)]
        {
            // Read the link target BEFORE mutating anything at the destination.
            let target = std::fs::read_link(&from).map_err(|e| format!("{}: {e}", from.display()))?;
            let src_stamp = std::fs::symlink_metadata(&from).ok().map(|m| FileStamp::of(&m));
            let mut replace_expected: Option<FileStamp> = None;
            let mut skipped_link = false;
            for attempt in 0..8 {
                if same_path(&from, &to) {
                    if job.op == FileOp::Move {
                        skipped_link = true;
                        break;
                    }
                    to = imp::unique_name(&to);
                    replace_expected = None;
                } else if replace_expected.is_none()
                    && let Ok(tm) = std::fs::symlink_metadata(&to)
                {
                    match job.decide_between(&from, &to) {
                        Conflict::Skip => {
                            job.record_skipped(crate::fs::display_name(&from));
                            skipped_link = true;
                            break;
                        }
                        Conflict::Rename => {
                            to = imp::unique_name(&to);
                            replace_expected = None;
                        }
                        Conflict::Replace => {
                            if tm.is_dir() {
                                return Err(format!("{}: существует папка с таким именем", to.display()));
                            }
                            replace_expected = Some(FileStamp::of(&tm));
                        }
                    }
                }
                let replaced = replace_expected.is_some();
                let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
                let part_link = to.with_file_name(format!(".folderfox-{}-{seq}.lnk", std::process::id()));
                std::os::unix::fs::symlink(&target, &part_link)
                    .map_err(|e| format!("{}: {e}", to.display()))?;
                let pub_res = if let Some(expected) = &replace_expected {
                    match std::fs::symlink_metadata(&to) {
                        Ok(now) if FileStamp::of(&now) == *expected => std::fs::rename(&part_link, &to),
                        Ok(_) => Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            folderfox_core::fsmove::rename_no_replace(&part_link, &to)
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    folderfox_core::fsmove::rename_no_replace(&part_link, &to)
                };
                match pub_res {
                    Ok(()) => {
                        if replaced {
                            done.replaced(&from, &to);
                        }
                        if job.op == FileOp::Move {
                            let unchanged = src_stamp.as_ref().is_some_and(|s| {
                                std::fs::symlink_metadata(&from).ok().map(|m| FileStamp::of(&m)) == Some(s.clone())
                            });
                            let copy_ok = std::fs::read_link(&to).ok().as_deref() == Some(target.as_path());
                            if !unchanged || !copy_ok || !job.proceed() {
                                if !replaced {
                                    done.record_copy(crate::history::CopiedFile::from_link(to, target));
                                }
                                return Err(crate::i18n::trf(
                                    "«{}» изменился во время переноса: исходник сохранён",
                                    &[&crate::fs::display_name(&from)],
                                ));
                            }
                            if let Err(e) = std::fs::remove_file(&from) {
                                if !replaced {
                                    done.record_copy(crate::history::CopiedFile::from_link(to, target));
                                }
                                return Err(format!("{}: {e}", from.display()));
                            }
                        }
                        if !replaced {
                            if job.op == FileOp::Move {
                                done.record_move(from.clone(), to.clone());
                            } else {
                                done.record_copy(crate::history::CopiedFile::from_link(to, target));
                            }
                        }
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 7 => {
                        let _ = std::fs::remove_file(&part_link);
                        replace_expected = None;
                        continue;
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&part_link);
                        return Err(format!("{}: {e}", to.display()));
                    }
                }
            }
            if skipped_link {
                continue;
            }
        }
        // Making a link needs special rights on Windows.
        #[cfg(not(unix))]
        {
            let _ = &to;
            job.skip(from);
        }
    }
    // Copies of small new files can run on a few workers at once. Move stays
    // sequential (source unlink + recovery) and any conflicting/duplicate/self
    // target stays on the sequential path so decisions never race.
    let mut fast_lane: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut copy_workers = 0usize;
    if job.op == FileOp::Copy {
        #[cfg(test)]
        let force_parallel = TEST_FORCE_PARALLEL_JOB_ID.load(Ordering::Relaxed) == job.id;
        #[cfg(not(test))]
        let force_parallel = false;
        let candidate_workers = if force_parallel {
            std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4))
        } else {
            parallel_copy_workers(&files)
        };
        if candidate_workers > 1 {
            let mut target_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(files.len());
            for (_, to, _) in &files {
                *target_counts.entry(crate::util::path_key(to)).or_insert(0) += 1;
            }
            let mut marks: Vec<bool> = Vec::with_capacity(files.len());
            let mut fast_count = 0usize;
            for (from, to, size) in &files {
                if !job.proceed() {
                    return Err(tr("отменено").into());
                }
                let unique_target = target_counts.get(&crate::util::path_key(to)).copied().unwrap_or(0) == 1;
                let fast = *size <= PARALLEL_COPY_MAX_SIZE
                    && !same_path(from, to)
                    && unique_target
                    && matches!(std::fs::symlink_metadata(to), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
                marks.push(fast);
                if fast {
                    fast_count += 1;
                }
            }
            if fast_count >= PARALLEL_COPY_MIN_FILES {
                copy_workers = candidate_workers;
            }
            let mut seq_lane = Vec::new();
            for ((from, to, size), fast) in files.into_iter().zip(marks) {
                if fast && copy_workers > 0 {
                    fast_lane.push((from, to, size));
                } else {
                    seq_lane.push((from, to, size));
                }
            }
            files = seq_lane;
        }
    }
    let mut retry_seq: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    if copy_workers > 0 && !fast_lane.is_empty() {
        let next_idx = AtomicUsize::new(0);
        let abort = AtomicBool::new(false);
        let completed: Mutex<Vec<crate::history::CopiedFile>> = Mutex::new(Vec::new());
        let retry: Mutex<Vec<(PathBuf, PathBuf, u64)>> = Mutex::new(Vec::new());
        let first_err: Mutex<Option<String>> = Mutex::new(None);
        let thread_count = copy_workers.min(fast_lane.len());
        std::thread::scope(|scope| {
            for _ in 0..thread_count {
                let _ = scope.spawn(|| {
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        if abort.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= fast_lane.len() {
                            break;
                        }
                        let (from, to, size) = &fast_lane[idx];
                        if !job.proceed() {
                            abort.store(true, Ordering::Relaxed);
                            break;
                        }
                        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::fs::display_name(from);
                        match copy_file_checked(job, from, to, &mut buf, None) {
                            Ok(receipt) => {
                                // Snapshot the published file immediately while it is still
                                // freshly copied, so a later edit during the rest of the batch
                                // (or while paused) is detected by Undo and never trashed.
                                let copied = crate::history::CopiedFile::from_disk(to.clone(), receipt.sha256);
                                job.done_files.fetch_add(1, Ordering::Relaxed);
                                completed
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push(copied);
                                #[cfg(test)]
                                maybe_test_after_copy(job, to);
                                #[cfg(test)]
                                maybe_test_cancel_after_copy(job);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                retry
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push((from.clone(), to.clone(), *size));
                            }
                            Err(e) => {
                                let mut slot = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if slot.is_none() {
                                    *slot = Some(e.to_string());
                                }
                                abort.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                });
            }
        });
        // Every file that landed on disk is recorded for Undo, even when a
        // sibling failed or the cancel arrived mid-batch.
        let completed = completed.into_inner().unwrap_or_else(|e| e.into_inner());
        for copied in completed {
            done.record_copy(copied);
        }
        retry_seq = retry.into_inner().unwrap_or_else(|e| e.into_inner());
        if job.cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(err);
        }
    }
    if !retry_seq.is_empty() {
        files.extend(retry_seq);
    }
    let mut buf = vec![0u8; 1 << 20];
    for (from, mut to, size) in files {
        if !job.proceed() {
            return Err(tr("отменено").into());
        }
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = crate::fs::display_name(&from);
        let mut replace_expected: Option<FileStamp> = None;
        let mut skipped_file = false;
        let mut copied: Option<(bool, CopyReceipt)> = None;
        for attempt in 0..8 {
            if same_path(&from, &to) {
                if job.op == FileOp::Move {
                    // Already there.
                    job.done_files.fetch_add(1, Ordering::Relaxed);
                    skipped_file = true;
                    break;
                }
                // A copy onto itself makes "name (копия)".
                to = imp::unique_name(&to);
                replace_expected = None;
            } else if replace_expected.is_none()
                && let Ok(tm) = std::fs::symlink_metadata(&to)
            {
                match job.decide_between(&from, &to) {
                    Conflict::Skip => {
                        job.record_skipped(crate::fs::display_name(&from));
                        job.done_files.fetch_add(1, Ordering::Relaxed);
                        // Not to be written: the bar measures what is.
                        let _ = job.total_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| Some(t.saturating_sub(size)));
                        skipped_file = true;
                        break;
                    }
                    Conflict::Rename => {
                        to = imp::unique_name(&to);
                        replace_expected = None;
                    }
                    Conflict::Replace => {
                        replace_expected = Some(FileStamp::of(&tm));
                    }
                }
            }
            let replaced = replace_expected.is_some();
            // The error names the side and the step itself.
            match copy_file_checked(job, &from, &to, &mut buf, replace_expected.as_ref()) {
                Ok(receipt) => {
                    copied = Some((replaced, receipt));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 7 => {
                    // Target appeared or changed while `.part` was written: re-resolve conflict.
                    replace_expected = None;
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        if skipped_file {
            continue;
        }
        let Some((replaced, receipt)) = copied else {
            return Err(format!("{}: файл постоянно меняется", to.display()));
        };
        if replaced {
            done.replaced(&from, &to);
        }
        if job.op == FileOp::Move {
            // Prove BOTH source and published copy still match the exact identity
            // and contents copied before unlinking the original.
            let both_ok = source_and_copy_still_match(job, &from, &to, &receipt, &mut buf);
            if !both_ok {
                if !replaced {
                    done.record_copy(crate::history::CopiedFile::from_disk(to, receipt.sha256));
                }
                if job.cancel.load(Ordering::Relaxed) {
                    return Err(tr("отменено").into());
                }
                return Err(crate::i18n::trf(
                    "«{}» изменился во время переноса: исходник сохранён",
                    &[&crate::fs::display_name(&from)],
                ));
            }
            if let Err(e) = std::fs::remove_file(&from) {
                #[cfg(windows)]
                let removed = if let Ok(m) = std::fs::symlink_metadata(&from) {
                    let mut perms = m.permissions();
                    if perms.readonly() {
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                        let _ = std::fs::set_permissions(&from, perms);
                        if std::fs::remove_file(&from).is_ok() {
                            true
                        } else {
                            relock_if_same(&from, &m);
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                #[cfg(not(windows))]
                let removed = false;
                if !removed {
                    if !replaced {
                        done.record_copy(crate::history::CopiedFile::from_disk(to, receipt.sha256));
                    }
                    return Err(format!("{}: {e}", from.display()));
                }
            }
        }
        if !replaced {
            if job.op == FileOp::Move {
                done.record_move(from.clone(), to.clone());
            } else {
                done.record_copy(crate::history::CopiedFile::from_disk(to.clone(), receipt.sha256));
            }
        }
        job.done_files.fetch_add(1, Ordering::Relaxed);
    }
    // Cancelled at the last question: the skip it answered is no success.
    if job.cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    // A move removes only the exact source directories that entered the move plan
    // (deepest first), never touching skipped folders or newly created external dirs.
    if job.op == FileOp::Move {
        // Only recreate parents needed by reversible items. A move in another
        // root must not resurrect a folder emptied solely by replacements.
        let mut replacement_only = done.replaced_parents.clone();
        if !replacement_only.is_empty() {
            for (from, _) in done.live_moves() {
                for parent in from.ancestors().skip(1) {
                    replacement_only.remove(parent);
                }
            }
        }
        let mut pruned_src_dirs = Vec::new();
        for dir in src_dirs_to_prune.into_iter().rev() {
            if std::fs::remove_dir(&dir).is_ok() && !replacement_only.contains(&dir) {
                pruned_src_dirs.push(dir);
            }
        }
        pruned_src_dirs.reverse();
        let pruned_set: std::collections::HashSet<String> =
            pruned_src_dirs.iter().map(|p| crate::util::path_key(p)).collect();
        // Collapse a whole folder into one Move entry only when it was newly created,
        // non-colliding, and actually pruned by this job; every other moved item is
        // taken from the authoritative `done` log in O(N * depth).
        let mut collapsed_dsts: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut collapsed_srcs: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut undo_moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (src, target, existed) in &root_dirs {
            let sk = crate::util::path_key(src);
            if !existed
                && !done.replaced_parents.contains(src)
                && pruned_set.contains(&sk)
                && std::fs::symlink_metadata(src).is_err()
            {
                undo_moves.push((src.clone(), target.clone()));
                collapsed_srcs.insert(sk);
                collapsed_dsts.insert(crate::util::path_key(target));
            }
        }
        let under_any = |p: &Path, set: &std::collections::HashSet<String>| {
            !set.is_empty() && p.ancestors().any(|a| set.contains(&crate::util::path_key(a)))
        };
        for (from, to) in done.moves.iter_mut().filter_map(Option::take) {
            if under_any(&to, &collapsed_dsts) {
                continue;
            }
            undo_moves.push((from, to));
        }
        let extra_created: Vec<PathBuf> = std::mem::take(&mut done.moved_dirs)
            .into_iter()
            .filter(|d| !under_any(d, &collapsed_dsts))
            .collect();
        let extra_pruned: Vec<PathBuf> = pruned_src_dirs
            .into_iter()
            .filter(|d| !under_any(d, &collapsed_srcs))
            .collect();
        if !extra_created.is_empty() || !extra_pruned.is_empty() {
            Ok(Some(crate::history::UndoEntry::MoveMerge {
                moves: undo_moves,
                created_dirs: extra_created,
                pruned_dirs: extra_pruned,
            }))
        } else {
            Ok((!undo_moves.is_empty()).then_some(crate::history::UndoEntry::Move(undo_moves)))
        }
    } else {
        let copied_files: Vec<_> = done.copied_files.iter_mut().filter_map(Option::take).collect();
        let copied_dirs = std::mem::take(&mut done.copied_dirs);
        Ok((!copied_files.is_empty() || !copied_dirs.is_empty()).then_some(
            crate::history::UndoEntry::CopyManifest {
                files: copied_files,
                dirs: copied_dirs,
            },
        ))
    }
}

/// An error of one step, with the file it was about: reading the source,
/// writing the copy, or putting it in place of the target.
fn step_error(e: std::io::Error, step: &str, path: &Path) -> std::io::Error {
    std::io::Error::new(e.kind(), format!("{} — {step}: {e}", path.display()))
}

/// Captures file identity and version metadata to detect concurrent changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(unix)]
    mtime_ns: (i64, i64),
    #[cfg(windows)]
    created: u64,
    #[cfg(windows)]
    written: u64,
}

impl FileStamp {
    fn of(m: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt as _;
        Self {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            dev: m.dev(),
            #[cfg(unix)]
            ino: m.ino(),
            #[cfg(unix)]
            ctime: (m.ctime(), m.ctime_nsec()),
            #[cfg(unix)]
            mtime_ns: (m.mtime(), m.mtime_nsec()),
            #[cfg(windows)]
            created: m.creation_time(),
            #[cfg(windows)]
            written: m.last_write_time(),
        }
    }

    /// Checks whether `after_rename` is the same file as `self` after an atomic
    /// publish (`rename`), ignoring fields that the filesystem legitimately
    /// updates on rename: `ctime` on Unix and `creation_time` on Windows (NTFS
    /// file tunneling restores a recently deleted name's creation time).
    fn same_published_file(&self, after_rename: &Self) -> bool {
        if self.len != after_rename.len || self.modified != after_rename.modified {
            return false;
        }
        #[cfg(unix)]
        if self.dev != after_rename.dev
            || self.ino != after_rename.ino
            || self.mtime_ns != after_rename.mtime_ns
        {
            return false;
        }
        #[cfg(windows)]
        if self.written != after_rename.written {
            return false;
        }
        true
    }
}

struct CopyReceipt {
    src_stamp: Option<FileStamp>,
    dst_stamp: Option<FileStamp>,
    bytes_copied: u64,
    sha256: Option<[u8; 32]>,
}

fn verify_one_side(
    job: &Job,
    path: &Path,
    expected_stamp: Option<&FileStamp>,
    expected_bytes: u64,
    expected_hash: Option<[u8; 32]>,
    buf: &mut [u8],
) -> bool {
    use sha2::Digest as _;
    use std::io::Read as _;
    if !job.proceed() {
        return false;
    }
    let Some(stamp) = expected_stamp else {
        return false;
    };
    let Ok(now_meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !now_meta.is_file() || now_meta.len() != expected_bytes || FileStamp::of(&now_meta) != *stamp {
        return false;
    }
    if let Some(expected_hash) = expected_hash {
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        let mut hasher = sha2::Sha256::new();
        let mut total = 0u64;
        loop {
            if !job.proceed() {
                return false;
            }
            match f.read(buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    total = total.saturating_add(n as u64);
                }
                Err(_) => return false,
            }
        }
        if total != expected_bytes || hasher.finalize().as_slice() != expected_hash.as_slice() {
            return false;
        }
    }
    // Re-check path identity after the hash pass so an atomic rename-over during
    // hashing is caught before unlink.
    let Ok(after_meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    after_meta.is_file() && after_meta.len() == expected_bytes && FileStamp::of(&after_meta) == *stamp
}

/// Verifies that BOTH `from` and the published copy `to` still match the exact
/// identity and contents copied, and that the job was not cancelled, before Move unlinks `from`.
fn source_and_copy_still_match(job: &Job, from: &Path, to: &Path, receipt: &CopyReceipt, buf: &mut [u8]) -> bool {
    verify_one_side(job, from, receipt.src_stamp.as_ref(), receipt.bytes_copied, receipt.sha256, buf)
        && verify_one_side(job, to, receipt.dst_stamp.as_ref(), receipt.bytes_copied, receipt.sha256, buf)
        && job.proceed()
        && std::fs::symlink_metadata(from).ok().map(|m| FileStamp::of(&m)) == receipt.src_stamp
        && std::fs::symlink_metadata(to).ok().map(|m| FileStamp::of(&m)) == receipt.dst_stamp
}

/// Copies `from` to `to` without ever replacing an existing `to` (fails with `AlreadyExists`).
#[cfg(test)]
pub(super) fn copy_file(job: &Job, from: &Path, to: &Path, buf: &mut [u8]) -> std::io::Result<()> {
    copy_file_checked(job, from, to, buf, None).map(|_| ())
}

#[cfg(test)]
pub(super) fn copy_then_check_source_for_move_test(
    job: &Job,
    from: &Path,
    to: &Path,
    mutate_before_unlink: impl FnOnce(),
) -> bool {
    let mut buf = [0u8; 32];
    let receipt = copy_file_checked(job, from, to, &mut buf, None).expect("copy succeeded");
    mutate_before_unlink();
    source_and_copy_still_match(job, from, to, &receipt, &mut buf)
}

fn copy_file_checked(
    job: &Job,
    from: &Path,
    to: &Path,
    buf: &mut [u8],
    replace_expected: Option<&FileStamp>,
) -> std::io::Result<CopyReceipt> {
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let part = to.with_file_name(format!(".folderfox-{pid}-{seq}.part"));
    copy_file_via_checked(job, from, to, buf, part, replace_expected)
}

#[cfg(test)]
fn copy_file_via(job: &Job, from: &Path, to: &Path, buf: &mut [u8], part: PathBuf) -> std::io::Result<()> {
    copy_file_via_checked(job, from, to, buf, part, None).map(|_| ())
}

#[cfg(target_os = "linux")]
const FICLONE: libc::c_ulong = 0x4004_9409;

#[cfg(target_os = "linux")]
const COPY_FILE_RANGE_CHUNK: u64 = 8 << 20;

#[cfg(target_os = "linux")]
fn try_ficlone(input: &std::fs::File, output: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: both descriptors stay valid for the whole ioctl call.
    let rc = unsafe { libc::ioctl(output.as_raw_fd(), FICLONE as libc::Ioctl, input.as_raw_fd()) };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Copies in chunks via `std::io::copy` (which uses kernel `copy_file_range` on
/// Linux with automatic stdlib fallback on EXDEV/ENOSYS/FIFO), checking `proceed`
/// before each chunk.
#[cfg(target_os = "linux")]
fn copy_file_chunks(
    input: &std::fs::File,
    output: &std::fs::File,
    chunk: u64,
    proceed: &dyn Fn() -> bool,
    on_bytes: &mut dyn FnMut(u64),
) -> std::io::Result<()> {
    use std::io::Read as _;
    loop {
        if !proceed() {
            return Err(std::io::Error::other(tr("отменено")));
        }
        let n = std::io::copy(&mut (&*input).take(chunk), &mut &*output)?;
        if n == 0 {
            return Ok(());
        }
        on_bytes(n);
    }
}

fn copy_file_via_checked(
    job: &Job,
    from: &Path,
    to: &Path,
    buf: &mut [u8],
    part: PathBuf,
    replace_expected: Option<&FileStamp>,
) -> std::io::Result<CopyReceipt> {
    use sha2::Digest as _;
    use std::io::{Read as _, Write as _};
    let read = |e| step_error(e, tr("чтение"), from);
    let mut input = std::fs::File::open(from).map_err(read)?;
    let meta = input.metadata().ok();
    let src_stamp = meta.as_ref().map(FileStamp::of);
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    let write = |e| step_error(e, tr("запись копии"), to);
    // A name collision gives us no ownership of the existing file. Enter
    // the cleanup path only after successfully creating our own copy.
    let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&part).map_err(write)?;
    // A read-only target made writable to be replaced: its attribute comes
    // back when the replace fails and the same file is still there.
    #[cfg(windows)]
    let mut unlocked: Option<std::fs::Metadata> = None;
    let mut bytes_copied = 0u64;
    let mut hasher = Some(sha2::Sha256::new());
    // On Linux Copy SHA-256 is only an optional undo-history aid; a fast clone
    // or `copy_file_range` must not read every byte back just to hash it. Move
    // keeps the full hash + sync + verification path below unchanged.
    #[cfg(target_os = "linux")]
    if job.op == FileOp::Copy {
        hasher = None;
    }
    let mut part_stamp: Option<FileStamp> = None;
    let result = (|| -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        let mut copied_fast = false;
        #[cfg(target_os = "linux")]
        if job.op == FileOp::Copy {
            if !job.proceed() {
                return Err(std::io::Error::other(tr("отменено")));
            }
            if try_ficlone(&input, &output).is_ok() {
                let len = output
                    .metadata()
                    .map_or_else(|_| meta.as_ref().map_or(0, |m| m.len()), |m| m.len());
                bytes_copied = len;
                job.done_bytes.fetch_add(len, Ordering::Relaxed);
                copied_fast = true;
            } else {
                copy_file_chunks(
                    &input,
                    &output,
                    COPY_FILE_RANGE_CHUNK,
                    &|| job.proceed(),
                    &mut |n| {
                        bytes_copied = bytes_copied.saturating_add(n);
                        job.done_bytes.fetch_add(n, Ordering::Relaxed);
                    },
                )
                .map_err(write)?;
                copied_fast = true;
            }
        }
        #[cfg(not(target_os = "linux"))]
        let copied_fast = false;
        if !copied_fast {
            loop {
                if !job.proceed() {
                    return Err(std::io::Error::other(tr("отменено")));
                }
                let n = input.read(buf).map_err(read)?;
                if n == 0 {
                    break;
                }
                if let Some(h) = hasher.as_mut() {
                    h.update(&buf[..n]);
                }
                output.write_all(&buf[..n]).map_err(write)?;
                bytes_copied = bytes_copied.saturating_add(n as u64);
                job.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        if let Some(t) = modified {
            let _ = output.set_modified(t);
        }
        // Cross-device Move unlinks the source right after copy returns: flush to
        // durable storage before deleting the original.
        if job.op == FileOp::Move {
            output.sync_all().map_err(write)?;
        }
        drop(output);
        if let Some(m) = &meta {
            let _ = std::fs::set_permissions(&part, m.permissions());
        }
        // Capture the exact identity of our `.part` file BEFORE publishing it so
        // post-publish verification proves `to` is still our file (not swapped).
        part_stamp = std::fs::symlink_metadata(&part).ok().map(|m| FileStamp::of(&m));
        if let Some(expected) = replace_expected {
            // Explicit Replace: verify target still matches the version the user agreed to replace.
            match std::fs::symlink_metadata(to) {
                Ok(tm) => {
                    if FileStamp::of(&tm) != *expected {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            tr("целевой файл изменился во время копирования"),
                        ));
                    }
                    #[cfg(windows)]
                    {
                        let mut perms = tm.permissions();
                        if perms.readonly() {
                            #[allow(clippy::permissions_set_readonly_false)]
                            perms.set_readonly(false);
                            if std::fs::set_permissions(to, perms).is_ok() {
                                unlocked = Some(tm);
                            }
                        }
                    }
                    std::fs::rename(&part, to).map_err(|e| {
                        step_error(e, tr("замена (прежний файл сохранён)"), to)
                    })?;
                    // Invalidate history immediately on replace (before sync_parent_dir can fail).
                    crate::history::invalidate_replaced(std::slice::from_ref(&to.to_path_buf()));
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    folderfox_core::fsmove::rename_no_replace(&part, to).map_err(|e| {
                        step_error(e, tr("сохранение под своим именем"), to)
                    })
                }
                Err(e) => Err(step_error(e, tr("замена (прежний файл сохранён)"), to)),
            }
        } else {
            // Default: atomic publish without replacing a target that appeared meanwhile.
            folderfox_core::fsmove::rename_no_replace(&part, to).map_err(|e| {
                step_error(e, tr("сохранение под своим именем"), to)
            })
        }
    })();
    if let Err(e) = result {
        #[cfg(windows)]
        if let Some(old) = unlocked {
            relock_if_same(to, &old);
        }
        // The copy took the source's attributes: Windows refuses to delete a
        // read-only file.
        #[cfg(windows)]
        set_writable(&part);
        // A caller retries after AlreadyExists by copying the file again, so a
        // discarded partial attempt must not keep counting toward progress.
        if e.kind() == std::io::ErrorKind::AlreadyExists && bytes_copied > 0 {
            let _ = job.done_bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |done| {
                Some(done.saturating_sub(bytes_copied))
            });
        }
        // Said when the partial copy could not be removed either.
        if std::fs::remove_file(&part).is_err() && std::fs::symlink_metadata(&part).is_ok() {
            return Err(std::io::Error::new(e.kind(), format!("{e}; {} {}", tr("неполная копия осталась:"), part.display())));
        }
        return Err(e);
    }
    // Cross-device Move unlinks the source right after `copy_file` returns:
    // sync the destination directory entry before the caller removes the original.
    #[cfg(unix)]
    if job.op == FileOp::Move
        && let Some(parent) = to.parent()
    {
        super::mv::sync_parent_dir(parent).map_err(|e| step_error(e, tr("сохранение под своим именем"), parent))?;
    }
    let dst_stamp = std::fs::symlink_metadata(to).ok().map(|m| FileStamp::of(&m)).filter(|post| {
        part_stamp.as_ref().is_none_or(|pre| pre.same_published_file(post))
    });
    let sha256 = hasher.map(|h| {
        let mut out = [0u8; 32];
        out.copy_from_slice(&h.finalize());
        out
    });
    Ok(CopyReceipt { src_stamp, dst_stamp, bytes_copied, sha256 })
}

/// Clears the read-only attribute of `path`, if any.
#[cfg(windows)]
fn set_writable(path: &Path) {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        let mut perms = m.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Sets the read-only attribute back on `path` when it is still the file
/// `old` described (same creation time, write time and size): another file
/// put there meanwhile keeps its own attributes.
#[cfg(windows)]
fn relock_if_same(path: &Path, old: &std::fs::Metadata) {
    use std::os::windows::fs::MetadataExt as _;
    let Ok(now) = std::fs::symlink_metadata(path) else { return };
    let same = now.creation_time() == old.creation_time()
        && now.last_write_time() == old.last_write_time()
        && now.file_size() == old.file_size();
    if same && !now.permissions().readonly() {
        let mut perms = now.permissions();
        perms.set_readonly(true);
        let _ = std::fs::set_permissions(path, perms);
    }
}



#[cfg(test)]
mod archive_job_tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-arcjob-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn totals(job: &Job) -> (u64, u64, u64, u64) {
        (
            job.done_bytes.load(Ordering::Relaxed),
            job.total_bytes.load(Ordering::Relaxed),
            job.done_files.load(Ordering::Relaxed),
            job.total_files.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn copy_out_of_archive_reports_progress() {
        let dir = scratch("out");
        let zip = dir.join("a.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("d/one.txt", b"hello"), ("d/two.txt", b"123"), ("x.txt", b"zz")])
            .unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let src = vec![zip.join("d")];
        let job = new_job(FileOp::Copy, &src, out.clone());
        run_archive_job(&job, &src, &out).unwrap();
        assert_eq!(totals(&job), (8, 8, 2, 2));
        assert_eq!(std::fs::read_to_string(out.join("d/two.txt")).unwrap(), "123");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_into_archive_reports_progress_and_cancels() {
        let dir = scratch("in");
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "AAAA").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "BB").unwrap();
        let src = vec![dir.join("src/a.txt"), dir.join("src/sub")];
        for name in ["t.zip", "t.tar.gz"] {
            let arc = dir.join(name);
            if name == "t.zip" {
                folderfox_archive::zip_arc::write_memory_entries(&arc, &[("keep.txt", b"k")]).unwrap();
            } else {
                folderfox_archive::tar_arc::write_tar_gz_file(&arc, "keep.txt", &dir.join("src/a.txt")).unwrap();
            }
            let dest = arc.join("in");
            // Cancelled before it starts: the archive is left as it was.
            let job = new_job(FileOp::Copy, &src, dest.clone());
            job.request_cancel();
            let err = run_archive_job(&job, &src, &dest).unwrap_err();
            assert!(folderfox_archive::is_cancelled(&err), "{name}: {err}");
            assert!(crate::fs::archive::list(&arc, "").unwrap().iter().all(|e| e.name == "keep.txt"), "{name}");

            let job = new_job(FileOp::Copy, &src, dest.clone());
            run_archive_job(&job, &src, &dest).unwrap();
            assert_eq!(totals(&job), (6, 6, 2, 2), "{name}");
            let names: Vec<String> =
                crate::fs::archive::list(&arc, "in").unwrap().into_iter().map(|e| e.name).collect();
            assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub".to_string()), "{name}: {names:?}");
            assert!(crate::fs::archive::list(&arc, "in/sub").unwrap().iter().any(|e| e.name == "b.txt"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_into_7z_adds_and_counts_new_files() {
        let dir = scratch("in7z");
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "AAAA").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "BB").unwrap();
        std::fs::write(dir.join("keep.txt"), "k").unwrap();
        let arc = dir.join("t.7z");
        crate::fs::archive::create(&arc, &[dir.join("keep.txt")], crate::fs::archive::Level::Fast).unwrap();
        let src = vec![dir.join("src/a.txt"), dir.join("src/sub")];
        let dest = arc.join("in");
        let job = new_job(FileOp::Copy, &src, dest.clone());
        run_archive_job(&job, &src, &dest).unwrap();
        assert_eq!(totals(&job), (6, 6, 2, 2));
        let names: Vec<String> =
            crate::fs::archive::list(&arc, "in").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub".to_string()), "{names:?}");
        assert!(crate::fs::archive::list(&arc, "in/sub").unwrap().iter().any(|e| e.name == "b.txt"));
        assert!(crate::fs::archive::list(&arc, "").unwrap().iter().any(|e| e.name == "keep.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_to_archive_counts_both_phases() {
        let dir = scratch("both");
        let from = dir.join("from.zip");
        folderfox_archive::zip_arc::write_memory_entries(&from, &[("f/x.txt", b"12345")]).unwrap();
        let to = dir.join("to.zip");
        folderfox_archive::zip_arc::write_memory_entries(&to, &[("keep.txt", b"k")]).unwrap();
        let src = vec![from.join("f")];
        let dest = to.join("");
        let job = new_job(FileOp::Copy, &src, dest.clone());
        run_archive_job(&job, &src, &to).unwrap();
        // Unpacked (5) and written (5).
        assert_eq!(totals(&job), (10, 10, 2, 2));
        assert!(crate::fs::archive::list(&to, "").unwrap().iter().any(|e| e.name == "f"));
        let _ = (dest, std::fs::remove_dir_all(&dir));
    }

    fn archive_with_readme(dir: &Path, name: &str) -> PathBuf {
        let zip = dir.join(name);
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("readme.txt", b"old")]).unwrap();
        zip
    }

    fn readme_source(dir: &Path) -> PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("readme.txt");
        std::fs::write(&file, b"new").unwrap();
        file
    }

    fn archive_contents(zip: &Path, name: &str) -> Vec<u8> {
        let out = zip.with_file_name(format!("out-{}", name.replace(['(', ')', ' '], "_")));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        let got = crate::fs::archive::extract(zip, name, &out).unwrap();
        let data = std::fs::read(&got).unwrap();
        let _ = std::fs::remove_dir_all(&out);
        data
    }

    #[test]
    fn archive_paste_conflict_skip_keeps_archive_untouched() {
        let dir = scratch("paste-skip");
        let src = readme_source(&dir);
        let zip = archive_with_readme(&dir, "skip.zip");
        let before = std::fs::read(&zip).unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Skip);
        run_archive_job(&job, std::slice::from_ref(&src), &zip).unwrap();
        assert_eq!(std::fs::read(&zip).unwrap(), before, "skipped paste must not rewrite the archive");
        assert_eq!(job.skipped_count.load(Ordering::Relaxed), 1);
        let skipped = job.skipped_names.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(skipped, vec!["readme.txt".to_string()]);
        assert_eq!(archive_contents(&zip, "readme.txt"), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_paste_conflict_replace_updates_single_entry() {
        let dir = scratch("paste-replace");
        let src = readme_source(&dir);
        let zip = archive_with_readme(&dir, "replace.zip");
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
        run_archive_job(&job, std::slice::from_ref(&src), &zip).unwrap();
        assert_eq!(job.skipped_count.load(Ordering::Relaxed), 0);
        let names: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert_eq!(names.iter().filter(|n| *n == "readme.txt").count(), 1, "no duplicate zip entries: {names:?}");
        assert_eq!(archive_contents(&zip, "readme.txt"), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_paste_conflict_rename_keeps_both() {
        let dir = scratch("paste-rename");
        let src = readme_source(&dir);
        let zip = archive_with_readme(&dir, "rename.zip");
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Rename);
        run_archive_job(&job, std::slice::from_ref(&src), &zip).unwrap();
        assert_eq!(job.skipped_count.load(Ordering::Relaxed), 0);
        let names: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert!(names.contains(&"readme.txt".to_string()), "{names:?}");
        assert!(names.contains(&"readme (2).txt".to_string()), "{names:?}");
        assert_eq!(archive_contents(&zip, "readme.txt"), b"old");
        assert_eq!(archive_contents(&zip, "readme (2).txt"), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_paste_replace_preserves_case_distinct_siblings() {
        let dir = scratch("paste-case");
        let zip = dir.join("case.zip");
        folderfox_archive::zip_arc::write_memory_entries(
            &zip,
            &[("Readme.txt", b"old-mixed"), ("README.txt", b"keep-upper")],
        )
        .unwrap();
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let incoming = src_dir.join("Readme.txt");
        std::fs::write(&incoming, b"new-mixed").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&incoming), zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
        run_archive_job(&job, std::slice::from_ref(&incoming), &zip).unwrap();
        let names: Vec<String> =
            folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert!(names.contains(&"Readme.txt".to_string()), "{names:?}");
        assert!(names.contains(&"README.txt".to_string()), "{names:?}");
        assert_eq!(archive_contents(&zip, "Readme.txt"), b"new-mixed");
        assert_eq!(archive_contents(&zip, "README.txt"), b"keep-upper");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn archive_paste_replace_skipped_symlink_keeps_existing_entry() {
        let dir = scratch("paste-symlink");
        let zip = archive_with_readme(&dir, "symlink.zip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let target = dir.join("secret.txt");
        std::fs::write(&target, b"secret").unwrap();
        let link = src_dir.join("readme.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let normal = src_dir.join("extra.txt");
        std::fs::write(&normal, b"extra").unwrap();
        let sources = vec![link, normal];
        let job = new_job(FileOp::Copy, &sources, zip.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Replace);
        run_archive_job(&job, &sources, &zip).unwrap();
        assert_eq!(archive_contents(&zip, "readme.txt"), b"old", "skipped symlink must never delete existing member");
        assert_eq!(archive_contents(&zip, "extra.txt"), b"extra");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn job_source_and_destination_labels_format_compactly() {
        let dir = scratch("labels");
        let src_a = dir.join("Downloads");
        let src_b = dir.join("Other");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        let dest = dir.join("Backups");
        std::fs::create_dir_all(&dest).unwrap();
        let one = src_a.join("file.txt");
        let two = src_a.join("second.txt");
        let three = src_b.join("third.txt");

        let single = new_job(FileOp::Copy, std::slice::from_ref(&one), dest.clone());
        assert_eq!(single.source_label, "file.txt");
        assert_eq!(single.dest_label, "Backups");

        let same_parent = new_job(FileOp::Copy, &[one.clone(), two.clone()], dest.clone());
        assert_eq!(same_parent.source_label, "Downloads (2)");
        assert_eq!(same_parent.dest_label, "Backups");

        let mixed = new_job(FileOp::Copy, &[one.clone(), three.clone()], dest.clone());
        assert_eq!(mixed.source_label, crate::i18n::trf("{} эл.", &[&2]));
        assert_eq!(mixed.dest_label, "Backups");

        let delete = new_job(FileOp::DeletePermanently, &[one, two], dest);
        assert_eq!(delete.source_label, "Downloads (2)");
        assert_eq!(delete.dest_label, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn totals_double_for_archive_sources() {
        let dir = scratch("tot");
        std::fs::write(dir.join("a.txt"), "abc").unwrap();
        let zip = dir.join("a.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("q.txt", b"12")]).unwrap();
        let sources = vec![dir.join("a.txt"), zip.join("q.txt")];
        let split: Vec<_> = sources.iter().map(|s| crate::fs::archive::split(s).filter(|(_, i)| !i.is_empty())).collect();
        assert!(split[0].is_none() && split[1].is_some());
        assert_eq!(archive_into_totals(&sources, &split), (3 + 2 * 2, 1 + 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn move_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-mv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("out")).unwrap();
        dir
    }

    fn inner_names(arc: &Path) -> Vec<String> {
        folderfox_archive::zip_arc::list(arc).unwrap().into_iter().filter(|i| !i.is_dir).map(|i| i.path).collect()
    }

    #[test]
    fn taking_files_out_never_changes_the_archive() {
        let dir = move_dir("tar");
        let tgz = dir.join("m.tar.gz");
        folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &[("a.txt", b"aaa"), ("d/b.txt", b"bbb"), ("k.txt", b"k")]).unwrap();
        let before = std::fs::read(&tgz).unwrap();
        let out = dir.join("out");
        for op in [FileOp::Copy, FileOp::Move] {
            let moved = [tgz.join("a.txt"), tgz.join("d")];
            let job = new_job(op, &moved, out.join(format!("{op:?}")));
            archive_out(&job, &moved, &out.join(format!("{op:?}"))).unwrap();
            assert_eq!(std::fs::read_to_string(out.join(format!("{op:?}/d/b.txt"))).unwrap(), "bbb");
            assert_eq!(job.total_bytes.load(Ordering::Relaxed), 6);
            assert_eq!(job.total_files.load(Ordering::Relaxed), 2);
        }
        assert_eq!(std::fs::read(&tgz).unwrap(), before, "the archive is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_copy_out_keeps_the_archive_and_delete_inside_works() {
        let dir = move_dir("cancel");
        let zip_path = dir.join("c.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("a.txt", b"a"), ("b.txt", b"b")]).unwrap();
        let out = dir.join("out");
        let sources = [zip_path.join("a.txt")];
        let job = new_job(FileOp::Move, &sources, out.clone());
        job.cancel.store(true, Ordering::Relaxed);
        assert!(archive_out(&job, &sources, &out).is_err());
        assert_eq!(inner_names(&zip_path), ["a.txt", "b.txt"]);
        let job = new_job(FileOp::DeletePermanently, &sources, zip_path.clone());
        archive_delete(&job, &sources).unwrap();
        assert_eq!(inner_names(&zip_path), ["b.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod task_job_tests {
    use super::*;
    use core::prelude::v1::test;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-taskjob-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn tree(root: &Path) {
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/1"), "1").unwrap();
        std::fs::write(root.join("a/2"), "22").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
    }

    #[test]
    fn permanent_delete_job_reports_files() {
        let dir = scratch("del");
        tree(&dir.join("t"));
        let src = vec![dir.join("t")];
        let job = new_job(FileOp::DeletePermanently, &src, dir.clone());
        super::super::imp::delete_job(&job, FileOp::DeletePermanently, &src).unwrap();
        // t, t/a, t/a/1, t/a/2, t/b.txt
        assert_eq!(job.total_files.load(Ordering::Relaxed), 5);
        assert_eq!(job.done_files.load(Ordering::Relaxed), 5);
        assert!(!dir.join("t").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_delete_job_keeps_files() {
        let dir = scratch("cancel");
        tree(&dir.join("t"));
        let src = vec![dir.join("t")];
        let job = new_job(FileOp::DeletePermanently, &src, dir.clone());
        job.request_cancel();
        assert!(super::super::imp::delete_job(&job, FileOp::DeletePermanently, &src).is_err());
        assert!(dir.join("t/a/2").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_job_runs_and_reports_errors() {
        let ok = futures::executor::block_on(run_task_job(JobKind::Delete, FileOp::Recycle, PathBuf::new(), |job| {
            job.total_files.store(1, Ordering::Relaxed);
            Ok(())
        }));
        assert_eq!(ok, Ok(Ok(())));
        let bad = futures::executor::block_on(run_task_job(JobKind::Delete, FileOp::Recycle, PathBuf::new(), |_| {
            Err("boom".into())
        }));
        assert_eq!(bad, Ok(Err("boom".to_string())));
    }

    #[test]
    fn cross_device_move_copies_with_progress_and_removes_source() {
        let dir = scratch("mv");
        tree(&dir.join("src"));
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options().write(true).open(dir.join("src/a/2")).unwrap().set_modified(old).unwrap();
        let job = new_job(FileOp::Move, &[], dir.clone());
        crate::linux_ext::move_across_devices(&dir.join("src"), &dir.join("dst"), &job).unwrap();
        assert_eq!(std::fs::metadata(dir.join("dst/a/2")).unwrap().modified().unwrap(), old);
        assert_eq!(job.total_bytes.load(Ordering::Relaxed), 4);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 4);
        assert_eq!(job.done_files.load(Ordering::Relaxed), 3);
        assert_eq!(std::fs::read_to_string(dir.join("dst/a/2")).unwrap(), "22");
        assert!(!dir.join("src").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn pipes_are_left_out_of_a_copy_and_told() {
        let dir = scratch("fifo");
        tree(&dir.join("src"));
        let pipe = dir.join("src/pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let sources = [dir.join("src")];
        let job = new_job(FileOp::Copy, &sources, dir.join("out"));
        let told = run_job(&job, &sources, &dir.join("out")).unwrap_err();
        assert!(told.contains("pipe"), "{told}");
        assert_eq!(std::fs::read_to_string(dir.join("out/src/a/2")).unwrap(), "22");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_cross_device_move_keeps_source() {
        let dir = scratch("mvc");
        tree(&dir.join("src"));
        let job = new_job(FileOp::Move, &[], dir.clone());
        job.request_cancel();
        assert!(crate::linux_ext::move_across_devices(&dir.join("src"), &dir.join("dst"), &job).is_err());
        assert!(dir.join("src/a/2").exists());
        assert!(!dir.join("dst").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn cross_device_move_does_not_follow_symlink_at_target() {
        let dir = scratch("mvlink");
        tree(&dir.join("src"));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let dst = dir.join("dst");
        std::os::unix::fs::symlink(&victim, &dst).unwrap();
        let job = new_job(FileOp::Move, &[], dir.clone());
        crate::linux_ext::move_across_devices(&dir.join("src"), &dst, &job).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep", "victim was overwritten");
        assert!(std::fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(dir.join("dst (2)/a/2")).unwrap(), "22");
        assert!(!dir.join("src").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod parallel_copy_tests {
    use super::*;
    use core::prelude::v1::test;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "folderfox-parcopy-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_small_batch(dir: &Path, prefix: &str, count: usize) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for i in 0..count {
            let path = dir.join(format!("{prefix}{i:02}.txt"));
            let data = format!("{prefix}-{i:02}-{}", "x".repeat((i * 13) % 97)).into_bytes();
            std::fs::write(&path, &data).unwrap();
            out.push((path, data));
        }
        out
    }

    #[test]
    fn parse_rotational_sysfs_handles_expected_values() {
        assert!(parse_rotational_sysfs("1\n"));
        assert!(parse_rotational_sysfs(" 1 "));
        assert!(!parse_rotational_sysfs("0\n"));
        assert!(!parse_rotational_sysfs(""));
        assert!(!parse_rotational_sysfs("abc"));
    }

    #[test]
    fn parallel_copy_workers_stays_sequential_for_small_batches() {
        let small: Vec<(PathBuf, PathBuf, u64)> = (0..PARALLEL_COPY_MIN_FILES - 1)
            .map(|i| {
                (
                    PathBuf::from(format!("/tmp/ff-par-src-{i}")),
                    PathBuf::from(format!("/tmp/ff-par-dst-{i}")),
                    16,
                )
            })
            .collect();
        assert_eq!(parallel_copy_workers(&small), 1);
        assert_eq!(parallel_copy_workers(&[]), 1);
    }

    #[test]
    fn small_batch_copies_are_parallel_and_undoable() {
        let d = scratch("batch24");
        let src = d.join("src");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let batch = write_small_batch(&src, "f", 24);
        let sources: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
        let expected_bytes: u64 = batch.iter().map(|(_, data)| data.len() as u64).sum();
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        let mut done = Done::default();
        let entry = run_job_undo_into(&job, &sources, &dest, &mut done).unwrap();
        assert_eq!(job.done_files.load(Ordering::Relaxed), 24);
        assert_eq!(job.total_files.load(Ordering::Relaxed), 24);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), expected_bytes);
        for (src_path, data) in &batch {
            let dst = dest.join(src_path.file_name().unwrap());
            assert_eq!(&std::fs::read(&dst).unwrap(), data);
        }
        match entry {
            Some(crate::history::UndoEntry::CopyManifest { files, .. }) => assert_eq!(files.len(), 24),
            _ => panic!("expected a CopyManifest with every copied file"),
        }
        let leftovers: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mixed_batch_handles_conflicts_and_duplicate_targets_sequentially() {
        let d = scratch("mixed");
        let src_a = d.join("a");
        let src_b = d.join("b");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let mut sources = Vec::new();
        let mut expected_contents = Vec::new();
        for i in 0..12 {
            let p = src_a.join(format!("new{i:02}.txt"));
            let data = format!("new-{i:02}");
            std::fs::write(&p, &data).unwrap();
            sources.push(p);
            expected_contents.push(data);
        }
        std::fs::write(dest.join("conflict.txt"), "old").unwrap();
        let conflict_src = src_a.join("conflict.txt");
        std::fs::write(&conflict_src, "new-conflict").unwrap();
        sources.push(conflict_src);
        expected_contents.push("new-conflict".into());
        let dup_a = src_a.join("dup.txt");
        let dup_b = src_b.join("dup.txt");
        std::fs::write(&dup_a, "from-a").unwrap();
        std::fs::write(&dup_b, "from-b").unwrap();
        sources.push(dup_a);
        sources.push(dup_b);
        expected_contents.push("from-a".into());
        expected_contents.push("from-b".into());
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        *job.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Conflict::Rename);
        let mut done = Done::default();
        run_job_undo_into(&job, &sources, &dest, &mut done).unwrap();
        assert_eq!(job.done_files.load(Ordering::Relaxed), 15);
        assert_eq!(job.total_files.load(Ordering::Relaxed), 15);
        assert_eq!(std::fs::read_to_string(dest.join("conflict.txt")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(dest.join("dup.txt")).unwrap(), "from-a");
        let mut actual: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file())
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        expected_contents.push("old".into());
        actual.sort();
        expected_contents.sort();
        assert_eq!(actual, expected_contents);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_mid_batch_stops_cleanly_and_records_published_copies() {
        let _hook_lock = TEST_PARALLEL_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = scratch("cancel");
        let src = d.join("src");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let batch = write_small_batch(&src, "c", 64);
        let sources: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        TEST_FORCE_PARALLEL_JOB_ID.store(job.id, Ordering::Relaxed);
        TEST_CANCEL_JOB_ID.store(job.id, Ordering::Relaxed);
        TEST_CANCEL_REMAINING.store(2, Ordering::Relaxed);
        let mut done = Done::default();
        let result = run_job_undo_into(&job, &sources, &dest, &mut done);
        TEST_FORCE_PARALLEL_JOB_ID.store(0, Ordering::Relaxed);
        TEST_CANCEL_JOB_ID.store(0, Ordering::Relaxed);
        TEST_CANCEL_REMAINING.store(0, Ordering::Relaxed);
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("expected cancellation"),
        };
        assert_eq!(err, tr("отменено"));
        let copied: Vec<_> = done.copied_files.iter().flatten().cloned().collect();
        assert!(copied.len() >= 2, "expected published copies, got {}", copied.len());
        assert!(copied.len() < 64, "cancel must stop before the whole batch, got {}", copied.len());
        for cf in &copied {
            let name = cf.path.file_name().unwrap().to_string_lossy().into_owned();
            let idx: usize = name.strip_prefix('c').unwrap().strip_suffix(".txt").unwrap().parse().unwrap();
            let (_, data) = &batch[idx];
            assert_eq!(&std::fs::read(&cf.path).unwrap(), data, "{}", cf.path.display());
        }
        let entries: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), copied.len(), "only published files should remain: {entries:?}");
        assert!(entries.iter().all(|n| !n.ends_with(".part")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parallel_copy_snapshots_undo_metadata_immediately_after_each_file() {
        let _hook_lock = TEST_PARALLEL_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = scratch("undo-snapshot");
        let src = d.join("src");
        let dest = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let batch = write_small_batch(&src, "u", 24);
        let sources: Vec<PathBuf> = batch.iter().map(|(p, _)| p.clone()).collect();
        let job = new_job(FileOp::Copy, &sources, dest.clone());
        TEST_FORCE_PARALLEL_JOB_ID.store(job.id, Ordering::Relaxed);
        let mutated_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let mutated_clone = mutated_path.clone();
        *TEST_AFTER_COPY.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            job.id,
            Box::new(move |copied_to: &Path| {
                let mut slot = mutated_clone.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    // Simulate the user editing a copied file before the rest of
                    // the parallel batch finishes.
                    std::fs::write(copied_to, b"user-edited-after-copy-extra-payload").unwrap();
                    *slot = Some(copied_to.to_path_buf());
                }
            }),
        ));
        let mut done = Done::default();
        let entry = run_job_undo_into(&job, &sources, &dest, &mut done).unwrap();
        TEST_FORCE_PARALLEL_JOB_ID.store(0, Ordering::Relaxed);
        *TEST_AFTER_COPY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mutated = mutated_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("hook must have mutated one file mid-batch");
        let files = match entry {
            Some(crate::history::UndoEntry::CopyManifest { files, .. }) => files,
            _ => panic!("expected CopyManifest"),
        };
        assert_eq!(files.len(), 24);
        let edited_cf = files.iter().find(|f| f.path == mutated).expect("mutated file in manifest");
        assert!(
            !edited_cf.unchanged_on_disk(),
            "Undo must detect a file modified mid-batch instead of trashing it"
        );
        let untouched_ok = files.iter().filter(|f| f.path != mutated).all(|f| f.unchanged_on_disk());
        assert!(untouched_ok, "untouched siblings must still be eligible for Undo");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod elapsed_tests {
    use super::*;

    #[test]
    fn formats_elapsed_as_ms_seconds_and_minutes() {
        assert_eq!(format_elapsed(Duration::from_millis(0)), "0 мс");
        assert_eq!(format_elapsed(Duration::from_millis(999)), "999 мс");
        assert_eq!(format_elapsed(Duration::from_millis(1000)), "1.0 с");
        assert_eq!(format_elapsed(Duration::from_millis(1540)), "1.5 с");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59.0 с");
        assert_eq!(format_elapsed(Duration::from_secs(60)), "1 м 0 с");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "2 м 5 с");
    }
}

/// A same-disk move renames without counting bytes: after a cancel the
/// counters cannot tell "nothing changed", which is why the ops center says
/// only "cancelled" when no bytes were counted.
#[cfg(test)]
mod review_803187e {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn cancelled_batch_can_have_a_completed_move_and_zero_bytes() {
        let d = std::env::temp_dir().join(format!("ff-batch-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let dest = d.join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let files = [d.join("a.txt"), d.join("b.txt")];
        std::fs::write(&files[0], b"moved").unwrap();
        std::fs::write(&files[1], b"source").unwrap();
        std::fs::write(dest.join("b.txt"), b"existing").unwrap();
        let job = new_job(FileOp::Move, &files, dest.clone());
        let mut done = Done::default();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| run_job_undo_into(&job, &files, &dest, &mut done));
            let started = Instant::now();
            let mut asked = false;
            while started.elapsed() < Duration::from_secs(8) {
                if job.asking.lock().unwrap().is_some() {
                    asked = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            job.request_cancel();
            let err = worker.join().unwrap().err().unwrap();
            assert!(asked);
            assert_eq!(err, tr("отменено"));
        });
        assert!(!files[0].exists());
        assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"moved");
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"source");
        assert_eq!(std::fs::read(dest.join("b.txt")).unwrap(), b"existing");
        let bytes = job.done_bytes.load(Ordering::Relaxed);
        assert_eq!(done.live_moves().count(), 1);
        assert_eq!(bytes, 0);
        std::fs::remove_dir_all(d).unwrap();
    }
}

/// A replace Windows refuses (the target is open without delete sharing)
/// leaves the target as it was, read-only included, and no partial copy.
#[cfg(test)]
mod copy_collision_tests {
    use super::*;

    #[test]
    fn existing_partial_copy_is_never_cleaned_up() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-part-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let (from, to, part) = (d.join("from"), d.join("to"), d.join("taken.part"));
        std::fs::write(&from, b"source").unwrap();
        std::fs::write(&to, b"original").unwrap();
        std::fs::write(&part, b"previous").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&from), d.clone());
        let mut perms = std::fs::metadata(&part).unwrap().permissions();
        for readonly in [false, true] {
            if readonly {
                perms.set_readonly(true);
                std::fs::set_permissions(&part, perms.clone()).unwrap();
            }
            let err = copy_file_via(&job, &from, &to, &mut [0; 32], part.clone()).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&part).unwrap(), b"previous");
            assert_eq!(std::fs::metadata(&part).unwrap().permissions().readonly(), readonly);
            assert_eq!(std::fs::read(&to).unwrap(), b"original");
        }
        #[cfg(windows)]
        set_writable(&part);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn retry_after_already_exists_does_not_count_bytes_twice() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ff-retry-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let from = d.join("from.bin");
        let to = d.join("to.bin");
        std::fs::write(&from, b"12345").unwrap();
        std::fs::write(&to, b"old").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&from), d.clone());
        job.total_bytes.store(5, Ordering::Relaxed);
        let mut buf = [0u8; 32];
        // First tries hit an existing target and must roll the attempt's bytes back.
        let err = copy_file_checked(&job, &from, &to, &mut buf, None).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 0, "failed attempt must not count");
        // The retry copies to a free name and counts exactly the file's bytes once.
        let retry = d.join("to (2).bin");
        copy_file_checked(&job, &from, &retry, &mut buf, None).unwrap();
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 5);
        assert_eq!(std::fs::read(&retry).unwrap(), b"12345");
        std::fs::remove_dir_all(d).unwrap();
    }
}

#[cfg(all(test, windows))]
mod locked_replace_tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    fn read_only(path: &Path) {
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn refused_replace_keeps_target_and_leaves_no_part() {
        let d = std::env::temp_dir().join(format!("ff-locked-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&d).unwrap();
        let (from, to) = (d.join("new.txt"), d.join("old.txt"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        read_only(&from);
        read_only(&to);
        // FILE_SHARE_READ | FILE_SHARE_WRITE: no FILE_SHARE_DELETE.
        let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(&to).unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&from), d.clone());
        let mut buf = vec![0u8; 64 * 1024];
        let result = copy_file(&job, &from, &to, &mut buf);
        drop(held);
        let kept = std::fs::read(&to).unwrap();
        let still_ro = std::fs::metadata(&to).unwrap().permissions().readonly();
        let names: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        for p in [&from, &to] {
            set_writable(p);
        }
        let _ = std::fs::remove_dir_all(&d);
        assert!(result.is_err());
        assert_eq!(kept, b"old");
        assert!(still_ro, "target must stay read-only");
        assert_eq!(names.len(), 2, "{names:?}");
    }
}

#[cfg(all(test, unix))]
mod symlink_dest_tests {
    use super::*;

    #[test]
    fn copy_folder_into_symlinked_destination() {
        let d = std::env::temp_dir().join(format!(
            "folderfox-symlink-dest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let real = d.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = d.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let src = d.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "A").unwrap();
        std::fs::write(src.join("sub/b.txt"), "B").unwrap();
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), link.clone());
        run_job(&job, std::slice::from_ref(&src), &link).unwrap();
        assert_eq!(std::fs::read_to_string(real.join("src/sub/b.txt")).unwrap(), "B");

        // A symlink inside the destination is still refused.
        let outside = d.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, real.join("inner")).unwrap();
        let mut created = Vec::new();
        let err = ensure_dir_no_symlink(&link, &link.join("inner/nested"), &mut created).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!outside.join("nested").exists());
        // Direct nested creation through the symlinked destination itself works.
        ensure_dir_no_symlink(&link, &link.join("fresh/deep"), &mut created).unwrap();
        assert!(real.join("fresh/deep").is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finish_guard_records_error_on_panic() {
        let job = Arc::new(new_job(FileOp::Copy, &[], PathBuf::from(".")));
        let j = job.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = FinishGuard(j);
            panic!("boom");
        }));
        assert!(res.is_err());
        assert!(job.finished.load(Ordering::Relaxed));
        assert!(
            job.error.lock().unwrap().is_some(),
            "a panicking job must record an error instead of looking like success"
        );
    }

    #[test]
    fn activity_guard_tracks_background_writes() {
        let before = ACTIVE_BACKGROUND.load(Ordering::Acquire);
        {
            let _g = acquire_activity();
            assert!(has_background_activity());
            assert_eq!(ACTIVE_BACKGROUND.load(Ordering::Acquire), before + 1);
        }
        assert_eq!(ACTIVE_BACKGROUND.load(Ordering::Acquire), before);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_copy_fast_tests {
    use super::*;
    use core::prelude::v1::test;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-linuxcopy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_file_chunks_copies_in_multiple_chunks() {
        let dir = scratch("chunks");
        let src = dir.join("src.bin");
        let dst = dir.join("dst.bin");
        let data: Vec<u8> = (0..(64 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let input = std::fs::File::open(&src).unwrap();
        let output = std::fs::OpenOptions::new().write(true).create_new(true).open(&dst).unwrap();
        let mut chunks = 0u64;
        let mut copied = 0u64;
        let res = copy_file_chunks(&input, &output, 4096, &|| true, &mut |n| {
            chunks += 1;
            copied += n;
        });
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(copied, data.len() as u64);
        assert!(chunks > 1, "expected chunked copy, got {chunks} call(s)");
        drop((input, output));
        assert_eq!(std::fs::read(&dst).unwrap(), data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_file_chunks_stops_between_chunks_on_cancel() {
        let dir = scratch("cancel");
        let src = dir.join("src.bin");
        let dst = dir.join("dst.bin");
        let data: Vec<u8> = (0..(32 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let input = std::fs::File::open(&src).unwrap();
        let output = std::fs::OpenOptions::new().write(true).create_new(true).open(&dst).unwrap();
        let checks = std::cell::Cell::new(0);
        let proceed = || {
            let n = checks.get() + 1;
            checks.set(n);
            n <= 2
        };
        let mut copied = 0u64;
        let res = copy_file_chunks(&input, &output, 1024, &proceed, &mut |n| copied += n);
        assert!(res.is_err(), "{res:?}");
        assert_eq!(copied, 2 * 1024);
        assert!(copied < data.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_file_via_checked_falls_back_for_fifo_source() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = scratch("fallback");
        let src = dir.join("fifo");
        let dst = dir.join("out.bin");
        let c = std::ffi::CString::new(src.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let writer = std::thread::spawn({
            let src = src.clone();
            move || {
                let mut w = std::fs::OpenOptions::new().write(true).open(&src).unwrap();
                std::io::Write::write_all(&mut w, b"fallback bytes").unwrap();
            }
        });
        let job = new_job(FileOp::Copy, std::slice::from_ref(&src), dir.clone());
        let mut buf = [0u8; 64];
        let part = dir.join("out.part");
        let receipt = copy_file_via_checked(&job, &src, &dst, &mut buf, part, None).unwrap();
        writer.join().unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"fallback bytes");
        assert_eq!(receipt.bytes_copied, 14);
        assert_eq!(job.done_bytes.load(Ordering::Relaxed), 14);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_empty_dir_records_exact_result_path() {
        let dir = scratch("empty-dir-result");
        let src_parent = dir.join("src");
        let dst_parent = dir.join("dst");
        let empty = src_parent.join("empty_folder");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&dst_parent).unwrap();

        let job = new_job(FileOp::Copy, std::slice::from_ref(&empty), dst_parent.clone());
        let res = run_job(&job, std::slice::from_ref(&empty), &dst_parent);
        assert!(res.is_ok(), "{res:?}");
        let expected = dst_parent.join("empty_folder");
        assert!(expected.is_dir());
        let recorded = job.result_path.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(recorded, Some(expected));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
