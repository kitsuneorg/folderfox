//! Archives (zip, 7z, rar, iso, tar, compressed streams) browsed as folders.

use crate::i18n::{tr, trf};
use super::Entry;
use folderfox_archive::streams::Comp;
use folderfox_archive::{ArchiveError, NoObserver, Observer};
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Name suffixes of compressed streams; `true` = a tar inside. Tar suffixes
/// come before the bare ones they end with (`.tar.gz` before `.gz`).
const STREAMS: &[(&str, Comp, bool)] = &[
    (".tar.gz", Comp::Gz, true),
    (".tgz", Comp::Gz, true),
    (".tar.zst", Comp::Zst, true),
    (".tzst", Comp::Zst, true),
    (".tar.xz", Comp::Xz, true),
    (".txz", Comp::Xz, true),
    (".tar.bz2", Comp::Bz2, true),
    (".tbz2", Comp::Bz2, true),
    (".tbz", Comp::Bz2, true),
    (".tar", Comp::Plain, true),
    (".gz", Comp::Gz, false),
    (".zst", Comp::Zst, false),
    (".xz", Comp::Xz, false),
    (".bz2", Comp::Bz2, false),
];

fn stream_of(lower: &str) -> Option<(&'static str, Comp, bool)> {
    STREAMS.iter().find(|(suffix, _, _)| lower.ends_with(suffix)).copied()
}

pub fn is_archive_name(lower: &str) -> bool {
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".iso")
        || lower.ends_with(".udf")
        || is_split_name(lower)
        || stream_of(lower).is_some()
}

/// The first part of a split archive; the others are found from it.
fn is_split_name(lower: &str) -> bool {
    lower.ends_with(".7z.001") || lower.ends_with(".zip.001")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Zip,
    SevenZ,
    Rar,
    Iso,
    Tar(Comp),
    /// One compressed file that is not a tar.
    Single(Comp),
}

/// A decoder over the file, streaming (memory stays bounded).
fn open_stream(arc: &Path, comp: Comp) -> Result<Box<dyn io::Read>, String> {
    folderfox_archive::streams::open_stream(arc, comp)
}

/// True when the first block of the stream is a tar header (`ustar` magic).
fn holds_tar(arc: &Path, comp: Comp) -> bool {
    let Ok(mut r) = open_stream(arc, comp) else { return false };
    let mut head = [0u8; 512];
    let mut got = 0;
    while got < head.len() {
        match io::Read::read(&mut r, &mut head[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    got == head.len() && &head[257..262] == b"ustar"
}

fn kind_of(arc: &Path) -> Kind {
    let lower = arc.to_string_lossy().to_lowercase();
    let lower = if is_split_name(&lower) { lower.trim_end_matches(".001") } else { lower.as_str() };
    if lower.ends_with(".zip") {
        Kind::Zip
    } else if lower.ends_with(".7z") {
        Kind::SevenZ
    } else if lower.ends_with(".rar") {
        Kind::Rar
    } else if lower.ends_with(".iso") || lower.ends_with(".udf") {
        Kind::Iso
    } else {
        match stream_of(lower) {
            Some((_, comp, true)) => Kind::Tar(comp),
            Some((_, comp, false)) if holds_tar(arc, comp) => Kind::Tar(comp),
            Some((_, comp, false)) => Kind::Single(comp),
            None => Kind::Tar(Comp::Plain),
        }
    }
}

/// Name of the one file inside a single-file compressed stream: the
/// archive's name without its suffix.
fn single_name(arc: &Path) -> String {
    let name = arc.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let cut = stream_of(&name.to_lowercase()).map_or(0, |(suffix, _, _)| suffix.len());
    let stem = &name[..name.len() - cut];
    if stem.is_empty() { "data".to_string() } else { stem.to_string() }
}

/// Unpacked size of a single-file stream when it is cheap to know, else 0.
fn single_size(arc: &Path, comp: Comp) -> u64 {
    use io::{Read as _, Seek as _};
    let Ok(mut file) = std::fs::File::open(arc) else { return 0 };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    match comp {
        // The trailer holds the size modulo 2^32: right below ~4 GiB, which a
        // file this small cannot exceed.
        Comp::Gz if (4..4 * 1024 * 1024).contains(&len) => {
            let mut tail = [0u8; 4];
            if file.seek(io::SeekFrom::End(-4)).is_ok() && file.read_exact(&mut tail).is_ok() {
                u64::from(u32::from_le_bytes(tail))
            } else {
                0
            }
        }
        Comp::Xz => folderfox_archive::streams::xz_uncompressed_size(file),
        _ => 0,
    }
}

#[derive(Clone)]
struct Item {
    /// "a/b/c", '/'-separated, no leading or trailing slash.
    path: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    encrypted: bool,
    /// Compressed byte size when the archive format reports it (zip, streams).
    compressed: Option<u64>,
}

type Index = Arc<Vec<Item>>;
type CacheEntry = (PathBuf, Option<SystemTime>, u64, Index);

/// Indexes of recently opened archives, by path, mtime and byte length.
static CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());
/// At most this many archive indexes are kept.
const CACHE_MAX_ARCHIVES: usize = 8;
/// And at most this many entries across all cached indexes, so a huge ISO or
/// ZIP cannot keep hundreds of megabytes alive.
const CACHE_MAX_ENTRIES: usize = 250_000;

fn cache_push_bounded(
    cache: &mut Vec<CacheEntry>,
    entry: CacheEntry,
    max_archives: usize,
    max_entries: usize,
) {
    cache.retain(|(p, _, _, _)| p != &entry.0);
    cache.push(entry);
    loop {
        let entries = cache.iter().fold(0usize, |n, (_, _, _, idx)| n.saturating_add(idx.len()));
        if cache.len() <= max_archives && entries <= max_entries {
            break;
        }
        // Always keep at least the most recently opened archive so browsing or
        // extracting a >250k-entry archive does not re-index it on every step.
        if cache.len() <= 1 {
            break;
        }
        cache.remove(0);
    }
}
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (archive file, path inside it) when `path` is an archive or inside one.
pub fn split(path: &Path) -> Option<(PathBuf, String)> {
    for anc in path.ancestors() {
        let name = anc.file_name()?.to_string_lossy().to_lowercase();
        if is_archive_name(&name) && anc.is_file() {
            let inner: Vec<String> = path
                .strip_prefix(anc)
                .ok()?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            return Some((anc.to_path_buf(), inner.join("/")));
        }
    }
    None
}

/// True when `path` is strictly inside an archive (not the archive file).
pub fn is_inside(path: &Path) -> bool {
    split(path).is_some_and(|(_, inner)| !inner.is_empty())
}

fn clean(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches("./").trim_matches('/').to_string()
}

/// A name safe to draw on one line: control characters (newlines, tabs and
/// the like) become a single space. Only for display; paths keep the raw name.
pub fn single_line_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_break = false;
    for c in s.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            if !in_break {
                out.push(' ');
                in_break = true;
            }
        } else {
            in_break = false;
            out.push(c);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkipReason {
    Symlink,
    TooDeep,
    Unreadable,
    Special,
    Rejected,
}

/// Counts entries skipped by packing or extraction so an operation can fail
/// explicitly instead of reporting success after silently losing items.
#[derive(Default)]
struct SkipCounts {
    symlinks: std::cell::Cell<usize>,
    too_deep: std::cell::Cell<usize>,
    unreadable: std::cell::Cell<usize>,
    special: std::cell::Cell<usize>,
    rejected: std::cell::Cell<usize>,
}

impl SkipCounts {
    fn note(&self, reason: SkipReason) {
        let cell = match reason {
            SkipReason::Symlink => &self.symlinks,
            SkipReason::TooDeep => &self.too_deep,
            SkipReason::Unreadable => &self.unreadable,
            SkipReason::Special => &self.special,
            SkipReason::Rejected => &self.rejected,
        };
        cell.set(cell.get() + 1);
    }

    fn total(&self) -> usize {
        self.symlinks.get()
            + self.too_deep.get()
            + self.unreadable.get()
            + self.special.get()
            + self.rejected.get()
    }

    fn reasons(&self) -> String {
        let parts: Vec<(usize, &str)> = [
            (self.symlinks.get(), tr("символические ссылки")),
            (self.too_deep.get(), tr("слишком глубокая вложенность")),
            (self.unreadable.get(), tr("нечитаемые элементы")),
            (self.special.get(), tr("специальные файлы")),
            (self.rejected.get(), tr("недопустимые имена")),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, label)| (n, label))
        .collect();
        parts
            .into_iter()
            .map(|(n, label)| format!("{label}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn pack_error(&self, planned_count: usize) -> Option<String> {
        // Symlinks inside folders (e.g. node_modules/.bin, .venv) are safely
        // skipped without following so archiving a project folder still works,
        // unless nothing at all could be packed.
        let hard = self.too_deep.get() + self.unreadable.get() + self.special.get() + self.rejected.get();
        let total = if hard > 0 || planned_count == 0 {
            self.total()
        } else {
            0
        };
        (total > 0).then(|| {
            trf(
                "Не удалось добавить в архив; пропущено элементов: {} ({})",
                &[&total, &self.reasons()],
            )
        })
    }

    fn unpack_error(&self) -> Option<String> {
        let total = self.total();
        (total > 0).then(|| {
            trf(
                "Не удалось распаковать архив; пропущено элементов: {} ({})",
                &[&total, &self.reasons()],
            )
        })
    }
}

/// Why an archive path cannot be safely extracted (or packed under that name).
fn unsafe_reason(s: &str) -> Option<SkipReason> {
    if s.is_empty() || s.contains('\0') {
        return Some(SkipReason::Rejected);
    }
    let rel = Path::new(s);
    let mut depth = 0usize;
    for c in rel.components() {
        let Component::Normal(os) = c else {
            return Some(SkipReason::Rejected);
        };
        let Some(seg) = os.to_str() else {
            return Some(SkipReason::Rejected);
        };
        if !folderfox_archive::is_safe_component(seg) {
            return Some(SkipReason::Rejected);
        }
        depth += 1;
        if depth > folderfox_archive::MAX_ARCHIVE_DEPTH {
            return Some(SkipReason::TooDeep);
        }
    }
    (depth == 0).then_some(SkipReason::Rejected)
}

fn safe_archive_rel(s: &str) -> Option<&Path> {
    unsafe_reason(s).is_none().then(|| Path::new(s))
}

fn index(arc: &Path) -> Result<Index, String> {
    let meta = std::fs::metadata(arc).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok());
    let arc_len = meta.as_ref().map_or(0, |m| m.len());
    if let Some((_, _, _, idx)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, m, l, _)| p == arc && *m == mtime && *l == arc_len)
    {
        return Ok(idx.clone());
    }
    let mut items = match kind_of(arc) {
        Kind::Zip => read_zip(arc)?,
        Kind::SevenZ => read_7z(arc)?,
        Kind::Rar => folderfox_archive::rar::list(arc, None)
            .map_err(archive_err_plain)?
            .into_iter()
            .map(|i| Item { path: i.path, is_dir: i.is_dir, size: i.size, modified: i.modified, encrypted: i.encrypted, compressed: None })
            .collect(),
        Kind::Iso => folderfox_archive::iso::list(arc)
            .map_err(archive_err_plain)?
            .into_iter()
            .map(|i| Item { path: i.path, is_dir: i.is_dir, size: i.size, modified: i.modified, encrypted: false, compressed: None })
            .collect(),
        Kind::Tar(comp) => read_tar(arc, comp)?,
        Kind::Single(comp) => vec![Item {
            path: single_name(arc),
            is_dir: false,
            size: single_size(arc, comp),
            modified: mtime,
            encrypted: false,
            compressed: (arc_len > 0).then_some(arc_len),
        }],
    };
    for it in &mut items {
        it.path = clean(&it.path);
    }
    items.retain(|it| safe_archive_rel(&it.path).is_some());
    // Folders are often implied by the files in them.
    let mut dirs: BTreeSet<String> = items.iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect();
    let mut implied = Vec::new();
    for it in &items {
        let mut p = it.path.as_str();
        while let Some(i) = p.rfind('/') {
            p = &p[..i];
            if dirs.insert(p.to_string()) {
                implied.push(Item { path: p.to_string(), is_dir: true, size: 0, modified: None, encrypted: false, compressed: None });
            }
        }
    }
    items.extend(implied);
    let idx = Arc::new(items);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache_push_bounded(
        &mut cache,
        (arc.to_path_buf(), mtime, arc_len, idx.clone()),
        CACHE_MAX_ARCHIVES,
        CACHE_MAX_ENTRIES,
    );
    Ok(idx)
}

fn read_zip(arc: &Path) -> Result<Vec<Item>, String> {
    folderfox_archive::zip_arc::list(arc).map(|items| {
        items
            .into_iter()
            .map(|f| Item {
                path: f.path,
                is_dir: f.is_dir,
                size: f.size,
                modified: f.modified,
                encrypted: f.encrypted,
                compressed: f.compressed_size.filter(|_| !f.is_dir),
            })
            .collect()
    })
}

fn read_7z(arc: &Path) -> Result<Vec<Item>, String> {
    let items = folderfox_archive::sevenz::list(arc).map_err(archive_err_plain)?;
    Ok(items
        .into_iter()
        .map(|f| Item { path: f.path, is_dir: f.is_dir, size: f.size, modified: f.modified, encrypted: f.encrypted, compressed: None })
        .collect())
}

fn read_tar(arc: &Path, comp: Comp) -> Result<Vec<Item>, String> {
    folderfox_archive::tar_arc::list(arc, comp).map(|items| {
        items
            .into_iter()
            .map(|f| Item { path: f.path, is_dir: f.is_dir, size: f.size, modified: f.modified, encrypted: false, compressed: None })
            .collect()
    })
}

/// What an archive holds, for the preview: totals of files, folders and
/// unpacked bytes.
pub struct Overview {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

pub fn overview(arc: &Path) -> io::Result<Overview> {
    let idx = index(arc).map_err(io::Error::other)?;
    let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
    for it in idx.iter() {
        if it.is_dir {
            dirs += 1;
        } else {
            files += 1;
            bytes = bytes.saturating_add(it.size);
        }
    }
    Ok(Overview { files, dirs, bytes })
}

/// Children of `inner` inside the archive.
pub fn list(arc: &Path, inner: &str) -> io::Result<Vec<Entry>> {
    let idx = index(arc).map_err(io::Error::other)?;
    let inner = clean(inner);
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut seen = HashMap::new();
    for it in idx.iter() {
        let Some(rest) = it.path.strip_prefix(&prefix) else { continue };
        if rest.is_empty() || rest.contains('/') {
            continue;
        }
        seen.entry(rest.to_string()).or_insert_with(|| {
            let mut entry =
                Entry::new(rest.to_string(), it.is_dir, rest.starts_with('.'), if it.is_dir { 0 } else { it.size }, it.modified);
            entry.encrypted = it.encrypted;
            if !it.is_dir {
                entry.set_compressed_size(it.compressed);
            }
            entry
        });
    }
    Ok(seen.into_values().collect())
}

/// Path under `target` for an archive path below `inner`, refusing `..` or drive prefixes.
fn out_path(target: &Path, inner: &str, path: &str) -> Option<PathBuf> {
    let rest = if path == inner { "" } else { path.strip_prefix(&format!("{inner}/"))? };
    if rest.is_empty() {
        return Some(target.to_path_buf());
    }
    let rel = safe_archive_rel(rest)?;
    Some(target.join(rel))
}

fn free_name(path: PathBuf) -> PathBuf {
    if std::fs::symlink_metadata(&path).is_err() {
        return path;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    (1..).map(|n| dir.join(format!("{name} ({n})"))).find(|p| std::fs::symlink_metadata(p).is_err()).unwrap()
}

/// Extracts `inner` (a file or a folder) into the folder `dest`; returns
/// what was created.
pub fn extract(arc: &Path, inner: &str, dest: &Path) -> Result<PathBuf, String> {
    let prefix = format!("{inner}/");
    if let Ok(items) = index(arc) {
        let total = items
            .iter()
            .filter(|i| !i.is_dir && (i.path == inner || i.path.starts_with(&prefix)))
            .fold(0u64, |a, i| a.saturating_add(i.size));
        check_extract_budget(total, dest, MAX_EXTRACT_BYTES)?;
    }
    extract_limited(arc, inner, dest, MAX_EXTRACT_BYTES)
}

/// `extract` that fails once more than `limit` bytes would be written.
pub fn extract_limited(arc: &Path, inner: &str, dest: &Path, limit: u64) -> Result<PathBuf, String> {
    extract_limited_observed(arc, inner, dest, limit, &NoObserver).map_err(|e| archive_err_string(e, None))
}

/// Whether unpacking would strew several items over a folder.
pub fn many_tops(arc: &Path) -> bool {
    let Ok(items) = index(arc) else { return false };
    let mut tops = items.iter().filter_map(|i| i.path.split('/').find(|p| !p.is_empty() && *p != "."));
    let first = tops.next();
    tops.any(|t| Some(t) != first)
}

/// (unpacked bytes, file count) of `inner` (a file or a folder) in the archive.
pub fn inner_totals(arc: &Path, inner: &str) -> Option<(u64, u64)> {
    let prefix = format!("{inner}/");
    index(arc).ok().map(|items| {
        items
            .iter()
            .filter(|i| !i.is_dir && (i.path == inner || i.path.starts_with(&prefix)))
            .fold((0u64, 0u64), |(b, n), i| (b.saturating_add(i.size), n + 1))
    })
}

/// `extract` that reports progress to `obs` and stops with
/// `folderfox_archive::CANCELLED` when it asks to; the file being written is removed.
pub fn extract_observed(arc: &Path, inner: &str, dest: &Path, obs: &dyn Observer) -> Result<PathBuf, String> {
    if let Some((total, _)) = inner_totals(arc, inner) {
        check_extract_budget(total, dest, MAX_EXTRACT_BYTES)?;
    }
    extract_limited_observed(arc, inner, dest, MAX_EXTRACT_BYTES, obs).map_err(|e| archive_err_string(e, None))
}

fn extract_limited_observed(
    arc: &Path,
    inner: &str,
    dest: &Path,
    limit: u64,
    obs: &dyn Observer,
) -> Result<PathBuf, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    match kind_of(arc) {
        Kind::Rar => return folderfox_archive::rar::extract(arc, inner, dest, None, limit, obs),
        Kind::Iso => return folderfox_archive::iso::extract_limited(arc, inner, dest, limit, obs),
        _ => {}
    }
    let motw = folderfox_archive::read_motw(arc);
    let name = inner.rsplit('/').next().unwrap_or(inner);
    let safe_name = safe_archive_rel(name)
        .ok_or_else(|| ArchiveError::Other(tr("недопустимое имя в архиве").to_string()))?;
    let target = free_name(dest.join(safe_name));
    if !crate::util::path_starts_with(&target, dest) {
        return Err(ArchiveError::Other(tr("недопустимое имя в архиве").to_string()));
    }
    let skipped = SkipCounts::default();
    let prefix = format!("{inner}/");
    let wanted = |raw: &str| {
        let p = clean(raw);
        if !(p == inner || p.starts_with(&prefix)) {
            return None;
        }
        if let Some(why) = unsafe_reason(&p) {
            skipped.note(why);
            return None;
        }
        Some(p)
    };
    unpack_with_password(
        arc,
        dest,
        &wanted,
        &|p| out_path(&target, inner, p),
        limit,
        None,
        motw.as_deref(),
        obs,
        None,
    )?;
    if let Some(err) = skipped.unpack_error() {
        return Err(ArchiveError::Other(err));
    }
    Ok(target)
}

/// The archive name without its archive extension: "a.tar.gz" → "a".
pub fn stem(arc: &Path) -> String {
    let name = arc.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let lower = name.to_lowercase();
    let cut = [".zip", ".7z", ".zip.001", ".7z.001", ".rar", ".iso", ".udf"]
        .iter()
        .find(|s| lower.ends_with(*s))
        .map(|s| s.len())
        .or_else(|| stream_of(&lower).map(|(s, _, _)| s.len()))
        .unwrap_or(0);
    let stem = &name[..name.len() - cut];
    if stem.is_empty() { name } else { stem.to_string() }
}

/// A relative path of plain components only.
fn safe_rel(p: &str) -> Option<&Path> {
    safe_archive_rel(p)
}

/// Sentinel prefix returned when an archive needs a password or the given password was wrong.
pub const PASSWORD_REQUIRED_PREFIX: &str = "PASSWORD_REQUIRED:";

/// Returns `true` if `err` indicates an encrypted archive requiring a password (or wrong password).
/// Only the sentinel prefix and the exact localized archive password phrases
/// match: an ordinary failure whose message names a file like `password.txt`
/// must never trigger a password prompt.
pub fn is_password_error(err: &str) -> bool {
    if err.contains(PASSWORD_REQUIRED_PREFIX) {
        return true;
    }
    let phrases = [
        tr("архив защищён паролем"),
        tr("Архив защищён паролем"),
        tr("неверный пароль"),
        tr("Неверный пароль архива"),
    ];
    phrases.contains(&err)
}

/// Localized message for a password error, carrying the sentinel prefix used
/// to ask the user for a password.
fn password_error_text(password: Option<&str>) -> String {
    let what = if password.is_some() { tr("неверный пароль") } else { tr("архив защищён паролем") };
    format!("{PASSWORD_REQUIRED_PREFIX} {what}")
}

/// Converts a typed archive error for the string-based API. Password errors
/// get the sentinel prefix (when `password` is given, "wrong password").
fn archive_err_string(err: ArchiveError, password: Option<&str>) -> String {
    if err.is_password_required() {
        password_error_text(password)
    } else {
        err.to_string()
    }
}

/// Like `archive_err_string` without the sentinel, for operations (add,
/// rewrite) that show the message directly instead of asking for a password.
fn archive_err_plain(err: ArchiveError) -> String {
    if err.is_password_required() {
        tr("архив защищён паролем").to_string()
    } else {
        err.to_string()
    }
}

/// Unpacks the whole archive into the folder `dest`. With `subfolder`
/// into a new folder named after the archive, else straight into `dest`;
/// names already taken there get " (1)", " (2)"... Returns the new
/// folder, or `dest`.
#[allow(dead_code)]
pub fn extract_all(arc: &Path, dest: &Path, subfolder: bool) -> Result<PathBuf, String> {
    extract_all_with_password(arc, dest, subfolder, None)
}

/// Default cap on the declared unpacked size of a normal (non-preview) extraction.
pub const MAX_EXTRACT_BYTES: u64 = 50 * 1024 * 1024 * 1024;

/// Fails when the archive declares more unpacked data than `max` bytes or than
/// the destination volume has free, so extraction cannot silently fill a disk.
/// Archives whose index cannot be read are not checked here (the declared size
/// is unknown); their writes stay exclusive and partial files are removed.
fn check_extract_budget(total: u64, dest: &Path, max: u64) -> Result<(), String> {
    if total > max {
        return Err(trf(
            "Распакованный размер архива ({}) превышает допустимый предел ({})",
            &[&crate::fs::format_size(total), &crate::fs::format_size(max)],
        ));
    }
    let probe = dest
        .ancestors()
        .find(|a| a.exists())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dest.to_path_buf());
    if let Some((free, _)) = crate::fs::space_of(&probe)
        && total > free
    {
        return Err(trf(
            "Недостаточно места: нужно {}, свободно {}",
            &[&crate::fs::format_size(total), &crate::fs::format_size(free)],
        ));
    }
    Ok(())
}

/// After a password failure the new folder is empty: remove it so a retry
/// does not land in "name (1)". Only a folder created by this extraction is
/// removed; a pre-existing destination/merge folder is always kept.
fn drop_if_password_error(err: &ArchiveError, target: &Path, created: bool) {
    if err.is_password_required() && created {
        let _ = std::fs::remove_dir(target);
    }
}

fn declared_total(arc: &Path) -> Option<u64> {
    declared_totals(arc).map(|(bytes, _)| bytes)
}

/// (unpacked bytes, file count) the archive declares, when its index can be
/// read (an archive with encrypted headers cannot, so progress is unknown).
pub fn declared_totals(arc: &Path) -> Option<(u64, u64)> {
    index(arc).ok().map(|items| {
        items
            .iter()
            .filter(|i| !i.is_dir)
            .fold((0u64, 0u64), |(b, n), i| (b.saturating_add(i.size), n + 1))
    })
}

/// Unpacks the whole archive with an optional password (ZIP AES/ZipCrypto, 7z AES-256, RAR).
pub fn extract_all_with_password(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
) -> Result<PathBuf, String> {
    extract_all_observed(arc, dest, subfolder, password, &NoObserver)
}

/// What to do when an extracted target already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractConflict {
    /// Overwrite an existing regular file atomically. Symlinks and folders are
    /// never replaced; they get a free name instead.
    Replace,
    /// Do not extract this entry.
    Skip,
    /// Keep the existing target and extract under a free name (" (1)", ...).
    Rename,
    /// Stop extraction with `folderfox_archive::CANCELLED`.
    Cancel,
}

