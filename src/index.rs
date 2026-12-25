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
const VERSION: u32 = 1;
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
}

pub fn config() -> Config {
    index_dir()
        .and_then(|d| std::fs::read(d.join("config.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_config(c: &Config) -> Result<(), String> {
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
static WATCHER_RUNNING: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum WatchCmdErr {
    ChannelClosed,
    TimedOut,
    Disconnected,
    Watcher(String),
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
enum WatchCmd {
    Unwatch(PathBuf, std::sync::mpsc::Sender<Result<(), WatchCmdErr>>),
    Watch(PathBuf, std::sync::mpsc::Sender<Result<(), WatchCmdErr>>),
}

#[cfg(windows)]
static WATCH_CMD_TX: Mutex<Option<std::sync::mpsc::Sender<WatchCmd>>> = Mutex::new(None);

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn handle_watch_cmd(watcher: &mut impl notify::Watcher, cmd: WatchCmd) {
    match cmd {
        WatchCmd::Unwatch(root, done) => {
            let res = match watcher.unwatch(&root) {
                Ok(()) => Ok(()),
                // Drive was not watched (e.g. plugged in before startup or already detached):
                // nothing to release, so safe removal must not be blocked.
                Err(e) if matches!(e.kind, notify::ErrorKind::WatchNotFound | notify::ErrorKind::PathNotFound) => Ok(()),
                Err(e) => Err(WatchCmdErr::Watcher(e.to_string())),
            };
            let _ = done.send(res);
        }
        WatchCmd::Watch(root, done) => {
            let res = watcher
                .watch(&root, notify::RecursiveMode::Recursive)
                .map_err(|e| WatchCmdErr::Watcher(e.to_string()));
            let _ = done.send(res);
        }
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn send_watch_cmd(
    tx: &std::sync::mpsc::Sender<WatchCmd>,
    build: impl FnOnce(std::sync::mpsc::Sender<Result<(), WatchCmdErr>>) -> WatchCmd,
    timeout: Duration,
) -> Result<(), WatchCmdErr> {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    tx.send(build(done_tx)).map_err(|_| WatchCmdErr::ChannelClosed)?;
    match done_rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(WatchCmdErr::TimedOut),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(WatchCmdErr::Disconnected),
    }
}

/// Releases any live `ReadDirectoryChangesW` watch held on `drive` (e.g. on USB safe removal).
/// Returns `true` when the watcher confirmed release (or was not running).
#[cfg(windows)]
pub fn unwatch_drive(drive: char) -> bool {
    let Some(tx) = WATCH_CMD_TX.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return true;
    };
    let root = PathBuf::from(format!("{}:\\", drive.to_ascii_uppercase()));
    match send_watch_cmd(&tx, |done| WatchCmd::Unwatch(root.clone(), done), Duration::from_millis(1500)) {
        Ok(()) => true,
        Err(e) => {
            crate::debug_log!("index::unwatch_drive({drive}) failed: {e:?}");
            false
        }
    }
}

/// Re-attaches live `ReadDirectoryChangesW` watching on `drive` after USB reconnect or cancelled eject.
#[cfg(windows)]
pub fn watch_drive(drive: char) {
    let Some(tx) = WATCH_CMD_TX.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    let root = PathBuf::from(format!("{}:\\", drive.to_ascii_uppercase()));
    if let Err(e) = send_watch_cmd(&tx, |done| WatchCmd::Watch(root.clone(), done), Duration::from_millis(1500)) {
        crate::debug_log!("index::watch_drive({drive}) failed: {e:?}");
    }
}
static WATCHED: AtomicU64 = AtomicU64::new(0);
/// Linux: the inotify watch limit was reached (some folders are not watched live).
static WATCH_LIMIT: AtomicBool = AtomicBool::new(false);

fn changes_file() -> Option<PathBuf> {
    index_dir().map(|d| d.join("changes.json"))
}

/// Build time of the index on disk (0 when there is none).
fn built_secs() -> u64 {
    index_file().and_then(|f| Index::open(&f).ok()).map_or(0, |i| i.meta.built)
}

fn load_changes() -> Changes {
    let built = built_secs();
    changes_file()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice::<Changes>(&b).ok())
        .filter(|c| c.built == built)
        .unwrap_or_else(|| Changes::new(built))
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

fn save_changes(c: &mut Changes) {
    if !c.dirty {
        return;
    }
    // The index was replaced meanwhile (another process): this layer is stale.
    if c.built != built_secs() {
        return;
    }
    write_changes(c);
    c.dirty = false;
}

/// Starts over after the index was (re)built: no changes, journal positions
/// as of the start of the build.
/// Called before the new index is renamed into place, so `changes.json`
/// already belongs to it when another process sees the new index.
fn reset_changes(built: u64, journals: HashMap<String, (u64, i64)>) {
    let mut c = Changes::new(built);
    c.journals = journals;
    write_changes(&c);
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner()) = c;
}

/// Writes the layer whatever index is on disk now.
fn write_changes(c: &Changes) {
    if let Some(f) = changes_file() {
        let _ = crate::util::write_bytes_atomic(&f, &serde_json::to_vec(c).unwrap_or_default(), false);
    }
}

/// Folder names left out of the live watch on Linux: caches and build
/// output change all the time; the periodic sweep still catches them.
#[cfg(target_os = "linux")]
const NO_LIVE_WATCH: &[&str] =
    &["node_modules", ".cache", ".cargo", ".rustup", ".npm", ".gradle", ".m2", ".git", "__pycache__", ".venv", "Trash"];

/// Largest watch budget accepted from `FOLDERFOX_MAX_INOTIFY_WATCHES`.
#[cfg(target_os = "linux")]
const MAX_INOTIFY_BUDGET: usize = 1_000_000;

/// Linux inotify watch budget: an explicit positive `FOLDERFOX_MAX_INOTIFY_WATCHES`
/// (capped at 1M), else at most a quarter of the system-wide limit, so FolderFox
/// still leaves the rest of the desktop sessions room to watch their folders.
#[cfg(target_os = "linux")]
fn inotify_budget_from(env: Option<&str>, max_user_watches: Option<&str>) -> usize {
    if let Some(n) = env.and_then(|s| s.trim().parse::<usize>().ok()).filter(|&n| n > 0) {
        return n.min(MAX_INOTIFY_BUDGET);
    }
    max_user_watches
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|max| (max / 4).clamp(512, 65_536))
        .unwrap_or(8192)
}

#[cfg(target_os = "linux")]
fn inotify_watch_budget() -> usize {
    let env = std::env::var("FOLDERFOX_MAX_INOTIFY_WATCHES").ok();
    let max_watches = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok();
    inotify_budget_from(env.as_deref(), max_watches.as_deref())
}

/// Direct child folders of `dir` in the snapshot (keys as in `index_changes::key`).
fn base_child_dirs(idx: &mut Index, dir: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let text = dir.to_string_lossy().to_lowercase();
    let Ok(blocks) = candidate_blocks(idx, text.trim_end_matches(['/', '\\'])) else { return out };
    for b in blocks {
        let Ok(raw) = idx.block(b as usize) else { continue };
        for rec in raw.split(|&x| x == 0).filter(|r| r.len() > 1 && r[0] == b'd') {
            let path = Path::new(std::str::from_utf8(&rec[1..]).unwrap_or(""));
            if path.parent().is_some_and(|p| crate::util::path_eq(p, dir))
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

/// Lists `dirs` again into the change layer; a full rebuild starts when the
/// layer grew too big.
fn refresh_dirs(dirs: Vec<PathBuf>) {
    crate::folder_sizes::refresh(&dirs);
    let _refresh_guard = REFRESH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut skip = skip_list();
    // FolderFox's own files change on every save: never a reason to list.
    skip.extend(index_dir());
    let skip_fn = |p: &Path| {
        skip.iter().any(|s| crate::util::path_starts_with(p, s))
            || p.file_name().is_some_and(|n| skip_name(&n.to_string_lossy()))
    };
    let Some(mut idx) = index_file().and_then(|f| Index::open(&f).ok()) else { return };
    // Snapshot `built` and known child dirs under `CHANGES`, then drop the lock
    // before doing any directory reads or zstd block decompression.
    let (built, initial_known): (u64, HashMap<String, HashSet<String>>) = {
        let c = changes();
        if c.built == 0 || c.overflow {
            return;
        }
        let mut map = HashMap::new();
        for d in &dirs {
            if let Some(known) = c.known_child_dirs(d) {
                map.insert(crate::index_changes::key(&d.to_string_lossy()), known);
            }
        }
        (c.built, map)
    };
    let mut stack: Vec<(PathBuf, bool)> = dirs.into_iter().map(|d| (d, true)).collect();
    let mut batch = Vec::new();
    while let Some((d, check_base)) = stack.pop() {
        if skip_fn(&d) {
            continue;
        }
        let k = crate::index_changes::key(&d.to_string_lossy());
        let known: HashSet<String> = match initial_known.get(&k) {
            Some(s) => s.clone(),
            None if check_base => base_child_dirs(&mut idx, &d),
            None => HashSet::new(),
        };
        let (mtime, children) = match crate::index_changes::list_fs(&d) {
            Some((m, mut ch)) => {
                ch.retain(|c| !skip_fn(&d.join(&c.name)));
                ch.sort_by_key(|c| crate::index_changes::key(&c.name));
                (m, Some(ch))
            }
            None => (-1, None),
        };
        if let Some(ch) = &children {
            for c in ch.iter().filter(|c| c.is_dir && !known.contains(&crate::index_changes::key(&c.name))) {
                stack.push((d.join(&c.name), false));
            }
        }
        batch.push((k, d, mtime, children));
    }
    let overflow = {
        let mut c = changes();
        if c.built != built {
            return;
        }
        c.apply_states(batch);
        c.overflow
    };
    if overflow {
        let _ = rebuild_all();
    }
}

fn queue_change(path: PathBuf) {
    if index_dir().is_some_and(|d| crate::util::path_starts_with(&path, &d)) {
        return;
    }
    if let Ok(mut p) = PENDING.lock()
        && p.len() < 100_000
    {
        p.push(path);
    }
}

/// Whether changes on disk are being reported right now.
pub fn is_live() -> bool {
    WATCHER_RUNNING.load(Ordering::SeqCst)
}

/// Folders whose contents have no real size (kernel and memory file
/// systems) or would be counted over the network.
pub fn unsized_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut out: Vec<PathBuf> = ["/proc", "/sys", "/dev"].iter().map(PathBuf::from).collect();
        // Files in a tmpfs are real files, only kept in memory.
        out.extend(pruned_mounts(&|fs| fs != "tmpfs" && fs != "ramfs"));
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Mount points of the `PRUNE_FS` types that `wanted` accepts.
#[cfg(target_os = "linux")]
fn pruned_mounts(wanted: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let text = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut it = line.split(' ').skip(1);
            let (point, fstype) = (it.next()?, it.next()?);
            (PRUNE_FS.contains(&fstype) && wanted(fstype)).then(|| PathBuf::from(point.replace("\\040", " ")))
        })
        .filter(|p| p != Path::new("/"))
        .collect()
}

/// Starts the live watcher: `ReadDirectoryChangesW` on the fixed drives
/// (Windows), `inotify` on the home folder without caches (Linux). Changed
/// folders are listed again in batches; the journal (Windows) and a folder
/// mtime sweep (Linux) catch what changed while FolderFox was closed.
pub fn start_live_watcher() {
    if WATCHER_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawn_reset = FlagReset(&WATCHER_RUNNING);
    let spawned = std::thread::Builder::new().name("folderfox-live-index".into()).spawn(move || {
        let _running = FlagReset(&WATCHER_RUNNING);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        use notify::EventKind;
        let (tx, rx) = std::sync::mpsc::channel();
        let Ok(mut watcher) = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        }) else {
            return;
        };
        add_watches(&mut watcher);
        #[cfg(windows)]
        let watch_cmd_rx = {
            let (utx, urx) = std::sync::mpsc::channel::<WatchCmd>();
            *WATCH_CMD_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(utx);
            urx
        };
        // What changed while FolderFox was closed.
        catch_up_offline();
        let mut last_batch = std::time::Instant::now();
        let mut last_save = std::time::Instant::now();
        let mut last_sweep = std::time::Instant::now();
        // Folders where files only grew or shrank: nothing for the search,
        // but their sizes changed.
        let mut grown: HashSet<PathBuf> = HashSet::new();
        let (mut last_sizes, mut last_sizes_save) = (std::time::Instant::now(), std::time::Instant::now());
        loop {
            #[cfg(windows)]
            while let Ok(cmd) = watch_cmd_rx.try_recv() {
                handle_watch_cmd(&mut watcher, cmd);
            }
            match rx.recv_timeout(Duration::from_millis(300)) {
                Ok(Ok(ev)) => {
                    if !matches!(ev.kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_)) | EventKind::Any) {
                        if matches!(ev.kind, EventKind::Modify(notify::event::ModifyKind::Data(_) | notify::event::ModifyKind::Any))
                            && grown.len() < 10_000
                        {
                            let own = index_dir();
                            grown.extend(
                                ev.paths
                                    .iter()
                                    .filter_map(|p| p.parent())
                                    .filter(|p| !own.as_ref().is_some_and(|d| crate::util::path_starts_with(p, d)))
                                    .map(Path::to_path_buf),
                            );
                        }
                        continue;
                    }
                    for path in ev.paths {
                        #[cfg(target_os = "linux")]
                        if matches!(ev.kind, EventKind::Create(_))
                            && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                        {
                            watch_tree(&mut watcher, &path);
                        }
                        if let Some(parent) = path.parent() {
                            queue_change(parent.to_path_buf());
                        }
                    }
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if last_batch.elapsed() >= Duration::from_millis(300) {
                last_batch = std::time::Instant::now();
                let mut batch = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
                batch.sort();
                batch.dedup();
                if !batch.is_empty() {
                    refresh_dirs(batch);
                }
            }
            if last_sizes.elapsed() >= Duration::from_secs(5) && !grown.is_empty() {
                last_sizes = std::time::Instant::now();
                crate::folder_sizes::refresh(&grown.drain().collect::<Vec<_>>());
            }
            if last_sizes_save.elapsed() >= Duration::from_secs(600) {
                last_sizes_save = std::time::Instant::now();
                crate::folder_sizes::save();
            }
            if last_save.elapsed() >= Duration::from_secs(10) {
                last_save = std::time::Instant::now();
                save_changes(&mut changes());
            }
            if last_sweep.elapsed() >= SWEEP_EVERY {
                last_sweep = std::time::Instant::now();
                catch_up_offline();
            }
        }
        }));
    });
    if spawned.is_ok() {
        std::mem::forget(spawn_reset);
    }
    // Otherwise `spawn_reset` drops here and clears `WATCHER_RUNNING`.
}

