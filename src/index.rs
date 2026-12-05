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

fn index_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("FolderFox").join("index"))
}

fn index_file() -> Option<PathBuf> {
    index_dir().map(|d| d.join("index.bin"))
}

// ------------------------------------------------------------------ config

/// How FolderFox's built-in whole-disk index stays up to date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexMode {
    /// Option 1: trigram disk snapshot + real-time filesystem watcher delta (no admin rights).
    #[default]
    LiveWatcher,
    /// Option 2: Windows NTFS MFT + live USN Journal engine (1-to-1 Everything analog).
    NtfsMft,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    /// Active built-in index mode.
    pub mode: IndexMode,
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

/// Switches FolderFox's built-in index mode (`LiveWatcher` or `NtfsMft`) and starts/stops watchers.
pub fn set_mode(mode: IndexMode) -> Result<(), String> {
    let mut c = config();
    c.mode = mode;
    save_config(&c)?;
    match mode {
        IndexMode::LiveWatcher => start_live_watcher(),
        IndexMode::NtfsMft => {
            // Keep live watcher as fallback only if index.bin exists and MFT isn't running.
            if exists() {
                start_live_watcher();
            }
        }
    }
    Ok(())
}

/// Whether `path` is left out of the index (itself or a folder above it).
pub fn is_excluded(path: &Path) -> bool {
    config().excluded.iter().any(|e| crate::util::path_starts_with(path, e))
}

// ------------------------------------------------------------ live watcher

const MAX_DELTA_ENTRIES: usize = 25_000;

#[derive(Default)]
struct LiveDelta {
    /// Normalized path key -> (original path, is_dir).
    added: HashMap<String, (PathBuf, bool)>,
    /// Normalized path keys removed or moved away since the last index snapshot.
    removed: HashSet<String>,
    watched_roots: usize,
    running: bool,
}

static LIVE_DELTA: std::sync::LazyLock<Mutex<LiveDelta>> =
    std::sync::LazyLock::new(|| Mutex::new(LiveDelta::default()));
static WATCHER_STOP: AtomicBool = AtomicBool::new(false);

fn norm_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let trimmed = s.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn record_live_event(path: PathBuf, removed: bool, skip: &[PathBuf]) {
    if skip.iter().any(|s| crate::util::path_starts_with(&path, s)) {
        return;
    }
    let key = norm_key(&path);
    if key.is_empty() {
        return;
    }
    let Ok(mut d) = LIVE_DELTA.lock() else { return };
    if removed {
        d.added.remove(&key);
        if d.removed.len() < MAX_DELTA_ENTRIES {
            d.removed.insert(key);
        }
        return;
    }
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            let is_dir = meta.is_dir();
            d.removed.remove(&key);
            if d.added.len() < MAX_DELTA_ENTRIES {
                d.added.insert(key, (path, is_dir));
            }
        }
        Err(_) => {
            // Path disappeared (e.g. RenameFrom source).
            d.added.remove(&key);
            if d.removed.len() < MAX_DELTA_ENTRIES {
                d.removed.insert(key);
            }
        }
    }
}

fn clear_live_delta() {
    if let Ok(mut d) = LIVE_DELTA.lock() {
        d.added.clear();
        d.removed.clear();
    }
}

/// Starts background recursive filesystem watchers (`ReadDirectoryChangesW` on Windows,
/// `inotify` on Linux) on local index roots so newly created/renamed/deleted files
/// appear immediately in FolderFox's built-in index without Administrator privileges.
pub fn start_live_watcher() {
    {
        let Ok(mut d) = LIVE_DELTA.lock() else { return };
        if d.running {
            return;
        }
        d.running = true;
    }
    WATCHER_STOP.store(false, Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("folderfox-live-index".into()).spawn(move || {
        use notify::{EventKind, RecursiveMode, Watcher as _};
        let (tx, rx) = std::sync::mpsc::channel();
        let Ok(mut watcher) = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        }) else {
            if let Ok(mut d) = LIVE_DELTA.lock() {
                d.running = false;
            }
            return;
        };
        let mut skip = pruned_paths();
        skip.extend(config().excluded);
        let roots = live_watch_roots();
        let mut count = 0usize;
        for root in &roots {
            if watcher.watch(root, RecursiveMode::Recursive).is_ok() {
                count += 1;
            }
        }
        if let Ok(mut d) = LIVE_DELTA.lock() {
            d.watched_roots = count;
        }
        while !WATCHER_STOP.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Ok(ev)) => {
                    let is_remove = matches!(ev.kind, EventKind::Remove(_));
                    let is_change = matches!(
                        ev.kind,
                        EventKind::Create(_)
                            | EventKind::Remove(_)
                            | EventKind::Modify(notify::event::ModifyKind::Name(_))
                    );
                    if !is_change {
                        continue;
                    }
                    for path in ev.paths {
                        record_live_event(path, is_remove, &skip);
                    }
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(watcher);
        if let Ok(mut d) = LIVE_DELTA.lock() {
            d.running = false;
            d.watched_roots = 0;
        }
    });
}

