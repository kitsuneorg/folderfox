//! TAR archive reading, extraction, and creation (plain, `.gz`, `.zst`, `.xz`, `.bz2`)
//! inside `folderfox-archive` (`FEN-010`).

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::streams::{Comp, compress_file, open_stream};
use crate::{ArchiveError, ArchiveItem, Observer};

/// Copies an entry's header while preserving the logical size from PAX / GNU
/// extensions (plain header size fields truncate sizes above 8 GiB).
fn copied_header<R: io::Read>(e: &tar::Entry<'_, R>) -> tar::Header {
    let mut h = e.header().clone();
    h.set_size(e.size());
    h
}

/// Lists file and directory entries inside a TAR (optionally compressed) archive.
/// Non-regular entries (symlinks, hardlinks, PAX global headers) are skipped so
/// tarballs created by `tar` or `git archive` remain browsable and editable.
pub fn list(arc: &Path, comp: Comp) -> Result<Vec<ArchiveItem>, String> {
    let mut ar = tar::Archive::new(open_stream(arc, comp)?);
    let mut out = Vec::new();
    for e in ar.entries().map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let h = e.header();
        let et = h.entry_type();
        if !(et.is_file() || et.is_dir()) {
            continue;
        }
        let path = e.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        out.push(ArchiveItem {
            path,
            is_dir: et.is_dir(),
            size: e.size(),
            compressed_size: None,
            modified: h.mtime().ok().map(|t| UNIX_EPOCH + Duration::from_secs(t)),
            encrypted: false,
        });
    }
    Ok(out)
}

/// Streams every regular file and directory entry of a TAR archive into `f`.
/// Metadata headers (PAX global/extended) and non-regular entries (symlinks,
/// hardlinks, special files) are safely skipped instead of failing extraction.
pub fn for_each_entry<F>(arc: &Path, comp: Comp, mut f: F) -> Result<(), String>
where
    F: FnMut(&str, bool, &mut dyn io::Read) -> Result<(), String>,
{
    let mut ar = tar::Archive::new(open_stream(arc, comp)?);
    for e in ar.entries().map_err(|e| e.to_string())? {
        let mut e = e.map_err(|e| e.to_string())?;
        let et = e.header().entry_type();
        if !(et.is_file() || et.is_dir()) {
            continue;
        }
        let path = e.path().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        f(&path, et.is_dir(), &mut e)?;
    }
    Ok(())
}

/// What extracting a TAR archive did with its entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractReport {
    /// Entries handed to the writer: regular files, folders and materialized
    /// hard links.
    pub extracted: usize,
    /// Entries that were skipped (symlinks, broken/unsafe hard links, special
    /// files).
    pub skipped: usize,
}

const SKIPPED_SYMLINK: &str = "символическая ссылка пропущена";
const SKIPPED_SPECIAL: &str = "специальный файл пропущен";
const SKIPPED_HARDLINK: &str = "жёсткая ссылка пропущена: цель не найдена в папке распаковки";

/// Safe forward-slash archive path, or `None` for traversal/absolute names.
fn clean_link_path(raw: &str) -> Option<String> {
    let rel = crate::safe_rel(raw)?;
    let mut out = String::new();
    for component in rel.components() {
        let std::path::Component::Normal(seg) = component else { return None };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg.to_str()?);
    }
    (!out.is_empty()).then_some(out)
}

/// Opens `path` only when it is a regular file inside `dest` reached without
/// any symlink or Windows reparse point below `dest`.
fn open_existing_within(dest: &Path, path: &Path) -> Option<std::fs::File> {
    let rel = path.strip_prefix(dest).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    let parts: Vec<_> = rel.components().collect();
    let mut cur = dest.to_path_buf();
    let mut last_meta = None;
    for (i, component) in parts.iter().enumerate() {
        let std::path::Component::Normal(seg) = component else { return None };
        cur.push(seg);
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return None;
            }
        }
        let last = i + 1 == parts.len();
        if (last && !meta.file_type().is_file()) || (!last && !meta.is_dir()) {
            return None;
        }
        if last {
            last_meta = Some(meta);
        }
    }
    let lmeta = last_meta?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(crate::O_NOFOLLOW);
    }
    let file = opts.open(&cur).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
            return None;
        }
    }
    #[cfg(not(unix))]
    let _ = lmeta;
    Some(file)
}

