//! Streamed viewer for large text files: a coarse line index built in the
//! background (one byte offset per `BLOCK_LINES` lines, so a 10 GB file costs
//! a few hundred KB), lines fetched on demand by seeking to the nearest
//! indexed offset, and a small LRU of decoded blocks so scrolled-away parts
//! are released. UI-free; the preview shows it with a virtual list.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

/// Lines per index entry and per cached block.
pub const BLOCK_LINES: usize = 256;
/// Characters of a line kept for display.
pub const MAX_LINE_CHARS: usize = 4000;
/// Decoded blocks kept in memory.
const CACHE_BLOCKS: usize = 64;
/// Rough byte budget of the cached blocks (very long lines).
const CACHE_BYTES: usize = 24 << 20;
/// Bytes read per indexing step.
const CHUNK: usize = 4 << 20;
// All block reads run off the UI thread so slow/hung network mounts never stall rendering.
/// Most bytes scanned to decode one block.
const BLOCK_READ_CAP: u64 = 256 << 20;
/// Bytes of a line kept before decoding (a line is cut for display anyway).
const LINE_KEEP: usize = MAX_LINE_CHARS * 4;
const MAX_LOADERS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Enc {
    Utf8,
    Utf16Le,
    Utf16Be,
}

/// (device, inode) of a file where the platform gives one cheaply.
type FileId = Option<(u64, u64)>;

fn file_id(m: &std::fs::Metadata) -> FileId {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

impl Enc {
    fn width(self) -> usize {
        if self == Enc::Utf8 { 1 } else { 2 }
    }
    /// Is the code unit at the start of `u` a line feed?
    fn is_nl(self, u: &[u8]) -> bool {
        match self {
            Enc::Utf8 => u[0] == b'\n',
            Enc::Utf16Le => u[0] == b'\n' && u[1] == 0,
            Enc::Utf16Be => u[0] == 0 && u[1] == b'\n',
        }
    }
}

/// What `open` made of a file.
pub enum Open {
    /// Not larger than the threshold: show it the usual way.
    Small,
    /// Does not look like text.
    Binary,
    Stream(Arc<TextStream>),
}

/// (encoding, bytes to skip) from the first bytes of the file.
fn sniff_bom(head: &[u8]) -> (Enc, u64) {
    if head.starts_with(&[0xFF, 0xFE]) {
        (Enc::Utf16Le, 2)
    } else if head.starts_with(&[0xFE, 0xFF]) {
        (Enc::Utf16Be, 2)
    } else if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (Enc::Utf8, 3)
    } else {
        (Enc::Utf8, 0)
    }
}

fn read_head(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let mut head = vec![0u8; 8192];
    let n = fill(&mut f, &mut head).ok()?;
    head.truncate(n);
    Some(head)
}

