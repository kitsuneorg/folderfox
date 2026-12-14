//! What the disk analyzer knows about a folder: a compact tree with the total
//! of every folder and the big files, kept on disk between runs.
//!
//! Small files are only counted (`SMALL` nodes), so a drive with millions of
//! files takes some tens of megabytes. A tree is brought up to date by listing
//! only the folders that changed: the NTFS journal names them on Windows; our
//! own operations and F5 name them everywhere. Without that all folders are
//! listed again, by several threads.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fs::Category;

/// Files smaller than this are not kept one by one.
const KEEP_FROM: u64 = 256 << 10;
const MAGIC: &[u8; 8] = b"FFTREE01";
const NODE_BYTES: usize = 41;
/// Saved trees kept at most.
const KEEP_TREES: usize = 12;
/// More changed folders than this: list everything again.
const MAX_CHANGED: usize = 60_000;
const MAX_DEPTH: usize = 512;

pub const DIR: u8 = 1;
/// The files of a folder that are too small to be kept, together.
pub const SMALL: u8 = 2;
/// A folder that could not be read.
pub const DENIED: u8 = 4;

/// What the space is used for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Kind {
    Games,
    Video,
    Photo,
    Audio,
    Documents,
    Archives,
    Backups,
    Projects,
    Programs,
    System,
    Other,
}

impl Kind {
    pub const ALL: [Kind; 11] = [
        Kind::Games,
        Kind::Video,
        Kind::Photo,
        Kind::Audio,
        Kind::Documents,
        Kind::Archives,
        Kind::Backups,
        Kind::Projects,
        Kind::Programs,
        Kind::System,
        Kind::Other,
    ];

    fn of_byte(b: u8) -> Kind {
        Kind::ALL.get(b as usize).copied().unwrap_or(Kind::Other)
    }

    /// The meaning a folder gives to everything inside.
    fn of_folder(name: &str, parent: &str) -> Option<Kind> {
        let n = name.to_lowercase();
        Some(match n.as_str() {
            "steamapps" | "epic games" | "gog games" | "xboxgames" | "riot games" | "ubisoft game launcher" => Kind::Games,
            "node_modules" | ".git" | ".cargo" | ".rustup" | ".gradle" | ".m2" | ".nuget" => Kind::Projects,
            "backup" | "backups" | "windowsimagebackup" | "timeshift" => Kind::Backups,
            "windows" | "windows.old" | "$recycle.bin" | "system volume information" | "$windows.~bt" => Kind::System,
            "program files" | "program files (x86)" => Kind::Programs,
            "games" if parent.is_empty() => Kind::Games,
            _ => return None,
        })
    }

    fn of_file(ext: &str, inherited: Option<Kind>) -> Kind {
        if let Some(k) = inherited {
            return k;
        }
        let ext = ext.to_lowercase();
        if matches!(ext.as_str(), "bak" | "vbk" | "vib" | "tib" | "tibx" | "mrimg" | "vma" | "old") {
            return Kind::Backups;
        }
        if matches!(ext.as_str(), "sys" | "dll" | "dmp" | "vhdx" | "vhd" | "vmdk" | "vdi" | "qcow2") {
            return Kind::System;
        }
        match Category::of_ext(&ext) {
            Category::Video => Kind::Video,
            Category::Image => Kind::Photo,
            Category::Audio => Kind::Audio,
            Category::Document => Kind::Documents,
            Category::Archive => Kind::Archives,
            Category::Code | Category::Model3d => Kind::Projects,
            Category::Program => Kind::Programs,
            Category::Folder | Category::Other => Kind::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Node {
    /// `u32::MAX` for the root.
    parent: u32,
    /// Its children stand together, the biggest first.
    first: u32,
    count: u32,
    name_at: u32,
    name_len: u16,
    pub flags: u8,
    kind: u8,
    pub size: u64,
    pub files: u32,
    /// Newest change inside (seconds since the epoch).
    pub newest: u32,
    /// Folders: their own time of change, to tell a replaced folder.
    own: u32,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.flags & DIR != 0
    }

    pub fn is_small(&self) -> bool {
        self.flags & SMALL != 0
    }

    pub fn kind(&self) -> Kind {
        Kind::of_byte(self.kind)
    }
}

#[derive(Debug, PartialEq)]
pub struct Tree {
    pub root: PathBuf,
    nodes: Vec<Node>,
    names: String,
    /// NTFS journal (id, position) from before the scan.
    journal: Option<(u64, i64)>,
    /// When it was scanned.
    pub at: u32,
}

/// What has to be listed again in a known tree.
pub enum Changed {
    Everything,
    /// These folders, but not the known ones inside them.
    Folders(HashSet<PathBuf>),
    /// One folder with everything inside.
    Under(PathBuf),
}

#[derive(Default)]
pub struct Progress {
    pub stop: AtomicBool,
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}

pub fn now() -> u32 {
    secs(Some(SystemTime::now()))
}

fn secs(t: Option<SystemTime>) -> u32 {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs().min(u32::MAX as u64) as u32)
}

pub fn ext_of(name: &str) -> &str {
    name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or("", |(_, e)| e)
}

/// One folder while scanning.
struct Raw {
    parent: usize,
    name: String,
    own: u32,
    denied: bool,
    files: Vec<(String, u64, u32)>,
    /// Number, bytes and newest change of the small files.
    small: (u32, u64, u32),
}

struct Job {
    id: usize,
    path: PathBuf,
    /// The same folder in the old tree.
    old: Option<usize>,
    /// Inside the folder that is read again completely.
    fresh: bool,
    depth: usize,
}

struct Listing {
    files: Vec<(String, u64, u32)>,
    small: (u32, u64, u32),
    dirs: Vec<(String, u32)>,
}

fn list(dir: &Path, progress: &Progress) -> Option<Listing> {
    let mut out = Listing { files: Vec::new(), small: (0, 0, 0), dirs: Vec::new() };
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        // On Windows both come with the listing, without opening the file.
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let (name, time) = (e.file_name().to_string_lossy().into_owned(), secs(meta.modified().ok()));
        if kind.is_dir() {
            out.dirs.push((name, time));
            continue;
        }
        let size = meta.len();
        progress.files.fetch_add(1, Ordering::Relaxed);
        progress.bytes.fetch_add(size, Ordering::Relaxed);
        if size >= KEEP_FROM {
            out.files.push((name, size, time));
        } else {
            out.small.0 += 1;
            out.small.1 += size;
            out.small.2 = out.small.2.max(time);
        }
    }
    Some(out)
}