fn live_watch_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        default_roots()
    }
    #[cfg(not(windows))]
    {
        // Watching `/` recursively exhausts Linux inotify user_watches; watch user home instead.
        dirs::home_dir().into_iter().collect()
    }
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
    /// Number of roots actively watched by Option 1 (`LiveWatcher`).
    pub watcher_roots: usize,
    /// Pending live-watcher additions / removals layered on top of `index.bin`.
    pub delta_added: usize,
    pub delta_removed: usize,
}

pub fn status() -> Status {
    let mut s = Status {
        building: BUILDING.load(Ordering::Relaxed).then(|| PROGRESS.load(Ordering::Relaxed)),
        error: LAST_ERROR.lock().ok().and_then(|e| e.clone()),
        ..Status::default()
    };
    if let Ok(d) = LIVE_DELTA.lock() {
        s.watcher_roots = d.watched_roots;
        s.delta_added = d.added.len();
        s.delta_removed = d.removed.len();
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
        || LIVE_DELTA.lock().is_ok_and(|d| !d.added.is_empty())
}

// ----------------------------------------------------------------- records

/// Paths packed into one buffer: each record is a flag byte (`d` folder,
/// `f` anything else) followed by the UTF-8 path.
#[derive(Default)]
struct Records {
    data: Vec<u8>,
    spans: Vec<(usize, u32)>,
}

impl Records {
    fn push(&mut self, is_dir: bool, path: &str) {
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
        if let Ok(text) = std::fs::read_to_string("/proc/mounts") {
            for line in text.lines() {
                let mut it = line.split(' ');
                let (_, point, fstype) = (it.next(), it.next(), it.next());
                if let (Some(point), Some(fstype)) = (point, fstype)
                    && PRUNE_FS.contains(&fstype)
                {
                    out.push(PathBuf::from(point.replace("\\040", " ")));
                }
            }
        }
        out.retain(|p| p != Path::new("/"));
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

/// Windows folders no one searches in.
fn skip_name(name: &str) -> bool {
    cfg!(windows) && (name.eq_ignore_ascii_case("$Recycle.Bin") || name.eq_ignore_ascii_case("System Volume Information"))
}

/// Records `root` and everything under it (links are recorded, not followed).
fn walk(root: &Path, skip: &[PathBuf], out: &mut Records, cancel: &AtomicBool) {
    let Some(text) = root.to_str() else { return };
    if skip.iter().any(|s| crate::util::path_starts_with(root, s)) {
        return;
    }
    out.push(true, text);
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
fn write_index(records: &Records, file: &Path) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("part");
    let result = (|| -> io::Result<()> {
        let mut w = BufWriter::new(std::fs::File::create(&tmp)?);
        let built = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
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

fn merge_live_delta(
    base: Vec<(PathBuf, bool)>,
    query: &str,
    limit: usize,
    added: &HashMap<String, (PathBuf, bool)>,
    removed: &HashSet<String>,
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

    // Put brand-new live-watched paths first so freshly created/downloaded files appear immediately.
    for (key, (path, is_dir)) in added {
        if out.len() >= limit {
            break;
        }
        let s = path.to_string_lossy();
        if path_matches_query(&s, &q_norm, whole_path, wild) && seen.insert(key.clone()) {
            out.push((path.clone(), *is_dir));
        }
    }

    for (path, is_dir) in base {
        if out.len() >= limit {
            break;
        }
        let key = norm_key(&path);
        if removed.contains(&key) {
            continue;
        }
        if seen.insert(key) {
            out.push((path, is_dir));
        }
    }
    out
}

/// Searches FolderFox's built-in index:
/// - In `IndexMode::NtfsMft` (Windows): queries the live NTFS MFT+USN engine first if active;
/// - Otherwise (or as fallback): merges the real-time `LiveDelta` watcher layer with `index.bin`.
pub fn search(query: &str, limit: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<(PathBuf, bool)>, String> {
    if config().mode == IndexMode::NtfsMft
        && let Ok(hits) = crate::mft_daemon::search(query, limit)
    {
        return Ok(hits);
    }
    let file = index_file().ok_or("no data dir")?;
    let (added, removed) = match LIVE_DELTA.lock() {
        Ok(d) => (d.added.clone(), d.removed.clone()),
        Err(_) => (HashMap::new(), HashSet::new()),
    };
    let base = if file.is_file() {
        let mut idx = Index::open(&file).map_err(|e| e.to_string())?;
        search_in(&mut idx, query, limit, cancelled)?
    } else if !added.is_empty() {
        Vec::new()
    } else {
        return Err(tr("индекс FolderFox ещё не построен (Настройки → Поиск)").into());
    };
    Ok(merge_live_delta(base, query, limit, &added, &removed))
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
    if BUILDING.swap(true, Ordering::SeqCst) {
        return Err(tr("индекс уже строится").into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    PROGRESS.store(0, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("folderfox-index".into())
        .spawn(move || {
            let result = if CANCEL.load(Ordering::Relaxed) {
                Err(tr("отменено").into())
            } else {
                job(&CANCEL)
            };
            if let Ok(mut e) = LAST_ERROR.lock() {
                *e = result.err();
            }
            BUILDING.store(false, Ordering::SeqCst);
        })
        .map(|_| ())
        .map_err(|e| {
            BUILDING.store(false, Ordering::SeqCst);
            e.to_string()
        })
}

/// Builds the index from scratch, in the background.
pub fn rebuild_all() -> Result<(), String> {
    spawn_job(|cancel| build_from(&default_roots(), cancel))
}

fn build_from(roots: &[PathBuf], cancel: &AtomicBool) -> Result<(), String> {
    let file = index_file().ok_or("no data dir")?;
    let mut skip = pruned_paths();
    skip.extend(config().excluded);
    let mut rec = Records::default();
    for root in roots {
        walk(root, &skip, &mut rec, cancel);
    }
    rec.sort();
    write_index(&rec, &file).map_err(|e| e.to_string())?;
    clear_live_delta();
    Ok(())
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
    walk(dir, &skip, &mut rec, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Err(tr("отменено").into());
    }
    rec.sort();
    write_index(&rec, &file).map_err(|e| e.to_string())?;
    clear_live_delta();
    Ok(())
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
    clear_live_delta();
    match index_file() {
        Some(f) if f.exists() => std::fs::remove_file(f).map_err(|e| e.to_string()),
        _ => Ok(()),
    }
}

/// At start: rebuild an index older than a day, in the background.
/// Releases any in-memory hot search cache (called when entering idle background
/// tray mode so resident RAM drops to minimum).
#[allow(dead_code)]
pub fn release_memory() {
    #[cfg(windows)]
    {
        if let Ok(mut guard) = HOT_SOA.lock() {
            *guard = Vec::new();
        }
        folderfox_win::memory::trim_working_set();
    }
}

#[cfg(windows)]
static HOT_SOA: Mutex<Vec<folderfox_win::nameindex::SoaIndex>> = Mutex::new(Vec::new());

/// Attempts an unprivileged USN catch-up on any loaded hot SoA indexes (takes ~0.2 s
/// instead of walking whole drives). Returns `(refreshed_dirs, had_gap)`.
/// When `catch_up_usn` reports a journal ID change or cursor gap (`Err(())`),
/// the stale volume index is dropped so the next rebuild recreates a clean snapshot (`FEN-013.1`).
#[cfg(windows)]
#[allow(dead_code)]
pub fn catch_up_usn_checked() -> (usize, bool) {
    let Ok(mut guard) = HOT_SOA.lock() else { return (0, false) };
    let mut total = 0usize;
    let mut had_gap = false;
    guard.retain_mut(|idx| match idx.catch_up_usn(50_000) {
        Ok(n) => {
            total += n;
            true
        }
        Err(()) => {
            had_gap = true;
            false
        }
    });
    (total, had_gap)
}

#[cfg(windows)]
#[allow(dead_code)]
pub fn catch_up_usn() -> usize {
    catch_up_usn_checked().0
}

/// Starts the live filesystem watcher (Option 1) and rebuilds the on-disk snapshot
/// if it is older than [`STALE_AFTER`] or if USN reported a journal ID reset / cursor gap.
pub fn refresh_if_stale() {
    let cfg = config();
    if cfg.mode == IndexMode::LiveWatcher || exists() {
        start_live_watcher();
    }
    #[cfg(windows)]
    let usn_gap = catch_up_usn_checked().1;
    #[cfg(not(windows))]
    let usn_gap = false;
    if usn_gap
        || status()
            .built
            .is_some_and(|built| built.elapsed().is_ok_and(|age| age > STALE_AFTER))
    {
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
        write_index(&records(&refs), &file).unwrap();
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
        walk(Path::new("/usr"), &[], &mut rec, &AtomicBool::new(false));
        let walked = t.elapsed();
        rec.sort();
        write_index(&rec, &file).unwrap();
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
        walk(&dir, &[dir.join("skip")], &mut rec, &AtomicBool::new(false));
        let all: Vec<String> = (0..rec.spans.len()).map(|i| String::from_utf8_lossy(&rec.get(i)[1..]).into_owned()).collect();
        assert!(all.iter().any(|p| p.ends_with("a.txt")));
        assert!(!all.iter().any(|p| p.contains("skip")), "{all:?}");
        let _ = std::fs::remove_dir_all(&dir);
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
    fn live_delta_merges_adds_and_filters_removes() {
        let base = vec![
            (PathBuf::from("F:\\games\\old.dem"), false),
            (PathBuf::from("F:\\games\\deleted.dem"), false),
        ];
        let mut added = HashMap::new();
        let fresh = PathBuf::from("F:\\games\\9114928543.dem");
        added.insert(norm_key(&fresh), (fresh.clone(), false));
        let mut removed = HashSet::new();
        removed.insert(norm_key(Path::new("F:\\games\\deleted.dem")));

        let hits = merge_live_delta(base, ".dem", 10, &added, &removed);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].0, fresh);
        assert_eq!(hits[1].0, PathBuf::from("F:\\games\\old.dem"));
    }
}