/// Reads until `buf` is full or the end of the input.
fn fill(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Opens `path` for streaming when it is larger than `min_size`. `known` is
/// true for files whose extension says text (they skip the UTF-8 check).
pub fn open(path: &Path, known: bool, min_size: u64) -> Open {
    let Ok(meta) = std::fs::metadata(path) else { return Open::Small };
    if !meta.is_file() || meta.len() <= min_size {
        return Open::Small;
    }
    let Some(head) = read_head(path) else { return Open::Small };
    let (enc, _) = sniff_bom(&head);
    if enc == Enc::Utf8 {
        let bad_utf8 = match std::str::from_utf8(&head) {
            Ok(_) => false,
            // A multi-byte character cut by the sniff window is fine.
            Err(e) => e.error_len().is_some(),
        };
        if head.contains(&0) || (!known && bad_utf8) {
            return Open::Binary;
        }
    }
    Open::Stream(TextStream::new(path.to_path_buf(), meta.len(), meta.modified().ok(), file_id(&meta)))
}

#[derive(Default)]
struct Index {
    /// Offset of line `k * BLOCK_LINES`.
    offsets: Vec<u64>,
    /// Complete lines seen.
    newlines: u64,
    /// Bytes scanned so far (absolute file offset).
    scanned: u64,
    last_nl: bool,
    done: bool,
}

struct Lru {
    /// Least recently used first: (block, lines it was read with, lines, approximate bytes).
    items: Vec<(usize, usize, Arc<Vec<String>>, usize)>,
    bytes: usize,
}

impl Lru {
    fn new() -> Self {
        Lru { items: Vec::new(), bytes: 0 }
    }

    /// The block when it was read with exactly `want` lines (a partial
    /// trailing block is only valid for the line count it was read with).
    fn get(&mut self, k: usize, want: usize) -> Option<Arc<Vec<String>>> {
        let pos = self.items.iter().position(|i| i.0 == k && i.1 == want)?;
        let item = self.items.remove(pos);
        let block = item.2.clone();
        self.items.push(item);
        Some(block)
    }

    fn put(&mut self, k: usize, want: usize, block: Arc<Vec<String>>) {
        if let Some(pos) = self.items.iter().position(|i| i.0 == k) {
            self.bytes -= self.items.remove(pos).3;
        }
        let size = block.iter().map(|l| l.len() + 24).sum::<usize>();
        self.bytes += size;
        self.items.push((k, want, block, size));
        while self.items.len() > 1 && (self.items.len() > CACHE_BLOCKS || self.bytes > CACHE_BYTES) {
            self.bytes -= self.items.remove(0).3;
        }
    }

    /// Keeps only blocks made entirely of complete lines among `newlines`.
    fn keep_complete(&mut self, newlines: u64) {
        self.items.retain(|i| (i.0 as u64 + 1) * BLOCK_LINES as u64 <= newlines);
        self.bytes = self.items.iter().map(|i| i.3).sum();
    }
}

struct Inner {
    epoch: u64,
    cancel: Arc<AtomicBool>,
    enc: Enc,
    start: u64,
    size: u64,
    mtime: Option<SystemTime>,
    id: FileId,
    index: Index,
    cache: Lru,
    /// Background block loads in flight: (epoch, block).
    loading: HashSet<(u64, usize)>,
    /// Monotonic count of blocks decoded into `cache` (wakes pollers even if a
    /// load starts and finishes between two poll ticks).
    blocks_loaded: u64,
    /// Indexing stopped on a read error.
    error: bool,
    /// Full re-indexes so far.
    restarts: u32,
}

/// The owner: dropping it stops indexing and loading. Background threads
/// hold only the path and `inner`, never this value.
pub struct TextStream {
    path: PathBuf,
    inner: Arc<Mutex<Inner>>,
}

impl Drop for TextStream {
    fn drop(&mut self) {
        lock(&self.inner).cancel.store(true, Ordering::Relaxed);
    }
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl TextStream {
    fn new(path: PathBuf, size: u64, mtime: Option<SystemTime>, id: FileId) -> Arc<Self> {
        let inner = Inner {
            epoch: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            enc: Enc::Utf8,
            start: 0,
            size,
            mtime,
            id,
            index: Index::default(),
            cache: Lru::new(),
            loading: HashSet::new(),
            blocks_loaded: 0,
            error: false,
            restarts: 0,
        };
        let s = Arc::new(Self { path, inner: Arc::new(Mutex::new(inner)) });
        s.restart(size, mtime, id);
        s
    }

    fn spawn_scan(&self, epoch: u64, cancel: Arc<AtomicBool>, enc: Enc, from: u64) {
        let (path, inner) = (self.path.clone(), self.inner.clone());
        let spawned = std::thread::Builder::new()
            .name("textstream-index".into())
            .spawn(move || scan(&path, &inner, epoch, &cancel, enc, from));
        if spawned.is_err() {
            let mut g = lock(&self.inner);
            g.index.done = true;
            g.error = true;
        }
    }

    /// Drops the index and the cache and indexes the file again.
    fn restart(&self, size: u64, mtime: Option<SystemTime>, id: FileId) {
        let (enc, start) = read_head(&self.path).map(|h| sniff_bom(&h)).unwrap_or((Enc::Utf8, 0));
        let (epoch, cancel) = {
            let mut g = lock(&self.inner);
            g.cancel.store(true, Ordering::Relaxed);
            g.epoch += 1;
            g.restarts += 1;
            g.cancel = Arc::new(AtomicBool::new(false));
            g.enc = enc;
            g.start = start;
            g.size = size;
            g.mtime = mtime;
            g.id = id;
            g.error = false;
            g.index = Index { offsets: vec![start], scanned: start, ..Index::default() };
            g.cache = Lru::new();
            (g.epoch, g.cancel.clone())
        };
        self.spawn_scan(epoch, cancel, enc, start);
    }

    /// The file only grew: keeps the index and continues from where it ended.
    fn resume(&self, size: u64, mtime: Option<SystemTime>) {
        let (epoch, cancel, enc, from) = {
            let mut g = lock(&self.inner);
            g.cancel.store(true, Ordering::Relaxed);
            g.epoch += 1;
            g.cancel = Arc::new(AtomicBool::new(false));
            g.size = size;
            g.mtime = mtime;
            g.error = false;
            g.index.done = false;
            // The last, possibly unterminated line may have grown.
            let newlines = g.index.newlines;
            g.cache.keep_complete(newlines);
            (g.epoch, g.cancel.clone(), g.enc, g.index.scanned)
        };
        self.spawn_scan(epoch, cancel, enc, from);
    }

    /// Lines known so far; all of them once indexing is done.
    pub fn lines(&self) -> usize {
        let g = lock(&self.inner);
        total_lines(&g.index, g.start) as usize
    }

    /// (bytes indexed, file size, done).
    pub fn progress(&self) -> (u64, u64, bool) {
        let g = lock(&self.inner);
        (g.index.scanned, g.size, g.index.done)
    }

    pub fn is_done(&self) -> bool {
        lock(&self.inner).index.done
    }

    /// Indexing stopped on a read error (the index covers what was read).
    pub fn failed(&self) -> bool {
        lock(&self.inner).error
    }

    /// Blocks being loaded in the background.
    pub fn pending(&self) -> usize {
        let g = lock(&self.inner);
        g.loading.iter().filter(|(e, _)| *e == g.epoch).count()
    }

    /// Monotonic count of blocks decoded into cache so UI pollers never miss
    /// fast loads that finish between ticks.
    pub fn blocks_loaded(&self) -> u64 {
        lock(&self.inner).blocks_loaded
    }

    /// The file's size or modification time differs from when it was indexed.
    #[allow(dead_code)] // tests and diagnostics
    pub fn is_stale(&self) -> bool {
        let Ok(m) = std::fs::metadata(&self.path) else { return false };
        let g = lock(&self.inner);
        m.len() != g.size || m.modified().ok() != g.mtime
    }

    /// Follows changes of the file; true when it changed. A file that only
    /// grew keeps its index and continues; shrinking, a replaced file or a
    /// new modification time at the same size indexes from scratch.
    pub fn refresh(&self) -> bool {
        let Ok(m) = std::fs::metadata(&self.path) else { return false };
        let (len, mtime, id) = (m.len(), m.modified().ok(), file_id(&m));
        enum Act {
            Nothing,
            Restart,
            Resume,
        }
        let (changed, act) = {
            let g = lock(&self.inner);
            if id != g.id || len < g.size || (len == g.size && mtime != g.mtime) {
                (true, Act::Restart)
            } else if len > g.size {
                // While indexing is running it reads on to the new end itself.
                (true, if g.index.done { Act::Resume } else { Act::Nothing })
            } else {
                (false, Act::Nothing)
            }
        };
        match act {
            Act::Restart => self.restart(len, mtime, id),
            Act::Resume => self.resume(len, mtime),
            Act::Nothing => {}
        }
        changed
    }

    /// Line `i` ready for display, or `None` while its block is still loading
    /// (it is fetched in the background; ask again later).
    pub fn line(&self, i: usize) -> Option<String> {
        let k = i / BLOCK_LINES;
        let mut g = lock(&self.inner);
        let (from, to, want) = block_span(&g, k)?;
        if let Some(b) = g.cache.get(k, want) {
            return b.get(i % BLOCK_LINES).cloned();
        }
        let _ = (from, to); // Always load off the UI thread so NFS/SMB never stalls rendering.
        let key = (g.epoch, k);
        if g.loading.len() < MAX_LOADERS && g.loading.insert(key) {
            let (path, inner) = (self.path.clone(), self.inner.clone());
            let spawned = std::thread::Builder::new().name("textstream-block".into()).spawn(move || {
                load_block(&path, &inner, k);
                lock(&inner).loading.remove(&key);
            });
            if spawned.is_err() {
                g.loading.remove(&key);
            }
        }
        None
    }

    /// Decodes block `k` (from the cache when present).
    #[allow(dead_code)] // tests and diagnostics
    pub fn block_blocking(&self, k: usize) -> Arc<Vec<String>> {
        load_block(&self.path, &self.inner, k)
    }

    /// (cached blocks, approximate bytes of them).
    #[allow(dead_code)] // tests and diagnostics
    pub fn cache_stats(&self) -> (usize, usize) {
        let g = lock(&self.inner);
        (g.cache.items.len(), g.cache.bytes)
    }

    /// Bytes held by the line index.
    #[allow(dead_code)] // tests and diagnostics
    pub fn index_bytes(&self) -> usize {
        lock(&self.inner).index.offsets.len() * 8
    }

    /// Full re-indexes so far.
    #[allow(dead_code)] // tests and diagnostics
    pub fn restarts(&self) -> u32 {
        lock(&self.inner).restarts
    }

    /// Searches indexed lines case-insensitively starting from `from_line`,
    /// returning the first matching 0-based line index.
    pub fn find_line(&self, query: &str, from_line: usize, backwards: bool, cancel: &AtomicBool) -> Option<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        let total = {
            let g = lock(&self.inner);
            total_lines(&g.index, g.start) as usize
        };
        if total == 0 {
            return None;
        }
        const MAX_SCAN_LINES: usize = 500_000;
        let max_block = (total - 1) / BLOCK_LINES;
        let start = from_line.min(total - 1);
        let start_block = start / BLOCK_LINES;
        let mut scanned = 0usize;

        if !backwards {
            for b in start_block..=max_block {
                if cancel.load(Ordering::Relaxed) || scanned >= MAX_SCAN_LINES {
                    return None;
                }
                let lines = load_block(&self.path, &self.inner, b);
                let first_line = b * BLOCK_LINES;
                let offset = if b == start_block { start - first_line } else { 0 };
                for (j, line) in lines.iter().enumerate().skip(offset) {
                    if line.to_lowercase().contains(&needle) {
                        return Some(first_line + j);
                    }
                }
                scanned += lines.len();
            }
            for b in 0..=start_block {
                if cancel.load(Ordering::Relaxed) || scanned >= MAX_SCAN_LINES {
                    return None;
                }
                let lines = load_block(&self.path, &self.inner, b);
                let first_line = b * BLOCK_LINES;
                for (j, line) in lines.iter().enumerate() {
                    let idx = first_line + j;
                    if b == start_block && idx >= start {
                        return None;
                    }
                    if line.to_lowercase().contains(&needle) {
                        return Some(idx);
                    }
                }
                scanned += lines.len();
            }
        } else {
            for b in (0..=start_block).rev() {
                if cancel.load(Ordering::Relaxed) || scanned >= MAX_SCAN_LINES {
                    return None;
                }
                let lines = load_block(&self.path, &self.inner, b);
                let first_line = b * BLOCK_LINES;
                let limit = if b == start_block { (start - first_line) + 1 } else { lines.len() };
                for (j, line) in lines[..limit.min(lines.len())].iter().enumerate().rev() {
                    if line.to_lowercase().contains(&needle) {
                        return Some(first_line + j);
                    }
                }
                scanned += lines.len();
            }
            for b in (start_block..=max_block).rev() {
                if cancel.load(Ordering::Relaxed) || scanned >= MAX_SCAN_LINES {
                    return None;
                }
                let lines = load_block(&self.path, &self.inner, b);
                let first_line = b * BLOCK_LINES;
                for (j, line) in lines.iter().enumerate().rev() {
                    let idx = first_line + j;
                    if b == start_block && idx <= start {
                        continue;
                    }
                    if line.to_lowercase().contains(&needle) {
                        return Some(idx);
                    }
                }
                scanned += lines.len();
            }
        }
        None
    }
}

/// Decodes block `k`, from the cache when present. Blocks read with an error
/// or short of the bytes they should have are returned but not cached.
fn load_block(path: &Path, inner: &Mutex<Inner>, k: usize) -> Arc<Vec<String>> {
    let (epoch, cancel, enc, span) = {
        let mut g = lock(inner);
        let span = block_span(&g, k);
        if let Some((_, _, want)) = span
            && let Some(b) = g.cache.get(k, want) {
                return b;
            }
        (g.epoch, g.cancel.clone(), g.enc, span)
    };
    let Some((from, to, want)) = span else { return Arc::new(Vec::new()) };
    let (lines, complete) = read_block(path, from, to, want, enc, &cancel).unwrap_or_else(|| (vec![String::new(); want], false));
    let block = Arc::new(lines);
    let mut g = lock(inner);
    if complete && g.epoch == epoch && !cancel.load(Ordering::Relaxed) {
        g.cache.put(k, want, block.clone());
        g.blocks_loaded = g.blocks_loaded.wrapping_add(1);
    }
    block
}

fn total_lines(ix: &Index, start: u64) -> u64 {
    if ix.done && ix.scanned > start && !ix.last_nl { ix.newlines + 1 } else { ix.newlines }
}

/// (from, to, lines wanted) for block `k`, when it is already indexed.
fn block_span(g: &Inner, k: usize) -> Option<(u64, u64, usize)> {
    let total = total_lines(&g.index, g.start);
    let first = (k * BLOCK_LINES) as u64;
    if first >= total {
        return None;
    }
    let from = *g.index.offsets.get(k)?;
    let to = g.index.offsets.get(k + 1).copied().unwrap_or(g.index.scanned).max(from);
    Some((from, to, (total - first).min(BLOCK_LINES as u64) as usize))
}

fn count_nl(buf: &[u8], enc: Enc) -> u64 {
    match enc {
        Enc::Utf8 => buf.iter().filter(|&&b| b == b'\n').count() as u64,
        _ => buf.as_chunks::<2>().0.iter().filter(|u| enc.is_nl(u.as_slice())).count() as u64,
    }
}

/// Adds a chunk read at absolute offset `base` to the index.
fn scan_chunk(ix: &mut Index, buf: &[u8], base: u64, enc: Enc) {
    let w = enc.width();
    let usable = buf.len() - buf.len() % w;
    let buf = &buf[..usable];
    if buf.is_empty() {
        return;
    }
    let next_mark = ix.offsets.len() as u64 * BLOCK_LINES as u64;
    let count = count_nl(buf, enc);
    if ix.newlines + count < next_mark {
        ix.newlines += count;
    } else {
        for (n, u) in buf.chunks_exact(w).enumerate() {
            if enc.is_nl(u) {
                ix.newlines += 1;
                if ix.newlines == ix.offsets.len() as u64 * BLOCK_LINES as u64 {
                    ix.offsets.push(base + ((n + 1) * w) as u64);
                }
            }
        }
    }
    ix.last_nl = enc.is_nl(&buf[usable - w..]);
    ix.scanned = base + usable as u64;
}

fn scan(path: &Path, inner: &Mutex<Inner>, epoch: u64, cancel: &AtomicBool, enc: Enc, start: u64) {
    let finish = |ok: bool| {
        let mut g = lock(inner);
        if g.epoch == epoch {
            g.index.done = true;
            if !ok {
                g.error = true;
            }
        }
    };
    let Ok(mut f) = File::open(path) else { return finish(false) };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return finish(false);
    }
    let mut buf = vec![0u8; CHUNK];
    let mut base = start;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let n = match fill(&mut f, &mut buf) {
            Ok(n) => n,
            Err(_) => return finish(false),
        };
        {
            let mut g = lock(inner);
            if g.epoch != epoch || cancel.load(Ordering::Relaxed) {
                return;
            }
            scan_chunk(&mut g.index, &buf[..n], base, enc);
        }
        base += n as u64;
        if n < buf.len() {
            return finish(true);
        }
    }
}

