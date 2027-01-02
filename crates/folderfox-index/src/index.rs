//! FolderFox's own disk index, built the way plocate builds its database:
//!
//! - every path of the indexed drives is recorded (names and the folder
//!   flag only, no stat), sorted, and cut into blocks of `BLOCK` paths, each
//!   compressed with zstd;
//! - for every trigram (three consecutive bytes of the lowercased path) the
//!   index keeps the list of blocks that contain it, delta + varint encoded;
//! - a search intersects the lists of the query's trigrams, unpacks only the
//!   candidate blocks and checks the paths in them.
//!
//! Files: `<data_local_dir>/FolderFox/index/index.bin` and `config.json`
//! (`{"excluded": [...]}`: folders left out). A folder can be scanned again
//! on its own (its paths are replaced, the rest is kept) or left out; the
//! whole index can be dropped.
//!
//! That is the compact format, the default. `"fast": true` in `config.json`
//! turns on the other one (`fast_format`, `fast_query`): names, sizes and
//! dates in a mapped file. `index_snapshot` picks between them; the change
//! layer and everything that keeps it current are shared.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::tr;

/// Resets a process-wide flag to `false` on normal return or panic unwind.
struct FlagReset(&'static AtomicBool);

impl Drop for FlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

const MAGIC: &[u8; 8] = b"FNRIDX01";
const VERSION: u32 = 2;
/// Paths per compressed block (plocate uses 32; bigger blocks pack better
/// and keep the trigram lists short).
const BLOCK: usize = 256;
/// Header: magic, version, block size, records, built (unix seconds).
const HEADER: u64 = 8 + 4 + 4 + 8 + 8;
/// Footer: block table offset + count, trigram table offset + count, magic.
const FOOTER: u64 = 8 + 4 + 8 + 4 + 8;
/// An index older than this is rebuilt in the background at start.
pub const STALE_AFTER: Duration = Duration::from_secs(24 * 3600);

/// Index folder given on the command line (the elevated MFT builder may run
/// as another account, so it is told where the user's index lives).
static DIR_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_dir(dir: PathBuf) {
    let _ = DIR_OVERRIDE.set(dir);
}

pub fn index_dir() -> Option<PathBuf> {
    if let Some(d) = DIR_OVERRIDE.get() {
        return Some(d.clone());
    }
    // Lets a test run or a second copy keep away from the user's own index.
    if let Some(d) = std::env::var_os("FOLDERFOX_INDEX_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    if let Some(d) = crate::util::test_sandbox() {
        return Some(d.join("index"));
    }
    dirs::data_local_dir().map(|d| d.join("FolderFox").join("index"))
}

fn index_file() -> Option<PathBuf> {
    index_dir().map(|d| d.join("index.bin"))
}

// ------------------------------------------------------------------ config

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    /// Folders not indexed (with everything inside).
    pub excluded: Vec<PathBuf>,
    /// The fast format (see `fast_format`) instead of the compact one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    /// A background process keeps the index up to date while FolderFox is
    /// closed (see `agent`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub agent: bool,
    /// Skip common build, dependency, and VCS directories (`target`,
    /// `node_modules`, `.git`, `dist`, `build`, `.venv`, `__pycache__`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skip_build_dirs: bool,
}

/// Directory names excluded when [`Config::skip_build_dirs`] is enabled.
pub const BUILD_DIR_NAMES: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    "dist",
    "build",
    ".venv",
    "__pycache__",
];

/// Returns whether `name` is a known build/dependency/VCS directory name.
pub fn is_build_dir_name(name: &str) -> bool {
    BUILD_DIR_NAMES.iter().any(|b| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(b)
        } else {
            name == *b
        }
    })
}

/// Persists whether build/dependency/VCS folders are skipped during indexing.
pub fn set_skip_build_dirs(skip: bool) -> Result<(), String> {
    let mut c = config();
    c.skip_build_dirs = skip;
    save_config(&c)
}