struct Work {
    raw: Vec<Raw>,
    jobs: Vec<Job>,
    /// Folders being listed right now.
    busy: usize,
}

/// Scans `root`. Folders of `old` that are not in `changed` are taken over
/// without a look at the disk. `None` when stopped or the root is unreadable.
pub fn scan(root: &Path, old: Option<(&Tree, &Changed)>, skip: &[PathBuf], progress: &Progress) -> Option<Tree> {
    let at = now();
    let journal = journal_of(root);
    let old = old.filter(|(t, c)| t.root == root && !matches!(c, Changed::Everything));
    let own = std::fs::metadata(root).ok().map_or(0, |m| secs(m.modified().ok()));
    let raw = |parent: usize, name: String, own: u32| Raw {
        parent,
        name,
        own,
        denied: false,
        files: Vec::new(),
        small: (0, 0, 0),
    };
    let work = Mutex::new(Work {
        raw: vec![raw(usize::MAX, crate::fs::display_name(root), own)],
        jobs: vec![Job { id: 0, path: root.to_path_buf(), old: old.map(|_| 0), fresh: false, depth: 0 }],
        busy: 0,
    });
    let (wake, stop) = (Condvar::new(), &progress.stop);
    let lock = || work.lock().unwrap_or_else(|e| e.into_inner());

    let worker = || {
        loop {
            let mut w = lock();
            let job = loop {
                if stop.load(Ordering::Relaxed) || (w.jobs.is_empty() && w.busy == 0) {
                    wake.notify_all();
                    return;
                }
                if let Some(j) = w.jobs.pop() {
                    break j;
                }
                w = wake.wait_timeout(w, std::time::Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
            };
            w.busy += 1;
            drop(w);

            let known = job.old.zip(old);
            let fresh = job.fresh || matches!(known, Some((_, (_, Changed::Under(p)))) if *p == job.path);
            let reuse = known.filter(|(id, (tree, changed))| {
                !fresh
                    && tree.nodes[*id].flags & DENIED == 0
                    && !matches!(changed, Changed::Folders(set) if set.contains(&job.path))
            });
            // Name → (node of the old tree, its time) of the folders inside.
            let before: HashMap<&str, (usize, u32)> = known
                .filter(|_| !fresh)
                .map(|(id, (tree, _))| {
                    let dirs = tree.children(id).filter(|c| tree.nodes[*c].is_dir());
                    dirs.map(|c| (tree.name(c), (c, tree.nodes[c].own))).collect()
                })
                .unwrap_or_default();
            let listing = match reuse {
                Some((id, (tree, _))) => Some(tree.listing(id, progress)),
                None => list(&job.path, progress),
            };

            let mut w = lock();
            match listing {
                None => w.raw[job.id].denied = true,
                Some(l) => {
                    w.raw[job.id].files = l.files;
                    w.raw[job.id].small = l.small;
                    for (name, own) in l.dirs {
                        let path = job.path.join(&name);
                        if skip.contains(&path) || job.depth >= MAX_DEPTH {
                            continue;
                        }
                        let old = before.get(name.as_str()).map(|b| b.0);
                        let id = w.raw.len();
                        w.raw.push(raw(job.id, name, own));
                        w.jobs.push(Job { id, path, old, fresh, depth: job.depth + 1 });
                    }
                }
            }
            w.busy -= 1;
            drop(w);
            wake.notify_all();
        }
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(worker);
        }
    });
    let w = work.into_inner().unwrap_or_else(|e| e.into_inner());
    if stop.load(Ordering::Relaxed) || w.raw[0].denied {
        return None;
    }
    Some(Tree::build(root.to_path_buf(), w.raw, journal, at))
}