/// How often the journal (Windows) / folder mtimes (Linux) are checked
/// while running: changes the live watch does not see (folders left out of
/// it, other mounts) show up at the latest after this.
#[cfg(windows)]
const SWEEP_EVERY: Duration = Duration::from_secs(60);
#[cfg(not(windows))]
const SWEEP_EVERY: Duration = Duration::from_secs(30 * 60);

#[cfg(windows)]
fn add_watches(watcher: &mut notify::RecommendedWatcher) {
    use notify::{RecursiveMode, Watcher as _};
    let mut n = 0;
    for root in default_roots() {
        if watcher.watch(&root, RecursiveMode::Recursive).is_ok() {
            n += 1;
        }
    }
    WATCHED.store(n, Ordering::Relaxed);
}

#[cfg(not(windows))]
fn add_watches(watcher: &mut notify::RecommendedWatcher) {
    WATCHED.store(0, Ordering::Relaxed);
    WATCH_LIMIT.store(false, Ordering::Relaxed);
    if let Some(home) = dirs::home_dir() {
        watch_tree(watcher, &home);
    }
}

/// Watches `root` and the folders under it one by one, leaving out caches.
#[cfg(not(windows))]
fn watch_tree(watcher: &mut notify::RecommendedWatcher, root: &Path) {
    use notify::{RecursiveMode, Watcher as _};
    let excluded = config().excluded;
    #[cfg(target_os = "linux")]
    let budget = inotify_watch_budget();
    // BFS so top-level folders across the tree get watches before one deep subtree
    // consumes the entire inotify watch budget.
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        if WATCH_LIMIT.load(Ordering::Relaxed) {
            return;
        }
        #[cfg(target_os = "linux")]
        if WATCHED.load(Ordering::Relaxed) as usize >= budget {
            WATCH_LIMIT.store(true, Ordering::Relaxed);
            return;
        }
        if excluded.iter().any(|e| crate::util::path_starts_with(&dir, e)) {
            continue;
        }
        match watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                WATCHED.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) if matches!(e.kind, notify::ErrorKind::MaxFilesWatch) => {
                WATCH_LIMIT.store(true, Ordering::Relaxed);
                return;
            }
            Err(_) => continue,
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name();
            if NO_LIVE_WATCH.iter().any(|n| name == *n) {
                continue;
            }
            queue.push_back(e.path());
        }
    }
}

