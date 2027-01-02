//! The fast index format (v2): one memory-mapped file, column by column.
//! A child of `index`; the default is the compact `index.bin`.
//!
//! - Entries are laid out folder by folder: the roots, then the children of
//!   entry 0, of entry 1 and so on. A parent always comes before its children,
//!   the children of one folder are adjacent and sorted by folded name.
//! - Full paths are not stored. A root keeps its whole path as its name.
//! - `FOLDED` holds the lowercased names one after another, each ending with
//!   NUL: a search is a substring scan over it. `NAMES` holds only the names
//!   that differ from their lowercase form.
//! - Files are `c-<generation>.seg`; `fast.json` names the one in use and is
//!   swapped last. A published segment is never written again, so Windows
//!   never has to replace a mapped file: it only delays deleting old ones.

use super::*;
use std::sync::Arc;

const SEG_MAGIC: &[u8; 8] = b"FNRIDX02";
const SEG_VERSION: u32 = 3;
/// "No entry": the parent of a root, the first child of an empty folder, the
/// name offset of a name that is lowercase already.
pub(super) const NONE: u32 = u32::MAX;
const DIR: u16 = 1;
/// Size and date were read (the MFT build has names only).
const KNOWN: u16 = 2;

const PARENT: usize = 0;
const CHILD: usize = 1;
const FOLD_OFF: usize = 2;
const NAME_OFF: usize = 3;
const SIZE: usize = 4;
const MTIME: usize = 5;
const FLAGS: usize = 6;
const FOLDED: usize = 7;
const NAMES: usize = 8;
const SECTIONS: usize = 9;
/// Magic, version, section count, entries, build time, file length, then
/// (offset, length, checksum) per section and the checksum of all that.
const SEG_HEADER: usize = 40 + SECTIONS * 20 + 4;

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, tr("индекс повреждён или другой версии"))
}

/// Size and date as the index keeps them: folders have no size, and neither
/// have links (folder totals do not count them).
pub(crate) fn meta_of(m: &std::fs::Metadata) -> (u64, u32) {
    let secs = crate::index_changes::mtime_secs(m).clamp(0, u32::MAX as i64) as u32;
    (if m.is_dir() || m.is_symlink() { 0 } else { m.len() }, secs)
}

/// Appends what a search compares: the folded name, for a root the last
/// part of its path (as `path_matches_query` does).
fn fold_into(out: &mut Vec<u8>, name: &str, root: bool) {
    if !root && name.is_ascii() {
        out.extend(name.bytes().map(|b| b.to_ascii_lowercase()));
        return;
    }
    let folded = crate::fold::fold_for_search(name);
    let part = if root { last_part(&folded) } else { &folded };
    out.extend_from_slice(part.as_bytes());
}

fn last_part(lower: &str) -> &str {
    let is_sep = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    lower.rsplit(is_sep).find(|s| !s.is_empty()).unwrap_or(lower)
}

// ----------------------------------------------------------------- builder

/// Entries being collected. The order does not matter, except that a folder
/// is pushed before what is in it.
#[derive(Default)]
pub(super) struct Tree {
    names: Vec<u8>,
    starts: Vec<u32>,
    parent: Vec<u32>,
    size: Vec<u64>,
    mtime: Vec<u32>,
    flags: Vec<u16>,
    too_big: bool,
}

impl Tree {
    pub(super) fn len(&self) -> usize {
        self.parent.len()
    }

    /// Adds an entry and returns its number; `parent` is [`NONE`] for a root,
    /// whose name is its full path.
    pub(super) fn push(&mut self, parent: u32, name: &str, is_dir: bool, meta: Option<(u64, u32)>) -> u32 {
        let (Ok(id), Ok(start)) = (u32::try_from(self.len()), u32::try_from(self.names.len())) else {
            self.too_big = true;
            return NONE;
        };
        if id == NONE {
            self.too_big = true;
            return NONE;
        }
        self.names.extend_from_slice(name.as_bytes());
        self.starts.push(start);
        self.parent.push(parent);
        let (size, mtime) = meta.unwrap_or_default();
        self.size.push(size);
        self.mtime.push(mtime);
        self.flags.push(if is_dir { DIR } else { 0 } | if meta.is_some() { KNOWN } else { 0 });
        id
    }