impl Tree {
    fn build(root: PathBuf, raw: Vec<Raw>, journal: Option<(u64, i64)>, at: u32) -> Tree {
        // Totals from the bottom: a folder always comes after its parent.
        let mut total: Vec<(u64, u32, u32)> = raw
            .iter()
            .map(|r| {
                let bytes = r.files.iter().map(|f| f.1).sum::<u64>() + r.small.1;
                let newest = r.files.iter().map(|f| f.2).max().unwrap_or(0).max(r.small.2);
                (bytes, r.files.len() as u32 + r.small.0, newest)
            })
            .collect();
        let mut inside: Vec<Vec<usize>> = vec![Vec::new(); raw.len()];
        for id in (1..raw.len()).rev() {
            let (t, p) = (total[id], raw[id].parent);
            total[p].0 = total[p].0.saturating_add(t.0);
            total[p].1 = total[p].1.saturating_add(t.1);
            total[p].2 = total[p].2.max(t.2);
            inside[p].push(id);
        }

        let mut names = String::new();
        let mut add_name = |n: &str| {
            let mut len = n.len().min(u16::MAX as usize);
            while !n.is_char_boundary(len) {
                len -= 1;
            }
            let at = names.len() as u32;
            names.push_str(&n[..len]);
            (at, len as u16)
        };
        let dir_node = |r: &Raw, parent: u32, name: (u32, u16), t: (u64, u32, u32), kind: Kind| Node {
            parent,
            first: 0,
            count: 0,
            name_at: name.0,
            name_len: name.1,
            flags: DIR | if r.denied { DENIED } else { 0 },
            kind: kind as u8,
            size: t.0,
            files: t.1,
            newest: t.2,
            own: r.own,
        };
        let top = add_name(&raw[0].name);
        // An analyzed folder may itself lie inside Games, Windows...
        let mut given = None;
        for part in root.components() {
            given = Kind::of_folder(&part.as_os_str().to_string_lossy(), "").or(given);
        }
        let mut nodes = vec![dir_node(&raw[0], u32::MAX, top, total[0], given.unwrap_or(Kind::Other))];
        // Breadth first, so the children of a folder stand together.
        let mut queue = std::collections::VecDeque::from([(0usize, 0usize, given)]);
        while let Some((at, r, given)) = queue.pop_front() {
            enum Kid {
                Dir(usize),
                File(usize),
                Small,
            }
            let of = &raw[r];
            let project = inside[r].iter().any(|d| raw[*d].name == ".git" || raw[*d].name == "node_modules");
            let given = given.or(project.then_some(Kind::Projects));
            let mut kids: Vec<(u64, Kid)> = inside[r].iter().map(|d| (total[*d].0, Kid::Dir(*d))).collect();
            kids.extend(of.files.iter().enumerate().map(|(i, f)| (f.1, Kid::File(i))));
            if of.small.0 > 0 {
                kids.push((of.small.1, Kid::Small));
            }
            kids.sort_by_key(|k| std::cmp::Reverse(k.0));
            nodes[at].first = nodes.len() as u32;
            nodes[at].count = kids.len() as u32;
            for (size, kid) in kids {
                let leaf = |name: (u32, u16), flags, kind: Kind, files, newest| Node {
                    parent: at as u32,
                    first: 0,
                    count: 0,
                    name_at: name.0,
                    name_len: name.1,
                    flags,
                    kind: kind as u8,
                    size,
                    files,
                    newest,
                    own: 0,
                };
                match kid {
                    Kid::Dir(d) => {
                        let parent = if at == 0 { "" } else { of.name.as_str() };
                        let given = given.or(Kind::of_folder(&raw[d].name, parent));
                        let name = add_name(&raw[d].name);
                        queue.push_back((nodes.len(), d, given));
                        nodes.push(dir_node(&raw[d], at as u32, name, total[d], given.unwrap_or(Kind::Other)));
                    }
                    Kid::File(i) => {
                        let f = &of.files[i];
                        nodes.push(leaf(add_name(&f.0), 0, Kind::of_file(ext_of(&f.0), given), 1, f.2));
                    }
                    Kid::Small => nodes.push(leaf((0, 0), SMALL, given.unwrap_or(Kind::Other), of.small.0, of.small.2)),
                }
            }
        }
        // A folder without a meaning of its own takes that of most of it.
        for id in (0..nodes.len()).rev() {
            if nodes[id].is_dir() && nodes[id].kind() == Kind::Other {
                let mut sum = [0u64; Kind::ALL.len()];
                for c in nodes[id].first as usize..(nodes[id].first + nodes[id].count) as usize {
                    sum[nodes[c].kind as usize] += nodes[c].size;
                }
                if let Some((k, most)) = sum.iter().enumerate().max_by_key(|s| s.1)
                    && *most * 2 > nodes[id].size
                {
                    nodes[id].kind = k as u8;
                }
            }
        }
        Tree { root, nodes, names, journal, at }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn node(&self, id: usize) -> &Node {
        &self.nodes[id]
    }

    pub fn name(&self, id: usize) -> &str {
        let n = &self.nodes[id];
        self.names.get(n.name_at as usize..n.name_at as usize + n.name_len as usize).unwrap_or_default()
    }

    pub fn children(&self, id: usize) -> std::ops::Range<usize> {
        let n = &self.nodes[id];
        n.first as usize..(n.first + n.count) as usize
    }

    pub fn parent(&self, id: usize) -> Option<usize> {
        Some(self.nodes[id].parent as usize).filter(|p| *p < self.nodes.len())
    }

    /// The path of a node; that of its folder for the small files.
    pub fn path(&self, id: usize) -> PathBuf {
        let mut parts = Vec::new();
        let mut at = id;
        while let Some(p) = self.parent(at) {
            if !self.nodes[at].is_small() {
                parts.push(self.name(at));
            }
            at = p;
        }
        let mut path = self.root.clone();
        path.extend(parts.iter().rev());
        path
    }

    /// The node at `path`, or the deepest known folder above it.
    pub fn nearest(&self, path: &Path) -> usize {
        let Ok(rest) = path.strip_prefix(&self.root) else { return 0 };
        let mut at = 0;
        for part in rest.components() {
            let part = part.as_os_str().to_string_lossy();
            match self.children(at).find(|c| !self.nodes[*c].is_small() && self.name(*c) == part) {
                Some(c) => at = c,
                None => break,
            }
        }
        at
    }

    /// What `list` would have returned for a folder of this tree.
    fn listing(&self, id: usize, progress: &Progress) -> Listing {
        let mut out = Listing { files: Vec::new(), small: (0, 0, 0), dirs: Vec::new() };
        for c in self.children(id) {
            let n = &self.nodes[c];
            if n.is_dir() {
                out.dirs.push((self.name(c).to_string(), n.own));
                continue;
            }
            progress.files.fetch_add(n.files as u64, Ordering::Relaxed);
            progress.bytes.fetch_add(n.size, Ordering::Relaxed);
            if n.is_small() {
                out.small = (n.files, n.size, n.newest);
            } else {
                out.files.push((self.name(c).to_string(), n.size, n.newest));
            }
        }
        out
    }

    // ---------------------------------------------------------------- on disk

    fn to_bytes(&self) -> Vec<u8> {
        let root = self.root.to_string_lossy();
        let mut out = Vec::with_capacity(64 + root.len() + self.nodes.len() * NODE_BYTES + self.names.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.at.to_le_bytes());
        let (id, pos) = self.journal.unwrap_or((0, -1));
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&pos.to_le_bytes());
        for n in [root.len(), self.nodes.len(), self.names.len()] {
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        out.extend_from_slice(root.as_bytes());
        for n in &self.nodes {
            for v in [n.parent, n.first, n.count, n.name_at, n.files, n.newest, n.own] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&n.size.to_le_bytes());
            out.extend_from_slice(&n.name_len.to_le_bytes());
            // One byte is spare.
            out.extend_from_slice(&[n.flags, n.kind, 0]);
        }
        out.extend_from_slice(self.names.as_bytes());
        out
    }