/// Decodes `want` lines from `from..to`; `None` when cancelled or unreadable.
/// The flag says the whole range was read (not cut short by the file shrinking).
fn read_block(path: &Path, from: u64, to: u64, want: usize, enc: Enc, cancel: &AtomicBool) -> Option<(Vec<String>, bool)> {
    let mut f = File::open(path).ok()?;
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut rd = f.take((to - from).min(BLOCK_READ_CAP));
    let w = enc.width();
    let mut lines: Vec<String> = Vec::with_capacity(want);
    let mut cur: Vec<u8> = Vec::new();
    let mut cut = false;
    let mut buf = vec![0u8; 64 * 1024];
    let mut read_total = 0u64;
    let expected = (to - from).min(BLOCK_READ_CAP);
    let mut reached_end = false;
    'outer: loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let n = fill(&mut rd, &mut buf).ok()?;
        read_total += n as u64;
        let usable = n - n % w;
        let mut seg = 0;
        for (i, u) in buf[..usable].chunks_exact(w).enumerate() {
            if enc.is_nl(u) {
                keep(&mut cur, &mut cut, &buf[seg..i * w]);
                lines.push(finish_line(&cur, cut, enc));
                cur.clear();
                cut = false;
                seg = (i + 1) * w;
                if lines.len() >= want {
                    break 'outer;
                }
            }
        }
        keep(&mut cur, &mut cut, &buf[seg..usable]);
        if n < buf.len() {
            reached_end = true;
            // End of the range: an unterminated last line.
            if lines.len() < want && (!cur.is_empty() || cut) {
                lines.push(finish_line(&cur, cut, enc));
            }
            break;
        }
    }
    let capped = read_total >= BLOCK_READ_CAP && to - from > BLOCK_READ_CAP;
    while lines.len() < want {
        lines.push(if capped { "…".to_string() } else { String::new() });
    }
    // Stopping early on `want` lines is fine; running dry before `expected` is not.
    let complete = !reached_end || read_total >= expected;
    Some((lines, complete))
}