    fn name(&self, i: u32) -> &str {
        let i = i as usize;
        let end = self.starts.get(i + 1).map_or(self.names.len(), |&e| e as usize);
        std::str::from_utf8(&self.names[self.starts[i] as usize..end]).unwrap_or("")
    }

    /// Adds sorted full paths, without sizes and dates (names-only builds).
    pub(super) fn extend_records(&mut self, rec: &Records) {
        let is_sep = |b: &u8| *b == b'/' || (cfg!(windows) && *b == b'\\');
        // A folder sorts before everything in it: its path is a prefix.
        let mut dirs: HashMap<&[u8], u32> = HashMap::new();
        for i in 0..rec.spans.len() {
            let r = rec.get(i);
            let (is_dir, full) = (r[0] == b'd', &r[1..]);
            let path = &full[..full.len() - full.iter().rev().take_while(|b| is_sep(b)).count()];
            let at = path.iter().rposition(is_sep);
            let parent = at.and_then(|at| dirs.get(&path[..at]).copied().map(|p| (p, at)));
            let text = |b| std::str::from_utf8(b).unwrap_or("");
            let id = match parent {
                Some((p, at)) => self.push(p, text(&path[at + 1..]), is_dir, None),
                None => self.push(NONE, text(full), is_dir, None),
            };
            if is_dir {
                dirs.insert(path, id);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn from_records(rec: &Records) -> Tree {
        let mut tree = Tree::default();
        tree.extend_records(rec);
        tree
    }

    /// Writes the entries as a new segment file and flushes it to the disk.
    pub(super) fn write(&self, path: &Path, built: u64) -> io::Result<()> {
        let n = self.len();
        if self.too_big || self.names.len().saturating_add(n) > u32::MAX as usize {
            return Err(io::Error::other(tr("слишком много файлов для быстрого индекса")));
        }
        let mut folded = Vec::with_capacity(self.names.len());
        let mut fold_at = Vec::with_capacity(n + 1);
        for i in 0..n {
            fold_at.push(folded.len());
            fold_into(&mut folded, self.name(i as u32), self.parent[i] == NONE);
        }
        fold_at.push(folded.len());
        let fold = |i: u32| &folded[fold_at[i as usize]..fold_at[i as usize + 1]];

        // Children grouped by parent (counting sort), each group sorted.
        let mut group = vec![0u32; n + 1];
        for &p in self.parent.iter().filter(|&&p| p != NONE) {
            group[p as usize + 1] += 1;
        }
        for i in 0..n {
            group[i + 1] += group[i];
        }
        let mut next = group.clone();
        let mut children = vec![0u32; group[n] as usize];
        let mut roots = Vec::new();
        for (i, &p) in self.parent.iter().enumerate() {
            if p == NONE {
                roots.push(i as u32);
            } else {
                children[next[p as usize] as usize] = i as u32;
                next[p as usize] += 1;
            }
        }
        drop(next);
        let sort = |list: &mut [u32]| {
            list.sort_unstable_by(|&a, &b| fold(a).cmp(fold(b)).then_with(|| self.name(a).cmp(self.name(b))));
        };
        sort(&mut roots);
        roots.dedup_by(|a, b| self.name(*a) == self.name(*b));

        // The layout: old number of every new one.
        let mut order = roots;
        order.reserve(children.len());
        let mut parent = vec![NONE; order.len()];
        parent.reserve(children.len());
        let mut child = Vec::with_capacity(n);
        while child.len() < order.len() {
            let new = child.len();
            let old = order[new] as usize;
            let list = &mut children[group[old] as usize..group[old + 1] as usize];
            sort(list);
            child.push(if list.is_empty() { NONE } else { order.len() as u32 });
            let mut last = None;
            for &c in list.iter().filter(|&&c| last.replace(c).is_none_or(|l| self.name(l) != self.name(c))) {
                order.push(c);
                parent.push(new as u32);
            }
        }
        drop((group, children));

        let mut out = SegWriter::create(path)?;
        out.column(parent.iter().map(|p| p.to_le_bytes()))?;
        out.column(child.iter().map(|c| c.to_le_bytes()))?;
        let mut at = 0u32;
        out.column(std::iter::once(0).chain(order.iter().map(|&i| {
            at += fold(i).len() as u32 + 1;
            at
        })).map(u32::to_le_bytes))?;
        let differs = |i: u32| self.name(i).as_bytes() != fold(i);
        let mut at = 0u32;
        out.column(order.iter().map(|&i| {
            let start = at;
            if !differs(i) {
                return NONE.to_le_bytes();
            }
            at += self.name(i).len() as u32 + 1;
            start.to_le_bytes()
        }))?;
        out.column(order.iter().map(|&i| self.size[i as usize].to_le_bytes()))?;
        out.column(order.iter().map(|&i| self.mtime[i as usize].to_le_bytes()))?;
        out.column(order.iter().map(|&i| self.flags[i as usize].to_le_bytes()))?;
        out.names(order.iter().map(|&i| fold(i)))?;
        out.names(order.iter().filter(|&&i| differs(i)).map(|&i| self.name(i).as_bytes()))?;
        out.finish(order.len() as u64, built)
    }
}

struct SegWriter {
    file: BufWriter<std::fs::File>,
    at: u64,
    table: Vec<u8>,
}

impl SegWriter {
    fn create(path: &Path) -> io::Result<Self> {
        let mut file = BufWriter::new(std::fs::OpenOptions::new().write(true).create_new(true).open(path)?);
        // The real header is written last: an unfinished file has no magic.
        file.write_all(&[0; SEG_HEADER])?;
        Ok(Self { file, at: SEG_HEADER as u64, table: Vec::new() })
    }

    fn section(&mut self, write: impl FnOnce(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>) -> io::Result<()> {
        let (mut crc, mut len) = (crc32fast::Hasher::new(), 0u64);
        // Whole chunks for the checksum and the file: columns come in 2 to 8 bytes.
        let mut chunk: Vec<u8> = Vec::with_capacity(1 << 16);
        let file = &mut self.file;
        write(&mut |b| {
            chunk.extend_from_slice(b);
            if chunk.len() >= (1 << 16) - 512 {
                crc.update(&chunk);
                len += chunk.len() as u64;
                file.write_all(&chunk)?;
                chunk.clear();
            }
            Ok(())
        })?;
        crc.update(&chunk);
        len += chunk.len() as u64;
        file.write_all(&chunk)?;
        self.table.extend_from_slice(&self.at.to_le_bytes());
        self.table.extend_from_slice(&len.to_le_bytes());
        self.table.extend_from_slice(&crc.finalize().to_le_bytes());
        self.at += len;
        Ok(())
    }

    fn column<const N: usize>(&mut self, mut values: impl Iterator<Item = [u8; N]>) -> io::Result<()> {
        self.section(|put| values.try_for_each(|v| put(&v)))
    }

    fn names<'a>(&mut self, mut names: impl Iterator<Item = &'a [u8]>) -> io::Result<()> {
        self.section(|put| names.try_for_each(|v| put(v).and_then(|()| put(&[0]))))
    }

    fn finish(mut self, entries: u64, built: u64) -> io::Result<()> {
        let mut head = Vec::with_capacity(SEG_HEADER);
        head.extend_from_slice(SEG_MAGIC);
        head.extend_from_slice(&SEG_VERSION.to_le_bytes());
        head.extend_from_slice(&(SECTIONS as u32).to_le_bytes());
        for v in [entries, built, self.at] {
            head.extend_from_slice(&v.to_le_bytes());
        }
        head.extend_from_slice(&self.table);
        head.extend_from_slice(&crc32fast::hash(&head).to_le_bytes());
        debug_assert_eq!(head.len(), SEG_HEADER);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&head)?;
        self.file.into_inner().map_err(|e| e.into_error())?.sync_all()
    }
}

// ------------------------------------------------------------------ reader

/// A published segment, mapped into memory. Its checksums were verified when
/// it was opened; the accessors still never index outside the file.
pub(super) struct Segment {
    map: memmap2::Mmap,
    entries: u32,
    pub(super) built: u64,
    sections: [(usize, usize); SECTIONS],
}

impl Segment {
    pub(super) fn open(path: &Path) -> io::Result<Segment> {
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        if len < SEG_HEADER as u64 {
            return Err(damaged());
        }
        // SAFETY: segments are written under another name, never changed after
        // publication and only ever unlinked, so the mapped bytes stay as they
        // are for as long as FolderFox is the one managing its index folder.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let head = &map[..SEG_HEADER];
        let sum = SEG_HEADER - 4;
        if &head[..8] != SEG_MAGIC
            || u32_at(head, 8) != SEG_VERSION
            || u32_at(head, 12) as usize != SECTIONS
            || u32_at(head, sum) != crc32fast::hash(&head[..sum])
            || u64_at(head, 32) != len
        {
            return Err(damaged());
        }
        let entries = u32::try_from(u64_at(head, 16)).ok().filter(|&n| n != NONE).ok_or_else(damaged)?;
        let built = u64_at(head, 24);
        UNIX_EPOCH.checked_add(Duration::from_secs(built)).ok_or_else(damaged)?;
        let n = entries as u64;
        let fixed = [Some(n * 4), Some(n * 4), Some((n + 1) * 4), Some(n * 4), Some(n * 8), Some(n * 4), Some(n * 2), None, None];
        let mut sections = [(0, 0); SECTIONS];
        for (i, section) in sections.iter_mut().enumerate() {
            let at = 40 + i * 20;
            let (start, size, crc) = (u64_at(head, at), u64_at(head, at + 8), u32_at(head, at + 16));
            let end = start.checked_add(size).filter(|&e| e <= len).ok_or_else(damaged)?;
            *section = (
                usize::try_from(start).map_err(|_| damaged())?,
                usize::try_from(end).map_err(|_| damaged())?,
            );
            if fixed[i].is_some_and(|want| want != size) || crc32fast::hash(&map[section.0..section.1]) != crc {
                return Err(damaged());
            }
        }
        Ok(Segment { map, entries, built, sections })
    }

    fn section(&self, id: usize) -> &[u8] {
        let (start, end) = self.sections[id];
        &self.map[start..end]
    }

    fn u32(&self, id: usize, i: usize) -> u32 {
        self.section(id).get(i * 4..i * 4 + 4).map_or(NONE, |b| u32_at(b, 0))
    }

    pub(super) fn len(&self) -> u32 {
        self.entries
    }

    pub(super) fn file_len(&self) -> u64 {
        self.map.len() as u64
    }

    /// The folder of entry `i`; `None` for a root (and never `i` or later, so
    /// that walking up always ends).
    pub(super) fn parent(&self, i: u32) -> Option<u32> {
        Some(self.u32(PARENT, i as usize)).filter(|&p| p < i)
    }

    pub(super) fn size(&self, i: u32) -> u64 {
        let i = i as usize;
        self.section(SIZE).get(i * 8..i * 8 + 8).map_or(0, |b| u64_at(b, 0))
    }

    pub(super) fn mtime(&self, i: u32) -> u32 {
        self.u32(MTIME, i as usize)
    }

    fn flags(&self, i: u32) -> u16 {
        let i = i as usize;
        self.section(FLAGS).get(i * 2..i * 2 + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub(super) fn is_dir(&self, i: u32) -> bool {
        self.flags(i) & DIR != 0
    }

    /// Size and date, when they were read.
    pub(super) fn meta(&self, i: u32) -> Option<(u64, u32)> {
        (self.flags(i) & KNOWN != 0).then(|| (self.size(i), self.mtime(i)))
    }

    /// All lowercased names, each ending with NUL.
    pub(super) fn all_folded(&self) -> &[u8] {
        self.section(FOLDED)
    }

    /// Where the lowercased name of entry `i` starts in [`Self::all_folded`].
    pub(super) fn fold_start(&self, i: u32) -> usize {
        self.u32(FOLD_OFF, i as usize) as usize
    }

    pub(super) fn folded(&self, i: u32) -> &str {
        let (start, end) = (self.fold_start(i), self.fold_start(i + 1).saturating_sub(1));
        self.all_folded().get(start..end).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("")
    }

    pub(super) fn name(&self, i: u32) -> &str {
        let at = self.u32(NAME_OFF, i as usize);
        if at == NONE {
            return self.folded(i);
        }
        let rest = self.section(NAMES).get(at as usize..).unwrap_or(&[]);
        let end = memchr::memchr(0, rest).unwrap_or(rest.len());
        std::str::from_utf8(&rest[..end]).unwrap_or("")
    }

    pub(super) fn path(&self, i: u32) -> PathBuf {
        let mut parts = vec![i];
        while let Some(p) = self.parent(parts[parts.len() - 1]) {
            parts.push(p);
        }
        parts.iter().rev().map(|&p| self.name(p)).collect()
    }

    pub(super) fn children(&self, i: u32) -> std::ops::Range<u32> {
        let start = self.u32(CHILD, i as usize);
        if start >= self.entries {
            return 0..0;
        }
        // Parents do not decrease from the first child on.
        start..partition(start, self.entries, |c| self.u32(PARENT, c as usize) <= i)
    }

    /// The entry of `path`.
    pub(super) fn find(&self, path: &Path) -> Option<u32> {
        let is_sep = |c: char| c == '/' || (cfg!(windows) && c == '\\');
        let wanted = crate::index_changes::key(&path.to_string_lossy());
        for root in (0..self.entries).take_while(|&i| self.parent(i).is_none()) {
            let Some(rest) = wanted.strip_prefix(&crate::index_changes::key(self.name(root))) else { continue };
            if !rest.is_empty() && !rest.starts_with(is_sep) {
                continue;
            }
            let mut at = Some(root);
            for part in rest.split(is_sep).filter(|p| !p.is_empty()) {
                at = at.and_then(|dir| self.child(dir, part));
            }
            if at.is_some() {
                return at;
            }
        }
        None
    }

    pub(super) fn child(&self, dir: u32, name: &str) -> Option<u32> {
        let fold = crate::fold::fold_for_search(name);
        let list = self.children(dir);
        let first = partition(list.start, list.end, |c| self.folded(c) < fold.as_str());
        (first..list.end)
            .take_while(|&c| self.folded(c) == fold)
            // Windows: `name` is a lowercased key already; compare exact lowercase
            // so siblings differing only by diacritics remain distinct.
            .find(|&c| {
                if cfg!(windows) {
                    self.name(c).to_lowercase() == name
                } else {
                    self.name(c) == name
                }
            })
    }

    /// The entries as a new tree without what is at or under `dirs`, and where
    /// each kept entry went ([`NONE`]: left out).
    pub(super) fn without(&self, dirs: &[&str]) -> (Tree, Vec<u32>) {
        let gone: HashSet<u32> = dirs.iter().filter_map(|d| self.find(Path::new(d))).collect();
        let mut tree = Tree::default();
        let mut moved = Vec::with_capacity(self.entries as usize);
        for i in 0..self.entries {
            let parent = self.parent(i).map(|p| moved[p as usize]);
            let out = gone.contains(&i)
                || parent == Some(NONE)
                || (parent.is_none() && dirs.iter().any(|d| under(self.name(i), d)));
            moved.push(if out {
                NONE
            } else {
                tree.push(parent.unwrap_or(NONE), self.name(i), self.is_dir(i), self.meta(i))
            });
        }
        (tree, moved)
    }
}

/// First number of `start..end` for which `before` is false.
pub(super) fn partition(mut start: u32, mut end: u32, before: impl Fn(u32) -> bool) -> u32 {
    while start < end {
        let mid = start + (end - start) / 2;
        if before(mid) { start = mid + 1 } else { end = mid }
    }
    start
}

// ---------------------------------------------------------------- manifest

/// Which segment is in use (`fast.json`).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Manifest {
    version: u32,
    generation: u64,
    built: u64,
}

fn manifest_file(dir: &Path) -> PathBuf {
    dir.join("fast.json")
}

fn segment_file(dir: &Path, generation: u64) -> PathBuf {
    dir.join(format!("c-{generation:06}.seg"))
}

fn generation_of(name: &str) -> Option<u64> {
    name.strip_prefix("c-")?.strip_suffix(".seg")?.parse().ok()
}

fn read_manifest(dir: &Path) -> io::Result<Option<Manifest>> {
    let mut text = Vec::new();
    match std::fs::File::open(manifest_file(dir)) {
        Ok(f) => f.take(4096).read_to_end(&mut text)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m: Manifest = serde_json::from_slice(&text).map_err(|_| damaged())?;
    if m.version == SEG_VERSION { Ok(Some(m)) } else { Err(damaged()) }
}

/// The segment read last: its folder, manifest and the mapped file (`None`
/// when it is damaged, so that it is not checked again on every search).
type Cached = Option<(PathBuf, Manifest, Option<Arc<Segment>>)>;
static CACHE: Mutex<Cached> = Mutex::new(None);

/// The published segment of the index folder `dir`; `None` when there is no
/// fast index, an error when it is damaged.
pub(super) fn current(dir: &Path) -> io::Result<Option<Arc<Segment>>> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut tried = None;
    loop {
        let Some(m) = read_manifest(dir)? else { return Ok(None) };
        if let Some((d, known, seg)) = cache.as_ref()
            && d == dir
            && *known == m
        {
            return seg.clone().map(Some).ok_or_else(damaged);
        }
        let opened = Segment::open(&segment_file(dir, m.generation))
            .and_then(|s| if s.built == m.built { Ok(s) } else { Err(damaged()) });
        match opened {
            Ok(seg) => {
                let seg = Arc::new(seg);
                *cache = Some((dir.to_path_buf(), m, Some(seg.clone())));
                return Ok(Some(seg));
            }
            // Another process may have published the next one meanwhile.
            Err(e) if e.kind() == io::ErrorKind::NotFound && tried != Some(m) => tried = Some(m),
            Err(e) => {
                if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) {
                    *cache = Some((dir.to_path_buf(), m, None));
                    return Err(damaged());
                }
                return Err(e);
            }
        }
    }
}

/// Whether there is a fast index that is not known to be damaged. Cheap: for
/// the UI thread.
pub(super) fn looks_present(dir: &Path) -> bool {
    let Ok(Some(m)) = read_manifest(dir) else { return false };
    // Held while a segment is being checked: nothing known against it yet.
    let Ok(cache) = CACHE.try_lock() else { return true };
    !cache.as_ref().is_some_and(|(d, known, seg)| d == dir && *known == m && seg.is_none())
}

pub(super) fn manifest_exists(dir: &Path) -> bool {
    manifest_file(dir).is_file()
}

/// Unmaps the cached segment (Windows cannot delete it before).
pub(super) fn forget_cached() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Files of the fast index in `dir`: finished segments and unfinished ones.
fn segment_files(dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| Some((e.path(), e.file_name().into_string().ok()?)))
        .filter(|(_, name)| generation_of(name).is_some() || name.starts_with("fast.part."))
        .collect()
}

pub(super) fn has_segments(dir: &Path) -> bool {
    !segment_files(dir).is_empty()
}

/// Puts the finished segment `tmp` in use. The caller holds the publication
/// lock. On an error the index in use before stays.
pub(super) fn publish(dir: &Path, tmp: &Path, built: u64) -> io::Result<()> {
    // Never a number that is taken: an old segment may still be mapped.
    let used = segment_files(dir).iter().filter_map(|(_, name)| generation_of(name)).max().unwrap_or(0);
    let last = read_manifest(dir).ok().flatten().map_or(0, |m| m.generation);
    let generation = used.max(last).checked_add(1).ok_or_else(damaged)?;
    let file = segment_file(dir, generation);
    std::fs::rename(tmp, &file)?;
    let swapped = crate::util::write_json_atomic(&manifest_file(dir), &Manifest { version: SEG_VERSION, generation, built }, false);
    if swapped.is_err() {
        let _ = std::fs::remove_file(&file);
    }
    swapped
}

/// Deletes the segments the manifest does not name, and what crashed builds
/// left. The caller holds the publication lock. Windows refuses to delete a
/// segment that is still mapped: it goes next time.
pub(super) fn remove_unused(dir: &Path) {
    let Ok(manifest) = read_manifest(dir) else { return };
    let keep = manifest.map(|m| m.generation);
    if CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|c| c.0 == dir && Some(c.1.generation) != keep) {
        forget_cached();
    }
    for (path, name) in segment_files(dir) {
        let unused = match generation_of(&name) {
            Some(g) => Some(g) != keep,
            // Another process may be writing it right now.
            None => std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE_AFTER)),
        };
        if unused {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Drops the fast index (the manifest first: without it nothing is read).
/// The caller holds the publication lock.
pub(super) fn remove(dir: &Path) -> io::Result<()> {
    match std::fs::remove_file(manifest_file(dir)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    remove_unused(dir);
    Ok(())
}