/// Windows: folders the NTFS journal reports changed since the saved
/// position (read without admin rights). A lost position means a rebuild.
#[cfg(windows)]
fn catch_up_offline() {
    let journals = changes().journals.clone();
    let mut dirs = Vec::new();
    let mut moved = HashMap::new();
    let mut lost = false;
    for (root, (id, next)) in journals {
        let root_path = PathBuf::from(&root);
        match folderfox_win::usn::changed_folders(&root_path, id, next, 200_000) {
            Ok((frns, at)) => {
                for frn in frns {
                    if let Some(p) = folderfox_win::usn::path_of_id(&root_path, frn) {
                        dirs.push(p);
                    }
                }
                moved.insert(root, (id, at));
            }
            Err(folderfox_win::usn::JournalGap::Lost) => lost = true,
            Err(folderfox_win::usn::JournalGap::Unreadable) => {}
        }
    }
    dirs.sort();
    dirs.dedup();
    if !dirs.is_empty() {
        refresh_dirs(dirs);
    }
    {
        let mut c = changes();
        for (root, pos) in moved {
            if c.journals.get(&root) != Some(&pos) {
                c.journals.insert(root, pos);
                c.dirty = true;
            }
        }
        save_changes(&mut c);
    }
    if lost {
        let _ = rebuild_all();
    }
}