pub fn config() -> Config {
    index_dir()
        .and_then(|d| std::fs::read(d.join("config.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(crate) fn save_config(c: &Config) -> Result<(), String> {
    let dir = index_dir().ok_or("no data dir")?;
    crate::util::write_json_atomic(&dir.join("config.json"), c, false).map_err(|e| e.to_string())
}

/// Whether `path` is left out of the index (itself or a folder above it).
pub fn is_excluded(path: &Path) -> bool {
    config().excluded.iter().any(|e| crate::util::path_starts_with(path, e))
}

// ------------------------------------------------------------ live changes

use crate::index_changes::Changes;

/// Changes since the index was built (see `index_changes`), loaded from
/// `changes.json` on first use.
static CHANGES: std::sync::LazyLock<Mutex<Changes>> = std::sync::LazyLock::new(|| Mutex::new(load_changes()));
/// Folders reported changed by the live watcher, refreshed in batches.
static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// Folders renamed into place: listed with everything inside.
static MOVED_IN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// The watcher should run the catch-up now: events were lost, or a build
/// replaced the layer that had the changes made meanwhile.
static SWEEP_DUE: AtomicBool = AtomicBool::new(false);
/// Least time between two catch-ups asked for that way.
const SWEEP_GAP: Duration = Duration::from_secs(if cfg!(windows) { 10 } else { 60 });
/// Windows: the index is past [`STALE_AFTER`], to be dealt with after the
/// first catch-up has shown which drives the journal accounts for.
static AGE_CHECK: AtomicBool = AtomicBool::new(false);
static WATCHER_RUNNING: AtomicBool = AtomicBool::new(false);

static WATCHED: AtomicU64 = AtomicU64::new(0);
/// Linux: the inotify watch limit was reached (some folders are not watched live).
static WATCH_LIMIT: AtomicBool = AtomicBool::new(false);

/// Serializes changes.json writers with a second instance or the elevated
/// MFT helper. The lock is never held while scanning or compressing an index.
fn lock_publication(index: &Path) -> io::Result<std::fs::File> {
    let path = index.with_file_name("publish.lock");
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    for _ in 0..50 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(io::ErrorKind::WouldBlock.into())
}

fn staged_changes(index: &Path, built: u64) -> PathBuf {
    index.with_file_name(format!("changes.{built}.json"))
}

fn read_layer(index: &Path, built: u64) -> Changes {
    let current = index.with_file_name("changes.json");
    let read = |f: &Path| {
        std::fs::read(f).ok()
            .and_then(|b| serde_json::from_slice::<Changes>(&b).ok())
            .filter(|c| c.built == built)
    };
    // A publisher may promote the staged file just as we try to open it.
    read(&current)
        .or_else(|| read(&staged_changes(index, built)))
        .or_else(|| read(&current))
        .unwrap_or_else(|| Changes::new(built))
}

/// Build time of the index on disk (0 when there is none).
fn built_secs() -> u64 {
    index_file().map_or(0, |f| live_built(&f))
}

fn load_changes() -> Changes {
    index_file().map_or_else(Changes::default, |file| read_layer(&file, built_secs()))
}

/// The layer for the index on disk now: reloaded when another process (the
/// MFT builder) or a rebuild replaced the index.
fn changes() -> std::sync::MutexGuard<'static, Changes> {
    let mut g = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let built = built_secs();
    if g.built != built {
        *g = load_changes();
    }
    g
}

/// A separate MFT process can swap the snapshot between opening its handle
/// and reading the layer. Never merge results from different generations.
fn open_snapshot(file: &Path) -> io::Result<(Snapshot, std::sync::MutexGuard<'static, Changes>)> {
    for _ in 0..3 {
        let idx = open_live(file)?;
        let layer = changes();
        if idx.built() == layer.built {
            return Ok((idx, layer));
        }
    }
    Err(io::ErrorKind::WouldBlock.into())
}

/// Takes up what another process wrote to the layer since it was read.
pub(crate) fn reload_changes() {
    let mut c = changes();
    if !c.dirty {
        *c = load_changes();
    }
}

/// Set while an agent that did not leave in time may still write the layer.
static HOLD_SAVES: AtomicBool = AtomicBool::new(false);

pub(crate) fn hold_saves() {
    HOLD_SAVES.store(true, Ordering::SeqCst);
}

/// The agent wrote after FolderFox had started. With nothing of our own its
/// layer is taken whole; otherwise the folders it listed are listed here too,
/// so that both sides' changes are kept, also on drives without a journal.
pub(crate) fn agent_left_late() {
    let theirs: Vec<PathBuf> = load_changes().dirs.into_values().map(|d| d.path).collect();
    reload_changes();
    if changes().dirty && !theirs.is_empty() {
        refresh_dirs(theirs, Vec::new());
    }
    HOLD_SAVES.store(false, Ordering::SeqCst);
    save_changes(&mut changes());
    SWEEP_DUE.store(true, Ordering::SeqCst);
}

fn save_changes(c: &mut Changes) {
    // The agent's layer is read first, or ours would be lost under it.
    if !c.dirty || HOLD_SAVES.load(Ordering::SeqCst) {
        return;
    }
    let Some(file) = index_file() else { return };
    let Ok(_lock) = lock_publication(&file) else { return };
    // Recheck the generation under the same cross-process lock as publication.
    if c.built == built_secs() && write_changes(&file.with_file_name("changes.json"), c).is_ok() {
        c.dirty = false;
        let _ = std::fs::remove_file(staged_changes(&file, c.built));
    }
}

fn write_changes(path: &Path, c: &Changes) -> io::Result<()> {
    let bytes = serde_json::to_vec(c).map_err(io::Error::other)?;
    crate::util::write_bytes_atomic(path, &bytes, false)
}

fn initial_layer(built: u64, journals: HashMap<String, (u64, i64)>) -> Changes {
    let mut c = Changes::new(built);
    c.journals = journals;
    c
}

// Keep recent blocks only for this refresh and its open snapshot.
#[derive(Default)]
struct RefreshBlocks {
    recent: std::collections::VecDeque<(usize, Vec<u8>)>,
    bytes: usize,
}

impl RefreshBlocks {
    const LIMIT: usize = 128;
    const MAX_BYTES: usize = 2 * 1024 * 1024;

    fn read(&mut self, idx: &mut Index, id: usize) -> io::Result<std::borrow::Cow<'_, [u8]>> {
        let entry = if let Some(pos) = self.recent.iter().position(|(key, _)| *key == id) {
            self.recent.remove(pos).unwrap()
        } else {
            let raw = idx.block(id)?;
            // Process unusually large blocks without retaining their allocation.
            if raw.capacity() > Self::MAX_BYTES {
                return Ok(std::borrow::Cow::Owned(raw));
            }
            while self.recent.len() == Self::LIMIT || self.bytes + raw.capacity() > Self::MAX_BYTES {
                self.bytes -= self.recent.pop_front().unwrap().1.capacity();
            }
            self.bytes += raw.capacity();
            (id, raw)
        };
        self.recent.push_back(entry);
        Ok(std::borrow::Cow::Borrowed(&self.recent.back().unwrap().1))
    }
}

/// Direct child folders of `dir` in the snapshot (keys as in `index_changes::key`).
fn base_child_dirs(idx: &mut Index, cache: &mut RefreshBlocks, dir: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let text = crate::fold::fold_for_search(&dir.to_string_lossy());
    let dir_key = crate::util::path_key(dir);
    let Ok(blocks) = candidate_blocks(idx, text.trim_end_matches(['/', '\\'])) else { return out };
    for b in blocks {
        let Ok(raw) = cache.read(idx, b as usize) else { continue };
        for rec in raw.split(|&x| x == 0).filter(|r| r.len() > 1 && r[0] == b'd') {
            let path = Path::new(std::str::from_utf8(&rec[1..]).unwrap_or(""));
            if path
                .parent()
                .is_some_and(|p| Path::new(&crate::util::path_key(p)) == Path::new(&dir_key))
                && let Some(name) = path.file_name()
            {
                out.insert(crate::index_changes::key(&name.to_string_lossy()));
            }
        }
    }
    out
}

/// Serializes directory refreshes without holding `CHANGES` during disk I/O
/// and base-index decompression so concurrent searches are never blocked.
static REFRESH_LOCK: Mutex<()> = Mutex::new(());

/// Lists `dirs` (and `replaced` folders, with their contents) again into the
/// change layer; when it grew too big, the roots filling it are scanned again.
/// `false` when the changes did not get into the layer.
fn refresh_dirs(dirs: Vec<PathBuf>, replaced: Vec<PathBuf>) -> bool {
    crate::folder_sizes::refresh(&dirs);
    crate::folder_sizes::refresh(&replaced);
    let _refresh_guard = REFRESH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut skip = skip_list();
    // FolderFox's own files change on every save: never a reason to list.
    skip.extend(index_dir());
    let skip_fn = |p: &Path| skip_dir(p, &skip);
    let Some((mut idx, layer)) = index_file().and_then(|f| open_snapshot(&f).ok()) else { return false };
    // Snapshot `built` and known child dirs under `CHANGES`, then drop the lock
    // before doing any directory reads or zstd block decompression.
    let (built, initial_known): (u64, HashMap<String, HashSet<String>>) = {
        let c = layer;
        if c.built == 0 || c.dropped {
            return false;
        }
        let mut map = HashMap::new();
        for d in &dirs {
            if let Some(known) = c.known_child_dirs(d) {
                map.insert(crate::index_changes::key(&d.to_string_lossy()), known);
            }
        }
        (c.built, map)
    };
    let mut cache = RefreshBlocks::default();
    let with_meta = matches!(idx, Snapshot::Fast(_));
    let mut known = |d: &Path, check_base: bool| match initial_known.get(&crate::index_changes::key(&d.to_string_lossy())) {
        Some(s) => s.clone(),
        None if check_base => match &mut idx {
            Snapshot::Compact(idx) => base_child_dirs(idx, &mut cache, d),
            Snapshot::Fast(seg) => seg.child_dirs(d),
        },
        None => HashSet::new(),
    };
    let batch = catchup::list_changed(dirs, replaced, &mut known, &skip_fn, with_meta);
    let (overflow, dropped) = {
        let mut c = changes();
        if c.built != built {
            return false;
        }
        c.apply_states(batch);
        (c.overflow, c.dropped)
    };
    if overflow {
        catchup::relieve_overflow();
    }
    !dropped
}

/// Saves the change layer (on exit).
pub fn flush() {
    // Quitting: written now or never.
    HOLD_SAVES.store(false, Ordering::SeqCst);
    crate::folder_sizes::save();
    save_changes(&mut changes());
}

// ------------------------------------------------------------------ status

static BUILDING: AtomicBool = AtomicBool::new(false);
pub(crate) static CANCEL: AtomicBool = AtomicBool::new(false);
static PROGRESS: AtomicU64 = AtomicU64::new(0);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Paths in the index on disk; None when there is no index.
    pub records: Option<u64>,
    /// Size of the index file.
    pub bytes: u64,
    pub built: Option<SystemTime>,
    /// Paths seen so far by a build that is running.
    pub building: Option<u64>,
    pub error: Option<String>,
    /// Folders (Linux) or drives (Windows) watched live; 0 = watcher off.
    pub watched: u64,
    /// Linux: the inotify limit was reached, some folders are not watched live.
    pub watch_limit: bool,
    /// Folders changed since the build and the entries listed in them.
    pub changed_dirs: usize,
    pub changed_entries: usize,
}