    fn from_bytes(b: &[u8]) -> Option<Tree> {
        struct Cut<'a>(&'a [u8]);
        impl<'a> Cut<'a> {
            fn take(&mut self, n: usize) -> Option<&'a [u8]> {
                let (a, b) = self.0.split_at_checked(n)?;
                self.0 = b;
                Some(a)
            }
            fn u32(&mut self) -> Option<u32> {
                Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
            }
            fn u64(&mut self) -> Option<u64> {
                Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
            }
        }
        let mut c = Cut(b.strip_prefix(MAGIC)?);
        let at = c.u32()?;
        let (id, pos) = (c.u64()?, c.u64()? as i64);
        let (root, count, names) = (c.u32()? as usize, c.u32()? as usize, c.u32()? as usize);
        let root = PathBuf::from(std::str::from_utf8(c.take(root)?).ok()?);
        let mut body = Cut(c.take(count.checked_mul(NODE_BYTES)?)?);
        let mut nodes = Vec::with_capacity(count);
        for i in 0..count {
            let mut v = [0u32; 7];
            for x in &mut v {
                *x = body.u32()?;
            }
            let size = body.u64()?;
            let tail = body.take(5)?;
            let n = Node {
                parent: v[0],
                first: v[1],
                count: v[2],
                name_at: v[3],
                files: v[4],
                newest: v[5],
                own: v[6],
                size,
                name_len: u16::from_le_bytes([tail[0], tail[1]]),
                flags: tail[2],
                kind: tail[3],
            };
            // A damaged file must not lead outside or into a loop.
            let end = n.first as usize + n.count as usize;
            let up = if i == 0 { n.parent == u32::MAX } else { (n.parent as usize) < i };
            if !up || (n.count > 0 && (n.first as usize <= i || end > count)) || n.kind as usize >= Kind::ALL.len() {
                return None;
            }
            nodes.push(n);
        }
        let names = std::str::from_utf8(c.take(names)?).ok()?.to_string();
        if nodes.is_empty() {
            return None;
        }
        Some(Tree { root, nodes, names, journal: (pos >= 0).then_some((id, pos)), at })
    }

    pub fn save(&self) {
        let Some(file) = file_of(&self.root) else { return };
        let Some(dir) = file.parent() else { return };
        let _ = std::fs::create_dir_all(dir);
        let _ = crate::util::write_bytes_atomic(&file, &self.to_bytes(), false);
        // The trees not opened for longest go first.
        let mut all: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "tree"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        all.sort();
        for (_, old) in all.iter().take(all.len().saturating_sub(KEEP_TREES)) {
            let _ = std::fs::remove_file(old);
        }
    }

    /// The tree saved for `root`.
    pub fn load(root: &Path) -> Option<Tree> {
        Tree::from_bytes(&std::fs::read(file_of(root)?).ok()?).filter(|t| t.root == root)
    }

    /// The folders that changed since the scan, when the journal can tell.
    pub fn changed_since(&self) -> Changed {
        #[cfg(windows)]
        if let Some((id, pos)) = self.journal
            && let Ok((ids, _)) = folderfox_win::usn::changed_folders(&self.root, id, pos, MAX_CHANGED)
        {
            // Folders deleted since have no path; their parents are listed too.
            let set = ids.into_iter().filter_map(|f| folderfox_win::usn::path_of_id(&self.root, f)).collect();
            return Changed::Folders(set);
        }
        let _ = MAX_CHANGED;
        Changed::Everything
    }
}