/// Linux: compares every indexed folder's mtime with the one stored at the
/// build (`dirs.tsv`) or at its last listing, and lists the changed ones.
#[cfg(not(windows))]
fn catch_up_offline() {
    use std::io::BufRead as _;
    let Some(list) = index_dir().map(|d| d.join("dirs.tsv")) else { return };
    let Ok(f) = std::fs::File::open(&list) else { return };
    let mut changed = Vec::new();
    let gone = crate::index_changes::GONE;
    // Mtimes of the folders listed since the build, read once.
    let listed: HashMap<String, i64> =
        changes().dirs.iter().map(|(k, st)| (k.clone(), st.mtime)).collect();
    for line in io::BufReader::new(f).lines().map_while(Result::ok) {
        let Some((m, path)) = line.split_once('\t') else { continue };
        let stored = listed.get(&crate::index_changes::key(path)).copied().unwrap_or_else(|| m.parse().unwrap_or(0));
        let path = PathBuf::from(path);
        let now = std::fs::metadata(&path).map(|m| crate::index_changes::mtime_secs(&m)).unwrap_or(gone);
        if now != stored {
            changed.push(path);
        }
    }
    // Folders found since the build are not in the list: check them too.
    let extra: Vec<(PathBuf, i64)> = changes()
        .dirs
        .values()
        .filter(|s| s.children.is_some())
        .map(|s| (s.path.clone(), s.mtime))
        .collect();
    for (path, stored) in extra {
        let now = std::fs::metadata(&path).map(|m| crate::index_changes::mtime_secs(&m)).unwrap_or(gone);
        if now != stored {
            changed.push(path);
        }
    }
    changed.sort();
    changed.dedup();
    if !changed.is_empty() {
        refresh_dirs(changed);
    }
    save_changes(&mut changes());
}

/// Saves the change layer (on exit).
pub fn flush() {
    crate::folder_sizes::save();
    save_changes(&mut changes());
}

// ------------------------------------------------------------------ status

static BUILDING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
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
    }
    s.watch_limit = WATCH_LIMIT.load(Ordering::Relaxed);
    if let Ok(c) = CHANGES.try_lock() {
        s.changed_dirs = c.len();
        s.changed_entries = c.entry_count();
    }
    if let Some(file) = index_file()
        && let Ok(idx) = Index::open(&file)
    {
        s.records = Some(idx.meta.records);
        s.built = Some(UNIX_EPOCH + Duration::from_secs(idx.meta.built));
        s.bytes = idx.meta.file_len;
    }
    s
}

pub fn exists() -> bool {
    index_file().is_some_and(|f| f.is_file())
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

/// Folders skipped whatever their file system.
fn pruned_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut out: Vec<PathBuf> =
            ["/proc", "/sys", "/dev", "/run", "/tmp", "/var/tmp", "/var/cache", "/lost+found"].iter().map(PathBuf::from).collect();
        out.extend(pruned_mounts(&|_| true));
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// What is indexed: the root file system on Linux, the fixed drives on Windows.
pub fn default_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        crate::fs::all_drives().into_iter().filter(|d| d.kind == crate::fs::DriveKind::Fixed).map(|d| d.path).collect()
    }
    #[cfg(not(windows))]
    {
        vec![PathBuf::from("/")]
    }
}

/// Drives that can be left out of the index one by one: root and caption.
pub fn drives() -> Vec<(PathBuf, String)> {
    crate::fs::all_drives()
        .into_iter()
        .filter(|d| d.kind == crate::fs::DriveKind::Fixed && d.mounted && (cfg!(windows) || d.path != Path::new("/")))
        .map(|d| {
            let root = d.path.display().to_string();
            let label = if d.label.is_empty() || d.label == root { root } else { format!("{} ({root})", d.label) };
            (d.path, label)
        })
        .collect()
}

/// Windows folders no one searches in.
fn skip_name(name: &str) -> bool {
    cfg!(windows) && (name.eq_ignore_ascii_case("$Recycle.Bin") || name.eq_ignore_ascii_case("System Volume Information"))
}