/// A build of this process is running.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_building() -> bool {
    BUILDING.load(Ordering::Relaxed)
}

pub fn status() -> Status {
    let mut s = Status {
        building: BUILDING.load(Ordering::Relaxed).then(|| PROGRESS.load(Ordering::Relaxed)),
        error: LAST_ERROR.lock().ok().and_then(|e| e.clone()),
        ..Status::default()
    };
    if WATCHER_RUNNING.load(Ordering::Relaxed) {
        s.watched = WATCHED.load(Ordering::Relaxed);
        // A drive is watched as a whole even when it is left out of the
        // index; do not report changes on it as tracked.
        if cfg!(windows) {
            let included = default_roots().iter().filter(|r| !is_excluded(r)).count() as u64;
            s.watched = s.watched.min(included);
        }
    }
    s.watch_limit = WATCH_LIMIT.load(Ordering::Relaxed);
    if let Ok(c) = CHANGES.try_lock() {
        s.changed_dirs = c.len();
        s.changed_entries = c.entry_count();
    }
    if let Some(file) = index_file()
        && let Ok(idx) = open_live(&file)
    {
        s.built = UNIX_EPOCH.checked_add(Duration::from_secs(idx.built()));
        (s.records, s.bytes) = match &idx {
            Snapshot::Compact(idx) => (Some(idx.meta.records), idx.meta.file_len),
            Snapshot::Fast(seg) => (Some(seg.len() as u64), seg.file_len()),
        };
    }
    s
}

pub fn exists() -> bool {
    index_file().is_some_and(|f| f.is_file() || f.parent().is_some_and(fast_format::looks_present))
}

// ----------------------------------------------------------------- records

/// Paths packed into one buffer: each record is a flag byte (`d` folder,
/// `f` anything else) followed by the UTF-8 path.
#[derive(Default)]
pub(crate) struct Records {
    data: Vec<u8>,
    spans: Vec<(usize, u32)>,
}

impl Records {
    pub(crate) fn push(&mut self, is_dir: bool, path: &str) {
        let start = self.data.len();
        self.data.push(if is_dir { b'd' } else { b'f' });
        self.data.extend_from_slice(path.as_bytes());
        self.spans.push((start, (self.data.len() - start) as u32));
    }

    fn get(&self, i: usize) -> &[u8] {
        let (s, l) = self.spans[i];
        &self.data[s..s + l as usize]
    }

    fn sort(&mut self) {
        let data = &self.data;
        self.spans.sort_by(|a, b| data[a.0 + 1..a.0 + a.1 as usize].cmp(&data[b.0 + 1..b.0 + b.1 as usize]));
        self.spans.dedup_by(|a, b| data[a.0 + 1..a.0 + a.1 as usize] == data[b.0 + 1..b.0 + b.1 as usize]);
    }
}

/// Mount types that are never indexed (kernel, memory, network), as
/// plocate's PRUNEFS.
#[cfg(target_os = "linux")]
const PRUNE_FS: &[&str] = &[
    "proc", "sysfs", "devtmpfs", "devpts", "tmpfs", "cgroup", "cgroup2", "securityfs", "pstore", "bpf", "tracefs",
    "debugfs", "mqueue", "hugetlbfs", "fusectl", "configfs", "autofs", "binfmt_misc", "efivarfs", "ramfs", "nfs",
    "nfs4", "cifs", "smb3", "smbfs", "fuse.sshfs", "fuse.rclone", "fuse.s3fs", "davfs", "fuse.davfs2", "9p", "afs",
    "ceph", "glusterfs", "fuse.glusterfs", "fuse.gvfsd-fuse", "fuse.portal", "fuse.gvfs-fuse-daemon",
];

/// Windows system folders that are safe to exclude without hiding user data.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn pruned_paths_for_windows(
    system_root: Option<&Path>,
    program_data: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(local) = local_app_data {
        out.push(local.join("Temp"));
    }
    if let Some(win) = system_root {
        out.push(win.join("Prefetch"));
        out.push(win.join("WinSxS"));
        out.push(win.join("SoftwareDistribution"));
        out.push(win.join("Temp"));
    }
    if let Some(pd) = program_data {
        out.push(pd.join("Microsoft").join("Windows").join("Caches"));
        out.push(pd.join("Microsoft").join("Windows").join("WER"));
    }
    out
}

/// Folders skipped whatever their file system.
fn pruned_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut out: Vec<PathBuf> =
            ["/proc", "/sys", "/dev", "/run", "/var/run", "/tmp", "/var/tmp", "/var/cache", "/lost+found"]
                .iter()
                .map(PathBuf::from)
                .collect();
        out.extend(pruned_mounts(&|_| true));
        out
    }
    #[cfg(target_os = "macos")]
    {
        let mut out: Vec<PathBuf> =
            ["/System/Volumes/VM", "/private/var/vm", "/private/var/folders", "/private/tmp", "/dev"]
                .iter()
                .map(PathBuf::from)
                .collect();
        if let Some(home) = dirs::home_dir() {
            out.push(home.join(".Trash"));
            out.push(home.join("Library/Caches"));
        }
        out
    }
    #[cfg(windows)]
    {
        let sys_root = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let prog_data = std::env::var_os("ProgramData")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let local_app = dirs::data_local_dir();
        let mut out = pruned_paths_for_windows(
            sys_root.as_deref(),
            prog_data.as_deref(),
            local_app.as_deref(),
        );
        for var in ["TEMP", "TMP"] {
            if let Some(dir) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                let p = PathBuf::from(dir);
                if !out.iter().any(|existing| crate::util::path_eq(existing, &p)) {
                    out.push(p);
                }
            }
        }
        out
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Vec::new()
    }
}