/// State of an interactive extraction: answers conflicts, remaps entries
/// below renamed folders, and remembers files waiting for their atomic replace.
struct ExtractResolver<'a> {
    on_conflict: &'a dyn Fn(&str, &Path) -> ExtractConflict,
    pending: Mutex<Vec<(PathBuf, PathBuf)>>,
    dirs: Mutex<HashMap<PathBuf, PathBuf>>,
    skipped: Mutex<std::collections::HashSet<PathBuf>>,
    cancelled: std::sync::atomic::AtomicBool,
}

impl<'a> ExtractResolver<'a> {
    fn new(on_conflict: &'a dyn Fn(&str, &Path) -> ExtractConflict) -> Self {
        Self {
            on_conflict,
            pending: Mutex::new(Vec::new()),
            dirs: Mutex::new(HashMap::new()),
            skipped: Mutex::new(std::collections::HashSet::new()),
            cancelled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Maps a logical destination path through renamed/skipped parent folders.
    fn remap(&self, logical: &Path) -> Option<PathBuf> {
        let skipped = self.skipped.lock().unwrap_or_else(|e| e.into_inner());
        if skipped.iter().any(|p| logical.starts_with(p)) {
            return None;
        }
        drop(skipped);
        let dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        let mut best: Option<(&PathBuf, &PathBuf, usize)> = None;
        for (from, to) in dirs.iter() {
            if logical.starts_with(from) {
                let depth = from.components().count();
                if best.is_none_or(|(_, _, d)| depth > d) {
                    best = Some((from, to, depth));
                }
            }
        }
        match best {
            Some((from, to, _)) => {
                let rest = logical.strip_prefix(from).unwrap_or_else(|_| Path::new(""));
                if rest.as_os_str().is_empty() {
                    Some(to.clone())
                } else {
                    Some(to.join(rest))
                }
            }
            None => Some(logical.to_path_buf()),
        }
    }

    /// Resolves an existing destination for `logical`; `None` means skip it.
    /// A folder meeting an existing folder is merged into it without asking.
    fn resolve(&self, logical: &Path, is_dir: bool) -> Result<Option<PathBuf>, ArchiveError> {
        self.resolve_with(logical, is_dir, true)
    }

    /// `resolve` for the new folder of a format that is unpacked without this
    /// resolver (RAR, ISO): files already there would silently get "name (2)"
    /// copies, so an existing folder is asked about like a file.
    fn resolve_unmerged_folder(&self, logical: &Path) -> Result<Option<PathBuf>, ArchiveError> {
        self.resolve_with(logical, true, false)
    }

    fn resolve_with(&self, logical: &Path, is_dir: bool, merge_folders: bool) -> Result<Option<PathBuf>, ArchiveError> {
        if self.is_cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let Some(actual) = self.remap(logical) else { return Ok(None) };
        // A hidden replacement temp is reserved for its own entry.
        if self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(tmp, _)| tmp == &actual) {
            return Ok(Some(actual));
        }
        let meta = match std::fs::symlink_metadata(&actual) {
            Ok(m) => m,
            Err(_) => return Ok(Some(actual)),
        };
        // An extracted folder meeting an existing real folder is a merge, not
        // a conflict; only files (or a folder colliding with a non-folder) ask.
        if merge_folders && is_dir && meta.is_dir() && !meta.file_type().is_symlink() {
            return Ok(Some(actual));
        }
        let choice = (self.on_conflict)(&crate::fs::display_name(&actual), &actual);
        match choice {
            ExtractConflict::Cancel => {
                self.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(ArchiveError::Cancelled)
            }
            ExtractConflict::Skip => {
                if is_dir {
                    self.skipped.lock().unwrap_or_else(|e| e.into_inner()).insert(logical.to_path_buf());
                }
                Ok(None)
            }
            ExtractConflict::Rename => {
                let renamed = free_name(actual);
                if is_dir {
                    self.dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(logical.to_path_buf(), renamed.clone());
                }
                Ok(Some(renamed))
            }
            ExtractConflict::Replace => {
                // Only an existing regular file may be replaced: a symlink or
                // folder (or a folder entry colliding with a file) is renamed.
                if is_dir || !meta.file_type().is_file() || meta.file_type().is_symlink() {
                    let renamed = free_name(actual);
                    if is_dir {
                        self.dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(logical.to_path_buf(), renamed.clone());
                    }
                    Ok(Some(renamed))
                } else {
                    let tmp = hidden_temp_for(&actual);
                    self.pending.lock().unwrap_or_else(|e| e.into_inner()).push((tmp.clone(), actual));
                    Ok(Some(tmp))
                }
            }
        }
    }

    fn cleanup(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (tmp, _) in pending.drain(..) {
            let _ = std::fs::remove_file(tmp);
        }
    }

    /// Atomically moves finished replacement temps over their targets. Any
    /// leftover temp is removed on error, so the old files stay untouched.
    fn finalize(&self, motw: Option<&[u8]>) -> Result<(), ArchiveError> {
        let pending: Vec<(PathBuf, PathBuf)> =
            std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        for (i, (tmp, target)) in pending.iter().enumerate() {
            // Never follow or replace a symlink/folder that appeared meanwhile.
            let target_now = match std::fs::symlink_metadata(target) {
                Ok(m) if m.file_type().is_file() && !m.file_type().is_symlink() => target.clone(),
                Ok(_) => free_name(target.clone()),
                Err(_) => target.clone(),
            };
            if let Err(e) = replace_file(tmp, &target_now) {
                let _ = std::fs::remove_file(tmp);
                for (rest, _) in pending.iter().skip(i + 1) {
                    let _ = std::fs::remove_file(rest);
                }
                return Err(ArchiveError::Other(e));
            }
            // Any Undo/Redo entry pointing at the replaced file must be
            // invalidated so Ctrl+Z / Ctrl+Y cannot move the newly extracted file.
            crate::history::invalidate_replaced(std::slice::from_ref(&target_now));
            if let Some(data) = motw {
                folderfox_archive::write_motw(&target_now, data);
            }
        }
        Ok(())
    }
}

/// A fresh hidden temp path next to `target`, for an atomic replacement.
fn hidden_temp_for(target: &Path) -> PathBuf {
    let mut tmp = part_of(target, "part");
    while std::fs::symlink_metadata(&tmp).is_ok() {
        tmp = part_of(target, "part");
    }
    tmp
}

/// Atomically renames `from` over `to` (retrying briefly on Windows, where an
/// indexer or antivirus may hold the existing file).
fn replace_file(from: &Path, to: &Path) -> Result<(), String> {
    let mut last = None;
    for attempt in 0..8u32 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && attempt < 7 => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(last.map(|e| e.to_string()).unwrap_or_else(|| "rename".into()))
}

/// `extract_all_with_password` that reports progress to `obs` and stops with
/// `folderfox_archive::CANCELLED` when it asks to. Files written completely stay;
/// the one being written is removed.
pub fn extract_all_observed(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    extract_all_interactive(arc, dest, subfolder, password, obs, None)
}

/// Like `extract_all_observed`, but asks `on_conflict(name, target)` whenever
/// a target already exists (with `None`: rename to a free name, as before).
pub fn extract_all_interactive(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
    obs: &dyn Observer,
    on_conflict: Option<&dyn Fn(&str, &Path) -> ExtractConflict>,
) -> Result<PathBuf, String> {
    let resolver = on_conflict.map(ExtractResolver::new);
    let result = extract_all_with_resolver(arc, dest, subfolder, password, obs, resolver.as_ref());
    if result.is_err()
        && let Some(r) = &resolver
    {
        r.cleanup();
    }
    result.map_err(|e| archive_err_string(e, password))
}

fn extract_all_with_resolver(
    arc: &Path,
    dest: &Path,
    subfolder: bool,
    password: Option<&str>,
    obs: &dyn Observer,
    resolver: Option<&ExtractResolver<'_>>,
) -> Result<PathBuf, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    if let Some(total) = declared_total(arc) {
        check_extract_budget(total, dest, MAX_EXTRACT_BYTES).map_err(ArchiveError::Other)?;
    }
    match kind_of(arc) {
        Kind::Rar => {
            let base = dest.join(stem(arc));
            let target = if subfolder {
                match resolver {
                    Some(r) => match r.resolve_unmerged_folder(&base)? {
                        Some(p) => p,
                        None => return Ok(base),
                    },
                    None => free_name(base),
                }
            } else {
                dest.to_path_buf()
            };
            let existed = std::fs::symlink_metadata(&target).is_ok();
            std::fs::create_dir_all(&target)?;
            let created = !existed;
            if let Err(e) = folderfox_archive::rar::extract(arc, "", &target, password, MAX_EXTRACT_BYTES, obs) {
                drop_if_password_error(&e, &target, created);
                return Err(e);
            }
            if let Some(r) = resolver {
                r.finalize(None)?;
            }
            return Ok(target);
        }
        Kind::Iso => {
            let base = dest.join(stem(arc));
            let target = if subfolder {
                match resolver {
                    Some(r) => match r.resolve_unmerged_folder(&base)? {
                        Some(p) => p,
                        None => return Ok(base),
                    },
                    None => free_name(base),
                }
            } else {
                dest.to_path_buf()
            };
            let existed = std::fs::symlink_metadata(&target).is_ok();
            std::fs::create_dir_all(&target)?;
            let created = !existed;
            if let Err(e) = folderfox_archive::iso::extract_limited(arc, "", &target, MAX_EXTRACT_BYTES, obs) {
                drop_if_password_error(&e, &target, created);
                return Err(e);
            }
            if let Some(r) = resolver {
                r.finalize(None)?;
            }
            return Ok(target);
        }
        _ => {}
    }
    let motw = folderfox_archive::read_motw(arc);
    let skip_counts = SkipCounts::default();
    let wanted = |raw: &str| {
        let c = clean(raw);
        // Tar archives often contain a "." / "./" root entry; it carries no
        // data and is not a skipped item.
        if c.is_empty() && matches!(raw.trim_matches('/'), "" | "." | "./") {
            return None;
        }
        if let Some(why) = unsafe_reason(&c) {
            skip_counts.note(why);
            return None;
        }
        Some(c)
    };
    if subfolder {
        // Extract smartly: if every entry in the archive lives under one single
        // top-level folder matching the archive's own name, unwrap it directly
        // into `dest` instead of creating a redundant `foo/foo/...` wrapper.
        let arc_stem = stem(arc);
        let single_root = single_root_dir(arc)
            .filter(|r| crate::util::name_key(r) == crate::util::name_key(&arc_stem));
        let base = dest.join(single_root.as_deref().unwrap_or(&arc_stem));
        let target = match resolver {
            Some(r) => match r.resolve(&base, true)? {
                Some(p) => p,
                None => return Ok(base),
            },
            None => free_name(base),
        };
        let existed = std::fs::symlink_metadata(&target).is_ok();
        std::fs::create_dir_all(&target)?;
        let created = !existed;
        let place_smart = |p: &str| -> Option<PathBuf> {
            if let Some(root_name) = single_root.as_deref() {
                // Match `single_root_dir`'s `name_key` normalization so archives
                // containing e.g. `foo/a.txt` and `Foo/b.txt` on Windows never
                // silently drop `Foo/b.txt`.
                let (head, rest) = match p.split_once('/') {
                    Some((h, r)) => (h, r),
                    None => (p, ""),
                };
                if crate::util::name_key(head) != crate::util::name_key(root_name) {
                    return None;
                }
                if rest.is_empty() {
                    return Some(target.clone());
                }
                safe_rel(rest).map(|r| target.join(r))
            } else {
                safe_rel(p).map(|r| target.join(r))
            }
        };
        if let Err(e) = unpack_with_password(
            arc,
            &target,
            &wanted,
            &place_smart,
            MAX_EXTRACT_BYTES,
            password,
            motw.as_deref(),
            obs,
            resolver,
        ) {
            drop_if_password_error(&e, &target, created);
            return Err(e);
        }
        if let Some(err) = skip_counts.unpack_error() {
            return Err(ArchiveError::Other(err));
        }
        if let Some(r) = resolver {
            if r.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            r.finalize(motw.as_deref())?;
        }
        return Ok(target);
    }
    // Each top-level item gets a free name next to the existing files
    // (case-keyed on Windows so "foo.txt" and "FOO.txt" don't collide).
    let mut tops: HashMap<String, PathBuf> = HashMap::new();
    let mut skipped: std::collections::HashSet<String> = std::collections::HashSet::new();
    // If listing encrypted 7z headers fails without password, fall back to direct extraction into dest.
    if let Ok(items) = index(arc) {
        let mut order: Vec<(String, String)> = Vec::new();
        let mut top_is_dir: HashMap<String, bool> = HashMap::new();
        for item in items.iter() {
            let top = item.path.split('/').next().unwrap_or_default();
            if top.is_empty() || safe_rel(top).is_none() {
                continue;
            }
            let key = crate::util::name_key(top);
            if !top_is_dir.contains_key(&key) {
                order.push((key.clone(), top.to_string()));
                top_is_dir.insert(key.clone(), false);
            }
            if item.is_dir || item.path.contains('/') {
                top_is_dir.insert(key, true);
            }
        }
        for (key, top) in &order {
            let is_dir = top_is_dir.get(key).copied().unwrap_or(false);
            let target = dest.join(top);
            if let Some(r) = resolver {
                match r.resolve(&target, is_dir)? {
                    Some(mut place) => {
                        let mut n = 1;
                        while tops.values().any(|v| crate::util::path_eq(v, &place)) {
                            n += 1;
                            place = free_name(dest.join(format!("{top} ({n})")));
                        }
                        tops.insert(key.clone(), place);
                    }
                    None => {
                        skipped.insert(key.clone());
                    }
                }
            } else {
                let mut place = free_name(dest.join(top));
                // Two tops may not get the same free name ("a (1)" and "a").
                let mut n = 1;
                while tops.values().any(|v| crate::util::path_eq(v, &place)) {
                    n += 1;
                    place = free_name(dest.join(format!("{top} ({n})")));
                }
                tops.insert(key.clone(), place);
            }
        }
    }
    let place = |p: &str| {
        let (top, rest) = p.split_once('/').unwrap_or((p, ""));
        let key = crate::util::name_key(top);
        if skipped.contains(&key) {
            return None;
        }
        if let Some(base) = tops.get(&key) {
            if rest.is_empty() { Some(base.clone()) } else { safe_rel(rest).map(|r| base.join(r)) }
        } else {
            safe_rel(p).map(|r| dest.join(r))
        }
    };
    unpack_with_password(
        arc,
        dest,
        &wanted,
        &place,
        MAX_EXTRACT_BYTES,
        password,
        motw.as_deref(),
        obs,
        resolver,
    )?;
    if let Some(err) = skip_counts.unpack_error() {
        return Err(ArchiveError::Other(err));
    }
    if let Some(r) = resolver {
        if r.is_cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        r.finalize(motw.as_deref())?;
    }
    Ok(dest.to_path_buf())
}