/// Extracts a TAR archive entry by entry. Only entries matching `wanted` are
/// extracted or warned about; safe hard links whose target was actually
/// extracted inside `dest` are materialized as copies of that extracted file
/// (never reading outside `dest` or copying skipped/unextracted files).
/// `write` returns `Ok(Some(actual_path))` when a regular file was written, or
/// `Ok(None)` when an entry was skipped or is a directory.
pub fn extract_entries<F>(
    arc: &Path,
    comp: Comp,
    dest: &Path,
    wanted: &dyn Fn(&str) -> bool,
    obs: &dyn Observer,
    mut write: F,
) -> Result<ExtractReport, ArchiveError>
where
    F: FnMut(&str, bool, &mut dyn std::io::Read) -> Result<Option<PathBuf>, ArchiveError>,
{
    let mut ar = tar::Archive::new(open_stream(arc, comp)?);
    let mut report = ExtractReport::default();
    let mut extracted_files: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    for e in ar.entries().map_err(|e| ArchiveError::Other(e.to_string()))? {
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let mut e = e.map_err(|e| ArchiveError::Other(e.to_string()))?;
        let et = e.header().entry_type();
        let path = e.path().map_err(|e| ArchiveError::Other(e.to_string()))?.to_string_lossy().into_owned();
        if et.is_gnu_longname()
            || et.is_gnu_longlink()
            || et.is_pax_global_extensions()
            || et.is_pax_local_extensions()
        {
            continue;
        }
        if !wanted(&path) {
            continue;
        }
        if et.is_file() || et.is_dir() {
            let written_path = write(&path, et.is_dir(), &mut e)?;
            if et.is_dir() {
                report.extracted += 1;
            } else if let Some(actual) = written_path {
                report.extracted += 1;
                if let Some(clean) = clean_link_path(&path) {
                    extracted_files.insert(clean, actual);
                }
            }
        } else if et.is_hard_link() {
            let link = e
                .link_name()
                .map_err(|e| ArchiveError::Other(e.to_string()))?
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let target = clean_link_path(&link).and_then(|rel| extracted_files.get(&rel).cloned());
            let opened = target.as_deref().and_then(|p| open_existing_within(dest, p));
            match opened {
                Some(mut file) => {
                    if let Some(actual) = write(&path, false, &mut file)? {
                        report.extracted += 1;
                        if let Some(clean) = clean_link_path(&path) {
                            extracted_files.insert(clean, actual);
                        }
                    }
                }
                None => {
                    report.skipped += 1;
                    obs.warning(&format!("{path}: {SKIPPED_HARDLINK}"));
                }
            }
        } else if et.is_symlink() {
            report.skipped += 1;
            obs.warning(&format!("{path}: {SKIPPED_SYMLINK}"));
        } else {
            report.skipped += 1;
            obs.warning(&format!("{path}: {SKIPPED_SPECIAL}"));
        }
    }
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    Ok(report)
}

/// The entry path as UTF-8, or an error when the entry cannot be copied
/// faithfully by a rewrite (non-UTF-8 name, GNU sparse data).
fn open_regular_nofollow(path: &Path, lmeta: &std::fs::Metadata) -> io::Result<(std::fs::File, std::fs::Metadata)> {
    let f = std::fs::File::open(path)?;
    let fmeta = f.metadata()?;
    if !fmeta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
            return Err(io::Error::other("path changed during archive creation"));
        }
    }
    #[cfg(not(unix))]
    let _ = lmeta;
    Ok((f, fmeta))
}

/// Caps reads at the header size so a growing file cannot overrun the entry.
struct CappedReader<'a, R: io::Read> {
    inner: &'a mut R,
    remaining: u64,
}