fn file_of(root: &Path) -> Option<PathBuf> {
    let key = crate::index_changes::key(&root.to_string_lossy());
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    Some(crate::index::index_dir()?.join("trees").join(format!("{hash:016x}.tree")))
}

fn journal_of(root: &Path) -> Option<(u64, i64)> {
    #[cfg(windows)]
    return folderfox_win::usn::query(root).map(|j| (j.id, j.next));
    #[cfg(not(windows))]
    {
        let _ = root;
        None
    }
}

// -------------------------------------------------------------------- filter

/// `*.mp4|*.mkv >1GB >2y :duplicates holiday`: all parts must hold.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Alternatives in lower case; with `*`/`?` they match the whole name.
    names: Vec<Vec<String>>,
    min: Option<u64>,
    max: Option<u64>,
    /// Seconds since the last change.
    older: Option<u64>,
    newer: Option<u64>,
    pub duplicates: bool,
}

const DAY: u64 = 24 * 3600;

/// "1.5GB" → bytes or "2y" → seconds.
enum Amount {
    Bytes(u64),
    Age(u64),
}

fn amount(s: &str) -> Option<Amount> {
    let s = s.trim().to_lowercase().replace(',', ".");
    let cut = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let n: f64 = s[..cut].parse().ok()?;
    let bytes = |shift: u32| Some(Amount::Bytes((n * (1u64 << shift) as f64) as u64));
    let age = |days: f64| Some(Amount::Age((n * days * DAY as f64) as u64));
    match &s[cut..] {
        "b" | "б" => bytes(0),
        "k" | "kb" | "к" | "кб" => bytes(10),
        "" | "m" | "mb" | "м" | "мб" => bytes(20),
        "g" | "gb" | "г" | "гб" => bytes(30),
        "t" | "tb" | "т" | "тб" => bytes(40),
        "d" | "д" => age(1.),
        "w" | "н" => age(7.),
        "mo" | "мес" => age(30.44),
        "y" | "л" | "год" => age(365.25),
        _ => None,
    }
}

impl Filter {
    pub fn parse(text: &str) -> Filter {
        let mut f = Filter::default();
        for part in text.split_whitespace() {
            let sign = part.chars().next().filter(|c| matches!(c, '>' | '<'));
            match sign.and_then(|s| amount(part[1..].trim_start_matches('=')).map(|a| (s, a))) {
                Some(('>', Amount::Bytes(n))) => f.min = Some(n),
                Some((_, Amount::Bytes(n))) => f.max = Some(n),
                Some(('>', Amount::Age(n))) => f.older = Some(n),
                Some((_, Amount::Age(n))) => f.newer = Some(n),
                None if matches!(part, ":duplicates" | ":dup" | ":дубликаты") => f.duplicates = true,
                // Being typed: "<" or ">10" followed by nonsense finds nothing to filter by yet.
                None if sign.is_some() => {}
                None => {
                    let any: Vec<String> =
                        part.split('|').filter(|p| !p.is_empty()).map(str::to_lowercase).collect();
                    if !any.is_empty() {
                        f.names.push(any);
                    }
                }
            }
        }
        f
    }