/// Appends to the current line while it stays short enough to display.
fn keep(cur: &mut Vec<u8>, cut: &mut bool, bytes: &[u8]) {
    let room = LINE_KEEP.saturating_sub(cur.len());
    if bytes.len() > room {
        *cut = true;
    }
    cur.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

fn finish_line(bytes: &[u8], cut: bool, enc: Enc) -> String {
    let text = match enc {
        Enc::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        _ => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>().0.iter()
                .map(|c| if enc == Enc::Utf16Le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
                .collect();
            String::from_utf16_lossy(&units)
        }
    };
    let text = if cut { text.trim_end_matches('\u{FFFD}') } else { text.strip_suffix('\r').unwrap_or(&text) };
    let mut out = String::with_capacity(text.len().min(MAX_LINE_CHARS + 8));
    let mut chars = 0;
    for ch in text.chars() {
        if chars >= MAX_LINE_CHARS {
            cut_mark(&mut out);
            return out;
        }
        if ch == '\t' {
            out.push_str("    ");
            chars += 4;
        } else {
            out.push(ch);
            chars += 1;
        }
    }
    if cut {
        cut_mark(&mut out);
    }
    out
}

fn cut_mark(out: &mut String) {
    out.push('…');
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str, data: &[u8]) -> Self {
            let p = std::env::temp_dir().join(format!("folderfox-ts-{}-{name}", std::process::id()));
            File::create(&p).unwrap().write_all(data).unwrap();
            Tmp(p)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn stream(t: &Tmp) -> Arc<TextStream> {
        let meta = std::fs::metadata(&t.0).unwrap();
        let s = TextStream::new(t.0.clone(), meta.len(), meta.modified().ok(), file_id(&meta));
        for _ in 0..2000 {
            if s.is_done() {
                return s;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("indexing did not finish");
    }

    fn naive(data: &str) -> Vec<String> {
        let mut v: Vec<&str> = data.split('\n').collect();
        if v.last() == Some(&"") {
            v.pop();
        }
        v.iter().map(|l| l.strip_suffix('\r').unwrap_or(l).replace('\t', "    ")).collect()
    }

    fn sample(lines: usize, eol: &str, trailing: bool) -> String {
        let mut s = String::new();
        for i in 0..lines {
            s.push_str(&format!("line {i}\t{}", "x".repeat(i % 37)));
            if i + 1 < lines || trailing {
                s.push_str(eol);
            }
        }
        s
    }

    fn check(name: &str, text: &str) {
        let t = Tmp::new(name, text.as_bytes());
        let s = stream(&t);
        let want = naive(text);
        assert_eq!(s.lines(), want.len(), "{name}");
        // Pseudo-random access order.
        let mut x = 12345u64;
        for _ in 0..want.len().min(2000) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let i = (x % want.len() as u64) as usize;
            assert_eq!(line_wait(&s, i).as_deref(), Some(want[i].as_str()), "{name} line {i}");
        }
        if let Some(last) = want.len().checked_sub(1) {
            assert_eq!(line_wait(&s, last).as_deref(), Some(want[last].as_str()));
        }
    }

    #[test]
    fn index_matches_naive_split() {
        check("lf", &sample(2000, "\n", true));
        check("crlf", &sample(1500, "\r\n", true));
        check("no-trailing", &sample(1000, "\n", false));
        check("block-edge", &sample(BLOCK_LINES * 3, "\n", true));
        check("block-edge-plus", &sample(BLOCK_LINES * 3 + 1, "\n", false));
    }

    #[test]
    fn empty_and_tiny_files() {
        let t = Tmp::new("empty", b"");
        assert_eq!(stream(&t).lines(), 0);
        let t = Tmp::new("nl", b"\n");
        let s = stream(&t);
        assert_eq!((s.lines(), line_wait(&s, 0).as_deref()), (1, Some("")));
        let t = Tmp::new("bom", b"\xEF\xBB\xBFab\ncd");
        let s = stream(&t);
        assert_eq!((s.lines(), line_wait(&s, 0).as_deref(), line_wait(&s, 1).as_deref()), (2, Some("ab"), Some("cd")));
    }

    #[test]
    fn huge_line_is_cut() {
        let mut data = "a".repeat(5 << 20).into_bytes();
        data.extend_from_slice(b"\ntail\n");
        let t = Tmp::new("huge", &data);
        let s = stream(&t);
        assert_eq!(s.lines(), 2);
        let first = s.block_blocking(0);
        assert_eq!(first[0].chars().count(), MAX_LINE_CHARS + 1);
        assert!(first[0].ends_with('…'));
        assert_eq!(first[1], "tail");
    }

    #[test]
    fn utf16_with_bom() {
        let text = "héllo\r\nwörld\nlast";
        for le in [true, false] {
            let mut data = if le { vec![0xFF, 0xFE] } else { vec![0xFE, 0xFF] };
            for u in text.encode_utf16() {
                data.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            let t = Tmp::new(if le { "u16le" } else { "u16be" }, &data);
            let s = stream(&t);
            assert_eq!(s.lines(), 3);
            assert_eq!(s.block_blocking(0).as_slice(), ["héllo", "wörld", "last"]);
        }
    }

    #[test]
    fn binary_is_refused() {
        let t = Tmp::new("bin", &[1, 2, 0, 3, 4]);
        assert!(matches!(open(&t.0, false, 0), Open::Binary));
        let t = Tmp::new("small", b"abc");
        assert!(matches!(open(&t.0, false, 100), Open::Small));
    }

    #[test]
    fn cache_stays_bounded() {
        let text = sample(BLOCK_LINES * (CACHE_BLOCKS + 40), "\n", true);
        let t = Tmp::new("lru", text.as_bytes());
        let s = stream(&t);
        for k in 0..CACHE_BLOCKS + 40 {
            assert_eq!(s.block_blocking(k).len(), BLOCK_LINES);
            assert!(s.cache_stats().0 <= CACHE_BLOCKS);
        }
        let (blocks, bytes) = s.cache_stats();
        assert_eq!(blocks, CACHE_BLOCKS);
        assert!(bytes < CACHE_BYTES);
        // The index is one offset per block.
        assert!(s.index_bytes() <= (CACHE_BLOCKS + 41) * 8);
    }

    #[test]
    fn rebuilds_when_the_file_changes() {
        let t = Tmp::new("grow", sample(300, "\n", true).as_bytes());
        let s = stream(&t);
        assert_eq!(s.lines(), 300);
        std::fs::OpenOptions::new().append(true).open(&t.0).unwrap().write_all(b"more\nlines\n").unwrap();
        assert!(s.is_stale());
        assert!(s.refresh());
        for _ in 0..1000 {
            if s.is_done() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(s.lines(), 302);
        assert_eq!(line_wait(&s, 301).as_deref(), Some("lines"));
    }

    fn line_wait(s: &TextStream, i: usize) -> Option<String> {
        for _ in 0..500 {
            if let Some(line) = s.line(i) {
                return Some(line);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        None
    }

    fn wait_done(s: &TextStream) {
        for _ in 0..2000 {
            if s.is_done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("indexing did not finish");
    }

    #[test]
    fn append_continues_the_index() {
        let t = Tmp::new("append", b"a\nb");
        let s = stream(&t);
        assert_eq!((s.lines(), line_wait(&s, 1).as_deref()), (2, Some("b")));
        assert_eq!(s.restarts(), 1);
        std::fs::OpenOptions::new().append(true).open(&t.0).unwrap().write_all(b"c\nd\n").unwrap();
        assert!(s.refresh());
        wait_done(&s);
        assert_eq!(s.restarts(), 1, "growth must not restart");
        assert_eq!(s.lines(), 3);
        assert_eq!(s.block_blocking(0).as_slice(), ["a", "bc", "d"]);
        // Nothing changed: nothing to do.
        assert!(!s.refresh());
        // Shrinking restarts.
        std::fs::write(&t.0, b"x\n").unwrap();
        assert!(s.refresh());
        wait_done(&s);
        assert_eq!((s.restarts(), s.lines()), (2, 1));
    }

    #[test]
    fn append_across_many_blocks() {
        let text = sample(BLOCK_LINES * 2 + 10, "\n", true);
        let t = Tmp::new("append-big", text.as_bytes());
        let s = stream(&t);
        let extra = sample(BLOCK_LINES + 5, "\n", true);
        std::fs::OpenOptions::new().append(true).open(&t.0).unwrap().write_all(extra.as_bytes()).unwrap();
        assert!(s.refresh());
        wait_done(&s);
        let all = format!("{text}{extra}");
        let want = naive(&all);
        assert_eq!((s.restarts(), s.lines()), (1, want.len()));
        for i in [0, BLOCK_LINES, BLOCK_LINES * 2 + 5, want.len() - 1] {
            assert_eq!(line_wait(&s, i).as_deref(), Some(want[i].as_str()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_error_does_not_loop() {
        // Reading a directory fails after a successful open.
        let dir = std::env::temp_dir().join(format!("folderfox-ts-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let meta = std::fs::metadata(&dir).unwrap();
        let s = TextStream::new(dir.clone(), meta.len(), meta.modified().ok(), file_id(&meta));
        wait_done(&s);
        assert!(s.failed());
        assert_eq!(s.progress().1, meta.len(), "the real size is kept");
        assert!(!s.refresh());
        assert!(!s.refresh());
        assert_eq!(s.restarts(), 1);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn truncated_block_is_not_cached() {
        let t = Tmp::new("trunc", sample(BLOCK_LINES * 3, "\n", true).as_bytes());
        let s = stream(&t);
        std::fs::OpenOptions::new().write(true).open(&t.0).unwrap().set_len(100).unwrap();
        let b = s.block_blocking(2);
        assert_eq!(b.len(), BLOCK_LINES);
        assert_eq!(s.cache_stats().0, 0);
    }

    #[test]
    fn dropping_the_owner_cancels() {
        let t = Tmp::new("drop", sample(100, "\n", true).as_bytes());
        let s = stream(&t);
        let cancel = lock(&s.inner).cancel.clone();
        drop(s);
        assert!(cancel.load(Ordering::Relaxed));
    }
}