/// The fixed drives, as the program lists them (Windows).
#[cfg(windows)]
static FIXED_DRIVES: std::sync::OnceLock<fn() -> Vec<PathBuf>> = std::sync::OnceLock::new();

#[cfg(windows)]
pub fn set_fixed_drives(list: fn() -> Vec<PathBuf>) {
    let _ = FIXED_DRIVES.set(list);
}

/// Index the user's home on macOS, the root filesystem on Linux and fixed drives on Windows.
pub fn default_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        FIXED_DRIVES.get().map_or_else(Vec::new, |list| list())
    }
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir().into_iter().filter(|home| home.is_absolute() && home.parent().is_some()).collect()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![PathBuf::from("/")]
    }
}

/// Windows folders no one searches in.
fn skip_name(name: &str) -> bool {
    cfg!(windows) && (name.eq_ignore_ascii_case("$Recycle.Bin") || name.eq_ignore_ascii_case("System Volume Information"))
}

fn skip_dir(path: &Path, skip: &[PathBuf]) -> bool {
    #[cfg(target_os = "linux")]
    if linux_prune::in_snapshots(path) {
        return true;
    }
    skip.iter().any(|s| crate::util::path_starts_with(path, s))
        || (cfg!(windows) && path.iter().any(|name| skip_name(&name.to_string_lossy())))
}

/// Folders never indexed: pruned system paths and the user's exclusions.
pub(crate) fn skip_list() -> Vec<PathBuf> {
    let mut skip = pruned_paths();
    skip.extend(config().excluded);
    // After the others: a second view of a folder left out is not a copy.
    #[cfg(target_os = "linux")]
    skip.extend(linux_prune::pruned_mounts(&skip));
    skip
}

/// Whether a path found some other way (the MFT) belongs in the index.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn keeps(path: &str, skip: &[PathBuf]) -> bool {
    keeps_with_opts(path, skip, config().skip_build_dirs, true)
}

pub(crate) fn keeps_with_opts(path: &str, skip: &[PathBuf], skip_build_dirs: bool, is_dir: bool) -> bool {
    let mut segs = path.split(['\\', '/']).filter(|seg| !seg.is_empty()).peekable();
    while let Some(seg) = segs.next() {
        let is_last = segs.peek().is_none();
        if skip_name(seg) || (skip_build_dirs && (!is_last || is_dir) && is_build_dir_name(seg)) {
            return false;
        }
    }
    let p = Path::new(path);
    !skip.iter().any(|s| crate::util::path_starts_with(p, s))
}

/// Records `root` and everything under it (links are recorded, not followed).
fn walk(root: &Path, skip: &[PathBuf], out: &mut Records, dir_times: &mut Vec<(i64, String)>, cancel: &AtomicBool) {
    walk_with_opts(root, skip, config().skip_build_dirs, out, dir_times, cancel);
}

fn walk_with_opts(
    root: &Path,
    skip: &[PathBuf],
    skip_build_dirs: bool,
    out: &mut Records,
    dir_times: &mut Vec<(i64, String)>,
    cancel: &AtomicBool,
) {
    walk_with_internal(root, skip, skip_build_dirs, dir_times, cancel, &mut |found| {
        out.push(found.is_dir, found.path);
        0
    });
}

/// One entry of [`walk_with`]. `item` is `None` for the root of the walk.
struct Walked<'a> {
    /// What `push` returned for the folder this is in.
    parent: u32,
    name: &'a str,
    path: &'a str,
    is_dir: bool,
    item: Option<&'a std::fs::DirEntry>,
}

fn walk_with(
    root: &Path,
    skip: &[PathBuf],
    dir_times: &mut Vec<(i64, String)>,
    cancel: &AtomicBool,
    push: &mut dyn FnMut(Walked) -> u32,
) {
    walk_with_internal(root, skip, config().skip_build_dirs, dir_times, cancel, push);
}

fn walk_with_internal(
    root: &Path,
    skip: &[PathBuf],
    skip_build_dirs: bool,
    dir_times: &mut Vec<(i64, String)>,
    cancel: &AtomicBool,
    push: &mut dyn FnMut(Walked) -> u32,
) {
    let Some(text) = root.to_str() else { return };
    if skip_dir(root, skip) {
        return;
    }
    let id = push(Walked { parent: 0, name: text, path: text, is_dir: true, item: None });
    // Folder mtimes for the Linux sweep (Windows reads the journal instead).
    let keep_times = !cfg!(windows);
    if keep_times && let Ok(m) = std::fs::metadata(root) {
        dir_times.push((crate::index_changes::mtime_secs(&m), text.to_string()));
    }
    let mut stack = vec![(root.to_path_buf(), id)];
    while let Some((dir, parent)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(items) = std::fs::read_dir(&dir) else { continue };
        for item in items.flatten() {
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            if skip_name(name) {
                continue;
            }
            let path = dir.join(name);
            let Some(text) = path.to_str() else { continue };
            let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
            if is_dir && skip_build_dirs && is_build_dir_name(name) {
                continue;
            }
            if is_dir && skip.iter().any(|s| crate::util::path_eq(&path, s)) {
                continue;
            }
            #[cfg(target_os = "linux")]
            if is_dir && linux_prune::is_snapshot_dir(&path) {
                continue;
            }
            let id = push(Walked { parent, name, path: text, is_dir, item: Some(&item) });
            PROGRESS.fetch_add(1, Ordering::Relaxed);
            if is_dir {
                if keep_times && let Ok(m) = item.metadata() {
                    dir_times.push((crate::index_changes::mtime_secs(&m), text.to_string()));
                }
                stack.push((path, id));
            }
        }
    }
}

// ------------------------------------------------------------------ writer