    pub fn is_empty(&self) -> bool {
        *self == Filter::default()
    }

    fn name_ok(&self, name: &str) -> bool {
        self.names.iter().all(|any| {
            any.iter().any(|p| if p.contains(['*', '?']) { glob(p, name) } else { name.contains(p.as_str()) })
        })
    }

    /// The matching nodes of a tree, the outermost ones only: what is inside a
    /// matching folder belongs to it. The biggest first.
    pub fn find(&self, tree: &Tree, duplicates: &HashSet<usize>, now: u32) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![0usize];
        // Only a name, a size or an age can mean a whole folder; types of
        // files and duplicates are about files.
        let folders = !self.duplicates && self.names.iter().flatten().all(|p| !p.starts_with("*."));
        while let Some(dir) = stack.pop() {
            for id in tree.children(dir) {
                let n = tree.node(id);
                let size_ok = self.min.is_none_or(|m| n.size >= m) && self.max.is_none_or(|m| n.size <= m);
                let age = u64::from(now.saturating_sub(n.newest));
                let age_ok = self.older.is_none_or(|a| n.newest > 0 && age >= a) && self.newer.is_none_or(|a| age <= a);
                let named = !n.is_small() && self.name_ok(&tree.name(id).to_lowercase());
                if n.is_dir() {
                    // A big folder says little ("Users" is over 1 GB too):
                    // by size alone only files are found.
                    let whole = folders && (!self.names.is_empty() || self.older.is_some()) && n.size > 0;
                    if whole && size_ok && age_ok && (self.names.is_empty() || named) {
                        out.push(id);
                    } else if self.min.is_none_or(|m| n.size >= m) {
                        stack.push(id);
                    }
                } else if !n.is_small() && named && size_ok && age_ok && (!self.duplicates || duplicates.contains(&id)) {
                    out.push(id);
                }
            }
        }
        out.sort_by_key(|id| std::cmp::Reverse(tree.node(*id).size));
        out
    }
}

/// `*` and `?` over a whole name, both in lower case.
fn glob(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < n.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            star = Some((si, sj + 1));
            (i, j) = (si + 1, sj + 1);
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

// --------------------------------------------------------------- suggestions

/// What usually can go. Nothing is deleted by itself: a group is highlighted
/// and the user picks from it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hint {
    NodeModules,
    Caches,
    Temp,
    WindowsOld,
    Huge,
    Untouched,
    Images,
    Duplicates,
}

const HUGE: u64 = 1 << 30;
const LARGE: u64 = 100 << 20;
/// Groups smaller than this are not worth a line.
const WORTH: u64 = 10 << 20;

fn hint_of_folder(name: &str, parent: &str) -> Option<Hint> {
    let (n, p) = (name.to_lowercase(), parent.to_lowercase());
    Some(match n.as_str() {
        "node_modules" => Hint::NodeModules,
        "windows.old" => Hint::WindowsOld,
        "temp" if matches!(p.as_str(), "local" | "windows") => Hint::Temp,
        "tmp" if p == "var" || p.is_empty() => Hint::Temp,
        ".cache" | "__pycache__" | "code cache" | "gpucache" | "shadercache" | "dxcache" | "inetcache" | "npm-cache" => {
            Hint::Caches
        }
        "caches" if p == "library" || p == ".gradle" => Hint::Caches,
        "_cacache" if p == ".npm" => Hint::Caches,
        "cache" if matches!(p.as_str(), "pip" | "yarn" | "registry" | "default") => Hint::Caches,
        "download" if p == "softwaredistribution" => Hint::Caches,
        _ => return None,
    })
}

/// The groups of a tree with their nodes, the biggest group first.
pub fn hints(tree: &Tree, now: u32) -> Vec<(Hint, Vec<usize>, u64)> {
    let mut groups: Vec<(Hint, Vec<usize>, u64)> = Vec::new();
    let mut add = |h: Hint, id: usize, size: u64| match groups.iter_mut().find(|g| g.0 == h) {
        Some(g) => {
            g.1.push(id);
            g.2 += size;
        }
        None => groups.push((h, vec![id], size)),
    };
    let mut stack = vec![0usize];
    while let Some(dir) = stack.pop() {
        let parent = if dir == 0 { "" } else { tree.name(dir) };
        for id in tree.children(dir) {
            let n = tree.node(id);
            if n.is_small() {
                continue;
            }
            if n.is_dir() {
                match hint_of_folder(tree.name(id), parent) {
                    Some(h) if n.size > 0 => add(h, id, n.size),
                    _ => stack.push(id),
                }
                continue;
            }
            // Files the system needs are never suggested.
            if n.kind() == Kind::System && !is_disk_image(tree.name(id)) {
                continue;
            }
            if n.size >= HUGE {
                add(Hint::Huge, id, n.size);
            }
            if n.size >= LARGE {
                if n.newest > 0 && u64::from(now.saturating_sub(n.newest)) > 2 * 365 * DAY {
                    add(Hint::Untouched, id, n.size);
                }
                if n.kind() == Kind::Archives || is_disk_image(tree.name(id)) {
                    add(Hint::Images, id, n.size);
                }
            }
        }
    }
    groups.retain(|g| g.2 >= WORTH);
    for g in &mut groups {
        g.1.sort_by_key(|id| std::cmp::Reverse(tree.node(*id).size));
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.2));
    groups
}