impl<R: io::Read> io::Read for CappedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let max = usize::try_from(self.remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = self.inner.read(&mut buf[..max])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

const SHRUNK_ERR: &str = "файл уменьшился во время упаковки";
const GROWN_WARNING: &str = "файл увеличился во время упаковки, дописанное в архив не вошло";

/// Appends exactly `size` bytes of `reader` as a tar entry. A file that shrank
/// (too few bytes) is refused instead of writing a corrupt archive. One that
/// grew, such as a log being written, is packed as it was when its size was
/// read, and `obs` gets a warning.
#[allow(clippy::too_many_arguments)]
fn append_exact<W: io::Write, R: io::Read>(
    b: &mut tar::Builder<W>,
    h: &mut tar::Header,
    name: &str,
    src: &Path,
    reader: &mut R,
    size: u64,
    obs: &dyn crate::Observer,
) -> Result<(), String> {
    let mut capped = CappedReader { inner: reader, remaining: size };
    {
        let mut r = crate::ObservedReader::new(&mut capped, obs, true);
        b.append_data(h, name, &mut r).map_err(|e| format!("{}: {e}", src.display()))?;
    }
    if capped.remaining != 0 {
        return Err(format!("{}: {SHRUNK_ERR}", src.display()));
    }
    // The entry is complete: a failure to look past its end changes nothing.
    if reader.take(1).read_to_end(&mut Vec::new()).is_ok_and(|n| n > 0) {
        obs.warning(&format!("{}: {GROWN_WARNING}", src.display()));
    }
    Ok(())
}

fn rewritable_path<R: io::Read>(e: &tar::Entry<'_, R>) -> Result<String, String> {
    let raw = e.path_bytes();
    let Ok(path) = std::str::from_utf8(&raw) else {
        return Err(format!("Архив нельзя переписать: имя записи не в UTF-8 ({})", String::from_utf8_lossy(&raw)));
    };
    if e.header().entry_type() == tar::EntryType::GNUSparse {
        return Err(format!("Архив нельзя переписать: «{path}» — разреженный файл GNU tar"));
    }
    Ok(path.to_string())
}

/// Creates or appends to a TAR archive (compressing with `comp` when not `Plain`).
pub fn write_plan(
    arc: &Path,
    tmp: &Path,
    plain_tmp: &Path,
    comp: Comp,
    plan: &[(PathBuf, String)],
    level: u32,
) -> Result<(), String> {
    write_plan_observed(arc, tmp, plain_tmp, comp, plan, level, &crate::NoObserver).map(|_| ())
}

/// `write_plan` that reports the bytes and files of `plan` to `obs` and stops
/// with [`crate::CANCELLED`] when it asks to. Returns the temp file actually
/// created (it may carry a suffix when `tmp` was already taken). Entries
/// already in the archive are copied along without counting.
pub fn write_plan_observed(
    arc: &Path,
    tmp: &Path,
    plain_tmp: &Path,
    comp: Comp,
    plan: &[(PathBuf, String)],
    level: u32,
    obs: &dyn crate::Observer,
) -> Result<PathBuf, String> {
    let target = if comp == Comp::Plain { tmp } else { plain_tmp };
    let (out, actual_plain) = crate::create_new_unique(target).map_err(|e| e.to_string())?;
    let built = (move || -> Result<(), String> {
        let mut b = tar::Builder::new(io::BufWriter::new(out));
        b.follow_symlinks(false);
        let mut old = if arc.exists() {
            Some(tar::Archive::new(open_stream(arc, comp)?))
        } else {
            None
        };
        let entries = match old.as_mut() {
            Some(o) => Some(o.entries().map_err(|e| e.to_string())?),
            None => None,
        };
        for e in entries.into_iter().flatten() {
            let mut e = e.map_err(|e| e.to_string())?;
            let path = PathBuf::from(rewritable_path(&e)?);
            let mut h = copied_header(&e);
            let kind = h.entry_type();
            if kind.is_symlink() || kind.is_hard_link() {
                let target = e.link_name().map_err(|e| e.to_string())?.unwrap_or_default().into_owned();
                b.append_link(&mut h, &path, &target).map_err(|e| e.to_string())?;
            } else {
                let mut r = crate::ObservedReader::new(&mut e, obs, false);
                b.append_data(&mut h, &path, &mut r).map_err(|e| e.to_string())?;
            }
        }
        for (src, name) in plan {
            if obs.cancelled() {
                return Err(crate::CANCELLED.into());
            }
            if let Some(dir) = name.strip_suffix('/') {
                let mut h = tar::Header::new_gnu();
                if let Ok(meta) = std::fs::metadata(src) {
                    h.set_metadata(&meta);
                }
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, dir, io::empty()).map_err(|e| e.to_string())?;
            } else {
                let lmeta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
                if lmeta.file_type().is_symlink() {
                    let target = std::fs::read_link(src).map_err(|e| format!("{}: {e}", src.display()))?;
                    let mut h = tar::Header::new_gnu();
                    h.set_metadata(&lmeta);
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_size(0);
                    obs.begin_file(name);
                    b.append_link(&mut h, name, &target).map_err(|e| format!("{}: {e}", src.display()))?;
                    obs.file_done();
                    continue;
                }
                let (mut f, meta) = open_regular_nofollow(src, &lmeta).map_err(|e| format!("{}: {e}", src.display()))?;
                let mut h = tar::Header::new_gnu();
                h.set_metadata(&meta);
                let size = meta.len();
                h.set_size(size);
                obs.begin_file(name);
                append_exact(&mut b, &mut h, name, src, &mut f, size, obs)?;
                obs.file_done();
            }
        }
        let mut out = b.into_inner().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    if let Err(e) = built {
        let _ = std::fs::remove_file(&actual_plain);
        return Err(e);
    }
    if comp == Comp::Plain {
        return Ok(actual_plain);
    }
    let packed = compress_file(&actual_plain, tmp, comp, level);
    let _ = std::fs::remove_file(&actual_plain);
    packed
}

/// Rewrites `arc` into the new file `tmp` (compressed with `comp`, via
/// `plain_tmp` when not `Plain`): every entry goes through `edit` (keep, drop
/// or rename). Reports the bytes and files of the kept entries to `obs` and
/// stops with [`crate::CANCELLED`] when it asks to. Returns the temp file
/// actually created (it may carry a suffix when `tmp` was already taken).
pub fn rewrite_observed(
    arc: &Path,
    tmp: &Path,
    plain_tmp: &Path,
    comp: Comp,
    level: u32,
    edit: &dyn Fn(&str) -> crate::Edit,
    obs: &dyn crate::Observer,
) -> Result<PathBuf, String> {
    let target = if comp == Comp::Plain { tmp } else { plain_tmp };
    let (out, actual_plain) = crate::create_new_unique(target).map_err(|e| e.to_string())?;
    let built = (move || -> Result<(), String> {
        struct Meta {
            path: String,
            kind: tar::EntryType,
            link: String,
        }
        // Pre-read the headers so the streaming pass can keep hardlinks alive
        // even when their target entry is dropped.
        let mut metas: Vec<Meta> = Vec::new();
        {
            let mut pre = tar::Archive::new(open_stream(arc, comp)?);
            for e in pre.entries().map_err(|e| e.to_string())? {
                let e = e.map_err(|e| e.to_string())?;
                let path = rewritable_path(&e)?;
                let kind = e.header().entry_type();
                let link = if kind.is_symlink() || kind.is_hard_link() {
                    let target = e.link_name().map_err(|e| e.to_string())?.unwrap_or_default();
                    target.to_str().ok_or_else(|| {
                        format!("Архив нельзя переписать: цель ссылки не в UTF-8 ({path})")
                    })?.to_string()
                } else {
                    String::new()
                };
                metas.push(Meta { path, kind, link });
            }
        }
        // Entries a `DropExtracted` removal leaves behind (links, specials),
        // and the folders above them, which must stay too.
        let left: Vec<String> = metas
            .iter()
            .filter(|m| !(m.kind.is_file() || m.kind.is_dir()) && edit(&m.path) == crate::Edit::DropExtracted)
            .map(|m| m.path.trim_end_matches('/').to_string())
            .collect();
        let outcome = |m: &Meta| -> Option<String> {
            match edit(&m.path) {
                crate::Edit::Drop => None,
                crate::Edit::DropExtracted => {
                    let dir = m.path.trim_end_matches('/');
                    let holds_left = m.kind.is_dir()
                        && left.iter().any(|l| l.strip_prefix(dir).is_some_and(|r| r.starts_with('/')));
                    if (m.kind.is_file() || m.kind.is_dir()) && !holds_left {
                        None
                    } else {
                        Some(m.path.clone())
                    }
                }
                crate::Edit::Keep => Some(m.path.clone()),
                crate::Edit::Rename(name) => Some(name),
            }
        };
        let outcomes: Vec<Option<String>> = metas.iter().map(&outcome).collect();
        // Renamed entries so hardlinks pointing at them follow the new path.
        let renamed: std::collections::HashMap<&str, &str> = metas
            .iter()
            .zip(&outcomes)
            .filter_map(|(m, out)| match out {
                Some(new) if new != &m.path => Some((m.path.as_str(), new.as_str())),
                _ => None,
            })
            .collect();
        let dropped_regular: std::collections::HashSet<&str> = metas
            .iter()
            .zip(&outcomes)
            .filter(|(m, out)| m.kind.is_file() && out.is_none())
            .map(|(m, _)| m.path.as_str())
            .collect();
        // Dropped regular files that surviving hardlinks still point to: the
        // first surviving hardlink becomes a regular file with that data and
        // the other links are repointed to it.
        struct Promotion {
            promoted_path: String,
            promoted_index: usize,
        }
        let mut promotions: std::collections::HashMap<&str, Promotion> = std::collections::HashMap::new();
        for (idx, (m, out)) in metas.iter().zip(&outcomes).enumerate() {
            if !m.kind.is_hard_link() || out.is_none() || !dropped_regular.contains(m.link.as_str()) {
                continue;
            }
            let promoted_path = out.as_ref().cloned().unwrap_or_default();
            promotions.entry(m.link.as_str()).or_insert(Promotion { promoted_path, promoted_index: idx });
        }
        let mut b = tar::Builder::new(io::BufWriter::new(out));
        let mut old = tar::Archive::new(open_stream(arc, comp)?);
        for (idx, e) in old.entries().map_err(|e| e.to_string())?.enumerate() {
            if obs.cancelled() {
                return Err(crate::CANCELLED.into());
            }
            let mut e = e.map_err(|e| e.to_string())?;
            let m = &metas[idx];
            let path = match outcomes[idx].as_ref() {
                Some(path) => path.clone(),
                None => {
                    // A dropped regular target still carries data needed by a
                    // surviving hardlink: emit it under the promoted name now.
                    if m.kind.is_file()
                        && let Some(p) = promotions.get(m.path.as_str())
                    {
                        let mut h = copied_header(&e);
                        let mut r = crate::ObservedReader::new(&mut e, obs, true);
                        b.append_data(&mut h, &p.promoted_path, &mut r).map_err(|e| e.to_string())?;
                        obs.file_done();
                    }
                    continue;
                }
            };
            let kind = m.kind;
            if kind.is_symlink() || kind.is_hard_link() {
                if kind.is_hard_link() {
                    if promotions.values().any(|p| p.promoted_index == idx) {
                        continue;
                    }
                    if let Some(p) = promotions.get(m.link.as_str()) {
                        let mut h = copied_header(&e);
                        b.append_link(&mut h, &path, &p.promoted_path).map_err(|e| e.to_string())?;
                        continue;
                    }
                }
                let mut h = copied_header(&e);
                let link = if kind.is_hard_link() {
                    renamed.get(m.link.as_str()).copied().unwrap_or(m.link.as_str())
                } else {
                    m.link.as_str()
                };
                b.append_link(&mut h, &path, link).map_err(|e| e.to_string())?;
            } else {
                let mut h = copied_header(&e);
                let counted = kind.is_file();
                let mut r = crate::ObservedReader::new(&mut e, obs, counted);
                b.append_data(&mut h, &path, &mut r).map_err(|e| e.to_string())?;
                if counted {
                    obs.file_done();
                }
            }
        }
        let mut out = b.into_inner().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    if let Err(e) = built {
        let _ = std::fs::remove_file(&actual_plain);
        return Err(e);
    }
    if comp == Comp::Plain {
        return Ok(actual_plain);
    }
    let packed = if obs.cancelled() {
        Err(crate::CANCELLED.to_string())
    } else {
        compress_file(&actual_plain, tmp, comp, level)
    };
    let _ = std::fs::remove_file(&actual_plain);
    packed
}

/// Writes an in-memory `.tar.gz` file from `(path, bytes)` entries.
pub fn write_tar_gz_memory(dest: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let gz = flate2::write::GzEncoder::new(std::fs::File::create(dest)?, flate2::Compression::default());
    let mut t = tar::Builder::new(gz);
    for (name, body) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        t.append_data(&mut h, *name, *body)?;
    }
    t.into_inner()?.finish()?;
    Ok(())
}

/// Writes an in-memory `.tar` byte buffer from `(path, bytes)` entries.
pub fn write_tar_bytes(entries: &[(&str, &[u8])]) -> io::Result<Vec<u8>> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, body) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, *name, *body)?;
    }
    b.into_inner()
}