fn varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn read_varint(b: &[u8], pos: &mut usize) -> Option<u32> {
    let mut v = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = *b.get(*pos)?;
        *pos += 1;
        v |= ((byte & 0x7f) as u32) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Trigrams of a lowercased string's bytes.
fn trigrams(lower: &[u8], out: &mut HashSet<u32>) {
    for w in lower.windows(3) {
        out.insert(u32::from_le_bytes([w[0], w[1], w[2], 0]));
    }
}

struct Posting {
    last: u32,
    count: u32,
    bytes: Vec<u8>,
}

/// Writes `records` (sorted) as the index at `file` (through a temporary file).
/// Prepare the matching layer before exposing the new generation.
fn write_index(
    records: &Records,
    file: &Path,
    prepare: impl FnOnce(u64, &Changes) -> io::Result<Changes>,
) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Per process: the elevated MFT builder may write at the same time.
    let tmp = file.with_extension(format!("part.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let previous = live_built(file);
    let built = next_built(previous)?;
    let result = (|| -> io::Result<()> {
        let mut w = BufWriter::new(std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?);
        w.write_all(MAGIC)?;
        w.write_all(&VERSION.to_le_bytes())?;
        w.write_all(&(BLOCK as u32).to_le_bytes())?;
        w.write_all(&(records.spans.len() as u64).to_le_bytes())?;
        w.write_all(&built.to_le_bytes())?;
        let mut pos = HEADER;
        let mut blocks: Vec<(u64, u32)> = Vec::new();
        let mut postings: HashMap<u32, Posting> = HashMap::new();
        let mut raw = Vec::new();
        let mut tris = HashSet::new();
        for (bi, chunk) in records.spans.chunks(BLOCK).enumerate() {
            raw.clear();
            tris.clear();
            for &(s, l) in chunk {
                let rec = &records.data[s..s + l as usize];
                raw.extend_from_slice(rec);
                raw.push(0);
                let folded = crate::fold::fold_for_search(&String::from_utf8_lossy(&rec[1..]));
                trigrams(folded.as_bytes(), &mut tris);
            }
            let mut packed = Vec::new();
            ruzstd::encoding::compress(&raw[..], &mut packed, ruzstd::encoding::CompressionLevel::Fastest);
            w.write_all(&packed)?;
            blocks.push((pos, packed.len() as u32));
            pos += packed.len() as u64;
            let bi = bi as u32;
            for &t in &tris {
                let p = postings.entry(t).or_insert(Posting { last: 0, count: 0, bytes: Vec::new() });
                // The first entry is the block number itself, then deltas.
                varint(&mut p.bytes, if p.count == 0 { bi } else { bi - p.last });
                p.last = bi;
                p.count += 1;
            }
        }
        let mut keys: Vec<u32> = postings.keys().copied().collect();
        keys.sort_unstable();
        let mut table: Vec<(u32, u64, u32, u32)> = Vec::with_capacity(keys.len());
        for k in &keys {
            let p = &postings[k];
            w.write_all(&p.bytes)?;
            table.push((*k, pos, p.bytes.len() as u32, p.count));
            pos += p.bytes.len() as u64;
        }
        let block_table = pos;
        for (off, len) in &blocks {
            w.write_all(&off.to_le_bytes())?;
            w.write_all(&len.to_le_bytes())?;
            pos += 12;
        }
        let tri_table = pos;
        for (k, off, len, count) in &table {
            w.write_all(&k.to_le_bytes())?;
            w.write_all(&off.to_le_bytes())?;
            w.write_all(&len.to_le_bytes())?;
            w.write_all(&count.to_le_bytes())?;
        }
        w.write_all(&block_table.to_le_bytes())?;
        w.write_all(&(blocks.len() as u32).to_le_bytes())?;
        w.write_all(&tri_table.to_le_bytes())?;
        w.write_all(&(table.len() as u32).to_le_bytes())?;
        w.write_all(MAGIC)?;
        let file = w.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let result = replace_live(file, previous, built, prepare, |next| {
        publish_index(file, &tmp, next)?;
        // The fast index, if this one replaces it.
        let _ = file.parent().map_or(Ok(()), fast_format::remove);
        Ok(())
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A reader can see the new index as soon as the rename succeeds. Its layer
/// must then be readable even if the MFT helper exits before the second rename.
fn publish_index(file: &Path, tmp: &Path, next: &Changes) -> io::Result<()> {
    let staged = staged_changes(file, next.built);
    write_changes(&staged, next)?;
    for attempt in 0..20 {
        match std::fs::rename(tmp, file) {
            Ok(()) => {
                *META_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
                // On failure keep the generation-specific layer for read_layer.
                let _ = std::fs::rename(&staged, file.with_file_name("changes.json"));
                return Ok(());
            }
            Err(_) if cfg!(windows) && attempt < 19 => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = std::fs::remove_file(staged);
                return Err(e);
            }
        }
    }
    unreachable!()
}

// ------------------------------------------------------------------ reader

const MAX_BLOCK_RAW: u64 = 16 << 20;
const MAX_TABLE_BYTES: u64 = 512 << 20;

struct IndexMeta {
    records: u64,
    built: u64,
    file_len: u64,
    blocks: Vec<(u64, u32)>,
    /// (trigram, offset, length, count), sorted by trigram.
    tris: Vec<(u32, u64, u32, u32)>,
}

type MetaCacheEntry = (PathBuf, u64, Option<SystemTime>, std::sync::Arc<IndexMeta>);

static META_CACHE: Mutex<Option<MetaCacheEntry>> = Mutex::new(None);

struct Index {
    file: std::fs::File,
    meta: std::sync::Arc<IndexMeta>,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

impl Index {
    fn open(path: &Path) -> io::Result<Index> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, tr("индекс повреждён или другой версии"));
        let mut file = std::fs::File::open(path)?;
        let fmeta = file.metadata()?;
        let len = fmeta.len();
        let mtime = fmeta.modified().ok();
        if len < HEADER + FOOTER {
            return Err(bad());
        }
        let mut head = [0u8; HEADER as usize];
        file.read_exact(&mut head)?;
        if &head[..8] != MAGIC || u32_at(&head, 8) != VERSION {
            return Err(bad());
        }
        let (records, built) = (u64_at(&head, 16), u64_at(&head, 24));
        UNIX_EPOCH.checked_add(Duration::from_secs(built)).ok_or_else(bad)?;
        if let Some((cp, cl, cm, cached)) = META_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && cp == path
            && *cl == len
            && *cm == mtime
            && cached.built == built
        {
            return Ok(Index { file, meta: cached.clone() });
        }
        let mut foot = [0u8; FOOTER as usize];
        file.seek(SeekFrom::Start(len - FOOTER))?;
        file.read_exact(&mut foot)?;
        if &foot[24..32] != MAGIC {
            return Err(bad());
        }
        let (bt, bn, tt, tn) = (u64_at(&foot, 0), u32_at(&foot, 8) as u64, u64_at(&foot, 12), u32_at(&foot, 20) as u64);
        let b_bytes = bn.checked_mul(12).ok_or_else(bad)?;
        let t_bytes = tn.checked_mul(20).ok_or_else(bad)?;
        if bt < HEADER || bt.checked_add(b_bytes) != Some(tt) || tt.checked_add(t_bytes) != Some(len - FOOTER) {
            return Err(bad());
        }
        let total_table = b_bytes.checked_add(t_bytes).ok_or_else(bad)?;
        if total_table > MAX_TABLE_BYTES {
            return Err(bad());
        }
        let total_usize = usize::try_from(total_table).map_err(|_| bad())?;
        let mut table = vec![0u8; total_usize];
        file.seek(SeekFrom::Start(bt))?;
        file.read_exact(&mut table)?;
        let blocks = (0..bn as usize).map(|i| (u64_at(&table, i * 12), u32_at(&table, i * 12 + 8))).collect();
        let base = b_bytes as usize;
        let tris = (0..tn as usize)
            .map(|i| {
                let at = base + i * 20;
                (u32_at(&table, at), u64_at(&table, at + 4), u32_at(&table, at + 12), u32_at(&table, at + 16))
            })
            .collect();
        let meta = std::sync::Arc::new(IndexMeta { records, built, file_len: len, blocks, tris });
        *META_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_path_buf(), len, mtime, meta.clone()));
        Ok(Index { file, meta })
    }

    /// Blocks holding trigram `t`; None when no path has it.
    fn postings(&mut self, t: u32) -> io::Result<Option<Vec<u32>>> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, tr("индекс повреждён или другой версии"));
        let Ok(i) = self.meta.tris.binary_search_by_key(&t, |e| e.0) else { return Ok(None) };
        let (_, off, len, count) = self.meta.tris[i];
        let end = off.checked_add(len as u64).ok_or_else(bad)?;
        if off < HEADER || end > self.meta.file_len {
            return Err(bad());
        }
        let mut buf = vec![0u8; len as usize];
        self.file.seek(SeekFrom::Start(off))?;
        self.file.read_exact(&mut buf)?;
        let mut out = Vec::with_capacity((count as usize).min(buf.len()));
        let (mut pos, mut cur) = (0usize, 0u32);
        while let Some(v) = read_varint(&buf, &mut pos) {
            cur = if out.is_empty() { v } else { cur.checked_add(v).ok_or_else(bad)? };
            if (cur as usize) >= self.meta.blocks.len() {
                return Err(bad());
            }
            out.push(cur);
        }
        Ok(Some(out))
    }

    /// Unpacked records of block `i`.
    fn block(&mut self, i: usize) -> io::Result<Vec<u8>> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, tr("индекс повреждён или другой версии"));
        let &(off, len) = self.meta.blocks.get(i).ok_or_else(bad)?;
        let end = off.checked_add(len as u64).ok_or_else(bad)?;
        if off < HEADER || end > self.meta.file_len {
            return Err(bad());
        }
        let mut packed = vec![0u8; len as usize];
        self.file.seek(SeekFrom::Start(off))?;
        self.file.read_exact(&mut packed)?;
        let dec = ruzstd::decoding::StreamingDecoder::new(&packed[..]).map_err(io::Error::other)?;
        let mut raw = Vec::new();
        dec.take(MAX_BLOCK_RAW + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > MAX_BLOCK_RAW {
            return Err(bad());
        }
        Ok(raw)
    }

    /// Every record of the index, for rewriting it.
    fn all_records(&mut self) -> io::Result<Records> {
        let mut out = Records::default();
        for i in 0..self.meta.blocks.len() {
            let raw = self.block(i)?;
            for rec in raw.split(|&b| b == 0).filter(|r| r.len() > 1) {
                out.push(rec[0] == b'd', &String::from_utf8_lossy(&rec[1..]));
            }
        }
        Ok(out)
    }
}