/// Returns `Some(name)` when every entry in `arc` resides inside one single
/// top-level directory `name` (so "Extract to folder" can avoid `name/name/`).
fn single_root_dir(arc: &Path) -> Option<String> {
    let items = index(arc).ok()?;
    if items.is_empty() {
        return None;
    }
    let mut root: Option<String> = None;
    let mut has_dir_or_nested = false;
    for item in items.iter() {
        let top = item.path.split('/').next().unwrap_or_default();
        if top.is_empty() || safe_rel(top).is_none() {
            return None;
        }
        if item.is_dir || item.path.contains('/') {
            has_dir_or_nested = true;
        }
        match &root {
            None => root = Some(top.to_string()),
            Some(prev) if crate::util::name_key(prev) == crate::util::name_key(top) => {}
            Some(_) => return None,
        }
    }
    has_dir_or_nested.then_some(root?).filter(|r| !r.is_empty())
}

/// Writes the entries `wanted` accepts (it returns the cleaned path) to
/// where `place` puts them; at most `limit` bytes in all.
/// ZIP archives with >= 8 files and no byte limit unpack in parallel across
/// worker threads inside `folderfox-archive`.
fn unpack_with_password(
    arc: &Path,
    root: &Path,
    wanted: &dyn Fn(&str) -> Option<String>,
    place: &dyn Fn(&str) -> Option<PathBuf>,
    limit: u64,
    password: Option<&str>,
    motw: Option<&[u8]>,
    obs: &dyn Observer,
    conflicts: Option<&ExtractResolver<'_>>,
) -> Result<(), ArchiveError> {
    use std::io::{Read as _, Write as _};
    let written = std::cell::Cell::new(0u64);
    let write = |path: &str, is_dir: bool, reader: &mut dyn io::Read| -> Result<Option<PathBuf>, ArchiveError> {
        let Some(out) = place(path) else { return Ok(None) };
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let out = match conflicts {
            Some(r) => match r.resolve(&out, is_dir)? {
                Some(p) => p,
                None => return Ok(None),
            },
            None => out,
        };
        if is_dir {
            folderfox_archive::create_dir_all_no_symlink(root, &out).map_err(ArchiveError::from)?;
            return Ok(None);
        }
        if let Some(dir) = out.parent() {
            folderfox_archive::create_dir_all_no_symlink(root, dir)?;
        }
        // Never truncate an existing file or follow a symlink: take a free name instead.
        let (mut file, actual) = folderfox_archive::create_new_unique(&out)?;
        obs.begin_file(path);
        let left = limit.saturating_sub(written.get());
        let res = (|| -> Result<(), ArchiveError> {
            let n = folderfox_archive::copy_observed(&mut reader.take(left.saturating_add(1)), &mut file, obs)?;
            written.set(written.get().saturating_add(n));
            if n > left {
                return Err(ArchiveError::LimitExceeded(tr("распакованный файл больше допустимого").to_string()));
            }
            file.flush()?;
            if let Some(data) = motw {
                folderfox_archive::write_motw(&actual, data);
            }
            obs.file_done();
            Ok(())
        })();
        if let Err(err) = res {
            drop(file);
            let _ = std::fs::remove_file(&actual);
            return Err(err);
        }
        Ok(Some(actual))
    };
    let kind = kind_of(arc);
    if kind == Kind::Zip {
        let dir_entries: std::collections::HashSet<String> = if conflicts.is_some() {
            index(arc)
                .map(|items| items.iter().filter(|i| i.is_dir).map(|i| i.path.clone()).collect())
                .unwrap_or_default()
        } else {
            std::collections::HashSet::new()
        };
        let resolved_place = |p: &str| -> Option<PathBuf> {
            let out = place(p)?;
            match conflicts {
                Some(r) => match r.resolve(&out, dir_entries.contains(&clean(p))) {
                    Ok(v) => v,
                    Err(_) => None,
                },
                None => Some(out),
            }
        };
        let zip_res = folderfox_archive::zip_arc::unpack(
            arc,
            root,
            wanted,
            &resolved_place,
            limit,
            password,
            tr("распакованный файл больше допустимого"),
            motw,
            obs,
        );
        if conflicts.is_some_and(ExtractResolver::is_cancelled) {
            return Err(ArchiveError::Cancelled);
        }
        zip_res?;
    } else if kind == Kind::SevenZ {
        folderfox_archive::sevenz::for_each_entry(arc, password, |name, is_dir, data| {
            if let Some(p) = wanted(name) {
                write(&p, is_dir, data)?;
            }
            Ok(())
        })?;
    } else if let Kind::Single(comp) = kind {
        let mut reader = open_stream(arc, comp)?;
        let p = single_name(arc);
        if let Some(p) = wanted(&p) {
            write(&p, false, &mut reader)?;
        }
    } else {
        let Kind::Tar(comp) = kind else {
            return Err(ArchiveError::Other(tr("не архив").into()));
        };
        folderfox_archive::tar_arc::extract_entries(
            arc,
            comp,
            root,
            &|path| wanted(path).is_some(),
            obs,
            |path, is_dir, data| match wanted(path) {
                Some(p) => write(&p, is_dir, data),
                None => Ok(None),
            },
        )?;
    }
    Ok(())
}

// ------------------------------------------------------------- writing

/// Files can be added to zip, 7z and tar archives (plain or gz/bz2/xz/zst).
pub fn writable(arc: &Path) -> bool {
    matches!(kind_of(arc), Kind::Zip | Kind::SevenZ | Kind::Tar(_))
        && !is_split_name(&arc.to_string_lossy().to_lowercase())
}

/// Existing entries can be removed or renamed in zip, 7z and tar archives.
pub fn rewritable(arc: &Path) -> bool {
    matches!(kind_of(arc), Kind::Zip | Kind::SevenZ | Kind::Tar(_))
        && !is_split_name(&arc.to_string_lossy().to_lowercase())
}

/// Suffix check for a writable archive name (zip, 7z or tar), with no
/// filesystem access: used on render paths to mark drop targets.
pub fn writable_name(lower: &str) -> bool {
    !is_split_name(lower)
        && (lower.ends_with(".zip") || lower.ends_with(".7z") || stream_of(lower).is_some_and(|(_, _, tar)| tar))
}

/// True when `path` is an existing archive file that files can be dropped onto
/// to add them (zip, 7z or tar).
#[cfg(test)]
pub fn accepts_file_drop(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let lower = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    writable_name(&lower) && !is_inside(path) && writable(path)
}

/// Adds `sources` (files or folders on disk) into the folder `inner_dir`
/// of the archive. Names already taken get " (копия)". The archive is
/// written to a copy that replaces it only when complete. (Jobs use
/// `add_observed`; this is kept for tests.)
#[cfg(test)]
pub fn add(arc: &Path, inner_dir: &str, sources: &[PathBuf]) -> Result<(), String> {
    add_observed(arc, inner_dir, sources, &NoObserver).map(|_| ())
}

/// `add` that reports the bytes and files written to `obs` (see
/// `tree_totals` for the expected totals) and stops with
/// `folderfox_archive::CANCELLED` when it asks to; the archive stays untouched then.
/// Returns the top-level inner paths that were added (free names included).
/// Canonical key for archive history stamps (follows symlinks like `add_with` / `rewrite`).
pub(crate) fn canonical_archive_key(arc: &Path) -> PathBuf {
    resolve_archive(arc)
}

#[cfg(test)]
pub fn add_observed(
    arc: &Path,
    inner_dir: &str,
    sources: &[PathBuf],
    obs: &dyn Observer,
) -> Result<Vec<String>, String> {
    add_with(arc, inner_dir, sources, Level::Normal, None, obs, None)
}

/// Like [`add_observed`], capturing the pre-write archive stamp and recording the
/// resulting `ArchiveAdd` history entry while still holding the per-archive lock
/// so a concurrent Undo in another window can never race with this add.
#[cfg(test)]
pub fn add_observed_and_record(
    window_id: u64,
    arc: &Path,
    inner_dir: &str,
    sources: &[PathBuf],
    obs: &dyn Observer,
) -> Result<Vec<String>, String> {
    let items: Vec<(PathBuf, String)> = sources
        .iter()
        .map(|s| {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (s.clone(), name)
        })
        .collect();
    add_observed_with_names_and_record(window_id, arc, inner_dir, &items, &[], obs)
}

/// Adds explicit `(source path, target name in inner_dir)` pairs, removing any
/// existing files listed in `replaces`. Directory collisions keep both entries.
pub fn add_observed_with_names_and_record(
    window_id: u64,
    arc: &Path,
    inner_dir: &str,
    items: &[(PathBuf, String)],
    replaces: &[String],
    obs: &dyn Observer,
) -> Result<Vec<String>, String> {
    add_with_named(arc, inner_dir, items, replaces, Level::Normal, None, obs, Some(window_id))
}

/// (bytes, files) that adding `sources` (files and folders on disk) writes.
pub fn tree_totals(sources: &[PathBuf]) -> (u64, u64) {
    let mut plan = Vec::new();
    for src in sources {
        // Unreadable items fail later with a proper error; here they count as nothing.
        let skipped = SkipCounts::default();
        let _ = collect(src, "x", &mut plan, 0, &skipped);
    }
    plan.iter()
        .filter(|(_, name)| !name.ends_with('/'))
        .fold((0u64, 0u64), |(b, n), (p, _)| (b.saturating_add(std::fs::metadata(p).map_or(0, |m| m.len())), n + 1))
}

/// How hard new archive entries are compressed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Level {
    /// Stored as is (zip "stored", xz preset 0, zstd uncompressed).
    Store,
    Fast,
    #[default]
    Normal,
    Max,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Store, Level::Fast, Level::Normal, Level::Max];

    pub fn label(self) -> &'static str {
        match self {
            Level::Store => "Без сжатия",
            Level::Fast => "Быстро",
            Level::Normal => "Обычно",
            Level::Max => "Максимум",
        }
    }

    /// The `-m<n>` method of the rar command line (0 store ... 5 best).
    fn rar_method(self) -> u32 {
        match self {
            Level::Store => 0,
            Level::Fast => 1,
            Level::Normal => 3,
            Level::Max => 5,
        }
    }

    /// The usual 0-9 scale (deflate, bzip2, xz presets).
    fn number(self) -> u32 {
        match self {
            Level::Store => 0,
            Level::Fast => 1,
            Level::Normal => 6,
            Level::Max => 9,
        }
    }
}

/// What goes into an archive: (file on disk, name inside); names ending in '/'
/// are folders. `taken` are the names in use, with the new ones added.
/// Also returns the top-level inner paths actually planned for each source.
fn plan_of(
    taken: &mut BTreeSet<String>,
    base: &str,
    sources: &[PathBuf],
) -> Result<(Vec<(PathBuf, String)>, Vec<String>), String> {
    let items: Vec<(PathBuf, String)> = sources
        .iter()
        .map(|s| {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (s.clone(), name)
        })
        .collect();
    plan_of_named(taken, base, &items)
}

/// Like [`plan_of`] with explicit top-level target names. Empty names fall
/// back to the source filename; collisions get a free name.
fn plan_of_named(
    taken: &mut BTreeSet<String>,
    base: &str,
    items: &[(PathBuf, String)],
) -> Result<(Vec<(PathBuf, String)>, Vec<String>), String> {
    let mut plan: Vec<(PathBuf, String)> = Vec::new();
    let mut tops: Vec<String> = Vec::new();
    let skipped = SkipCounts::default();
    for (src, name) in items {
        let name = if name.is_empty() {
            src.file_name().ok_or_else(|| tr("не архив").to_string())?.to_string_lossy().into_owned()
        } else {
            name.clone()
        };
        let target = free_inner(taken, base, &name);
        let first = plan.len();
        collect(src, &target, &mut plan, 0, &skipped)?;
        for (_, n) in &plan[first..] {
            taken.insert(n.trim_end_matches('/').to_string());
        }
        if plan.len() > first {
            tops.push(target);
        }
    }
    if let Some(err) = skipped.pack_error(plan.len()) {
        return Err(err);
    }
    Ok((plan, tops))
}

fn add_with(
    arc: &Path,
    inner_dir: &str,
    sources: &[PathBuf],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
    record_window: Option<u64>,
) -> Result<Vec<String>, String> {
    let items: Vec<(PathBuf, String)> = sources
        .iter()
        .map(|s| {
            let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (s.clone(), name)
        })
        .collect();
    add_with_named(arc, inner_dir, &items, &[], level, password, obs, record_window)
}

/// `add_with` with explicit top-level target names for each source and full
/// archive-relative file paths (`replaces`) eligible for replacement.
fn add_with_named(
    arc: &Path,
    inner_dir: &str,
    items: &[(PathBuf, String)],
    replaces: &[String],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
    record_window: Option<u64>,
) -> Result<Vec<String>, String> {
    let kind = kind_of(arc);
    if !writable(arc) {
        return Err(tr("в архив этого формата добавлять нельзя: только zip и tar").into());
    }
    // A link to the archive is followed: the real file is rewritten, the link stays.
    let arc = &resolve_archive(arc);
    let _lock = lock_archive(arc, obs)?;
    let before_stamp = record_window.and_then(|_| crate::history::archive_stamp_of(arc));
    if kind == Kind::Zip
        && password.is_none()
        && arc.exists()
        && folderfox_archive::zip_arc::has_encrypted_entries(arc)?
    {
        return Err(tr("архив защищён паролем").into());
    }
    if items.iter().any(|(s, _)| crate::util::path_starts_with(arc, s)) {
        return Err(tr("нельзя добавить архив в самого себя").into());
    }
    let mut replaces: Vec<String> = replaces.iter().map(|r| clean(r)).filter(|r| !r.is_empty()).collect();
    // A folder may have appeared since the conflict prompt. Recheck under
    // the archive lock. The index includes implied parent directories.
    if !replaces.is_empty() && arc.exists() {
        let current = index(arc)?;
        let folders: BTreeSet<&str> =
            current.iter().filter(|i| i.is_dir).map(|i| i.path.as_str()).collect();
        replaces.retain(|name| !folders.contains(name.as_str()));
    }
    let (tops, effective_replaces) = if kind == Kind::SevenZ {
        add_sevenz(arc, inner_dir, items, &replaces, level, password, obs)?
    } else {
        // A missing archive is a new, empty one (see `create`).
        let is_requested_replace = |path: &str| replaces.iter().any(|r| path == r);
        let existing = if arc.exists() { Some(index(arc)?) } else { None };
        let mut taken: BTreeSet<String> = existing
            .as_ref()
            .map(|items| {
                items.iter().filter(|i| !is_requested_replace(&i.path)).map(|i| i.path.clone()).collect()
            })
            .unwrap_or_default();
        let (plan, tops) = plan_of_named(&mut taken, &clean(inner_dir), items)?;
        // Only drop existing archive entries whose replacement source actually
        // produced entries in `plan` (e.g. a skipped symlink must never wipe
        // out the existing member).
        let planned_tops: BTreeSet<&str> = tops.iter().map(String::as_str).collect();
        let effective_replaces: Vec<String> = replaces
            .iter()
            .filter(|r| planned_tops.contains(r.as_str()))
            .cloned()
            .collect();
        let is_replaced = |path: &str| effective_replaces.iter().any(|r| path == r);
        // A replaced archive is first rewritten without the old entries so the
        // append below leaves exactly one entry per path.
        let filtered = if let Some(existing) = &existing
            && existing.iter().any(|i| is_replaced(&i.path))
        {
            let filter_tmp = part_of(arc, "filter");
            let edit = |raw: &str| {
                let c = clean(raw);
                if safe_archive_rel(&c).is_some() && is_replaced(&c) {
                    folderfox_archive::Edit::Drop
                } else {
                    folderfox_archive::Edit::Keep
                }
            };
            let result = match kind {
                Kind::Zip => {
                    folderfox_archive::zip_arc::rewrite_observed(arc, &filter_tmp, &edit, &CancelOnly(obs))
                }
                Kind::Tar(comp) => folderfox_archive::tar_arc::rewrite_observed(
                    arc,
                    &filter_tmp,
                    &part_of(arc, "filtertar"),
                    comp,
                    level.number(),
                    &edit,
                    &CancelOnly(obs),
                ),
                _ => unreachable!(),
            };
            Some(result?)
        } else {
            None
        };
        let source_arc = filtered.as_deref().unwrap_or(arc);
        let tmp = part_of(arc, "part");
        let result = match kind {
            Kind::Zip => add_zip(source_arc, &tmp, &plan, level, password, obs),
            Kind::Tar(comp) => add_tar(source_arc, &tmp, comp, &plan, level, obs),
            _ => unreachable!(),
        };
        let replaced = replace_archive(arc, result);
        if let Some(path) = filtered {
            let _ = std::fs::remove_file(path);
        }
        replaced?;
        (tops, effective_replaces)
    };
    if !effective_replaces.is_empty() {
        crate::history::invalidate_archive_undo(arc);
    }
    let undoable_tops: Vec<String> = tops
        .iter()
        .filter(|t| !effective_replaces.iter().any(|r| is_under(t, r)))
        .cloned()
        .collect();
    if let Some(win_id) = record_window
        && !undoable_tops.is_empty()
    {
        crate::history::record_archive_add(win_id, arc, before_stamp, undoable_tops);
    }
    Ok(tops)
}