fn is_disk_image(name: &str) -> bool {
    matches!(
        ext_of(name).to_lowercase().as_str(),
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "wim" | "esd" | "dmg"
    )
}

/// Files of at least `min` bytes with the same contents, in groups. Reads only
/// files of equal size.
pub fn duplicates(tree: &Tree, min: u64, stop: &AtomicBool) -> Vec<Vec<usize>> {
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for id in 0..tree.len() {
        let n = tree.node(id);
        if !n.is_dir() && !n.is_small() && n.size >= min {
            by_size.entry(n.size).or_default().push(id);
        }
    }
    let mut groups = Vec::new();
    for (size, ids) in by_size {
        if ids.len() < 2 {
            continue;
        }
        let mut near: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
        for id in ids {
            if stop.load(Ordering::Relaxed) {
                return Vec::new();
            }
            if let Ok(h) = crate::hash::head_tail_hash(&tree.path(id), size) {
                near.entry(h).or_default().push(id);
            }
        }
        for ids in near.into_values().filter(|v| v.len() > 1) {
            let mut same: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
            for id in ids {
                if let Ok(h) = crate::hash::sha256_file(&tree.path(id), stop) {
                    same.entry(h).or_default().push(id);
                }
            }
            groups.extend(same.into_values().filter(|v| v.len() > 1));
        }
    }
    if stop.load(Ordering::Relaxed) {
        return Vec::new();
    }
    groups.sort_by_key(|g| std::cmp::Reverse(tree.node(g[0]).size * (g.len() as u64 - 1)));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(path: PathBuf, size: usize, fill: u8) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![fill; size]).unwrap();
    }

    const K: usize = 1024;

    fn sample(name: &str) -> Tmp {
        let root = std::env::temp_dir().join(format!("folderfox-tree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        put(root.join("films/one.mkv"), 900 * K, 1);
        put(root.join("films/copy/one.mkv"), 900 * K, 1);
        put(root.join("films/two.mkv"), 900 * K, 2);
        put(root.join("app/node_modules/a/index.js"), 300 * K, 3);
        put(root.join("app/readme.txt"), 10, 4);
        Tmp(root)
    }

    fn full(root: &Path) -> Tree {
        scan(root, None, &[], &Progress::default()).unwrap()
    }

    /// Path → size of every folder and kept file.
    fn sizes(t: &Tree) -> HashMap<PathBuf, (u64, u32)> {
        (0..t.len()).filter(|i| !t.node(*i).is_small()).map(|i| (t.path(i), (t.node(i).size, t.node(i).files))).collect()
    }

    #[test]
    fn totals_paths_and_order() {
        let tmp = sample("totals");
        let t = full(&tmp.0);
        let s = sizes(&t);
        assert_eq!(s[&tmp.0], (3000 * K as u64 + 10, 5));
        assert_eq!(s[&tmp.0.join("films")], (2700 * K as u64, 3));
        assert_eq!(t.name(t.children(0).start), "films");
        assert_eq!(t.path(t.nearest(&tmp.0.join("films/copy/one.mkv"))), tmp.0.join("films/copy/one.mkv"));
        assert_eq!(t.path(t.nearest(&tmp.0.join("films/gone/x"))), tmp.0.join("films"));
        assert_eq!(t.node(t.nearest(&tmp.0.join("films"))).kind(), Kind::Video);
        assert_eq!(t.node(t.nearest(&tmp.0.join("app"))).kind(), Kind::Projects);
    }

    #[test]
    fn file_round_trip_and_damage() {
        let tmp = sample("file");
        let t = full(&tmp.0);
        let bytes = t.to_bytes();
        assert_eq!(Tree::from_bytes(&bytes).unwrap(), t);
        for cut in [0, 7, 20, bytes.len() / 2, bytes.len() - 1] {
            assert!(Tree::from_bytes(&bytes[..cut]).is_none());
        }
        // Any byte may be wrong: no panic while reading it or walking it.
        for i in (8..bytes.len()).step_by(7) {
            let mut b = bytes.clone();
            b[i] ^= 0xFF;
            if let Some(t) = Tree::from_bytes(&b) {
                (0..t.len()).for_each(|id| drop(t.path(id)));
            }
        }
    }

    #[test]
    fn only_changed_folders_are_listed_again() {
        let tmp = sample("changed");
        let old = full(&tmp.0);
        put(tmp.0.join("films/three.mkv"), 400 * K, 5);
        put(tmp.0.join("app/new/big.bin"), 500 * K, 6);
        let again = |c: &Changed| sizes(&scan(&tmp.0, Some((&old, c)), &[], &Progress::default()).unwrap());
        // Told about one folder, it does not see the other change.
        let s = again(&Changed::Folders([tmp.0.join("films")].into()));
        assert_eq!(s[&tmp.0.join("films")].0, 3100 * K as u64);
        assert_eq!(s[&tmp.0.join("app")].0, 300 * K as u64 + 10);
        // A new folder inside a changed one is read completely.
        let s = again(&Changed::Folders([tmp.0.join("app"), tmp.0.join("films")].into()));
        assert_eq!(s, sizes(&full(&tmp.0)));
        // Everything under a folder, and only there.
        put(tmp.0.join("app/node_modules/a/more.js"), 300 * K, 7);
        let s = again(&Changed::Under(tmp.0.join("app")));
        assert_eq!(s[&tmp.0.join("app")].0, 1100 * K as u64 + 10);
        assert_eq!(s[&tmp.0.join("films")].0, 2700 * K as u64);
        // A deleted folder is gone.
        std::fs::remove_dir_all(tmp.0.join("app")).unwrap();
        let s = again(&Changed::Folders([tmp.0.clone()].into()));
        assert!(!s.contains_key(&tmp.0.join("app")));
    }

    #[test]
    fn stopped_and_missing() {
        let tmp = sample("stopped");
        let p = Progress::default();
        p.stop.store(true, Ordering::Relaxed);
        assert!(scan(&tmp.0, None, &[], &p).is_none());
        assert!(scan(&tmp.0.join("nope"), None, &[], &Progress::default()).is_none());
        let t = scan(&tmp.0, None, &[tmp.0.join("films")], &Progress::default()).unwrap();
        assert_eq!(t.node(0).size, 300 * K as u64 + 10);
    }

    #[test]
    fn filters() {
        let f = Filter::parse("*.MP4|*.mkv >1,5GB >2y :duplicates отпуск");
        assert_eq!(f.names, [vec!["*.mp4".to_string(), "*.mkv".into()], vec!["отпуск".into()]]);
        assert_eq!((f.min, f.max), (Some(3 << 29), None));
        assert_eq!(f.older, Some(2 * 365 * DAY + DAY / 2));
        assert!(f.duplicates);
        assert!(Filter::parse("  > <x ").is_empty());
        assert!(glob("a*c?", "abbcd") && !glob("*.mp4", "a.mp3") && glob("*", ""));

        let tmp = sample("filter");
        let t = full(&tmp.0);
        let find = |q: &str| -> Vec<String> {
            let dup: HashSet<usize> = duplicates(&t, 1, &AtomicBool::new(false)).concat().into_iter().collect();
            let mut v: Vec<String> = Filter::parse(q)
                .find(&t, &dup, now())
                .into_iter()
                .map(|i| t.path(i).strip_prefix(&tmp.0).unwrap().to_string_lossy().replace('\\', "/"))
                .collect();
            v.sort();
            v
        };
        assert_eq!(find("two"), ["films/two.mkv"]);
        // A matching folder stands for what is inside.
        assert_eq!(find("node"), ["app/node_modules"]);
        assert_eq!(find(":duplicates"), ["films/copy/one.mkv", "films/one.mkv"]);
        assert_eq!(find("*.mkv :duplicates copy"), [""; 0]);
        assert_eq!(find(">800KB").len(), 3);
        assert_eq!(find("<400KB"), ["app/node_modules/a/index.js"]);
        assert_eq!(find(">1y"), [""; 0]);
    }

    #[test]
    fn suggestions() {
        let names = [("node_modules", "x"), ("Temp", "Local"), ("Temp", "photos"), ("cache", "my"), ("Windows.old", "")];
        let found: Vec<_> = names.iter().map(|(n, p)| hint_of_folder(n, p)).collect();
        assert_eq!(found, [Some(Hint::NodeModules), Some(Hint::Temp), None, None, Some(Hint::WindowsOld)]);

        let file = |name: &str, size: u64, age_days: u64| (name.to_string(), size, (10_000 - age_days) as u32 * DAY as u32);
        let raw = vec![Raw {
            parent: usize::MAX,
            name: "d".into(),
            own: 0,
            denied: false,
            files: vec![
                file("old.mkv", 2 << 30, 1000),
                file("new.iso", 200 << 20, 1),
                file("pagefile.sys", 8 << 30, 1000),
                file("few.zip", 1 << 20, 1),
            ],
            small: (0, 0, 0),
        }];
        let t = Tree::build("/d".into(), raw, None, 0);
        let h = hints(&t, 10_000 * DAY as u32);
        let by = |k: Hint| -> Vec<&str> {
            h.iter().find(|g| g.0 == k).map(|g| g.1.iter().map(|i| t.name(*i)).collect()).unwrap_or_default()
        };
        assert_eq!(by(Hint::Huge), ["old.mkv"]);
        assert_eq!(by(Hint::Untouched), ["old.mkv"]);
        assert_eq!(by(Hint::Images), ["new.iso"]);
    }
}