/// Writes a single `.tar.gz` archive containing one file from disk (used in tests).
pub fn write_tar_gz_file(dest: &Path, inner_name: &str, src_file: &Path) -> io::Result<()> {
    let gz = flate2::write::GzEncoder::new(std::fs::File::create(dest)?, flate2::Compression::default());
    let mut b = tar::Builder::new(gz);
    b.append_path_with_name(src_file, inner_name)?;
    b.into_inner()?.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn tar_with_symlink(dest: &Path) {
        let mut b = tar::Builder::new(std::fs::File::create(dest).unwrap());
        for (name, body) in [("d/a.txt", &b"aaa"[..]), ("e/b.txt", b"bbb"), ("top.txt", b"t")] {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, name, body).unwrap();
        }
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Directory);
        h.set_size(0);
        h.set_mode(0o755);
        b.append_data(&mut h, "d/", io::empty()).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, "d/link", "a.txt").unwrap();
        b.into_inner().unwrap().flush().unwrap();
    }

    fn names(arc: &Path) -> Vec<String> {
        let mut ar = tar::Archive::new(std::fs::File::open(arc).unwrap());
        ar.entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned()).collect()
    }

    fn pax_record(key: &str, value: &str) -> String {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        loop {
            let rec = format!("{len}{body}");
            if rec.len() == len {
                return rec;
            }
            len = rec.len();
        }
    }

    fn make_links_tar(dest: &Path) {
        let mut b = tar::Builder::new(std::fs::File::create(dest).unwrap());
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
        let mut h = tar::Header::new_gnu();
        h.set_size(0);
        h.set_mode(0o600);
        h.set_entry_type(tar::EntryType::Fifo);
        b.append_data(&mut h, "pipe", io::empty()).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(0);
        h.set_mode(0o644);
        h.set_entry_type(tar::EntryType::Link);
        b.append_link(&mut h, "broken.txt", "missing.txt").unwrap();
        drop(b.into_inner().unwrap());
    }

    #[test]
    fn extract_entries_materializes_hardlinks_and_reports_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let arc = dir.path().join("links.tar");
        make_links_tar(&arc);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let warnings = Warnings::default();
        let report = extract_entries(
            &arc,
            Comp::Plain,
            &dest,
            &|_| true,
            &warnings,
            |path, is_dir, data| {
                let target = dest.join(path);
                if is_dir {
                    std::fs::create_dir_all(&target)?;
                    return Ok(None);
                }
                let (mut f, actual) = crate::create_new_unique(&target)?;
                io::copy(data, &mut f)?;
                Ok(Some(actual))
            },
        )
        .unwrap();
        assert_eq!(report.extracted, 2, "{report:?}");
        assert_eq!(report.skipped, 3, "{report:?}");
        assert_eq!(std::fs::read(dest.join("link.txt")).unwrap(), b"shared");
        assert!(!dest.join("sym.txt").exists());
        assert!(!dest.join("pipe").exists());
        assert!(!dest.join("broken.txt").exists());
        let got = warnings.0.lock().unwrap();
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got.iter().any(|w| w.starts_with("sym.txt: ")), "{got:?}");
        assert!(got.iter().any(|w| w.starts_with("pipe: ")), "{got:?}");
        assert!(got.iter().any(|w| w.starts_with("broken.txt: ")), "{got:?}");
    }

    #[test]
    fn hardlink_never_reads_outside_destination() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, b"secret").unwrap();
        let arc = dir.path().join("escape.tar");
        {
            let mut b = tar::Builder::new(std::fs::File::create(&arc).unwrap());
            let mut h = tar::Header::new_gnu();
            h.set_size(6);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            b.append_data(&mut h, "target.txt", &b"inside"[..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Link);
            b.append_link(&mut h, "escaped.txt", "target.txt").unwrap();
            drop(b.into_inner().unwrap());
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let warnings = Warnings::default();
        let report = extract_entries(&arc, Comp::Plain, &dest, &|_| true, &warnings, |path, _, data| {
            if path == "target.txt" {
                let (mut f, _) = crate::create_new_unique(&dest.join(path))?;
                io::copy(data, &mut f)?;
                // Return a path outside `dest` to prove `open_existing_within` rejects it.
                return Ok(Some(outside.clone()));
            }
            let (mut f, actual) = crate::create_new_unique(&dest.join(path))?;
            io::copy(data, &mut f)?;
            Ok(Some(actual))
        })
        .unwrap();
        assert_eq!(report.extracted, 1, "{report:?}");
        assert_eq!(report.skipped, 1, "{report:?}");
        assert!(!dest.join("escaped.txt").exists());
        assert_eq!(warnings.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn copied_header_preserves_pax_size_over_8gib() {
        let big: u64 = 9 * 1024 * 1024 * 1024;
        let rec = pax_record("size", &big.to_string());
        let mut b = tar::Builder::new(Vec::new());
        let mut xh = tar::Header::new_gnu();
        xh.set_entry_type(tar::EntryType::new(b'x'));
        xh.set_size(rec.len() as u64);
        xh.set_mode(0o644);
        b.append_data(&mut xh, "PaxHeaders/big.bin", rec.as_bytes()).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Regular);
        h.set_size(0);
        h.set_mode(0o644);
        b.append_data(&mut h, "big.bin", io::empty()).unwrap();
        let bytes = b.into_inner().unwrap();
        let mut ar = tar::Archive::new(io::Cursor::new(bytes));
        let mut entries = ar.entries().unwrap();
        let e = entries.next().unwrap().unwrap();
        assert_eq!(e.path().unwrap().to_string_lossy(), "big.bin");
        assert_eq!(e.header().size().unwrap(), 0);
        assert_eq!(e.size(), big);
        let copied = copied_header(&e);
        assert_eq!(copied.size().unwrap(), big);
    }

    #[test]
    fn delete_hardlink_target_promotes_first_link() {
        let dir = std::env::temp_dir().join(format!("folderfox-tar-hardlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("in.tar"), dir.join("out.tar"));
        {
            let mut b = tar::Builder::new(std::fs::File::create(&src).unwrap());
            let data = b"shared-data";
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, "orig.txt", &data[..]).unwrap();
            for name in ["first.txt", "second.txt"] {
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(tar::EntryType::Link);
                h.set_size(0);
                h.set_mode(0o644);
                b.append_link(&mut h, name, "orig.txt").unwrap();
            }
            b.into_inner().unwrap();
        }
        let edit = |p: &str| if p == "orig.txt" { crate::Edit::Drop } else { crate::Edit::Keep };
        rewrite_observed(&src, &out, &dir.join("p.tar"), Comp::Plain, 1, &edit, &crate::NoObserver).unwrap();
        let mut ar = tar::Archive::new(std::fs::File::open(&out).unwrap());
        let mut got = Vec::new();
        for e in ar.entries().unwrap() {
            let mut e = e.unwrap();
            let path = e.path().unwrap().to_string_lossy().into_owned();
            let et = e.header().entry_type();
            let link = e.link_name().unwrap().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let mut body = Vec::new();
            io::Read::read_to_end(&mut e, &mut body).unwrap();
            got.push((path, et, link, body));
        }
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, "first.txt");
        assert!(got[0].1.is_file(), "{:?}", got[0]);
        assert_eq!(got[0].3, b"shared-data");
        assert_eq!(got[1].0, "second.txt");
        assert!(got[1].1.is_hard_link(), "{:?}", got[1]);
        assert_eq!(got[1].2, "first.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_and_extract_skip_symlinks_without_failing() {
        let dir = std::env::temp_dir().join(format!("folderfox-tar-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc = dir.join("in.tar");
        tar_with_symlink(&arc);
        let items = list(&arc, Comp::Plain).unwrap();
        assert_eq!(items.len(), 4);
        assert!(!items.iter().any(|i| i.path.contains("link")));
        let mut seen = 0usize;
        for_each_entry(&arc, Comp::Plain, |_, _, _| {
            seen += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_extracted_keeps_links_and_their_folder() {
        let dir = std::env::temp_dir().join(format!("folderfox-tar-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("a.tar"), dir.join("b.tar"));
        tar_with_symlink(&src);
        let under = |p: &str, n: &str| p == n || p.strip_prefix(n).is_some_and(|r| r.starts_with('/'));
        let edit = |p: &str| if under(p.trim_end_matches('/'), "d") || under(p, "e") { crate::Edit::DropExtracted } else { crate::Edit::Keep };
        rewrite_observed(&src, &out, &dir.join("p.tar"), Comp::Plain, 1, &edit, &crate::NoObserver).unwrap();
        // d/a.txt and e/ are gone; the link stays and so does its folder.
        assert_eq!(names(&out), ["top.txt", "d/", "d/link"]);
        // Plain Drop (a user delete) still removes everything.
        let edit = |p: &str| if under(p.trim_end_matches('/'), "d") { crate::Edit::Drop } else { crate::Edit::Keep };
        let out2 = rewrite_observed(&src, &out, &dir.join("p.tar"), Comp::Plain, 1, &edit, &crate::NoObserver).unwrap();
        assert!(!names(&out2).iter().any(|n| n.starts_with('d')));
        assert_eq!(out2, dir.join("b (2).tar"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Default)]
    struct Warnings(std::sync::Mutex<Vec<String>>);
    impl crate::Observer for Warnings {
        fn warning(&self, message: &str) {
            self.0.lock().unwrap().push(message.to_string());
        }
    }

    /// Packs `body` as `f.bin` under a header that says `size` bytes.
    fn pack_as(b: &mut tar::Builder<Vec<u8>>, mut body: &[u8], size: u64, obs: &Warnings) -> Result<(), String> {
        let mut h = tar::Header::new_gnu();
        h.set_size(size);
        h.set_mode(0o644);
        append_exact(b, &mut h, "f.bin", Path::new("f.bin"), &mut body, size, obs)
    }

    #[test]
    fn pack_caps_a_growing_file_and_refuses_a_shrinking_one() {
        // (bytes in the file now, warnings): the header says 4 in each case.
        for (body, warnings) in [(&b"abcd"[..], 0), (b"abcdNEW LOG LINES", 1)] {
            let obs = Warnings::default();
            let mut b = tar::Builder::new(Vec::new());
            pack_as(&mut b, body, 4, &obs).unwrap();
            // What follows is still in its place.
            pack_as(&mut b, b"next", 4, &obs).unwrap();
            let bytes = b.into_inner().unwrap();
            let mut ar = tar::Archive::new(io::Cursor::new(bytes));
            let mut got = Vec::new();
            for e in ar.entries().unwrap() {
                let mut text = String::new();
                e.unwrap().read_to_string(&mut text).unwrap();
                got.push(text);
            }
            assert_eq!(got, ["abcd", "next"]);
            let told = obs.0.lock().unwrap();
            assert_eq!(told.len(), warnings, "{told:?}");
            assert!(told.iter().all(|w| w == &format!("f.bin: {GROWN_WARNING}")), "{told:?}");
        }
        // Shrank: the entry cannot be filled, the archive would be corrupt.
        let obs = Warnings::default();
        let err = pack_as(&mut tar::Builder::new(Vec::new()), b"123", 4, &obs).unwrap_err();
        assert!(err.contains(SHRUNK_ERR), "{err}");
        assert!(obs.0.lock().unwrap().is_empty());
    }

    #[test]
    fn packing_goes_on_when_a_log_grows_meanwhile() {
        /// Appends to the file as soon as its entry has been started.
        struct Writer(PathBuf, Warnings);
        impl crate::Observer for Writer {
            fn begin_file(&self, name: &str) {
                if name == "app.log" {
                    let mut f = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
                    f.write_all(b"second line\n").unwrap();
                }
            }
            fn warning(&self, message: &str) {
                self.1.warning(message);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let (log, other) = (dir.path().join("app.log"), dir.path().join("b.txt"));
        std::fs::write(&log, b"first line\n").unwrap();
        std::fs::write(&other, b"other").unwrap();
        let plan = [(log.clone(), "app.log".to_string()), (other, "b.txt".to_string())];
        let (arc, tmp) = (dir.path().join("a.tar.gz"), dir.path().join("a.part"));
        let obs = Writer(log.clone(), Warnings::default());
        let made = write_plan_observed(&arc, &tmp, &dir.path().join("p.tar"), Comp::Gz, &plan, 1, &obs).unwrap();
        let mut got = Vec::new();
        for_each_entry(&made, Comp::Gz, |path, _, r| {
            let mut text = String::new();
            r.read_to_string(&mut text).map_err(|e| e.to_string())?;
            got.push((path.to_string(), text));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, [("app.log".into(), "first line\n".into()), ("b.txt".into(), "other".to_string())]);
        assert_eq!(*obs.1.0.lock().unwrap(), [format!("{}: {GROWN_WARNING}", log.display())]);
    }

    #[test]
    fn multi_frame_zst_streams_are_all_read_and_rewritten() {
        let dir = std::env::temp_dir().join(format!("folderfox-tar-multizst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tar = write_tar_bytes(&[("a.txt", b"frame-one"), ("b.txt", b"frame-two")]).unwrap();
        // The first entry (header + data block) is 1024 bytes; put each entry
        // in its own concatenated zstd frame.
        let cut = 1024;
        assert!(cut < tar.len());
        let mut framed = crate::streams::compress_bytes(&tar[..cut], Comp::Zst, 1).unwrap();
        framed.extend(crate::streams::compress_bytes(&tar[cut..], Comp::Zst, 1).unwrap());
        let arc = dir.join("multi.tar.zst");
        std::fs::write(&arc, framed).unwrap();
        let listed = list(&arc, Comp::Zst).unwrap();
        assert_eq!(listed.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["a.txt", "b.txt"]);
        let out = dir.join("out.tar.zst");
        rewrite_observed(&arc, &out, &dir.join("plain.tar"), Comp::Zst, 1, &|_| crate::Edit::Keep, &crate::NoObserver)
            .unwrap();
        let listed = list(&out, Comp::Zst).unwrap();
        assert_eq!(listed.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["a.txt", "b.txt"]);
        let mut got = Vec::new();
        for_each_entry(&out, Comp::Zst, |path, _, r| {
            let mut body = Vec::new();
            r.read_to_end(&mut body).map_err(|e| e.to_string())?;
            got.push((path.to_string(), body));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, vec![("a.txt".into(), b"frame-one".to_vec()), ("b.txt".into(), b"frame-two".to_vec())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_and_corrupt_tar_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let good = write_tar_bytes(&[("a.txt", b"hello world"), ("b.txt", b"second entry")]).unwrap();
        // Cutting through the second entry's body leaves the archive incomplete.
        for (i, cut) in [600usize, 1024 + 600].into_iter().enumerate() {
            let p = dir.path().join(format!("cut{i}.tar"));
            std::fs::write(&p, &good[..cut]).unwrap();
            assert!(list(&p, Comp::Plain).is_err(), "cut {cut}: list must fail");
            assert!(
                extract_entries(&p, Comp::Plain, dir.path(), &|_| true, &crate::NoObserver, |_, _, _| Ok(None)).is_err(),
                "cut {cut}: extraction must fail"
            );
        }
        let garbage = dir.path().join("garbage.tar");
        std::fs::write(&garbage, b"this is definitely not a tar archive").unwrap();
        assert!(list(&garbage, Comp::Plain).is_err());
        assert!(
            extract_entries(&garbage, Comp::Plain, dir.path(), &|_| true, &crate::NoObserver, |_, _, _| Ok(None))
                .is_err()
        );
        // A truncated compressed stream must fail even if its header is intact.
        let gz = crate::streams::compress_bytes(&good, Comp::Gz, 1).unwrap();
        let bad_gz = dir.path().join("cut.tar.gz");
        std::fs::write(&bad_gz, &gz[..gz.len() / 2]).unwrap();
        assert!(list(&bad_gz, Comp::Gz).is_err());
    }

    #[test]
    fn symlinks_never_escape_or_get_created() {
        let dir = tempfile::tempdir().unwrap();
        let arc = dir.path().join("sym.tar");
        {
            let mut b = tar::Builder::new(std::fs::File::create(&arc).unwrap());
            let mut h = tar::Header::new_gnu();
            h.set_size(2);
            h.set_mode(0o644);
            b.append_data(&mut h, "ok.txt", &b"ok"[..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            b.append_link(&mut h, "link", "../../outside.txt").unwrap();
            b.into_inner().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let outside = dir.path().join("outside.txt");
        let warnings = Warnings::default();
        let report = extract_entries(&arc, Comp::Plain, &dest, &|_| true, &warnings, |path, is_dir, data| {
            let Some(rel) = crate::safe_rel(path) else { return Ok(None) };
            let target = dest.join(rel);
            if is_dir {
                std::fs::create_dir_all(&target)?;
                return Ok(None);
            }
            let (mut f, actual) = crate::create_new_unique(&target)?;
            io::copy(data, &mut f)?;
            Ok(Some(actual))
        })
        .unwrap();
        assert_eq!((report.extracted, report.skipped), (1, 1));
        assert!(std::fs::symlink_metadata(dest.join("link")).is_err());
        assert!(!outside.exists());
        assert_eq!(std::fs::read(dest.join("ok.txt")).unwrap(), b"ok");
        let got = warnings.0.lock().unwrap();
        assert!(got.iter().any(|w| w.starts_with("link: ")), "{got:?}");
    }

    #[test]
    fn traversal_tar_entries_are_skipped_or_confined() {
        let dir = tempfile::tempdir().unwrap();
        let arc = dir.path().join("trav.tar");
        // tar::Builder refuses `..` in names, so build with placeholders and
        // patch the raw headers (keeping their checksums valid).
        let entries: [(&str, &[u8]); 3] =
            [("../evil.txt", &b"evil"[..]), ("/etc/passwd", b"passwd"), ("ok.txt", b"ok")];
        let mut bytes = {
            let mut b = tar::Builder::new(Vec::new());
            for (_, body) in entries {
                let mut h = tar::Header::new_gnu();
                h.set_size(body.len() as u64);
                h.set_mode(0o644);
                b.append_data(&mut h, "placeholder", body).unwrap();
            }
            b.into_inner().unwrap()
        };
        let mut off = 0usize;
        for (name, body) in entries {
            bytes[off..off + 100].fill(0);
            bytes[off..off + name.len()].copy_from_slice(name.as_bytes());
            bytes[off + 148..off + 156].copy_from_slice(b"        ");
            let sum: u32 = bytes[off..off + 512].iter().map(|&b| u32::from(b)).sum();
            let checksum = format!("{sum:06o}\0 ");
            bytes[off + 148..off + 156].copy_from_slice(checksum.as_bytes());
            off += 512 + body.len().div_ceil(512) * 512;
        }
        std::fs::write(&arc, bytes).unwrap();
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let report = extract_entries(&arc, Comp::Plain, &dest, &|_| true, &crate::NoObserver, |path, _, data| {
            let Some(rel) = crate::safe_rel(path) else { return Ok(None) };
            let target = dest.join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let (mut f, actual) = crate::create_new_unique(&target)?;
            io::copy(data, &mut f)?;
            Ok(Some(actual))
        })
        .unwrap();
        assert!(!dir.path().join("evil.txt").exists());
        assert_eq!(std::fs::read(dest.join("ok.txt")).unwrap(), b"ok");
        assert_eq!(std::fs::read(dest.join("etc/passwd")).unwrap(), b"passwd");
        assert_eq!(report.extracted, 2);
    }

    #[test]
    fn renaming_hardlink_target_updates_the_link() {
        let dir = std::env::temp_dir().join(format!("folderfox-tar-link-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("in.tar"), dir.join("out.tar"));
        {
            let mut b = tar::Builder::new(std::fs::File::create(&src).unwrap());
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(4);
            h.set_mode(0o644);
            b.append_data(&mut h, "orig.txt", &b"data"[..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Link);
            h.set_size(0);
            h.set_mode(0o644);
            b.append_link(&mut h, "link.txt", "orig.txt").unwrap();
            b.into_inner().unwrap();
        }
        let edit = |p: &str| if p == "orig.txt" { crate::Edit::Rename("renamed.txt".into()) } else { crate::Edit::Keep };
        rewrite_observed(&src, &out, &dir.join("p.tar"), Comp::Plain, 1, &edit, &crate::NoObserver).unwrap();
        let mut ar = tar::Archive::new(std::fs::File::open(&out).unwrap());
        let mut got = Vec::new();
        for e in ar.entries().unwrap() {
            let e = e.unwrap();
            let path = e.path().unwrap().to_string_lossy().into_owned();
            let et = e.header().entry_type();
            let link = e.link_name().unwrap().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            got.push((path, et, link));
        }
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, "renamed.txt");
        assert!(got[0].1.is_file(), "{:?}", got[0]);
        assert_eq!(got[1].0, "link.txt");
        assert!(got[1].1.is_hard_link(), "{:?}", got[1]);
        assert_eq!(got[1].2, "renamed.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