/// Observer of a re-created 7z that forwards progress for the newly added
/// entries only; unpacking and re-packing the existing members is not progress
/// of the user's add.
struct AddProgress<'a> {
    inner: &'a dyn Observer,
    new_names: std::collections::HashSet<String>,
    /// Whether each zero-length file callback belongs to a new entry, in the
    /// order `create_observed` emits them (before any non-empty file).
    zero_new: Vec<bool>,
    zero_seen: std::sync::atomic::AtomicUsize,
    zero_started: std::sync::atomic::AtomicBool,
    current_new: std::sync::atomic::AtomicBool,
}

impl Observer for AddProgress<'_> {
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }
    fn set_total(&self, bytes: u64, files: u64) {
        self.inner.set_total(bytes, files);
    }
    fn begin_file(&self, name: &str) {
        use std::sync::atomic::Ordering::Relaxed;
        self.zero_started.store(true, Relaxed);
        let is_new = self.new_names.contains(name);
        self.current_new.store(is_new, Relaxed);
        if is_new {
            self.inner.begin_file(name);
        }
    }
    fn bytes(&self, n: u64) {
        if self.current_new.load(std::sync::atomic::Ordering::Relaxed) {
            self.inner.bytes(n);
        }
    }
    fn warning(&self, message: &str) {
        self.inner.warning(message);
    }
    fn file_done(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.zero_started.load(Relaxed) {
            if self.current_new.swap(false, Relaxed) {
                self.inner.file_done();
            }
        } else {
            let i = self.zero_seen.fetch_add(1, Relaxed);
            if self.zero_new.get(i).copied().unwrap_or(false) {
                self.inner.file_done();
            }
        }
    }
}

/// Observer for work whose progress is not reported (unpacking the old
/// members of a 7z before re-packing them); only cancel/pause are honoured.
struct CancelOnly<'a>(&'a dyn Observer);
impl Observer for CancelOnly<'_> {
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }
}