/// Folders never indexed: pruned system paths and the user's exclusions.
pub(crate) fn skip_list() -> Vec<PathBuf> {
    let mut skip = pruned_paths();
    skip.extend(config().excluded);
    skip
}

/// Whether a path found some other way (the MFT) belongs in the index.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn keeps(path: &str, skip: &[PathBuf]) -> bool {
    if path.split(['\\', '/']).any(skip_name) {
        return false;
    }
    let p = Path::new(path);
    !skip.iter().any(|s| crate::util::path_starts_with(p, s))
}

/// Walks `roots` into `rec` (used for drives the MFT cannot read).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn walk_roots(roots: &[PathBuf], skip: &[PathBuf], rec: &mut Records) {
    let cancel = AtomicBool::new(false);
    let mut times = Vec::new();
    for r in roots {
        walk(r, skip, rec, &mut times, &cancel);
    }
}

/// Records `root` and everything under it (links are recorded, not followed).
fn walk(root: &Path, skip: &[PathBuf], out: &mut Records, dir_times: &mut Vec<(i64, String)>, cancel: &AtomicBool) {
    let Some(text) = root.to_str() else { return };
    if skip.iter().any(|s| crate::util::path_starts_with(root, s)) {
        return;
    }
    out.push(true, text);
    // Folder mtimes for the Linux sweep (Windows reads the journal instead).
    let keep_times = !cfg!(windows);
    if keep_times && let Ok(m) = std::fs::metadata(root) {
        dir_times.push((crate::index_changes::mtime_secs(&m), text.to_string()));
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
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
            if is_dir && skip.iter().any(|s| crate::util::path_eq(&path, s)) {
                continue;
            }
            out.push(is_dir, text);
            PROGRESS.fetch_add(1, Ordering::Relaxed);
            if is_dir {
                if keep_times && let Ok(m) = item.metadata() {
                    dir_times.push((crate::index_changes::mtime_secs(&m), text.to_string()));
                }
                stack.push(path);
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
/// `publish(built)` runs right before the new file replaces the old one, so
/// the change layer for it is on disk first.
fn write_index(records: &Records, file: &Path, publish: &mut dyn FnMut(u64)) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Per process: the elevated MFT builder may write at the same time.
    let tmp = file.with_extension(format!("part.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    // Always later than the index it replaces: other processes notice it.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let built = now.max(built_secs() + 1);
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
                let lower = String::from_utf8_lossy(&rec[1..]).to_lowercase();
                trigrams(lower.as_bytes(), &mut tris);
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
    publish(built);
    // Windows refuses to replace a file a search has open: retry a moment.
    let mut last = None;
    for _ in 0..20 {
        match std::fs::rename(&tmp, file) {
            Ok(()) => {
                *META_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Ok(());
            }
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last.unwrap_or_else(|| io::Error::other("rename")))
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
        if let Some((cp, cl, cm, cached)) = META_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && cp == path
            && *cl == len
            && *cm == mtime
        {
            return Ok(Index { file, meta: cached.clone() });
        }
        if len < HEADER + FOOTER {
            return Err(bad());
        }
        let mut head = [0u8; HEADER as usize];
        file.read_exact(&mut head)?;
        if &head[..8] != MAGIC || u32_at(&head, 8) != VERSION {
            return Err(bad());
        }
        let (records, built) = (u64_at(&head, 16), u64_at(&head, 24));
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
    let lower = path.to_lowercase();
    let norm;
    let target = if whole_path {
        norm = lower.replace('\\', "/");
        norm.as_str()
    } else {
        lower.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(&lower)
    };
    if wild {
        crate::everything::name_matches(q_norm, target)
    } else {
        target.contains(q_norm)
    }
}

/// Snapshot hits without the entries that are gone, plus the matching
/// entries of changed folders (first, as they are the newest).
#[cfg(test)]
fn merge_changes(
    base: Vec<(PathBuf, bool)>,
    query: &str,
    limit: usize,
    changes: &Changes,
    cancelled: &dyn Fn() -> bool,
) -> Vec<(PathBuf, bool)> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let whole_path = q.contains(['/', '\\']);
    let wild = q.contains(['*', '?']);
    let q_norm = if whole_path { q.replace('\\', "/") } else { q };
    let mut out = Vec::with_capacity(base.len().min(limit));
    let mut seen: HashSet<String> = HashSet::new();
    for (n, (path, is_dir)) in changes.entries().enumerate() {
        if out.len() >= limit || (n % 4096 == 0 && cancelled()) {
            return out;
        }
        if path_matches_query(&path.to_string_lossy(), &q_norm, whole_path, wild)
            && seen.insert(crate::index_changes::key(&path.to_string_lossy()))
        {
            out.push((path, is_dir));
        }
    }
    for (path, is_dir) in base {
        if out.len() >= limit {
            break;
        }
        if changes.visible(&path) && seen.insert(crate::index_changes::key(&path.to_string_lossy())) {
            out.push((path, is_dir));
        }
    }
    out
}

/// Searches FolderFox's own index: the snapshot on disk with the changes
/// made since it was built. Applies visibility filtering *before* stopping at
/// `limit` so deleted prefixes never starve visible matches in later blocks.
pub fn search(query: &str, limit: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<(PathBuf, bool)>, String> {
    let file = index_file().ok_or("no data dir")?;
    if !file.is_file() {
        return Err(tr("индекс FolderFox ещё не построен (Настройки → Поиск)").into());
    }
    let q = query.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let whole_path = q.contains(['/', '\\']);
    let wild = q.contains(['*', '?']);
    let q_norm = if whole_path { q.replace('\\', "/") } else { q.clone() };
    let mut out = Vec::with_capacity(limit.min(256));
    let mut seen: HashSet<String> = HashSet::new();
    let mut idx = Index::open(&file).map_err(|e| e.to_string())?;
    let c = changes();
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
    let mut candidates = candidate_blocks(&mut idx, &q)?;
    if cfg!(windows) && whole_path && q.contains('/') {
        let q_bs = q.replace('/', "\\");
        let extra = candidate_blocks(&mut idx, &q_bs)?;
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
    let mut lists = Vec::new();
    for t in tris {
        match idx.postings(t).map_err(|e| e.to_string())? {
            Some(l) => lists.push(l),
            None => return Ok(Vec::new()),
        }
    }
    lists.sort_by_key(Vec::len);
    let mut acc = lists[0].clone();
    for l in &lists[1..] {
        acc = intersect(&acc, l);
    }
    Ok(acc)
}

#[cfg(test)]
fn search_in(idx: &mut Index, query: &str, limit: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<(PathBuf, bool)>, String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let whole_path = q.contains(['/', '\\']);
    let wild = q.contains(['*', '?']);
    let q_norm = if whole_path { q.replace('\\', "/") } else { q.clone() };
    let mut candidates = candidate_blocks(idx, &q)?;
    if cfg!(windows) && whole_path && q.contains('/') {
        let q_bs = q.replace('/', "\\");
        let extra = candidate_blocks(idx, &q_bs)?;
        if !extra.is_empty() {
            candidates.extend(extra);
            candidates.sort_unstable();
            candidates.dedup();
        }
    }
    let mut out = Vec::new();
    for b in candidates {
        if cancelled() {
            break;
        }
        let raw = idx.block(b as usize).map_err(|e| e.to_string())?;
        for rec in raw.split(|&x| x == 0).filter(|r| r.len() > 1) {
            let path = String::from_utf8_lossy(&rec[1..]);
            if path_matches_query(&path, &q_norm, whole_path, wild) {
                out.push((PathBuf::from(path.into_owned()), rec[0] == b'd'));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
    }
    Ok(out)
}

// --------------------------------------------------------------- building

/// Whether a path is `dir` or inside it, on the strings of the index.
fn under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        let p = path.to_lowercase();
        let d = dir.to_lowercase();
        p == d || (p.starts_with(&d) && p[d.len()..].starts_with(['/', '\\'])) || (d.is_empty() && !p.is_empty())
    } else {
        path == dir
            || (path.starts_with(dir) && path[dir.len()..].starts_with(['/', '\\']))
            || (dir.is_empty() && !path.is_empty())
    }
}

/// Runs `job` on a background thread unless a build is running.
fn spawn_job(job: impl FnOnce(&AtomicBool) -> Result<(), String> + Send + 'static) -> Result<(), String> {
    if crate::mft_build::running() || BUILDING.swap(true, Ordering::SeqCst) {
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
    let skip = skip_list();
    // Journal positions before the walk: whatever changes during it is
    // read from the journal afterwards.
    let journals = journal_positions(roots);
    let mut rec = Records::default();
    let mut dir_times = Vec::new();
    for root in roots {
        walk(root, &skip, &mut rec, &mut dir_times, cancel);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    rec.sort();
    write_dir_times(&dir_times);
    write_index(&rec, &file, &mut |built| reset_changes(built, journals.clone())).map_err(|e| e.to_string())

}

/// Current NTFS journal position of every root's volume (Windows).
pub fn journal_positions(roots: &[PathBuf]) -> HashMap<String, (u64, i64)> {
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
fn write_dir_times(dirs: &[(i64, String)]) {
    if cfg!(windows) {
        return;
    }
    let Some(f) = index_dir().map(|d| d.join("dirs.tsv")) else { return };
    let mut text = String::with_capacity(dirs.len() * 48);
    for (m, p) in dirs {
        if !p.contains(['\n', '\t']) {
            text.push_str(&m.to_string());
            text.push('\t');
            text.push_str(p);
            text.push('\n');
        }
    }
    let _ = crate::util::write_bytes_atomic(&f, text.as_bytes(), false);
}

/// Writes an index built elsewhere (the elevated MFT builder) and starts
/// the change layer at the given journal positions.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn write_built(mut rec: Records, journals: HashMap<String, (u64, i64)>) -> Result<(), String> {
    let file = index_file().ok_or("no data dir")?;
    rec.sort();
    write_index(&rec, &file, &mut |built| reset_changes(built, journals.clone())).map_err(|e| e.to_string())
}

/// Scans `dir` again: its paths in the index are replaced by what is on
/// disk now (nothing when it is excluded); the rest of the index is kept.
pub fn rescan(dir: PathBuf) -> Result<(), String> {
    spawn_job(move |cancel| rescan_now(&dir, cancel))
}

fn rescan_now(dir: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let file = index_file().ok_or("no data dir")?;
    let Some(dir_text) = dir.to_str() else { return Err(tr("путь не в UTF-8").into()) };
    let old = if file.is_file() {
        Index::open(&file).and_then(|mut i| i.all_records()).map_err(|e| e.to_string())?
    } else {
        Records::default()
    };
    let mut rec = Records::default();
    for i in 0..old.spans.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        let r = old.get(i);
        let path = String::from_utf8_lossy(&r[1..]);
        if !under(&path, dir_text) {
            rec.push(r[0] == b'd', &path);
        }
    }
    let mut skip = pruned_paths();
    skip.extend(config().excluded);
    let mut dir_times = Vec::new();
    walk(dir, &skip, &mut rec, &mut dir_times, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    rec.sort();
    // Changes inside `dir` are in the new snapshot; the others stay.
    write_index(&rec, &file, &mut |built| {
        let mut c = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        c.forget_under(dir);
        c.built = built;
        c.dirty = false;
        write_changes(&c);
    })
    .map_err(|e| e.to_string())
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
    *META_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner()) = Changes::new(0);
    if let Some(d) = index_dir() {
        let _ = std::fs::remove_file(d.join("changes.json"));
        let _ = std::fs::remove_file(d.join("dirs.tsv"));
    }
    match index_file() {
        Some(f) if f.exists() => std::fs::remove_file(f).map_err(|e| e.to_string()),
        _ => Ok(()),
    }
}

/// Trims the working set (idle tray mode); the index keeps nothing big in memory.
#[allow(dead_code)]
pub fn release_memory() {
    #[cfg(windows)]
    folderfox_win::memory::trim_working_set();
}

/// At start: the live watcher (with the catch-up of what changed while
/// FolderFox was closed), and a rebuild in the background when the index is
/// older than [`STALE_AFTER`] or its change layer overflowed.
pub fn refresh_if_stale() {
    if !exists() {
        return;
    }
    start_live_watcher();
    let stale = status().built.is_some_and(|built| built.elapsed().is_ok_and(|age| age > STALE_AFTER));
    if stale || changes().overflow {
        let _ = rebuild_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn records(paths: &[(&str, bool)]) -> Records {
        let mut r = Records::default();
        for (p, d) in paths {
            r.push(*d, p);
        }
        r.sort();
        r
    }

    #[test]
    fn varints_round_trip() {
        let mut b = Vec::new();
        for v in [0, 1, 127, 128, 300, u32::MAX] {
            varint(&mut b, v);
        }
        let mut pos = 0;
        let back: Vec<u32> = std::iter::from_fn(|| read_varint(&b, &mut pos)).collect();
        assert_eq!(back, [0, 1, 127, 128, 300, u32::MAX]);
    }

    #[test]
    fn builds_and_searches() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.bin");
        // Enough paths for many blocks.
        let mut paths: Vec<(String, bool)> = (0..2000).map(|i| (format!("/data/set{}/file{i}.txt", i % 7), false)).collect();
        paths.push(("/home/me/Проекты/FolderFox".into(), true));
        paths.push(("/home/me/Проекты/FolderFox/README.md".into(), false));
        paths.push(("/home/me/notes/folderfox-ideas.txt".into(), false));
        let refs: Vec<(&str, bool)> = paths.iter().map(|(p, d)| (p.as_str(), *d)).collect();
        write_index(&records(&refs), &file, &mut |_| {}).unwrap();
        let mut idx = Index::open(&file).unwrap();
        assert_eq!(idx.meta.records, 2003);
        let never = || false;
        let names = |r: Vec<(PathBuf, bool)>| r.into_iter().map(|(p, _)| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        let found = names(search_in(&mut idx, "FOLDERFOX", 100, &never).unwrap());
        assert_eq!(found, ["/home/me/notes/folderfox-ideas.txt", "/home/me/Проекты/FolderFox"]);
        let found = search_in(&mut idx, "folderfox", 100, &never).unwrap();
        assert!(found.iter().any(|(p, d)| *d && p.ends_with("FolderFox")));
        // Whole-path query, Cyrillic, wildcard, short query, missing trigram.
        assert_eq!(names(search_in(&mut idx, "проекты/folderfox/read", 10, &never).unwrap()), ["/home/me/Проекты/FolderFox/README.md"]);
        assert_eq!(search_in(&mut idx, "file1999.txt", 10, &never).unwrap().len(), 1);
        assert_eq!(search_in(&mut idx, "*.md", 10, &never).unwrap().len(), 1);
        assert_eq!(search_in(&mut idx, "e1", 5, &never).unwrap().len(), 5);
        assert!(search_in(&mut idx, "zzzqqq", 10, &never).unwrap().is_empty());
        // Compressed: well below the raw size of the paths.
        let raw: usize = paths.iter().map(|(p, _)| p.len() + 2).sum();
        assert!(std::fs::metadata(&file).unwrap().len() < raw as u64, "not compressed");
        // Rewriting from the index itself keeps everything.
        let all = idx.all_records().unwrap();
        assert_eq!(all.spans.len(), 2003);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `cargo test index_real -- --ignored --nocapture`: speed and size on /usr.
    #[test]
    #[ignore]
    fn index_real_tree() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-real-{}", std::process::id()));
        let file = dir.join("index.bin");
        let t = std::time::Instant::now();
        let mut rec = Records::default();
        walk(Path::new("/usr"), &[], &mut rec, &mut Vec::new(), &AtomicBool::new(false));
        let walked = t.elapsed();
        rec.sort();
        write_index(&rec, &file, &mut |_| {}).unwrap();
        let built = t.elapsed();
        let raw: usize = rec.data.len() + rec.spans.len();
        let size = std::fs::metadata(&file).unwrap().len();
        let mut idx = Index::open(&file).unwrap();
        let t2 = std::time::Instant::now();
        let hits = search_in(&mut idx, "python", 2000, &|| false).unwrap().len();
        let q1 = t2.elapsed();
        let t3 = std::time::Instant::now();
        let hits2 = search_in(&mut idx, "libssl", 2000, &|| false).unwrap().len();
        let q2 = t3.elapsed();
        eprintln!(
            "paths {} walk {walked:?} total {built:?} raw {raw} index {size} ({:.0}%) | python {hits} in {q1:?} | libssl {hits2} in {q2:?}",
            rec.spans.len(),
            size as f64 * 100.0 / raw as f64
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn under_matches_whole_components() {
        assert!(under("/a/b", "/a"));
        assert!(under("/a", "/a/"));
        assert!(!under("/ab", "/a"));
        assert!(under("C:\\x\\y", "C:\\x"));
    }

    #[test]
    fn walks_with_exclusions() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("keep/sub")).unwrap();
        std::fs::create_dir_all(dir.join("skip/sub")).unwrap();
        std::fs::write(dir.join("keep/sub/a.txt"), "").unwrap();
        std::fs::write(dir.join("skip/sub/b.txt"), "").unwrap();
        let mut rec = Records::default();
        walk(&dir, &[dir.join("skip")], &mut rec, &mut Vec::new(), &AtomicBool::new(false));
        let all: Vec<String> = (0..rec.spans.len()).map(|i| String::from_utf8_lossy(&rec.get(i)[1..]).into_owned()).collect();
        assert!(all.iter().any(|p| p.ends_with("a.txt")));
        assert!(!all.iter().any(|p| p.contains("skip")), "{all:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mft_paths_follow_exclusions() {
        let skip = vec![PathBuf::from("/data/skip")];
        assert!(keeps("/data/keep/a.txt", &skip));
        assert!(!keeps("/data/skip", &skip));
        assert!(!keeps("/data/skip/sub/b.txt", &skip));
        assert!(keeps("/data/skipped.txt", &skip));
        if cfg!(windows) {
            assert!(!keeps(r"C:\$Recycle.Bin\x", &[]));
        }
    }

    #[test]
    fn open_rejects_corrupt_and_truncated_buffers() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-bad-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        for (name, bytes) in [
            ("short.bin", b"FNR".as_slice()),
            ("bad-magic.bin", b"XXXX\x01\x00\x00\x00\x00\x00\x00\x00".as_slice()),
            ("bad-footer.bin", b"FNRI\x02\x00\x00\x00\xff\xff\xff\xff\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".as_slice()),
        ] {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            assert!(Index::open(&p).is_err(), "{name} should fail cleanly");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_hide_gone_hits_and_add_new_ones() {
        use crate::index_changes::{Child, DirState, key};
        let base = vec![(PathBuf::from("/g/old.dem"), false), (PathBuf::from("/g/deleted.dem"), false)];
        let mut c = Changes::new(1);
        c.dirs.insert(
            key("/g"),
            DirState {
                path: "/g".into(),
                mtime: 0,
                children: Some(vec![
                    Child { name: "new.dem".into(), is_dir: false },
                    Child { name: "old.dem".into(), is_dir: false },
                ]),
            },
        );
        let hits = merge_changes(base, ".dem", 10, &c, &|| false);
        let paths: Vec<_> = hits.iter().map(|h| h.0.clone()).collect();
        assert!(paths.contains(&PathBuf::from("/g/new.dem")));
        assert!(paths.contains(&PathBuf::from("/g/old.dem")));
        assert!(!paths.contains(&PathBuf::from("/g/deleted.dem")));
        assert_eq!(paths.len(), 2);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod inotify_budget_tests {
    use super::*;

    #[test]
    fn inotify_budget_env_and_limit() {
        // Environment override wins when positive and is capped at 1M.
        assert_eq!(inotify_budget_from(Some("1000"), Some("524288")), 1000);
        assert_eq!(inotify_budget_from(Some("5000000"), Some("524288")), 1_000_000);
        // Invalid env values fall back to the quarter-of-system-limit rule.
        assert_eq!(inotify_budget_from(Some("0"), Some("65536")), 16_384);
        assert_eq!(inotify_budget_from(Some("-5"), Some("65536")), 16_384);
        assert_eq!(inotify_budget_from(Some("abc"), Some("65536")), 16_384);
        // Quarter of max_user_watches, clamped to 512..=65536.
        assert_eq!(inotify_budget_from(None, Some("65536")), 16_384);
        assert_eq!(inotify_budget_from(None, Some("10000")), 2500);
        assert_eq!(inotify_budget_from(None, Some("1000")), 512);
        assert_eq!(inotify_budget_from(None, Some("524288")), 65_536);
        // Unreadable/unparsable file falls back to 8192.
        assert_eq!(inotify_budget_from(None, None), 8192);
        assert_eq!(inotify_budget_from(None, Some("garbage")), 8192);
    }
}

#[cfg(test)]
mod watch_cmd_tests {
    use super::*;

    #[test]
    fn watch_cmd_unwatch_and_rewatch_real_notify_watcher() {
        let dir = std::env::temp_dir().join(format!("folderfox-watch-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, rx) = std::sync::mpsc::channel::<WatchCmd>();
        let worker = std::thread::spawn(move || {
            let mut watcher = notify::recommended_watcher(|_| {}).expect("recommended_watcher");
            while let Ok(cmd) = rx.recv() {
                handle_watch_cmd(&mut watcher, cmd);
            }
        });

        // Unwatching a drive that was never watched (e.g. USB connected before startup) must return Ok
        // so Windows safe removal is never blocked by WatchNotFound.
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());

        // Attach real OS watcher -> detach (USB eject) -> idempotent repeat detach -> re-attach (USB reconnect).
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Watch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Watch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());

        // Real watcher errors (e.g. watching a nonexistent path) are still surfaced.
        let missing = dir.join("does-not-exist");
        assert!(matches!(
            send_watch_cmd(&tx, |d| WatchCmd::Watch(missing, d), Duration::from_secs(2)),
            Err(WatchCmdErr::Watcher(_))
        ));
        drop(tx);
        worker.join().unwrap();

        // Timeout handling when watcher thread stalls / never acknowledges.
        let (tx2, _rx2) = std::sync::mpsc::channel::<WatchCmd>();
        let err = send_watch_cmd(&tx2, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_millis(20)).unwrap_err();
        assert_eq!(err, WatchCmdErr::TimedOut);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