/// Intersection of sorted lists.
fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

fn path_matches_query(path: &str, q_norm: &str, whole_path: bool, wild: bool) -> bool {
    let folded = crate::fold::fold_for_search(path);
    let norm;
    let target = if whole_path {
        if cfg!(windows) {
            norm = folded.replace('\\', "/");
            norm.as_str()
        } else {
            folded.as_str()
        }
    } else if cfg!(windows) {
        folded.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(&folded)
    } else {
        folded.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&folded)
    };
    if wild {
        crate::util::name_matches(q_norm, target)
    } else {
        target.contains(q_norm)
    }
}

/// Searches FolderFox's own index: the snapshot on disk with the changes
/// made since it was built. Applies visibility filtering *before* stopping at
/// `limit` so deleted prefixes never starve visible matches in later blocks.
pub fn search(query: &str, limit: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<(PathBuf, bool)>, String> {
    search_ordered(query, limit, None, cancelled)
}

/// [`search`] with the first `limit` hits of `order` over the whole index.
/// Only the fast index can do that (see [`sorts`]); the compact one returns
/// the first hits it finds.
pub fn search_ordered(
    query: &str,
    limit: usize,
    order: Option<Order>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<(PathBuf, bool)>, String> {
    let file = index_file().ok_or("no data dir")?;
    let fast = file.parent().is_some_and(fast_format::manifest_exists);
    if !fast && !file.is_file() {
        return Err(tr("индекс FolderFox ещё не построен (Настройки → Поиск)").into());
    }
    let raw = query.trim();
    let q = crate::fold::fold_for_search(raw);
    if q.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let opened = open_snapshot(&file);
    if fast && repair_if_damaged(&file) && opened.is_err() {
        return Err(tr("индекс повреждён, строится заново").into());
    }
    // Clone the change layer and drop the global mutex immediately so slow
    // disk I/O and zstd block decompression never stall watchers or writers.
    let (idx, c) = opened.map(|(idx, layer)| (idx, layer.clone())).map_err(|e| e.to_string())?;
    SORTS.store(matches!(idx, Snapshot::Fast(_)), Ordering::Relaxed);
    match idx {
        Snapshot::Compact(mut idx) => {
            let hits = search_compact(&mut idx, &c, &q, limit, cancelled)?;
            if !hits.is_empty() || cancelled() {
                return Ok(hits);
            }
            if let Some(flipped) = crate::fold::flip_en_ru_layout(raw) {
                let fq = crate::fold::fold_for_search(&flipped);
                if !fq.is_empty() && fq != q {
                    return search_compact(&mut idx, &c, &fq, limit, cancelled);
                }
            }
            Ok(hits)
        }
        Snapshot::Fast(seg) => Ok(fast_query::search(&seg, &c, raw, limit, order, cancelled)),
    }
}

fn search_compact(
    idx: &mut Index,
    c: &Changes,
    q: &str,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<(PathBuf, bool)>, String> {
    let whole_path = q.contains(['/', '\\']);
    let wild = q.contains(['*', '?']);
    let q_norm = if whole_path { q.replace('\\', "/") } else { q.to_string() };
    let mut out = Vec::with_capacity(limit.min(256));
    let mut seen: HashSet<String> = HashSet::new();
    for (n, (path, is_dir)) in c.entries().enumerate() {
        if out.len() >= limit || (n % 4096 == 0 && cancelled()) {
            return Ok(out);
        }
        if path_matches_query(&path.to_string_lossy(), &q_norm, whole_path, wild)
            && seen.insert(crate::index_changes::key(&path.to_string_lossy()))
        {
            out.push((path, is_dir));
        }
    }
    if out.len() >= limit {
        return Ok(out);
    }
    let mut candidates = candidate_blocks(idx, q)?;
    if cfg!(windows) && whole_path && q.contains('/') {
        let q_bs = q.replace('/', "\\");
        let extra = candidate_blocks(idx, &q_bs)?;
        if !extra.is_empty() {
            candidates.extend(extra);
            candidates.sort_unstable();
            candidates.dedup();
        }
    }
    for b in candidates {
        if cancelled() || out.len() >= limit {
            break;
        }
        let raw = idx.block(b as usize).map_err(|e| e.to_string())?;
        for (i, rec) in raw.split(|&x| x == 0).filter(|r| r.len() > 1).enumerate() {
            if i % 4096 == 4095 && cancelled() {
                return Ok(out);
            }
            let path_str = String::from_utf8_lossy(&rec[1..]);
            if path_matches_query(&path_str, &q_norm, whole_path, wild) {
                let pb = PathBuf::from(path_str.as_ref());
                if c.visible(&pb) && seen.insert(crate::index_changes::key(&path_str)) {
                    out.push((pb, rec[0] == b'd'));
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn candidate_blocks(idx: &mut Index, q: &str) -> Result<Vec<u32>, String> {
    let mut tris = HashSet::new();
    for part in q.split(['*', '?']) {
        trigrams(part.as_bytes(), &mut tris);
    }
    if tris.is_empty() {
        return Ok((0..idx.meta.blocks.len() as u32).collect());
    }
    // Look up posting-list counts in memory first and decode smallest-first,
    // bailing as soon as any trigram is missing or the intersection empties.
    let mut ranked: Vec<(u32, u32)> = Vec::with_capacity(tris.len());
    for t in tris {
        match idx.meta.tris.binary_search_by_key(&t, |e| e.0) {
            Ok(i) => ranked.push((idx.meta.tris[i].3, t)),
            Err(_) => return Ok(Vec::new()),
        }
    }
    ranked.sort_unstable_by_key(|&(count, _)| count);
    let mut acc = match idx.postings(ranked[0].1).map_err(|e| e.to_string())? {
        Some(l) => l,
        None => return Ok(Vec::new()),
    };
    for &(_, t) in &ranked[1..] {
        if acc.is_empty() {
            return Ok(acc);
        }
        match idx.postings(t).map_err(|e| e.to_string())? {
            Some(l) => acc = intersect(&acc, &l),
            None => return Ok(Vec::new()),
        }
    }
    Ok(acc)
}

// --------------------------------------------------------------- building

/// Whether a path is `dir` or inside it, on the strings of the index.
fn under(path: &str, dir: &str) -> bool {
    if cfg!(windows) {
        let dir = dir.trim_end_matches(['/', '\\']);
        let p = path.to_lowercase();
        let d = dir.to_lowercase();
        p == d || (p.starts_with(&d) && p[d.len()..].starts_with(['/', '\\'])) || (d.is_empty() && !p.is_empty())
    } else {
        let dir = dir.trim_end_matches('/');
        path == dir
            || (path.starts_with(dir) && path[dir.len()..].starts_with('/'))
            || (dir.is_empty() && !path.is_empty())
    }
}

/// Whether a build outside this process (the elevated MFT builder) is running.
static EXTERNAL_BUILD: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

pub fn set_external_build(running: fn() -> bool) {
    let _ = EXTERNAL_BUILD.set(running);
}

/// Runs `job` on a background thread unless a build is running.
fn spawn_job(job: impl FnOnce(&AtomicBool) -> Result<(), String> + Send + 'static) -> Result<(), String> {
    if EXTERNAL_BUILD.get().is_some_and(|running| running()) || BUILDING.swap(true, Ordering::SeqCst) {
        return Err(tr("индекс уже строится").into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    PROGRESS.store(0, Ordering::Relaxed);
    let spawn_reset = FlagReset(&BUILDING);
    let spawned = std::thread::Builder::new()
        .name("folderfox-index".into())
        .spawn(move || {
            let _building = FlagReset(&BUILDING);
            let result: Result<(), String> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if CANCEL.load(Ordering::Relaxed) {
                    Err(tr("отменено").to_string())
                } else {
                    job(&CANCEL)
                }
            }))
            .unwrap_or_else(|payload| {
                crate::debug_log!("index build worker panicked: {}", panic_message(payload));
                Err(tr("Операция прервана из-за внутренней ошибки").to_string())
            });
            if result.is_ok() {
                REPAIRING.store(false, Ordering::SeqCst);
                // Changes listed into the old layer while building are gone
                // with it: the journal / mtime sweep finds them again.
                SWEEP_DUE.store(true, Ordering::SeqCst);
                start_live_watcher();
            }
            if let Ok(mut e) = LAST_ERROR.lock() {
                *e = result.err();
            }
        });
    match spawned {
        Ok(_) => {
            std::mem::forget(spawn_reset);
            Ok(())
        }
        // Dropping the guard resets `BUILDING` when spawn fails.
        Err(e) => Err(e.to_string()),
    }
}

/// Builds the index from scratch, in the background.
pub fn rebuild_all() -> Result<(), String> {
    spawn_job(|cancel| build_from(&default_roots(), cancel))
}

fn build_from(roots: &[PathBuf], cancel: &AtomicBool) -> Result<(), String> {
    let file = index_file().ok_or("no data dir")?;
    build_at(&file, roots, &skip_list(), config().fast, cancel)
}

/// Builds the index at `file` in the wanted format. Whatever is there now
/// stays in use until the new one is complete.
fn build_at(file: &Path, roots: &[PathBuf], skip: &[PathBuf], fast: bool, cancel: &AtomicBool) -> Result<(), String> {
    // Journal positions before the walk: whatever changes during it is
    // read from the journal afterwards.
    let journals = journal_positions(roots);
    let mut rec = Records::default();
    let mut tree = fast_format::Tree::default();
    let mut dir_times = Vec::new();
    for root in roots {
        if fast {
            walk_tree(root, skip, &mut tree, None, &mut dir_times, cancel);
        } else {
            walk(root, skip, &mut rec, &mut dir_times, cancel);
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    let layer = |built, _: &Changes| Ok(initial_layer(built, journals));
    if fast {
        write_fast(&tree, file, layer)
    } else {
        rec.sort();
        write_index(&rec, file, layer)
    }
    .map_err(|e| e.to_string())?;
    write_dir_times(&file.with_file_name("dirs.tsv"), None, &dir_times).map_err(|e| e.to_string())
}

/// Current NTFS journal position of every root's volume (Windows).
pub(crate) fn journal_positions(roots: &[PathBuf]) -> HashMap<String, (u64, i64)> {
    #[cfg(windows)]
    {
        roots
            .iter()
            .filter_map(|r| folderfox_win::usn::query(r).map(|j| (r.to_string_lossy().into_owned(), (j.id, j.next))))
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = roots;
        HashMap::new()
    }
}

/// Linux: every indexed folder with its mtime at build time (`dirs.tsv`),
/// for the sweep that finds what changed while FolderFox was closed.
fn write_dir_times(f: &Path, rescan: Option<&Path>, dirs: &[(i64, String)]) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    let mut text = String::with_capacity(dirs.len() * 48);
    if let Some(dir) = rescan {
        use std::io::BufRead as _;
        match std::fs::File::open(f) {
            Ok(old) => {
                for line in io::BufReader::new(old).lines() {
                    let line = line?;
                    if let Some((_, path)) = line.split_once('\t')
                        && !Path::new(path).starts_with(dir)
                    {
                        text.push_str(&line);
                        text.push('\n');
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    for (m, p) in dirs {
        if !p.contains(['\n', '\t']) {
            text.push_str(&m.to_string());
            text.push('\t');
            text.push_str(p);
            text.push('\n');
        }
    }
    crate::util::write_bytes_atomic(f, text.as_bytes(), false)
}

/// Scans `dir` again: its paths in the index are replaced by what is on
/// disk now (nothing when it is excluded); the rest of the index is kept.
pub fn rescan(dir: PathBuf) -> Result<(), String> {
    spawn_job(move |cancel| rescan_now(std::slice::from_ref(&dir), cancel))
}

/// Scans whole drives again, keeping what is known about the others.
fn rescan_roots(roots: Vec<PathBuf>) -> Result<(), String> {
    spawn_job(move |cancel| rescan_now(&roots, cancel))
}

fn rescan_now(dirs: &[PathBuf], cancel: &AtomicBool) -> Result<(), String> {
    let file = index_file().ok_or("no data dir")?;
    let has_fast = file.parent().is_some_and(fast_format::manifest_exists);
    if !has_fast && (file.is_file() || !config().fast) {
        return rescan_compact(&file, dirs, cancel);
    }
    match open_live(&file) {
        Ok(Snapshot::Compact(_)) => rescan_compact(&file, dirs, cancel),
        Ok(Snapshot::Fast(seg)) => rescan_fast(&file, Some(&seg), dirs, &skip_list(), cancel),
        Err(_) if has_fast => build_from(&default_roots(), cancel),
        Err(_) => rescan_fast(&file, None, dirs, &skip_list(), cancel),
    }
}

fn rescan_compact(file: &Path, dirs: &[PathBuf], cancel: &AtomicBool) -> Result<(), String> {
    let Some(texts) = dirs.iter().map(|d| d.to_str()).collect::<Option<Vec<_>>>() else {
        return Err(tr("путь не в UTF-8").into());
    };
    let (old, previous) = if file.is_file() {
        let mut idx = Index::open(file).map_err(|e| e.to_string())?;
        (idx.all_records().map_err(|e| e.to_string())?, idx.meta.built)
    } else {
        (Records::default(), 0)
    };
    let mut rec = Records::default();
    for i in 0..old.spans.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        let r = old.get(i);
        let path = String::from_utf8_lossy(&r[1..]);
        if !texts.iter().any(|d| under(&path, d)) {
            rec.push(r[0] == b'd', &path);
        }
    }
    let skip = skip_list();
    let mut dir_times = Vec::new();
    // Taken before the walk, as in a full build.
    let journals = journal_positions(dirs);
    for dir in dirs {
        walk(dir, &skip, &mut rec, &mut dir_times, cancel);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    rec.sort();
    // Changes inside `dirs` are in the new snapshot; the others stay.
    write_index(&rec, file, |built, current| {
        if current.built != previous {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(catchup::rescanned_layer(current, dirs, built, &journals))
    })
    .map_err(|e| e.to_string())?;
    write_dir_times(&file.with_file_name("dirs.tsv"), dirs.first().map(PathBuf::as_path), &dir_times).map_err(|e| e.to_string())
}

/// Leaves `dir` out of the index (or takes it back) and updates the index.
pub fn set_excluded(dir: &Path, excluded: bool) -> Result<(), String> {
    let mut c = config();
    c.excluded.retain(|e| !crate::util::path_eq(e, dir));
    if excluded {
        c.excluded.push(dir.to_path_buf());
        c.excluded.sort();
    }
    save_config(&c)?;
    if exists() { rescan(dir.to_path_buf()) } else { Ok(()) }
}

/// Deletes the whole index (the exclusions stay).
pub fn reset() -> Result<(), String> {
    CANCEL.store(true, Ordering::SeqCst);
    if BUILDING.load(Ordering::SeqCst) {
        return Err(tr("индекс уже строится").into());
    }
    let Some(file) = index_file() else { return Ok(()) };
    let fast = file.parent().filter(|d| fast_format::manifest_exists(d));
    if fast.is_none() && !file.exists() {
        return Ok(());
    }
    let _refresh = REFRESH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut layer = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let _publication = lock_publication(&file).map_err(|e| e.to_string())?;
    let previous = built_secs();
    if let Some(dir) = fast {
        fast_format::remove(dir).map_err(|e| e.to_string())?;
    }
    if fast.is_none() || file.exists() {
        std::fs::remove_file(&file).map_err(|e| e.to_string())?;
    }
    *META_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *layer = Changes::new(0);
    let _ = std::fs::remove_file(staged_changes(&file, previous));
    let _ = std::fs::remove_file(file.with_file_name("changes.json"));
    let _ = std::fs::remove_file(file.with_file_name("dirs.tsv"));
    Ok(())
}

/// Trims the working set (idle tray mode); the index keeps nothing big in memory.
#[allow(dead_code)]
pub fn release_memory() {
    #[cfg(windows)]
    folderfox_win::memory::trim_working_set();
}

/// At start: the live watcher (with the catch-up of what changed while
/// FolderFox was closed), and a rebuild in the background when the index is
/// older than [`STALE_AFTER`] (on Windows only the drives without a journal
/// are scanned again), the fast index is damaged or a switch of the format was
/// not finished. An overflowed change layer scans the roots filling it again.
pub fn refresh_if_stale() {
    if let Some(file) = index_file()
        && needs_rebuild(&file)
    {
        start_live_watcher();
        let _ = rebuild_all();
        return;
    }
    if !exists() {
        return;
    }
    let stale = status().built.is_some_and(|built| built.elapsed().is_ok_and(|age| age > STALE_AFTER));
    AGE_CHECK.store(cfg!(windows) && stale, Ordering::SeqCst);
    start_live_watcher();
    if stale && !cfg!(windows) {
        let _ = rebuild_all();
    } else if changes().overflow {
        catchup::relieve_overflow();
    }
}

#[cfg(target_os = "linux")]
#[path = "linux_prune.rs"]
mod linux_prune;
#[path = "index_watch.rs"]
mod watch;
pub use watch::{is_live, start_live_watcher, unsized_paths};
#[cfg(windows)]
pub use watch::{unwatch_drive, watch_drive};
#[cfg_attr(not(any(test, target_os = "linux")), allow(unused_imports))]
use watch::*;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[path = "index_built.rs"]
mod built;
#[cfg_attr(not(windows), allow(unused_imports))]
pub(crate) use built::Built;
#[path = "fast_sizes.rs"]
mod fast_sizes;
pub use fast_sizes::IndexSizes;
#[path = "index_catchup.rs"]
mod catchup;
use catchup::{WatchAction, catch_up_offline};
#[path = "fast_format.rs"]
mod fast_format;
pub(crate) use fast_format::meta_of;
#[path = "fast_query.rs"]
mod fast_query;
pub use fast_query::{Order, SortBy};
#[path = "index_snapshot.rs"]
mod snapshot;
pub use snapshot::{set_fast, sorts};
use snapshot::*;

#[cfg(test)]
#[path = "fast_tests.rs"]
mod fast_suites;
#[cfg(test)]
#[path = "index_tests.rs"]
mod suites;