/// Adds files into a 7z by unpacking the existing members to a hidden folder
/// next to the archive and writing a fresh archive with both old and new
/// entries. 7z has no append operation; the finish goes through
/// `replace_archive`, so a failure or cancel leaves the old archive untouched.
fn add_sevenz(
    arc: &Path,
    inner_dir: &str,
    items: &[(PathBuf, String)],
    replaces: &[String],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<(Vec<String>, Vec<String>), String> {
    if obs.cancelled() {
        return Err(folderfox_archive::CANCELLED.into());
    }
    let raw_existing = if arc.exists() {
        let raw = folderfox_archive::sevenz::list(arc).map_err(archive_err_plain)?;
        let skipped = SkipCounts::default();
        for item in &raw {
            let rel = clean(&item.path);
            if rel.is_empty() || matches!(rel.as_str(), "." | "./") {
                continue;
            }
            if let Some(why) = unsafe_reason(&rel) {
                skipped.note(why);
            }
        }
        if let Some(err) = skipped.unpack_error() {
            return Err(err);
        }
        let items = index(arc).map_err(|e| {
            if is_password_error(&e) { tr("архив защищён паролем").to_string() } else { e }
        })?;
        Some(items)
    } else {
        None
    };
    let is_requested_replace = |path: &str| replaces.iter().any(|r| path == r);
    let mut taken: BTreeSet<String> = raw_existing
        .as_ref()
        .map(|items| {
            items
                .iter()
                .filter(|i| !is_requested_replace(&i.path))
                .map(|i| i.path.trim_end_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default();
    let (new_plan, new_tops) = plan_of_named(&mut taken, &clean(inner_dir), items)?;
    let planned_tops: BTreeSet<&str> = new_tops.iter().map(String::as_str).collect();
    let effective_replaces: Vec<String> = replaces
        .iter()
        .filter(|r| planned_tops.contains(r.as_str()))
        .cloned()
        .collect();
    let existing = raw_existing.map(|items| {
        items
            .iter()
            .filter(|i| !effective_replaces.iter().any(|r| i.path == *r))
            .cloned()
            .collect::<Vec<Item>>()
    });
    let staging = part_of(arc, "sevenzadd");
    let result = (|| -> Result<(Vec<String>, Vec<String>), String> {
        let new_names: std::collections::HashSet<String> =
            new_plan.iter().filter(|(_, n)| !n.ends_with('/')).map(|(_, n)| n.clone()).collect();
        let mut plan: Vec<(PathBuf, String)> = Vec::new();
        if let Some(items) = &existing {
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            if obs.cancelled() {
                return Err(folderfox_archive::CANCELLED.into());
            }
            let unpack_skipped = SkipCounts::default();
            let wanted = |raw: &str| {
                let c = clean(raw);
                if effective_replaces.iter().any(|r| c == *r) {
                    return None;
                }
                if let Some(why) = unsafe_reason(&c) {
                    unpack_skipped.note(why);
                    return None;
                }
                Some(c)
            };
            let place = |p: &str| safe_rel(p).map(|r| staging.join(r));
            unpack_with_password(
                arc,
                &staging,
                &wanted,
                &place,
                MAX_EXTRACT_BYTES,
                password,
                None,
                &CancelOnly(obs),
                None,
            )
            .map_err(archive_err_plain)?;
            if let Some(err) = unpack_skipped.unpack_error() {
                return Err(err);
            }
            for item in items.iter() {
                let rel = item.path.trim_end_matches('/');
                let rel_path = safe_rel(rel).ok_or_else(|| {
                    trf("В 7z-архиве найдено недопустимое имя записи: {}", &[&rel])
                })?;
                let staged = staging.join(rel_path);
                if item.is_dir {
                    std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
                    plan.push((staged, format!("{rel}/")));
                } else if staged.is_file() {
                    plan.push((staged, rel.to_string()));
                } else {
                    return Err(trf(
                        "Не удалось сохранить запись «{}» при пересборке 7z-архива",
                        &[&rel],
                    ));
                }
            }
        }
        plan.extend(new_plan);
        let mut zero_new = Vec::new();
        for (src, name) in &plan {
            if name.ends_with('/') {
                continue;
            }
            let len = std::fs::metadata(src).map_err(|e| format!("{}: {e}", src.display()))?.len();
            if len == 0 {
                zero_new.push(new_names.contains(name));
            }
        }
        let progress = AddProgress {
            inner: obs,
            new_names,
            zero_new,
            zero_seen: std::sync::atomic::AtomicUsize::new(0),
            zero_started: std::sync::atomic::AtomicBool::new(false),
            current_new: std::sync::atomic::AtomicBool::new(false),
        };
        let tmp = part_of(arc, "part");
        let packing = folderfox_archive::sevenz::Packing { level: level.number(), dict: None, password };
        let created = folderfox_archive::sevenz::create_observed(&tmp, &plan, packing, &progress)?;
        let verified = folderfox_archive::sevenz::list(&created).map_err(|e| e.to_string()).and_then(|listed| {
            if listed.len() == plan.len() {
                Ok(())
            } else {
                Err(trf(
                    "Пересобранный 7z-архив неполный: записей {}, ожидалось {}",
                    &[&listed.len(), &plan.len()],
                ))
            }
        });
        if let Err(e) = verified {
            let _ = std::fs::remove_file(&created);
            return Err(e);
        }
        replace_archive(arc, Ok(created))?;
        Ok((new_tops, effective_replaces))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// The real file behind an archive path that may be a symlink.
fn resolve_archive(arc: &Path) -> PathBuf {
    std::fs::canonicalize(arc).unwrap_or_else(|_| arc.to_path_buf())
}

/// Archives being rewritten right now by this process.
static REWRITING: (Mutex<BTreeSet<PathBuf>>, std::sync::Condvar) = (Mutex::new(BTreeSet::new()), std::sync::Condvar::new());

/// Held while one archive is rewritten, so two jobs on the same archive run
/// one after the other instead of losing each other's changes.
struct ArchiveLock(PathBuf);

impl Drop for ArchiveLock {
    fn drop(&mut self) {
        REWRITING.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        REWRITING.1.notify_all();
    }
}

/// Waits for its turn on `arc` (a resolved path); a cancel ends the wait.
fn lock_archive(arc: &Path, obs: &dyn Observer) -> Result<ArchiveLock, String> {
    let mut busy = REWRITING.0.lock().unwrap_or_else(|e| e.into_inner());
    while busy.contains(arc) {
        if obs.cancelled() {
            return Err(folderfox_archive::CANCELLED.into());
        }
        busy = REWRITING.1.wait_timeout(busy, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
    }
    busy.insert(arc.to_path_buf());
    Ok(ArchiveLock(arc.to_path_buf()))
}

/// Atomically replaces `arc` with the finished temp file when `result` is Ok
/// (retrying the rename on Windows, where an antivirus or indexer may hold
/// the file for a moment); on any error the temp file is removed and `arc`
/// stays as it was.
fn replace_archive(arc: &Path, result: Result<PathBuf, String>) -> Result<(), String> {
    let tmp = result?;
    // The new file keeps the mode of the one it replaces.
    if let Ok(m) = std::fs::metadata(arc) {
        let _ = std::fs::set_permissions(&tmp, m.permissions());
    }
    let renamed = (|| -> Result<(), String> {
        let mut last = None;
        for attempt in 0..8u32 {
            match std::fs::rename(&tmp, arc) {
                Ok(()) => return Ok(()),
                Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && attempt < 7 => {
                    last = Some(e);
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(last.map(|e| e.to_string()).unwrap_or_else(|| "rename".into()))
    })();
    match renamed {
        Ok(()) => {
            CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(p, _, _, _)| p != arc && std::fs::canonicalize(p).ok().as_deref() != Some(arc));
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// ------------------------------------------------- removing and renaming

/// Message for formats entries cannot be removed from or renamed in.
fn read_only_error() -> String {
    tr("архив этого формата открыт только для чтения: изменять его можно только в zip и tar").into()
}

/// True when `c` (a cleaned entry path) is `inner` or lies below it.
fn is_under(c: &str, inner: &str) -> bool {
    c == inner || c.strip_prefix(inner).is_some_and(|r| r.starts_with('/'))
}

/// Cleans and checks entries to remove: no empty path (that is the archive itself).
fn clean_inners(inners: &[String]) -> Result<Vec<String>, String> {
    let out: Vec<String> = inners.iter().map(|i| clean(i)).collect();
    if out.iter().any(String::is_empty) {
        return Err(tr("не архив").into());
    }
    Ok(out)
}

/// (unpacked bytes, files) a rewrite of `arc` without `inners` copies along.
pub fn remove_totals(arc: &Path, inners: &[String]) -> (u64, u64) {
    let inners: Vec<String> = inners.iter().map(|i| clean(i)).collect();
    index(arc).map_or((0, 0), |items| {
        items
            .iter()
            .filter(|i| !i.is_dir && !inners.iter().any(|n| is_under(&i.path, n)))
            .fold((0u64, 0u64), |(b, n), i| (b.saturating_add(i.size), n + 1))
    })
}

/// Unpacks the members of a 7z archive to a hidden folder next to it, applies
/// `edit` to every entry and packs the result into a new archive. 7z has no
/// in-place editing; cancel or failure leaves the archive untouched and always
/// removes the staging folder and temp file.
fn rewrite_sevenz(
    arc: &Path,
    tmp: &Path,
    edit: &dyn Fn(&str) -> folderfox_archive::Edit,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    use std::io::Write as _;
    if obs.cancelled() {
        return Err(folderfox_archive::CANCELLED.into());
    }
    let listed = folderfox_archive::sevenz::list(arc).map_err(archive_err_plain)?;
    if listed.iter().any(|i| i.encrypted) {
        return Err(tr("архив защищён паролем").to_string());
    }
    let total = listed.iter().filter(|i| !i.is_dir).fold(0u64, |a, i| a.saturating_add(i.size));
    if total > MAX_EXTRACT_BYTES {
        return Err(trf(
            "Распакованный размер архива ({}) превышает допустимый предел ({})",
            &[&crate::fs::format_size(total), &crate::fs::format_size(MAX_EXTRACT_BYTES)],
        ));
    }
    let staging = part_of(arc, "sevenzrewrite");
    let result = (|| -> Result<PathBuf, String> {
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        if obs.cancelled() {
            return Err(folderfox_archive::CANCELLED.into());
        }
        let mut plan: Vec<(PathBuf, String)> = Vec::new();
        let mut written = 0u64;
        let mut seq = 0u64;
        folderfox_archive::sevenz::for_each_entry(arc, None, |name, is_dir, data| {
            if obs.cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            let target = match edit(name) {
                folderfox_archive::Edit::Drop | folderfox_archive::Edit::DropExtracted => return Ok(()),
                folderfox_archive::Edit::Keep => name.to_string(),
                folderfox_archive::Edit::Rename(name) => name,
            };
            seq += 1;
            let staged = staging.join(format!("e{seq}"));
            if is_dir {
                std::fs::create_dir_all(&staged)?;
                plan.push((staged, format!("{}/", target.trim_end_matches('/'))));
                return Ok(());
            }
            let (mut file, actual) = folderfox_archive::create_new_unique(&staged)?;
            let mut buf = [0u8; 64 * 1024];
            let res = (|| -> Result<(), ArchiveError> {
                loop {
                    if obs.cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }
                    let n = match data.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(ArchiveError::Io(e)),
                    };
                    written = written.saturating_add(n as u64);
                    if written > MAX_EXTRACT_BYTES {
                        return Err(ArchiveError::LimitExceeded(tr("распакованный файл больше допустимого").into()));
                    }
                    file.write_all(&buf[..n])?;
                }
                file.flush()?;
                Ok(())
            })();
            if res.is_err() {
                drop(file);
                let _ = std::fs::remove_file(&actual);
                return res;
            }
            plan.push((actual, target));
            Ok(())
        })
        .map_err(archive_err_plain)?;
        if obs.cancelled() {
            return Err(folderfox_archive::CANCELLED.into());
        }
        let packing = folderfox_archive::sevenz::Packing { level: Level::Normal.number(), dict: None, password: None };
        let created = folderfox_archive::sevenz::create_observed(tmp, &plan, packing, obs)?;
        let listed = folderfox_archive::sevenz::list(&created);
        let ok = listed.as_ref().is_ok_and(|items| items.len() == plan.len());
        if !ok {
            let _ = std::fs::remove_file(&created);
            return Err(match listed {
                Ok(items) => trf(
                    "Пересобранный 7z-архив неполный: записей {}, ожидалось {}",
                    &[&items.len(), &plan.len()],
                ),
                Err(e) => trf("Не удалось проверить пересобранный 7z-архив: {}", &[&e]),
            });
        }
        Ok(created)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Rewrites `arc` through `edit` into a temp file next to it and replaces
/// the original only when that is complete. Cancel or failure leaves the
/// archive untouched and removes the temp file.
fn rewrite(arc: &Path, edit: &dyn Fn(&str) -> folderfox_archive::Edit, obs: &dyn Observer) -> Result<(), String> {
    rewrite_with_hooks(arc, edit, obs, None, None)
}

fn rewrite_with_hooks(
    arc: &Path,
    edit: &dyn Fn(&str) -> folderfox_archive::Edit,
    obs: &dyn Observer,
    before_write: Option<&dyn Fn(&Path) -> Result<(), String>>,
    after_replace: Option<&dyn Fn(&Path)>,
) -> Result<(), String> {
    let kind = kind_of(arc);
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    if obs.cancelled() {
        return Err(folderfox_archive::CANCELLED.into());
    }
    let arc = &resolve_archive(arc);
    let _lock = lock_archive(arc, obs)?;
    if let Some(check) = before_write {
        check(arc)?;
    }
    let tmp = part_of(arc, "part");
    let result = match kind {
        Kind::Zip => folderfox_archive::zip_arc::rewrite_observed(arc, &tmp, edit, obs),
        Kind::Tar(comp) => {
            let plain = part_of(arc, "tar");
            folderfox_archive::tar_arc::rewrite_observed(arc, &tmp, &plain, comp, Level::Normal.number(), edit, obs)
        }
        Kind::SevenZ => rewrite_sevenz(arc, &tmp, edit, obs),
        _ => unreachable!(),
    };
    replace_archive(arc, result)?;
    if let Some(on_done) = after_replace {
        on_done(arc);
    }
    Ok(())
}

/// Removes the entries `inners` (files, and folders with everything in them)
/// from a zip or tar archive by rewriting it; see `remove_totals` for the
/// expected progress totals. Nothing to remove changes nothing.
pub fn remove_observed(arc: &Path, inners: &[String], obs: &dyn Observer) -> Result<(), String> {
    remove_with(arc, inners, obs, folderfox_archive::Edit::Drop)
}

/// Like [`remove_observed`], executing `before_write` and `after_replace`
/// inside the same per-archive lock so Undo stamp verification and removal
/// cannot race with a concurrent add/rename in another window.
pub(crate) fn remove_observed_checked(
    arc: &Path,
    inners: &[String],
    obs: &dyn Observer,
    before_write: &dyn Fn(&Path) -> Result<(), String>,
    after_replace: &dyn Fn(&Path),
) -> Result<(), String> {
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    let inners = clean_inners(inners)?;
    let drop = folderfox_archive::Edit::Drop;
    rewrite_with_hooks(
        arc,
        &|raw| {
            let c = clean(raw);
            if safe_archive_rel(&c).is_some() && inners.iter().any(|n| is_under(&c, n)) {
                drop.clone()
            } else {
                folderfox_archive::Edit::Keep
            }
        },
        obs,
        Some(before_write),
        Some(after_replace),
    )
}

fn remove_with(arc: &Path, inners: &[String], obs: &dyn Observer, drop: folderfox_archive::Edit) -> Result<(), String> {
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    let inners = clean_inners(inners)?;
    if !index(arc)?.iter().any(|i| inners.iter().any(|n| is_under(&i.path, n))) {
        return Ok(());
    }
    rewrite(
        arc,
        &|raw| {
            let c = clean(raw);
            // Entries with unsafe names are not listed, so never extracted or removed.
            if safe_archive_rel(&c).is_some() && inners.iter().any(|n| is_under(&c, n)) {
                drop.clone()
            } else {
                folderfox_archive::Edit::Keep
            }
        },
        obs,
    )
}

/// Renames the entry `inner` (a file, or a folder with everything in it) to
/// `new_name` within its folder. Returns the new path inside the archive.
/// Records an undo entry; use [`rename_inner_no_record`] for undo/redo itself.
#[cfg(test)]
pub fn rename_inner(arc: &Path, inner: &str, new_name: &str, obs: &dyn Observer) -> Result<String, String> {
    rename_inner_for_window(crate::ui::active_window(), arc, inner, new_name, obs)
}

/// Like [`rename_inner`], attributing the undo entry to an explicit `window_id`
/// captured before spawning background work and recording it under the archive lock.
pub fn rename_inner_for_window(
    window_id: u64,
    arc: &Path,
    inner: &str,
    new_name: &str,
    obs: &dyn Observer,
) -> Result<String, String> {
    rename_inner_impl(arc, inner, new_name, obs, Some(window_id))
}

/// [`rename_inner`] without recording history (for undo/redo itself).
pub(crate) fn rename_inner_no_record(
    arc: &Path,
    inner: &str,
    new_name: &str,
    obs: &dyn Observer,
) -> Result<String, String> {
    rename_inner_impl(arc, inner, new_name, obs, None)
}

fn rename_inner_impl(
    arc: &Path,
    inner: &str,
    new_name: &str,
    obs: &dyn Observer,
    record_window: Option<u64>,
) -> Result<String, String> {
    if !rewritable(arc) {
        return Err(read_only_error());
    }
    let from = clean(inner);
    if from.is_empty() || new_name.contains(['/', '\\']) || !folderfox_archive::is_safe_component(new_name) {
        return Err(tr("недопустимое имя в архиве").into());
    }
    let to = match from.rfind('/') {
        Some(i) => format!("{}/{new_name}", &from[..i]),
        None => new_name.to_string(),
    };
    if from == to {
        return Ok(to);
    }
    let items = index(arc)?;
    let key = crate::util::name_key;
    if items.iter().any(|i| key(&i.path) == key(&to)) && key(&from) != key(&to) {
        return Err(trf("«{}» уже существует", &[&new_name]));
    }
    let from_rec = from.clone();
    let to_rec = to.clone();
    let after = |resolved: &Path| {
        if let Some(win_id) = record_window {
            #[cfg(test)]
            let _history_guard = crate::history::TEST_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
            crate::history::record_for_window(
                win_id,
                crate::history::UndoEntry::ArchiveRename {
                    archive: resolved.to_path_buf(),
                    from: from_rec.clone(),
                    to: to_rec.clone(),
                },
            );
        }
    };
    rewrite_with_hooks(
        arc,
        &|raw| {
            let c = clean(raw);
            if !is_under(&c, &from) {
                return folderfox_archive::Edit::Keep;
            }
            let mut name = format!("{to}{}", &c[from.len()..]);
            if raw.ends_with('/') {
                name.push('/');
            }
            folderfox_archive::Edit::Rename(name)
        },
        obs,
        None,
        record_window.map(|_| &after as &dyn Fn(&Path)),
    )?;
    Ok(to)
}

/// A name a new archive can get: zip, 7z or tar (plain or gz/bz2/xz/zst), and rar
/// when the external `rar` program is installed.
pub fn creatable(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || stream_of(&lower).is_some_and(|(_, _, tar)| tar)
        || (lower.ends_with(".rar") && rar_binary().is_some())
}

/// True when a new archive of this name can be protected by a password
/// (zip and 7z: AES-256; rar: `-hp`). Tar formats have no encryption. The same
/// formats can be split into parts.
pub fn supports_password(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip") || lower.ends_with(".7z") || (lower.ends_with(".rar") && rar_binary().is_some())
}

/// The first `names` file that exists (and is executable on Unix) in `dirs`.
pub fn find_binary_in<I: IntoIterator<Item = PathBuf>>(dirs: I, names: &[&str]) -> Option<PathBuf> {
    for dir in dirs {
        for name in names {
            let cand = dir.join(name);
            let Ok(meta) = std::fs::metadata(&cand) else { continue };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            if meta.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Folders searched for `rar`: the PATH, and on Windows the WinRAR folders.
fn rar_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(var) {
                dirs.push(PathBuf::from(base).join("WinRAR"));
            }
        }
    }
    dirs
}

/// The external `rar` program, looked up once.
pub fn rar_binary() -> Option<&'static Path> {
    static RAR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let names: &[&str] = if cfg!(windows) { &["Rar.exe", "rar.exe"] } else { &["rar"] };
    RAR.get_or_init(|| find_binary_in(rar_search_dirs(), names)).as_deref()
}

/// Command line (without the program) that packs `sources` into `arc`.
/// The password is passed as `-hp<password>` (it also encrypts file names).
fn rar_args(arc: &Path, sources: &[PathBuf], how: &Packing) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["a".into(), "-ep1".into(), "-idq".into(), "-r".into()];
    args.push(format!("-m{}", how.level.rar_method()).into());
    if let Some(size) = how.volume {
        args.push(format!("-v{size}b").into());
    }
    if let Some(pw) = how.password() {
        args.push(format!("-hp{pw}").into());
    }
    args.push("--".into());
    args.push(arc.into());
    args.extend(sources.iter().map(|s| s.as_os_str().to_owned()));
    args
}

/// The parts `<name>.part1.rar`, `<name>.part2.rar`... of the rar `arc`.
fn rar_parts(arc: &Path) -> Vec<PathBuf> {
    let base = format!("{}.part", crate::util::name_key(&stem(arc)));
    let is_part = |p: &PathBuf| {
        let name = crate::util::name_key(&p.file_name().unwrap_or_default().to_string_lossy());
        name.strip_prefix(&base)
            .and_then(|n| n.strip_suffix(".rar").or_else(|| n.strip_suffix(".RAR")))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let dir = arc.parent().unwrap_or(Path::new(""));
    let mut parts: Vec<PathBuf> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(is_part).collect();
    parts.sort_by_key(|p| (p.as_os_str().len(), p.clone()));
    parts
}

/// Packs `sources` into the new rar archive `arc` with the external `rar`.
/// Progress is the growth of the archive file against the size of the
/// sources. On cancel or failure the partial archive is removed.
fn create_rar(arc: &Path, sources: &[PathBuf], how: &Packing, obs: &dyn Observer) -> Result<PathBuf, String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let bin = rar_binary().ok_or_else(|| tr("не найден rar: установите WinRAR или rar").to_string())?;
    if let Some(taken) = rar_parts(arc).first().filter(|_| how.volume.is_some()) {
        return Err(trf("«{}» уже существует", &[&taken.file_name().unwrap_or_default().to_string_lossy()]));
    }
    obs.set_total(tree_totals(sources).0, 1);
    // Absolute paths: a name can then never read as a switch or "@listfile".
    let abs: Vec<PathBuf> = sources.iter().map(|s| std::path::absolute(s).unwrap_or_else(|_| s.clone())).collect();
    let arc_abs = std::path::absolute(arc).unwrap_or_else(|_| arc.to_path_buf());
    let mut cmd = Command::new(bin);
    cmd.args(rar_args(&arc_abs, &abs, how))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("rar: {e}"))?;
    let mut stderr = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.take(4096).read_to_string(&mut text);
        }
        text
    });
    let mut seen = 0u64;
    let outcome = loop {
        if obs.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            break Err(folderfox_archive::CANCELLED.to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(e) => break Err(e.to_string()),
        }
        let written = if how.volume.is_some() { rar_parts(&arc_abs) } else { vec![arc_abs.clone()] };
        let len: u64 = written.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
        if len > seen {
            obs.bytes(len - seen);
            seen = len;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stderr_text = err_reader.join().unwrap_or_default();
    let result = match outcome {
        Ok(status) if status.success() => {
            obs.file_done();
            Ok(())
        }
        Ok(status) => {
            let detail = stderr_text.trim();
            Err(if detail.is_empty() { trf("rar завершился с кодом {}", &[&status.code().unwrap_or(-1)]) } else { detail.to_string() })
        }
        Err(e) => Err(e),
    };
    let parts = if how.volume.is_some() { rar_parts(&arc_abs) } else { Vec::new() };
    if result.is_err() {
        for p in parts.iter().chain([&arc_abs]) {
            let _ = std::fs::remove_file(p);
        }
    }
    result.map(|()| parts.into_iter().next().unwrap_or(arc_abs))
}

/// How a new archive is packed.
#[derive(Clone, Debug, Default)]
pub struct Packing {
    pub level: Level,
    /// zip, 7z and rar only; an empty one is none.
    pub password: Option<String>,
    /// Dictionary of a 7z in bytes; `None` goes by the level.
    pub dict: Option<u32>,
    /// Size of one part in bytes when the archive is split (zip, 7z, rar).
    pub volume: Option<u64>,
}

impl Packing {
    fn password(&self) -> Option<&str> {
        self.password.as_deref().filter(|p| !p.is_empty())
    }
}

/// Packs `sources` into the new archive `arc`; its format comes from the
/// name (`creatable`).
#[cfg(test)]
pub fn create(arc: &Path, sources: &[PathBuf], level: Level) -> Result<(), String> {
    create_with(arc, sources, &Packing { level, ..Default::default() }, &NoObserver).map(|_| ())
}

/// `create` with a password, parts, progress and cancel. Returns the file to
/// open: `arc`, or its first part.
pub fn create_with(arc: &Path, sources: &[PathBuf], how: &Packing, obs: &dyn Observer) -> Result<PathBuf, String> {
    let name = arc.file_name().unwrap_or_default().to_string_lossy();
    if !creatable(&name) {
        return Err(tr("формат архива: .zip, .7z, .tar, .tar.gz, .tar.xz, .tar.zst или .tar.bz2").into());
    }
    if how.password().is_some() && !supports_password(&name) {
        return Err(tr("Этот формат не поддерживает пароль").into());
    }
    if how.volume.is_some() && !supports_password(&name) {
        return Err(tr("Этот формат не делится на части").into());
    }
    let first = folderfox_archive::volume::part_path(arc, 1);
    for taken in [Some(arc), how.volume.is_some().then_some(first.as_path())].into_iter().flatten() {
        if std::fs::symlink_metadata(taken).is_ok() {
            return Err(trf("«{}» уже существует", &[&taken.file_name().unwrap_or_default().to_string_lossy()]));
        }
    }
    if sources.iter().any(|s| crate::util::path_starts_with(arc, s)) {
        return Err(tr("нельзя добавить архив в самого себя").into());
    }
    let lower = name.to_lowercase();
    if lower.ends_with(".rar") {
        return create_rar(arc, sources, how, obs);
    }
    let (bytes, files) = tree_totals(sources);
    obs.set_total(bytes, files);
    if lower.ends_with(".7z") {
        let (plan, _) = plan_of(&mut BTreeSet::new(), "", sources)?;
        let tmp = part_of(arc, "part");
        let packing = folderfox_archive::sevenz::Packing {
            level: how.level.number(),
            dict: how.dict,
            password: how.password(),
        };
        let result = folderfox_archive::sevenz::create_observed(&tmp, &plan, packing, obs);
        replace_archive(arc, result)?;
    } else {
        add_with(arc, "", sources, how.level, how.password(), obs, None)?;
    }
    match how.volume {
        Some(size) => folderfox_archive::volume::split_file(arc, size, obs),
        None => Ok(arc.to_path_buf()),
    }
}

/// "archive.zip" → ".archive.zip.<pid>.<seq>.<nanos>.<tag>.tmp" next to it.
/// The archive writers create it exclusively and add a suffix on collision.
fn part_of(arc: &Path, tag: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let name = arc.file_name().and_then(|n| n.to_str()).unwrap_or("arc");
    arc.with_file_name(format!(".{name}.{pid}.{seq}.{nanos}.{tag}.tmp"))
}

/// `base/name`, or `base/stem (копия)ext`, `(копия 2)`... when taken.
fn free_inner(taken: &BTreeSet<String>, base: &str, name: &str) -> String {
    let join = |n: &str| if base.is_empty() { n.to_string() } else { format!("{base}/{n}") };
    let first = join(name);
    if !taken.contains(&first) {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| {
            let suffix = crate::i18n::copy_suffix(n);
            join(&format!("{stem}{suffix}{ext}"))
        })
        .find(|c| !taken.contains(c))
        .unwrap_or(first)
}

/// Walks `src` into `plan`. Symlinks (to files or folders) are never followed
/// so creating an archive cannot silently exfiltrate target files outside the tree.
/// Anything that cannot be added is recorded in `skipped` and fails the pack.
fn collect(
    src: &Path,
    name: &str,
    plan: &mut Vec<(PathBuf, String)>,
    depth: usize,
    skipped: &SkipCounts,
) -> Result<(), String> {
    if depth > 64 {
        skipped.note(SkipReason::TooDeep);
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if meta.file_type().is_symlink() {
        skipped.note(SkipReason::Symlink);
        return Ok(());
    }
    if let Some(why) = unsafe_reason(name) {
        skipped.note(why);
        return Ok(());
    }
    if meta.is_dir() {
        plan.push((src.to_path_buf(), format!("{name}/")));
        let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
        let mut kids: Vec<PathBuf> = Vec::new();
        for ent in rd {
            match ent {
                Ok(e) => kids.push(e.path()),
                Err(_) => skipped.note(SkipReason::Unreadable),
            }
        }
        kids.sort();
        for kid in kids {
            let kid_name = kid.file_name().unwrap_or_default().to_string_lossy().into_owned();
            collect(&kid, &format!("{name}/{kid_name}"), plan, depth + 1, skipped)?;
        }
    } else if meta.is_file() {
        plan.push((src.to_path_buf(), name.to_string()));
    } else {
        skipped.note(SkipReason::Special);
    }
    Ok(())
}

fn add_zip(
    arc: &Path,
    tmp: &Path,
    plan: &[(PathBuf, String)],
    level: Level,
    password: Option<&str>,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    folderfox_archive::zip_arc::write_plan_observed(arc, tmp, plan, level.number(), password, obs)
        .map_err(archive_err_plain)
}

fn add_tar(
    arc: &Path,
    tmp: &Path,
    comp: Comp,
    plan: &[(PathBuf, String)],
    level: Level,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    let plain = part_of(arc, "tar");
    folderfox_archive::tar_arc::write_plan_observed(arc, tmp, &plain, comp, plan, level.number(), obs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_zip_extraction_and_aes_password() {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-par-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1) Multi-file ZIP (>= 8 files) triggers parallel extraction path.
        let par_zip = dir.join("many.zip");
        let owned: Vec<(String, Vec<u8>)> = (0..16)
            .map(|i| (format!("sub/f{i}.txt"), format!("payload-{i}").into_bytes()))
            .collect();
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
        folderfox_archive::zip_arc::write_memory_entries(&par_zip, &refs).unwrap();
        let out_par = extract_all(&par_zip, &dir, true).unwrap();
        for i in 0..16 {
            assert_eq!(
                std::fs::read_to_string(out_par.join(format!("sub/f{i}.txt"))).unwrap(),
                format!("payload-{i}")
            );
        }

        // 2) AES-256 encrypted ZIP fails with password error when empty and succeeds with right password.
        let enc_zip = dir.join("secret.zip");
        folderfox_archive::zip_arc::write_aes256_entry(
            &enc_zip,
            "top_secret.txt",
            b"classified-content",
            "folderfox-pw-42",
        )
        .unwrap();
        let err = extract_all(&enc_zip, &dir, true).unwrap_err();
        assert!(is_password_error(&err), "expected password error, got: {err}");
        let out_enc = extract_all_with_password(&enc_zip, &dir, true, Some("folderfox-pw-42")).unwrap();
        assert_eq!(
            std::fs::read_to_string(out_enc.join("top_secret.txt")).unwrap(),
            "classified-content"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adds_into_zip_and_tar_gz() {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-add-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "A").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
        let zip_path = dir.join("t.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("x/a.txt", b"old")]).unwrap();
        add(&zip_path, "x", &[dir.join("src/a.txt"), dir.join("src/sub")]).unwrap();
        let names: Vec<String> = index(&zip_path).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.contains(&"x/a.txt".to_string()));
        assert!(names.contains(&"x/a (копия).txt".to_string()));
        assert!(names.contains(&"x/sub/b.txt".to_string()));
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let got = extract(&zip_path, "x/a (копия).txt", &out).unwrap();
        assert_eq!(std::fs::read_to_string(got).unwrap(), "A");

        let tgz = dir.join("t.tar.gz");
        folderfox_archive::tar_arc::write_tar_gz_file(&tgz, "keep.txt", &dir.join("src/a.txt")).unwrap();
        add(&tgz, "", &[dir.join("src/sub")]).unwrap();
        let names: Vec<String> = index(&tgz).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.contains(&"keep.txt".to_string()) && names.contains(&"sub/b.txt".to_string()));
        assert!(!part_of(&tgz, "folderfox-tar").exists() && !part_of(&tgz, "folderfox-part").exists());
        // 7z is writable too now (adding re-packs the archive; see `adds_into_7z_and_accepts_drops`).
        assert!(writable(&dir.join("t.7z")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adds_into_7z_and_accepts_drops() {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-add7z-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "A").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
        let arc = dir.join("t.7z");
        create(&arc, &[dir.join("src/a.txt")], Level::Fast).unwrap();
        assert!(accepts_file_drop(&arc));
        add(&arc, "x", &[dir.join("src/a.txt"), dir.join("src/sub")]).unwrap();
        let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.contains(&"a.txt".to_string()), "{names:?}");
        assert!(names.contains(&"x/sub/b.txt".to_string()), "{names:?}");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let got = extract(&arc, "x/sub/b.txt", &out).unwrap();
        assert_eq!(std::fs::read_to_string(got).unwrap(), "B");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_whole_archives() {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "A").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
        let arc = dir.join("pack.tar.gz");
        create(&arc, &[dir.join("src/a.txt"), dir.join("src/sub")], Level::Fast).unwrap();
        assert_eq!(stem(&arc), "pack");

        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let got = extract_all(&arc, &out, true).unwrap();
        assert_eq!(got, out.join("pack"));
        assert_eq!(std::fs::read_to_string(out.join("pack/sub/b.txt")).unwrap(), "B");
        assert_eq!(extract_all(&arc, &out, true).unwrap(), out.join("pack (1)"));

        // Here: a taken name gets a free one, nothing is overwritten.
        std::fs::write(out.join("a.txt"), "mine").unwrap();
        extract_all(&arc, &out, false).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(out.join("a.txt (1)")).unwrap(), "A");
        assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_new_archives() {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "A").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
        let sources = [dir.join("src/a.txt"), dir.join("src/sub")];
        for name in ["n.zip", "n.tar", "n.tar.gz", "n.tar.xz", "n.tar.zst", "n.tar.bz2"] {
            let arc = dir.join(name);
            create(&arc, &sources, Level::Max).unwrap();
            let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
            assert!(names.contains(&"a.txt".to_string()) && names.contains(&"sub/b.txt".to_string()), "{name}: {names:?}");
            assert!(create(&arc, &sources, Level::Store).is_err(), "{name}: overwrote");
        }
        for (i, level) in Level::ALL.into_iter().enumerate() {
            for ext in ["zip", "7z", "tar.gz", "tar.xz", "tar.bz2", "tar.zst"] {
                let arc = dir.join(format!("l{i}.{ext}"));
                create(&arc, &sources, level).unwrap();
                let out = dir.join(format!("out-l{i}-{ext}"));
                std::fs::create_dir_all(&out).unwrap();
                extract_all(&arc, &out, false).unwrap();
                assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B", "{level:?} {ext}");
            }
        }
        assert!(create(&dir.join("n.gz"), &sources, Level::Normal).is_err());
        assert!(create(&dir.join("src/sub/in.zip"), &[dir.join("src")], Level::Normal).is_err());
        assert!(creatable("A.TGZ") && !creatable("a.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_listing_and_extract() {
        let dir = std::env::temp_dir().join(format!("folderfox-zip-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let zip_path = dir.join("t.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("a/b.txt", b"hello"), ("c.txt", b"")]).unwrap();
        let root = list(&zip_path, "").unwrap();
        assert_eq!(root.len(), 2); // "a" (implied folder) and "c.txt"
        assert!(root.iter().any(|e| e.name == "a" && e.is_dir));
        assert_eq!(split(&zip_path.join("a").join("b.txt")).unwrap().1, "a/b.txt");
        let out = extract(&zip_path, "a", &dir).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("b.txt")).unwrap(), "hello");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn tar_bytes() -> Vec<u8> {
        folderfox_archive::tar_arc::write_tar_bytes(&[("d/one.txt", b"hello tar"), ("two.txt", b"2")]).unwrap()
    }

    fn compress(comp: Comp, data: &[u8]) -> Vec<u8> {
        folderfox_archive::streams::compress_bytes(data, comp, 1).unwrap()
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compressed_tars_list_and_extract() {
        let dir = scratch("tar");
        let tar = tar_bytes();
        let cases = [
            ("a.tar.zst", Comp::Zst),
            ("b.tzst", Comp::Zst),
            ("c.tar.xz", Comp::Xz),
            ("d.txz", Comp::Xz),
            ("e.tar.bz2", Comp::Bz2),
            ("f.tbz2", Comp::Bz2),
            ("g.tbz", Comp::Bz2),
            ("h.tar.gz", Comp::Gz),
            ("i.tgz", Comp::Gz),
            ("j.tar", Comp::Plain),
            // A tar named like a single stream is still opened as a tar.
            ("k.xz", Comp::Xz),
            ("l.zst", Comp::Zst),
            ("m.gz", Comp::Gz),
            ("n.bz2", Comp::Bz2),
        ];
        for (name, comp) in cases {
            assert!(is_archive_name(name), "{name}");
            let path = dir.join(name);
            std::fs::write(&path, compress(comp, &tar)).unwrap();
            let root = list(&path, "").unwrap();
            assert_eq!(root.len(), 2, "{name}");
            assert!(root.iter().any(|e| e.name == "d" && e.is_dir), "{name}");
            let ov = overview(&path).unwrap();
            assert_eq!((ov.files, ov.bytes), (2, 10), "{name}");
            let out = extract(&path, "d", &dir).unwrap();
            assert_eq!(std::fs::read_to_string(out.join("one.txt")).unwrap(), "hello tar", "{name}");
            std::fs::remove_dir_all(&out).unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn single_compressed_files_are_one_file_archives() {
        let dir = scratch("single");
        let text: Vec<u8> = b"just some log text\n".repeat(50);
        for (name, comp) in [("app.log.gz", Comp::Gz), ("app.log.zst", Comp::Zst), ("app.log.xz", Comp::Xz), ("app.log.bz2", Comp::Bz2)] {
            let path = dir.join(name);
            std::fs::write(&path, compress(comp, &text)).unwrap();
            assert_eq!(kind_of(&path), Kind::Single(comp), "{name}");
            let root = list(&path, "").unwrap();
            assert_eq!(root.len(), 1, "{name}");
            assert_eq!(root[0].name, "app.log");
            assert!(!root[0].is_dir);
            if matches!(comp, Comp::Gz | Comp::Xz) {
                assert_eq!(root[0].size, text.len() as u64, "{name}: cheap size");
            }
            assert_eq!(split(&path.join("app.log")).unwrap().1, "app.log");
            let out = extract(&path, "app.log", &dir).unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), text, "{name}");
            std::fs::remove_file(out).unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn broken_stream_is_an_error() {
        let dir = scratch("broken");
        let path = dir.join("x.tar.zst");
        std::fs::write(&path, b"not zstd at all").unwrap();
        assert!(list(&path, "").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn traversal_and_drive_paths_are_rejected() {
        assert!(safe_archive_rel("../evil.txt").is_none());
        assert!(safe_archive_rel("a/../../evil.txt").is_none());
        assert!(safe_archive_rel("a/\0b.txt").is_none());
        if cfg!(windows) {
            assert!(safe_archive_rel("foo.txt:ads").is_none());
            assert!(safe_archive_rel("dir/CON.txt").is_none());
            assert!(safe_archive_rel("C:evil.txt").is_none());
            assert!(safe_archive_rel("C:/evil.txt").is_none());
        } else {
            // Colon and Windows device names are ordinary Unix file names.
            assert_eq!(safe_archive_rel("log 12:30.txt"), Some(Path::new("log 12:30.txt")));
            assert_eq!(safe_archive_rel("foo.txt:ads"), Some(Path::new("foo.txt:ads")));
            assert_eq!(safe_archive_rel("dir/CON.txt"), Some(Path::new("dir/CON.txt")));
        }
        let dir = scratch("zipslip");
        let zip_path = dir.join("slip.zip");
        let outside = dir.parent().unwrap().join(format!("folderfox-zipslip-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&outside);
        let evil2 = format!("../{}", outside.file_name().unwrap().to_string_lossy());
        folderfox_archive::zip_arc::write_memory_entries(
            &zip_path,
            &[("../evil.txt", b"pwn"), (evil2.as_str(), b"pwn"), ("safe.txt", b"ok")],
        )
        .unwrap();
        let root = list(&zip_path, "").unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "safe.txt");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        // Extraction must report the rejected entries instead of silent success.
        let err = extract_all(&zip_path, &out_dir, false).unwrap_err();
        assert!(err.contains("пропущено"), "{err}");
        assert!(!outside.exists());
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unpack_reports_depth_skips() {
        let dir = scratch("deep-skip");
        let zip_path = dir.join("deep.zip");
        let deep = format!("{}/file.txt", vec!["a"; folderfox_archive::MAX_ARCHIVE_DEPTH + 2].join("/"));
        folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[(deep.as_str(), b"x"), ("ok.txt", b"ok")]).unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let err = extract_all(&zip_path, &out, false).unwrap_err();
        assert!(err.contains("вложенность"), "{err}");
        assert_eq!(std::fs::read_to_string(out.join("ok.txt")).unwrap(), "ok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unpack_extracts_regular_files_and_skips_tar_symlinks() {
        let dir = scratch("tar-skip");
        let arc = dir.join("links.tar");
        {
            let mut b = tar::Builder::new(std::fs::File::create(&arc).unwrap());
            let data = b"payload";
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, "ok.txt", &data[..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            b.append_link(&mut h, "link", "ok.txt").unwrap();
            b.into_inner().unwrap();
        }
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        extract_all(&arc, &out, false).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("ok.txt")).unwrap(), "payload");
        assert!(!out.join("link").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_skips_symlinks_safely_and_rejects_deep_items() {
        let dir = scratch("pack-skip");
        // A source folder with a symlink (e.g. node_modules/.bin) packs its
        // regular files while safely omitting the symlink.
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("ok.txt"), "ok").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src.join("ok.txt"), src.join("link.txt")).unwrap();
            let arc = dir.join("links.zip");
            create(&arc, &[src.clone()], Level::Fast).unwrap();
            let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
            assert!(names.iter().any(|n| n.ends_with("ok.txt")), "{names:?}");
            assert!(!names.iter().any(|n| n.ends_with("link.txt")), "{names:?}");
            // Passing ONLY a symlink still refuses to create an empty archive.
            let only_link = dir.join("only-link.zip");
            let err = create(&only_link, &[src.join("link.txt")], Level::Fast).unwrap_err();
            assert!(err.contains("пропущено"), "{err}");
            assert!(!only_link.exists());
        }
        // Depth beyond 64 is reported, not truncated.
        let mut deep = dir.join("deep");
        for i in 0..(folderfox_archive::MAX_ARCHIVE_DEPTH + 2) {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("leaf.txt"), "leaf").unwrap();
        let arc = dir.join("deep.tar");
        let err = create(&arc, &[dir.join("deep")], Level::Fast).unwrap_err();
        assert!(err.contains("вложенность"), "{err}");
        assert!(!arc.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn colon_names_roundtrip_on_unix_and_7z_add_keeps_them() {
        let dir = scratch("colon-name");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let name = if cfg!(windows) { "safe.txt" } else { "log 12:30.txt" };
        std::fs::write(src.join(name), "colons").unwrap();
        for ext in ["zip", "tar.gz", "7z"] {
            let arc = dir.join(format!("c.{ext}"));
            create(&arc, &[src.join(name)], Level::Fast).unwrap();
            let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
            assert!(names.contains(&name.to_string()), "{ext}: {names:?}");
            let out = dir.join(format!("out-{ext}"));
            std::fs::create_dir_all(&out).unwrap();
            extract_all(&arc, &out, false).unwrap();
            assert_eq!(std::fs::read_to_string(out.join(name)).unwrap(), "colons", "{ext}");
        }
        // Adding to an existing 7z must keep a colon-named entry.
        let arc = dir.join("c.7z");
        let extra = dir.join("extra.txt");
        std::fs::write(&extra, "extra").unwrap();
        add(&arc, "", &[extra]).unwrap();
        let names: Vec<String> = index(&arc).unwrap().iter().map(|i| i.path.clone()).collect();
        assert!(names.contains(&name.to_string()) && names.contains(&"extra.txt".to_string()), "{names:?}");
        let got = contents(&arc);
        assert_eq!(got.get(name).map(Vec::as_slice), Some(&b"colons"[..]));
        assert_eq!(got.get("extra.txt").map(Vec::as_slice), Some(&b"extra"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_to_7z_with_unusual_name_errors_and_keeps_original() {
        let dir = scratch("7z-unsafe-add");
        let good = dir.join("good.txt");
        let weird = dir.join("weird.txt");
        let extra = dir.join("extra.txt");
        std::fs::write(&good, "good").unwrap();
        std::fs::write(&weird, "weird").unwrap();
        std::fs::write(&extra, "extra").unwrap();
        let arc = dir.join("raw.7z");
        let plan = vec![(good.clone(), "good.txt".to_string()), (weird.clone(), "../evil.txt".to_string())];
        let packing = folderfox_archive::sevenz::Packing { level: 1, dict: None, password: None };
        let created = folderfox_archive::sevenz::create_observed(&arc, &plan, packing, &NoObserver).unwrap();
        assert_eq!(created, arc);
        let before = std::fs::read(&arc).unwrap();
        let err = add(&arc, "", &[extra]).unwrap_err();
        assert!(err.contains("пропущено") || err.contains("недопустим"), "{err}");
        assert_eq!(std::fs::read(&arc).unwrap(), before, "original archive must stay untouched");
        let leftovers: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(leftovers.len(), 4, "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_budget_rejects_oversize_and_no_space() {
        let d = std::env::temp_dir();
        assert!(check_extract_budget(10, &d, 5).is_err());
        assert!(check_extract_budget(1, &d, MAX_EXTRACT_BYTES).is_ok());
        if let Some((free, _)) = crate::fs::space_of(&d) {
            assert!(check_extract_budget(free.saturating_add(1 << 30), &d, u64::MAX).is_err());
        }
    }

    #[test]
    fn extract_all_keeps_existing_and_dedupes() {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("t.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip_path, &[("a.txt", b"zip")]).unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), "old").unwrap();
        extract_all(&zip_path, &out, false).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn single_file_archive(dir: &Path, ext: &str, name: &str, body: &str) -> PathBuf {
        let stamp = name.replace(['.', '/'], "_");
        let src = dir.join(format!("src-{ext}-{stamp}"));
        let _ = std::fs::remove_dir_all(&src);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join(name), body).unwrap();
        let arc = dir.join(format!("arc-{ext}-{stamp}.{ext}"));
        create(&arc, &[src.join(name)], Level::Store).unwrap();
        arc
    }

    #[test]
    fn extraction_conflict_replace_overwrites_regular_file_atomically() {
        for ext in ["zip", "tar", "7z"] {
            let dir = scratch(&format!("conflict-replace-{ext}"));
            let arc = single_file_archive(&dir, ext, "a.txt", "new");
            let out = dir.join("out");
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(out.join("a.txt"), "old").unwrap();
            std::fs::write(out.join("keep.txt"), "keep").unwrap();
            let asked = std::sync::Mutex::new(Vec::new());
            let cb = |name: &str, target: &Path| {
                asked.lock().unwrap().push((name.to_string(), target.to_path_buf()));
                ExtractConflict::Replace
            };
            extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
            assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "new", "{ext}");
            assert_eq!(std::fs::read_to_string(out.join("keep.txt")).unwrap(), "keep", "{ext}");
            let asked = asked.lock().unwrap();
            assert_eq!(asked.len(), 1, "{ext}");
            assert_eq!(asked[0].1, out.join("a.txt"), "{ext}");
            let names: Vec<String> =
                std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(names.len(), 2, "{ext}: temp left behind: {names:?}");
            assert!(names.iter().all(|n| !n.starts_with('.')), "{ext}: {names:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn extraction_conflict_skip_leaves_existing_file_untouched() {
        for ext in ["zip", "tar"] {
            let dir = scratch(&format!("conflict-skip-{ext}"));
            let src = dir.join("src");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("a.txt"), "new-a").unwrap();
            std::fs::write(src.join("b.txt"), "new-b").unwrap();
            let arc = dir.join(format!("mix.{ext}"));
            create(&arc, &[src.join("a.txt"), src.join("b.txt")], Level::Store).unwrap();
            let out = dir.join("out");
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(out.join("a.txt"), "old-a").unwrap();
            let cb = |_name: &str, target: &Path| {
                if target.ends_with("a.txt") { ExtractConflict::Skip } else { ExtractConflict::Rename }
            };
            extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
            assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old-a", "{ext}");
            assert_eq!(std::fs::read_to_string(out.join("b.txt")).unwrap(), "new-b", "{ext}");
            assert!(!out.join("a.txt (1)").exists(), "{ext}: skipped entry must not be extracted");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn extraction_conflict_rename_keeps_existing_and_both() {
        for ext in ["zip", "tar", "7z"] {
            let dir = scratch(&format!("conflict-rename-{ext}"));
            let arc = single_file_archive(&dir, ext, "a.txt", "new");
            let out = dir.join("out");
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(out.join("a.txt"), "old").unwrap();
            let asked = std::sync::Mutex::new(Vec::new());
            let cb = |name: &str, target: &Path| {
                asked.lock().unwrap().push((name.to_string(), target.to_path_buf()));
                ExtractConflict::Rename
            };
            extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
            assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old", "{ext}");
            assert_eq!(std::fs::read_to_string(out.join("a.txt (1)")).unwrap(), "new", "{ext}");
            assert_eq!(asked.lock().unwrap().len(), 1, "{ext}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn extraction_conflict_cancel_stops_without_touching_destination() {
        for ext in ["zip", "tar"] {
            let dir = scratch(&format!("conflict-cancel-{ext}"));
            let arc = single_file_archive(&dir, ext, "a.txt", "new");
            let out = dir.join("out");
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(out.join("a.txt"), "old").unwrap();
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let cb = |_name: &str, _target: &Path| {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ExtractConflict::Cancel
            };
            let err = extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap_err();
            assert!(folderfox_archive::is_cancelled(&err), "{ext}: {err}");
            assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "{ext}");
            assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old", "{ext}");
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "{ext}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn extraction_conflict_replace_never_overwrites_symlink_or_directory() {
        use std::os::unix::fs::symlink;
        let dir = scratch("conflict-symlink");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "outside").unwrap();
        let cb = |_name: &str, _target: &Path| ExtractConflict::Replace;

        let link_arc = single_file_archive(&dir, "zip", "a.txt", "new");
        symlink(&outside, out.join("a.txt")).unwrap();
        extract_all_interactive(&link_arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
        assert!(
            std::fs::symlink_metadata(out.join("a.txt")).unwrap().file_type().is_symlink(),
            "replace must never follow or overwrite a symlink"
        );
        assert_eq!(std::fs::read_to_string(out.join("a.txt (1)")).unwrap(), "new");

        std::fs::create_dir_all(out.join("b.txt")).unwrap();
        let dir_arc = single_file_archive(&dir, "zip", "b.txt", "bnew");
        extract_all_interactive(&dir_arc, &out, false, None, &NoObserver, Some(&cb)).unwrap();
        assert!(out.join("b.txt").is_dir(), "replace must never replace a directory");
        assert_eq!(std::fs::read_to_string(out.join("b.txt (1)")).unwrap(), "bnew");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_target_conflicts_replace_atomically() {
        for ext in ["zip", "tar"] {
            let dir = scratch(&format!("conflict-nested-{ext}"));
            let arc = single_file_archive(&dir, ext, "nested.txt", "new");
            let out = dir.join("out");
            std::fs::create_dir_all(out.join("sub")).unwrap();
            std::fs::write(out.join("sub/nested.txt"), "old").unwrap();
            let cb = |_name: &str, _target: &Path| ExtractConflict::Replace;
            let resolver = ExtractResolver::new(&cb);
            let wanted = |p: &str| {
                let c = clean(p);
                safe_archive_rel(&c).is_some().then_some(c)
            };
            let place = |p: &str| safe_rel(p).map(|r| out.join("sub").join(r));
            unpack_with_password(
                &arc,
                &out,
                &wanted,
                &place,
                MAX_EXTRACT_BYTES,
                None,
                None,
                &NoObserver,
                Some(&resolver),
            )
            .unwrap();
            resolver.finalize(None).unwrap();
            assert_eq!(std::fs::read_to_string(out.join("sub/nested.txt")).unwrap(), "new", "{ext}");
            assert_eq!(std::fs::read_dir(out.join("sub")).unwrap().count(), 1, "{ext}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn extraction_conflict_subfolder_dir_merges_with_existing_folder() {
        let dir = scratch("conflict-subfolder");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("x.txt"), "new").unwrap();
        let arc = dir.join("pack.zip");
        create(&arc, &[src.join("x.txt")], Level::Store).unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(out.join("pack")).unwrap();
        std::fs::write(out.join("pack/old.txt"), "old").unwrap();
        let asked = std::sync::Mutex::new(0usize);
        let cb = |_name: &str, _target: &Path| {
            *asked.lock().unwrap() += 1;
            ExtractConflict::Skip
        };
        extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb)).unwrap();
        assert_eq!(*asked.lock().unwrap(), 0, "existing folder must not ask");
        assert_eq!(std::fs::read_to_string(out.join("pack/old.txt")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(out.join("pack/x.txt")).unwrap(), "new");
        assert!(!out.join("pack (1)").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// RAR and ISO do not ask about single files, so the folder itself is
    /// asked about; the other formats merge into it (see the tests around).
    #[test]
    fn rar_and_iso_ask_before_an_existing_folder() {
        for ext in ["rar", "iso"] {
            let dir = scratch(&format!("conflict-folder-{ext}"));
            // Never read when the answer stops the extraction first.
            let arc = dir.join(format!("pack.{ext}"));
            std::fs::write(&arc, b"not an archive").unwrap();
            let out = dir.join("out");
            std::fs::create_dir_all(out.join("pack")).unwrap();
            std::fs::write(out.join("pack/old.txt"), "old").unwrap();
            let asked = std::sync::Mutex::new(Vec::new());
            let run = |answer: ExtractConflict| {
                let cb = |_name: &str, target: &Path| {
                    asked.lock().unwrap().push(target.to_path_buf());
                    answer
                };
                extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb))
            };
            assert_eq!(run(ExtractConflict::Skip).unwrap(), out.join("pack"), "{ext}");
            assert!(folderfox_archive::is_cancelled(&run(ExtractConflict::Cancel).unwrap_err()), "{ext}");
            assert_eq!(*asked.lock().unwrap(), [out.join("pack"), out.join("pack")], "{ext}");
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "{ext}");
            assert_eq!(std::fs::read_dir(out.join("pack")).unwrap().count(), 1, "{ext}");

            // "Keep both" and "Replace" unpack next to the folder, never into it.
            for answer in [ExtractConflict::Rename, ExtractConflict::Replace] {
                let cb = |_: &str, _: &Path| answer;
                let resolver = ExtractResolver::new(&cb);
                assert_eq!(resolver.resolve_unmerged_folder(&out.join("pack")).unwrap(), Some(out.join("pack (1)")));
                assert_eq!(resolver.resolve(&out.join("pack"), true).unwrap(), Some(out.join("pack (1)")));
            }
            // A free name needs no question.
            let never = |_: &str, _: &Path| -> ExtractConflict { panic!("asked about a free name") };
            let resolver = ExtractResolver::new(&never);
            assert_eq!(resolver.resolve_unmerged_folder(&out.join("new")).unwrap(), Some(out.join("new")));
            assert_eq!(resolver.resolve(&out.join("pack"), true).unwrap(), Some(out.join("pack")));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn extract_to_folder_merges_existing_dirs_without_conflict() {
        for ext in ["zip", "tar.gz"] {
            let dir = scratch(&format!("extract-folder-merge-{ext}"));
            let src = dir.join("foo");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("a.txt"), "payload").unwrap();
            let arc = dir.join(format!("foo.{ext}"));
            create(&arc, &[src], Level::Store).unwrap();
            let out = dir.join("out");
            std::fs::create_dir_all(out.join("foo")).unwrap();
            std::fs::write(out.join("foo/keep.txt"), "keep").unwrap();
            let asked = std::sync::Mutex::new(Vec::new());
            let cb = |name: &str, target: &Path| {
                asked.lock().unwrap().push((name.to_string(), target.to_path_buf()));
                ExtractConflict::Skip
            };
            extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb)).unwrap();
            assert!(
                asked.lock().unwrap().is_empty(),
                "{ext}: conflicts asked for existing directories: {:?}",
                asked.lock().unwrap()
            );
            assert_eq!(std::fs::read_to_string(out.join("foo/a.txt")).unwrap(), "payload", "{ext}");
            assert_eq!(std::fs::read_to_string(out.join("foo/keep.txt")).unwrap(), "keep", "{ext}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn extract_here_into_symlinked_destination_root() {
        use std::os::unix::fs::symlink;
        let dir = scratch("symlink-dest-root");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.join("link");
        symlink(&real, &link).unwrap();

        let zip = dir.join("pack.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("sub/a.txt", b"ok")]).unwrap();
        extract_all(&zip, &link, false).unwrap();
        assert_eq!(std::fs::read_to_string(real.join("sub/a.txt")).unwrap(), "ok");

        let src = dir.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/b.txt"), "tar-ok").unwrap();
        let tar = dir.join("pack.tar");
        create(&tar, &[src], Level::Store).unwrap();
        extract_all(&tar, &link, false).unwrap();
        assert_eq!(std::fs::read_to_string(real.join("src/sub/b.txt")).unwrap(), "tar-ok");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypted_archive_entries_are_marked_in_listing() {
        let dir = scratch("list-encrypted");
        let enc = dir.join("enc.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&enc, "secret.txt", b"hidden", "pw").unwrap();
        let root = list(&enc, "").unwrap();
        let item = root.iter().find(|e| e.name == "secret.txt").unwrap();
        assert!(item.encrypted, "AES ZIP entry must carry the lock flag");
        let plain = dir.join("plain.zip");
        folderfox_archive::zip_arc::write_memory_entries(&plain, &[("plain.txt", b"ok")]).unwrap();
        let root = list(&plain, "").unwrap();
        assert!(root.iter().all(|e| !e.encrypted), "plain ZIP entry must not carry the lock flag");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_zip_with_password_roundtrip() {
        let dir = scratch("zip-pw");
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "A").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "B").unwrap();
        let sources = [dir.join("src/a.txt"), dir.join("src/sub")];
        let arc = dir.join("p.zip");
        let secret = Packing { password: Some("pw-7".into()), ..Default::default() };
        create_with(&arc, &sources, &secret, &NoObserver).unwrap();
        let out = dir.join("o1");
        std::fs::create_dir_all(&out).unwrap();
        assert!(is_password_error(&extract_all(&arc, &out, false).unwrap_err()));
        let err = extract_all_with_password(&arc, &out, false, Some("bad")).unwrap_err();
        assert!(is_password_error(&err), "{err}");
        extract_all_with_password(&arc, &out, false, Some("pw-7")).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("sub/b.txt")).unwrap(), "B");
        // Tar has no encryption: refused, nothing written.
        let tgz = dir.join("p.tar.gz");
        assert!(create_with(&tgz, &sources, &secret, &NoObserver).is_err());
        assert!(!tgz.exists());
        assert!(supports_password("a.ZIP") && !supports_password("a.tar.gz"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_to_encrypted_zip_without_password_is_refused() {
        let dir = scratch("zip-add-enc");
        let arc = dir.join("enc.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&arc, "secret.txt", b"hidden", "pw").unwrap();
        let before = std::fs::read(&arc).unwrap();
        let src = dir.join("public.txt");
        std::fs::write(&src, "plain").unwrap();
        let err = add(&arc, "", &[src]).unwrap_err();
        assert!(is_password_error(&err), "{err}");
        assert_eq!(std::fs::read(&arc).unwrap(), before);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct CancelAfterFiles(std::sync::atomic::AtomicUsize, usize);
    impl Observer for CancelAfterFiles {
        fn cancelled(&self) -> bool {
            self.0.load(std::sync::atomic::Ordering::Relaxed) >= self.1
        }
        fn file_done(&self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Text that packs, and bytes that do not.
    fn pack_samples(dir: &Path) -> Vec<PathBuf> {
        std::fs::create_dir_all(dir.join("src/пусто")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "строка\n".repeat(50_000)).unwrap();
        std::fs::write(dir.join("src/b.txt"), "").unwrap();
        let mut x = 1u64;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (x >> 56) as u8
        })
        .take(2_500_000)
        .collect();
        std::fs::write(dir.join("src/n.bin"), noise).unwrap();
        vec![dir.join("src")]
    }

    fn assert_same(dir: &Path, out: &Path) {
        for f in ["a.txt", "b.txt", "n.bin"] {
            assert!(std::fs::read(dir.join("src").join(f)).unwrap() == std::fs::read(out.join("src").join(f)).unwrap(), "{f}");
        }
        assert!(out.join("src/пусто").is_dir());
    }

    #[test]
    fn sevenz_with_a_dictionary_and_a_password() {
        let dir = scratch("7z-new");
        let sources = pack_samples(&dir);
        let arc = dir.join("a.7z");
        let how = Packing { password: Some("pw".into()), dict: Some(16 << 20), level: Level::Max, volume: None };
        assert_eq!(create_with(&arc, &sources, &how, &NoObserver).unwrap(), arc);
        assert!(list(&arc, "src").unwrap().iter().any(|e| e.name == "a.txt"));
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        for wrong in [None, Some("no")] {
            let err = extract_all_with_password(&arc, &out, false, wrong).unwrap_err();
            assert!(is_password_error(&err), "{err}");
        }
        let out = dir.join("out2");
        std::fs::create_dir_all(&out).unwrap();
        extract_all_with_password(&arc, &out, false, Some("pw")).unwrap();
        assert_same(&dir, &out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_archive_in_parts_is_made_and_read() {
        let dir = scratch("parts");
        let sources = pack_samples(&dir);
        for ext in ["7z", "zip"] {
            let arc = dir.join(format!("a.{ext}"));
            let how = Packing { volume: Some(1 << 20), ..Default::default() };
            let first = create_with(&arc, &sources, &how, &NoObserver).unwrap();
            assert_eq!(first, dir.join(format!("a.{ext}.001")));
            assert!(!arc.exists() && dir.join(format!("a.{ext}.003")).is_file());
            assert!(!writable(&first) && is_archive_name(&format!("a.{ext}.001")));
            if ext == "zip" {
                let items = index(&first).unwrap();
                let files: Vec<_> = items.iter().filter(|i| !i.is_dir).collect();
                assert!(!files.is_empty());
                assert!(
                    files.iter().all(|i| i.compressed.is_some()),
                    "multi-part zip must report compressed sizes for every file"
                );
            }
            let out = dir.join(format!("out-{ext}"));
            std::fs::create_dir_all(&out).unwrap();
            extract_all(&first, &out, false).unwrap();
            assert_same(&dir, &out);
            // Never over the parts of another archive.
            assert!(create_with(&arc, &sources, &how, &NoObserver).is_err());
        }
        // A small one stays whole; tar has no parts.
        let how = Packing { volume: Some(1 << 30), ..Default::default() };
        assert_eq!(create_with(&dir.join("s.7z"), &sources, &how, &NoObserver).unwrap(), dir.join("s.7z"));
        assert!(create_with(&dir.join("s.tar.gz"), &sources, &how, &NoObserver).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_7z_leaves_nothing() {
        let dir = scratch("7z-cancel");
        let sources = pack_samples(&dir);
        let err = create_with(&dir.join("c.7z"), &sources, &Packing::default(), &CancelAfterFiles(0.into(), 1)).unwrap_err();
        assert!(folderfox_archive::is_cancelled(&err), "{err}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_extraction_keeps_finished_files_only() {
        let dir = scratch("cancel");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("src/f{i}.txt")), vec![b'x'; 200_000]).unwrap();
        }
        let sources: Vec<PathBuf> = (0..5).map(|i| dir.join(format!("src/f{i}.txt"))).collect();
        for ext in ["tar.gz", "zip"] {
            let arc = dir.join(format!("c.{ext}"));
            create(&arc, &sources, Level::Fast).unwrap();
            let out = dir.join(format!("out-{ext}"));
            std::fs::create_dir_all(&out).unwrap();
            let obs = CancelAfterFiles(0.into(), 2);
            let err = extract_all_observed(&arc, &out, false, None, &obs).unwrap_err();
            assert!(folderfox_archive::is_cancelled(&err), "{ext}: {err}");
            let sizes: Vec<u64> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).collect();
            assert_eq!(sizes.len(), 2, "{ext}");
            assert!(sizes.iter().all(|s| *s == 200_000), "{ext}: partial file left");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_rar_in_a_path_like_list() {
        let dir = scratch("rarfind");
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        let write_exe = |p: &Path, exec: bool| {
            std::fs::write(p, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 })).unwrap();
            }
            let _ = exec;
        };
        assert_eq!(find_binary_in([a.clone(), b.clone()], &["rar"]), None);
        write_exe(&b.join("rar"), true);
        write_exe(&c.join("rar"), true);
        assert_eq!(find_binary_in([a.clone(), b.clone(), c.clone()], &["rar"]), Some(b.join("rar")));
        // A folder named like the program is not the program.
        std::fs::create_dir_all(a.join("rar")).unwrap();
        assert_eq!(find_binary_in([a.clone(), c.clone()], &["rar"]), Some(c.join("rar")));
        #[cfg(unix)]
        {
            std::fs::remove_file(b.join("rar")).unwrap();
            write_exe(&b.join("rar"), false);
            assert_eq!(find_binary_in([b.clone()], &["rar"]), None, "not executable");
        }
        // Names are tried per folder in order.
        write_exe(&a.join("Rar.exe"), true);
        assert_eq!(find_binary_in([a.clone()], &["Rar.exe", "rar.exe"]), Some(a.join("Rar.exe")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rar_command_line_has_no_shell_and_levels_map() {
        let args = rar_args(Path::new("/o/a.rar"), &[PathBuf::from("/s/x y"), PathBuf::from("/s/-z")], &Packing { level: Level::Max, password: Some("p w".into()), ..Default::default() });
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..3], ["a", "-ep1", "-idq"]);
        assert!(args.contains(&"-m5".to_string()) && args.contains(&"-hpp w".to_string()));
        let dashes = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[dashes + 1..], ["/o/a.rar", "/s/x y", "/s/-z"]);
        let plain = rar_args(Path::new("a.rar"), &[], &Packing { level: Level::Store, password: Some(String::new()), volume: Some(5_000_000), ..Default::default() });
        assert!(plain.iter().any(|a| a == "-m0") && !plain.iter().any(|a| a.to_string_lossy().starts_with("-hp")));
    }

    /// Observer that asks to cancel from the `n`-th check on.
    struct CancelAfter(std::sync::atomic::AtomicUsize, usize);
    impl Observer for CancelAfter {
        fn cancelled(&self) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= self.1
        }
    }

    fn rewrite_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-arc-rw-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn big() -> Vec<u8> {
        (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
    }

    /// Content of every file entry (and the folder names) of a readable archive.
    fn contents(arc: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let dest = arc.with_extension("out");
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::create_dir_all(&dest).unwrap();
        for it in index(arc).unwrap().iter() {
            if it.is_dir {
                out.insert(format!("{}/", it.path), Vec::new());
            } else {
                let got = extract(arc, &it.path, &dest).unwrap();
                out.insert(it.path.clone(), std::fs::read(&got).unwrap());
                std::fs::remove_file(got).unwrap();
            }
        }
        let _ = std::fs::remove_dir_all(&dest);
        out
    }

    fn no_leftovers(dir: &Path, expected: usize) {
        let n = std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.path().is_file()).count();
        assert_eq!(n, expected, "temp files left in {}", dir.display());
    }

    #[test]
    fn remove_from_zip_and_targz_keeps_the_rest() {
        let dir = rewrite_dir("remove");
        let blob = big();
        let entries: Vec<(&str, &[u8])> = vec![
            ("keep.txt", b"keep me"),
            ("d/", b""),
            ("d/a.txt", b"aaa"),
            ("d/sub/b.txt", b"bbb"),
            ("e/c.bin", &blob),
            ("z.txt", b"zzz"),
        ];
        let zip = dir.join("t.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &entries).unwrap();
        let tgz = dir.join("t.tar.gz");
        let files: Vec<(&str, &[u8])> = entries.iter().filter(|(n, _)| !n.ends_with('/')).cloned().collect();
        folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &files).unwrap();
        for arc in [&zip, &tgz] {
            let before = contents(arc);
            // A file, a whole folder and a name that is not there.
            remove_observed(arc, &["z.txt".into(), "d".into(), "nope".into()], &NoObserver).unwrap();
            let after = contents(arc);
            let mut want = before.clone();
            want.retain(|k, _| k != "z.txt" && k != "d/" && !k.starts_with("d/"));
            assert_eq!(after, want, "{}", arc.display());
            assert_eq!(after["e/c.bin"], blob);
            assert_eq!(after["keep.txt"], b"keep me");
        }
        // Removing the last entries leaves a valid, empty archive.
        remove_observed(&zip, &["keep.txt".into(), "e".into()], &NoObserver).unwrap();
        assert!(index(&zip).unwrap().is_empty());
        no_leftovers(&dir, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_entries_are_copied_raw() {
        let dir = rewrite_dir("raw");
        let blob = big();
        let zip = dir.join("r.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("a.bin", &blob), ("b.txt", b"b")]).unwrap();
        let raw = |p: &Path, name: &str| {
            let mut z = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
            let at = (0..z.len()).find(|&i| z.by_index_raw(i).unwrap().name().unwrap() == name).unwrap();
            let mut e = z.by_index_raw(at).unwrap();
            let mut v = Vec::new();
            io::Read::read_to_end(&mut e, &mut v).unwrap();
            (v, e.crc32(), e.compressed_size())
        };
        let before = raw(&zip, "a.bin");
        remove_observed(&zip, &["b.txt".into()], &NoObserver).unwrap();
        assert_eq!(raw(&zip, "a.bin"), before, "compressed bytes must be copied as they are");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_rewrite_leaves_the_archive_untouched() {
        let dir = rewrite_dir("cancel");
        let blob = big();
        let files: Vec<(&str, &[u8])> = vec![("a.txt", b"a"), ("b.bin", &blob), ("c.txt", b"c"), ("d.txt", b"d")];
        let zip = dir.join("c.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &files).unwrap();
        let tgz = dir.join("c.tar.gz");
        folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &files).unwrap();
        for arc in [&zip, &tgz] {
            let bytes = std::fs::read(arc).unwrap();
            // Cancel at the very start, and part-way through the entries.
            for after in [0usize, 2] {
                let obs = CancelAfter(Default::default(), after);
                let err = remove_observed(arc, &["a.txt".into()], &obs).unwrap_err();
                assert!(folderfox_archive::is_cancelled(&err), "{err}");
                assert_eq!(std::fs::read(arc).unwrap(), bytes, "{}", arc.display());
            }
        }
        no_leftovers(&dir, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_inside_zip_and_targz() {
        let dir = rewrite_dir("rename");
        let files: Vec<(&str, &[u8])> = vec![("top.txt", b"t"), ("d/a.txt", b"a"), ("d/sub/b.txt", b"b"), ("other.txt", b"o")];
        let zip = dir.join("n.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &files).unwrap();
        let tgz = dir.join("n.tar.gz");
        folderfox_archive::tar_arc::write_tar_gz_memory(&tgz, &files).unwrap();
        for arc in [&zip, &tgz] {
            assert_eq!(rename_inner(arc, "d", "e", &NoObserver).unwrap(), "e");
            assert_eq!(rename_inner(arc, "top.txt", "new.txt", &NoObserver).unwrap(), "new.txt");
            let got = contents(arc);
            let names: Vec<&str> = got.keys().map(String::as_str).collect();
            assert_eq!(names, ["e/", "e/a.txt", "e/sub/", "e/sub/b.txt", "new.txt", "other.txt"], "{}", arc.display());
            assert_eq!(got["e/sub/b.txt"], b"b");
            // Taken names and bad names are refused, the archive stays.
            assert!(rename_inner(arc, "new.txt", "other.txt", &NoObserver).is_err());
            assert!(rename_inner(arc, "new.txt", "../x", &NoObserver).is_err());
            assert!(rename_inner(arc, "new.txt", "a/b", &NoObserver).is_err());
            assert_eq!(contents(arc), got);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_only_formats_refuse_changes() {
        let dir = rewrite_dir("ro");
        let gz = dir.join("a.txt.gz");
        std::fs::write(&gz, b"not really gzip").unwrap();
        assert!(!writable(&gz));
        assert_eq!(remove_observed(&gz, &["a.txt".into()], &NoObserver).unwrap_err(), read_only_error());
        assert_eq!(rename_inner(&dir.join("x.rar"), "a", "b", &NoObserver).unwrap_err(), read_only_error());
        assert!(rewritable(&dir.join("x.7z")) && !rewritable(&dir.join("x.7z.001")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_from_7z_keeps_the_rest() {
        let dir = rewrite_dir("7z-remove");
        let blob = big();
        std::fs::create_dir_all(dir.join("src/d/sub")).unwrap();
        std::fs::create_dir_all(dir.join("src/e")).unwrap();
        std::fs::write(dir.join("src/keep.txt"), "keep me").unwrap();
        std::fs::write(dir.join("src/z.txt"), "zzz").unwrap();
        std::fs::write(dir.join("src/d/a.txt"), "aaa").unwrap();
        std::fs::write(dir.join("src/d/sub/b.txt"), "bbb").unwrap();
        std::fs::write(dir.join("src/e/c.bin"), &blob).unwrap();
        let arc = dir.join("t.7z");
        let sources = [
            dir.join("src/keep.txt"),
            dir.join("src/z.txt"),
            dir.join("src/d"),
            dir.join("src/e"),
        ];
        create(&arc, &sources, Level::Fast).unwrap();
        let before = contents(&arc);
        remove_observed(&arc, &["z.txt".into(), "d".into(), "nope".into()], &NoObserver).unwrap();
        let after = contents(&arc);
        let mut want = before;
        want.retain(|k, _| k != "z.txt" && k != "d/" && !k.starts_with("d/"));
        assert_eq!(after, want);
        assert_eq!(after["e/c.bin"], blob);
        assert_eq!(after["keep.txt"], b"keep me");
        // Removing what is left leaves a valid, empty archive.
        remove_observed(&arc, &["keep.txt".into(), "e".into()], &NoObserver).unwrap();
        assert!(index(&arc).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2); // t.7z and src
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_inside_7z() {
        let dir = rewrite_dir("7z-rename");
        std::fs::create_dir_all(dir.join("src/d/sub")).unwrap();
        std::fs::write(dir.join("src/top.txt"), "t").unwrap();
        std::fs::write(dir.join("src/d/a.txt"), "a").unwrap();
        std::fs::write(dir.join("src/d/sub/b.txt"), "b").unwrap();
        std::fs::write(dir.join("src/other.txt"), "o").unwrap();
        let arc = dir.join("n.7z");
        let sources = [dir.join("src/top.txt"), dir.join("src/d"), dir.join("src/other.txt")];
        create(&arc, &sources, Level::Fast).unwrap();
        assert_eq!(rename_inner(&arc, "d", "e", &NoObserver).unwrap(), "e");
        assert_eq!(rename_inner(&arc, "top.txt", "new.txt", &NoObserver).unwrap(), "new.txt");
        let got = contents(&arc);
        let names: Vec<&str> = got.keys().map(String::as_str).collect();
        assert_eq!(names, ["e/", "e/a.txt", "e/sub/", "e/sub/b.txt", "new.txt", "other.txt"]);
        assert_eq!(got["e/sub/b.txt"], b"b");
        // Taken names and bad names are refused, the archive stays.
        assert!(rename_inner(&arc, "new.txt", "other.txt", &NoObserver).is_err());
        assert!(rename_inner(&arc, "new.txt", "../x", &NoObserver).is_err());
        assert!(rename_inner(&arc, "new.txt", "a/b", &NoObserver).is_err());
        assert_eq!(contents(&arc), got);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_or_corrupted_7z_rewrite_leaves_original() {
        let dir = rewrite_dir("7z-cancel");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let blob = big();
        std::fs::write(dir.join("src/a.txt"), "a").unwrap();
        std::fs::write(dir.join("src/b.bin"), &blob).unwrap();
        std::fs::write(dir.join("src/c.txt"), "c").unwrap();
        std::fs::write(dir.join("src/d.txt"), "d").unwrap();
        let arc = dir.join("c.7z");
        let sources = [
            dir.join("src/a.txt"),
            dir.join("src/b.bin"),
            dir.join("src/c.txt"),
            dir.join("src/d.txt"),
        ];
        create(&arc, &sources, Level::Fast).unwrap();
        let bytes = std::fs::read(&arc).unwrap();
        for after in [0usize, 2, 4] {
            let obs = CancelAfter(Default::default(), after);
            let err = remove_observed(&arc, &["a.txt".into()], &obs).unwrap_err();
            assert!(folderfox_archive::is_cancelled(&err), "{err}");
            assert_eq!(std::fs::read(&arc).unwrap(), bytes);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2); // c.7z and src
        }
        // A damaged archive fails before anything is touched.
        std::fs::write(&arc, b"not a 7z archive").unwrap();
        let bad = std::fs::read(&arc).unwrap();
        assert!(remove_observed(&arc, &["a.txt".into()], &NoObserver).is_err());
        assert_eq!(std::fs::read(&arc).unwrap(), bad);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypted_7z_refuses_rewrite_without_changes() {
        let dir = rewrite_dir("7z-enc-rw");
        let src = dir.join("secret.txt");
        std::fs::write(&src, "hidden").unwrap();
        let arc = dir.join("enc.7z");
        let how = Packing { password: Some("pw".into()), ..Default::default() };
        create_with(&arc, &[src], &how, &NoObserver).unwrap();
        let bytes = std::fs::read(&arc).unwrap();
        let err = remove_observed(&arc, &["secret.txt".into()], &NoObserver).unwrap_err();
        assert!(is_password_error(&err), "{err}");
        assert_eq!(std::fs::read(&arc).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2); // enc.7z and secret.txt
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrite_keeps_unsafe_entries_it_never_listed() {
        let dir = rewrite_dir("slip");
        let zip = dir.join("s.zip");
        folderfox_archive::zip_arc::write_memory_entries(
            &zip,
            &[("d/ok.txt", b"ok"), ("d/../../evil.txt", b"evil"), ("other.txt", b"o")],
        )
        .unwrap();
        // The unsafe name is not listed, so it is neither extracted nor removed.
        assert!(index(&zip).unwrap().iter().all(|i| !i.path.contains("..")));
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let err = extract(&zip, "d", &out).unwrap_err();
        assert!(err.contains("пропущено"), "{err}");
        assert!(!dir.join("evil.txt").exists() && !out.join("evil.txt").exists());
        remove_observed(&zip, &["d".into()], &NoObserver).unwrap();
        let names: Vec<String> = folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert_eq!(names, ["d/../../evil.txt", "other.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn rewrite_keeps_mode_and_symlink() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = rewrite_dir("mode");
        let real = dir.join("real.zip");
        folderfox_archive::zip_arc::write_memory_entries(&real, &[("a.txt", b"a"), ("b.txt", b"b")]).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.join("link.zip");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        remove_observed(&link, &["a.txt".into()], &NoObserver).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        let names: Vec<String> = folderfox_archive::zip_arc::list(&real).unwrap().into_iter().map(|i| i.path).collect();
        assert_eq!(names, ["b.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_locks_on_one_archive_serialize() {
        let dir = rewrite_dir("lock");
        let arc = dir.join("l.zip");
        let first = lock_archive(&arc, &NoObserver).unwrap();
        // A second taker is cancelled while it waits.
        let err = lock_archive(&arc, &CancelAfter(Default::default(), 1)).err().unwrap();
        assert!(folderfox_archive::is_cancelled(&err));
        drop(first);
        assert!(lock_archive(&arc, &NoObserver).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn password_word_in_a_file_name_is_not_a_password_error() {
        // Plain error strings naming a password-looking file must not prompt.
        for text in [
            "failed to create directory: /tmp/password/secret.txt",
            "password.txt: permission denied",
            "decrypt failed for /tmp/password.dat",
            "cannot read password archive file",
        ] {
            assert!(!is_password_error(text), "{text}");
        }
        let dir = scratch("password-name");
        let arc = dir.join("names.zip");
        folderfox_archive::zip_arc::write_memory_entries(&arc, &[("a/password/secret.txt", b"x")]).unwrap();
        let out = dir.join("out");
        std::fs::create_dir_all(out.join("a")).unwrap();
        std::fs::write(out.join("a/password"), b"file").unwrap();
        let cb = |_: &str, _: &Path| ExtractConflict::Rename;
        // Existing folder "a" merges; the file where "a/password" belongs fails
        // with its path, which contains the word "password".
        let err = extract_all_interactive(&arc, &out, false, None, &NoObserver, Some(&cb)).unwrap_err();
        assert!(err.contains("password"), "{err}");
        assert!(!is_password_error(&err), "filename must not trigger password: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_extraction_materializes_hardlinks_and_warns_about_skips() {
        struct Warnings(std::sync::Mutex<Vec<String>>);
        impl Observer for Warnings {
            fn warning(&self, message: &str) {
                self.0.lock().unwrap().push(message.to_string());
            }
        }
        let dir = scratch("tar-links");
        let arc = dir.join("links.tar");
        {
            let mut b = tar::Builder::new(std::fs::File::create(&arc).unwrap());
            let mut h = tar::Header::new_gnu();
            h.set_size(6);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            b.append_data(&mut h, "orig.txt", &b"shared"[..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Link);
            b.append_link(&mut h, "link.txt", "orig.txt").unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o777);
            h.set_entry_type(tar::EntryType::Symlink);
            b.append_link(&mut h, "sym.txt", "orig.txt").unwrap();
            drop(b.into_inner().unwrap());
        }
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let obs = Warnings(std::sync::Mutex::new(Vec::new()));
        extract_all_observed(&arc, &out, false, None, &obs).unwrap();
        assert_eq!(std::fs::read(out.join("orig.txt")).unwrap(), b"shared");
        assert_eq!(std::fs::read(out.join("link.txt")).unwrap(), b"shared");
        assert!(!out.join("sym.txt").exists());
        let warnings = obs.0.lock().unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("sym.txt: "), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_if_password_error_keeps_preexisting_directory() {
        let dir = scratch("pw-drop");
        let existing = dir.join("existing");
        std::fs::create_dir_all(&existing).unwrap();
        drop_if_password_error(&folderfox_archive::ArchiveError::PasswordRequired, &existing, false);
        assert!(existing.is_dir(), "pre-existing destination must survive");
        let fresh = dir.join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        drop_if_password_error(&folderfox_archive::ArchiveError::PasswordRequired, &fresh, true);
        assert!(!fresh.exists(), "folder created by extraction is removed");
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        drop_if_password_error(
            &folderfox_archive::ArchiveError::Other("password.txt: denied".into()),
            &other,
            true,
        );
        assert!(other.is_dir(), "non-password errors never remove anything");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypted_zip_password_error_keeps_preexisting_empty_folder() {
        let dir = scratch("pw-merge");
        let arc = dir.join("secret.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&arc, "a.txt", b"x", "pw").unwrap();
        let out = dir.join("out");
        let existing = out.join("secret");
        std::fs::create_dir_all(&existing).unwrap();
        let cb = |_: &str, _: &Path| ExtractConflict::Rename;
        let err = extract_all_interactive(&arc, &out, true, None, &NoObserver, Some(&cb)).unwrap_err();
        assert!(is_password_error(&err), "{err}");
        assert!(existing.is_dir(), "merged empty folder must survive a password error");
        let err = extract_all(&arc, &out, true).unwrap_err();
        assert!(is_password_error(&err), "{err}");
        assert!(existing.is_dir());
        assert!(!out.join("secret (1)").exists(), "fresh folder for retry is removed");
        let flat = dir.join("flat");
        std::fs::create_dir_all(&flat).unwrap();
        let err = extract_all(&arc, &flat, false).unwrap_err();
        assert!(is_password_error(&err), "{err}");
        assert!(flat.is_dir(), "pre-existing destination folder must survive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_archive_replace_cannot_remove_a_directory() {
        let dir = scratch("stale-replace-dir");
        let docs = dir.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("keep.txt"), b"keep").unwrap();
        let file = dir.join("incoming");
        std::fs::write(&file, b"new").unwrap();
        for name in ["t.zip", "t.tar.gz", "t.7z"] {
            let arc = dir.join(name);
            create(&arc, std::slice::from_ref(&docs), Level::Normal).unwrap();
            let added = add_observed_with_names_and_record(
                0,
                &arc,
                "",
                &[(file.clone(), "docs".into())],
                &["docs".into()],
                &NoObserver,
            )
            .unwrap();
            assert_ne!(added[0], "docs");
            let got = contents(&arc);
            assert_eq!(got["docs/keep.txt"], b"keep");
            assert_eq!(got[&added[0]], b"new");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_with_names_replaces_and_renames_without_duplicates() {
        let dir = scratch("named-add");
        let zip = dir.join("t.zip");
        folderfox_archive::zip_arc::write_memory_entries(&zip, &[("readme.txt", b"old")]).unwrap();
        let src = dir.join("readme.txt");
        std::fs::write(&src, b"new").unwrap();

        // Explicit replace: old entry is dropped, new content appended once.
        add_observed_with_names_and_record(
            0,
            &zip,
            "",
            &[(src.clone(), "readme.txt".to_string())],
            &["readme.txt".to_string()],
            &NoObserver,
        )
        .unwrap();
        let names: Vec<String> = folderfox_archive::zip_arc::list(&zip).unwrap().into_iter().map(|i| i.path).collect();
        assert_eq!(names.iter().filter(|n| *n == "readme.txt").count(), 1, "{names:?}");
        let got = contents(&zip);
        assert_eq!(got.get("readme.txt").map(Vec::as_slice), Some(&b"new"[..]));

        // Explicit rename target: original stays, new entry gets the new name.
        add_observed_with_names_and_record(
            0,
            &zip,
            "",
            &[(src.clone(), "readme (2).txt".to_string())],
            &[],
            &NoObserver,
        )
        .unwrap();
        let got = contents(&zip);
        assert_eq!(got.get("readme.txt").map(Vec::as_slice), Some(&b"new"[..]));
        assert_eq!(got.get("readme (2).txt").map(Vec::as_slice), Some(&b"new"[..]));

        // Replace inside an inner folder leaves sibling entries intact.
        let nested = dir.join("nested.zip");
        folderfox_archive::zip_arc::write_memory_entries(
            &nested,
            &[("in/readme.txt", b"old"), ("in/keep.txt", b"k")],
        )
        .unwrap();
        add_observed_with_names_and_record(
            0,
            &nested,
            "in",
            &[(src.clone(), "readme.txt".to_string())],
            &["in/readme.txt".to_string()],
            &NoObserver,
        )
        .unwrap();
        let got = contents(&nested);
        assert_eq!(got.get("in/readme.txt").map(Vec::as_slice), Some(&b"new"[..]));
        assert_eq!(got.get("in/keep.txt").map(Vec::as_slice), Some(&b"k"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_cache_is_bounded_by_archives_and_entries() {
        fn entry(path: &str, count: usize) -> CacheEntry {
            let items = (0..count)
                .map(|i| Item {
                    path: format!("f{i}"),
                    is_dir: false,
                    size: 0,
                    modified: None,
                    encrypted: false,
                    compressed: None,
                })
                .collect();
            (PathBuf::from(path), None, 0, Arc::new(items))
        }
        let mut cache = Vec::new();
        for i in 0..10 {
            cache_push_bounded(&mut cache, entry(&format!("a{i}.zip"), 2), 8, 1000);
        }
        assert_eq!(cache.len(), 8);
        assert_eq!(cache[0].0, PathBuf::from("a2.zip"));
        assert_eq!(cache.last().unwrap().0, PathBuf::from("a9.zip"));

        let mut cache = Vec::new();
        for i in 0..4 {
            cache_push_bounded(&mut cache, entry(&format!("b{i}.zip"), 3), 8, 7);
        }
        let total: usize = cache.iter().map(|(_, _, _, idx)| idx.len()).sum();
        assert!(total <= 7, "cached entries {total}");
        assert!(cache.len() <= 2, "cache size {}", cache.len());
        assert_eq!(cache.last().unwrap().0, PathBuf::from("b3.zip"));

        let mut cache = Vec::new();
        cache_push_bounded(&mut cache, entry("small.zip", 2), 8, 7);
        cache_push_bounded(&mut cache, entry("huge.iso", 50), 8, 7);
        assert_eq!(cache.len(), 1, "most recent oversized archive stays cached alone");
        assert_eq!(cache[0].0, PathBuf::from("huge.iso"));
        assert_eq!(CACHE_MAX_ARCHIVES, 8);
        assert_eq!(CACHE_MAX_ENTRIES, 250_000);
    }
}
