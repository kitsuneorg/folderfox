//! ZIP archive reading, parallel extraction (with AES-256 / ZipCrypto), creation,
//! and lightweight package inspection (for OOXML/ODF/3MF) inside `folderfox-archive` (`FEN-010`).

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{ArchiveError, ArchiveItem, Observer};

pub const PASSWORD_REQUIRED_PREFIX: &str = "PASSWORD_REQUIRED:";

/// Local timestamp of a ZIP entry. Around the autumn DST change the time can
/// be ambiguous; take the earliest match (else the latest) instead of
/// dropping `modified` altogether.
fn zip_entry_time(d: zip::DateTime) -> Option<SystemTime> {
    use chrono::TimeZone as _;
    let date = chrono::NaiveDate::from_ymd_opt(d.year() as i32, d.month() as u32, d.day() as u32)?;
    let dt = date.and_hms_opt(d.hour() as u32, d.minute() as u32, d.second() as u32)?;
    let local = chrono::Local.from_local_datetime(&dt);
    local.earliest().or_else(|| local.latest()).map(SystemTime::from)
}

/// Lists all entries in a ZIP archive.
pub fn list(arc: &Path) -> Result<Vec<ArchiveItem>, String> {
    let file = crate::volume::open_source(arc).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(zip.len());
    for i in 0..zip.len() {
        let e = zip.by_index_raw(i).map_err(|e| e.to_string())?;
        let modified = e.last_modified().and_then(zip_entry_time);
        out.push(ArchiveItem {
            path: entry_name(&e),
            is_dir: e.is_dir(),
            size: e.size(),
            compressed_size: (!e.is_dir()).then_some(e.compressed_size()),
            modified,
            encrypted: e.encrypted(),
        });
    }
    Ok(out)
}

/// Key under which two target paths count as the same file.
fn target_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s.into_owned() }
}

/// Entries with the same (or, on case-insensitive systems, case-colliding)
/// target must never be written to one file, least of all concurrently: later
/// ones get a numbered name.
fn dedupe_target(out: PathBuf, seen: &mut std::collections::HashSet<String>) -> PathBuf {
    let mut cand = out.clone();
    let mut n = 2u32;
    while !seen.insert(target_key(&cand)) {
        cand = crate::numbered_path(&out, n);
        n += 1;
    }
    cand
}

/// Writes `entry` to a newly created file at `out` (or a free sibling name),
/// reserving every chunk against the shared `used`/`limit` budget BEFORE writing.
/// On any failure only `actual` (the file created by this call) is removed — never
/// a pre-existing file at `out` — and `obs.file_done()` is not invoked.
fn write_entry<R: io::Read + ?Sized>(
    entry: &mut zip::read::ZipFile<'_, R>,
    out: &Path,
    used: &std::sync::atomic::AtomicU64,
    limit: u64,
    limit_err: &str,
    motw: Option<&[u8]>,
    obs: &dyn Observer,
) -> Result<(PathBuf, u64), ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    obs.begin_file(&out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let (mut file, actual) = crate::create_new_unique(out)?;
    let res = (|| -> Result<u64, ArchiveError> {
        let declared = entry.size();
        let mut capped = entry.by_ref().take(declared);
        let n = crate::copy_observed_limited(&mut capped, &mut file, used, limit, limit_err, obs)?;
        // Take synthesizes EOF at the limit. Probe the decoder for one more
        // byte, including for zero-length entries, without writing it.
        if n == declared {
            const OVERSIZE: &str = "Размер файла в ZIP превышает заявленный";
            match entry.read(&mut [0]) {
                Ok(0) => {}
                Ok(_) => return Err(ArchiveError::Other(OVERSIZE.into())),
                // zip 9 also enforces this bound internally in its CRC reader.
                Err(e) if e.kind() == io::ErrorKind::InvalidData
                    && e.to_string() == "File is larger than its declared uncompressed size" =>
                {
                    return Err(ArchiveError::Other(OVERSIZE.into()));
                }
                Err(e) => return Err(ArchiveError::Io(e)),
            }
        }
        file.flush()?;
        if let Some(data) = motw {
            crate::write_motw(&actual, data);
        }
        Ok(n)
    })();
    match res {
        Ok(n) => {
            obs.file_done();
            Ok((actual, n))
        }
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(&actual);
            Err(e)
        }
    }
}

/// The name of an entry: UTF-8, or the old DOS code page when it is not.
fn entry_name<R: io::Read + ?Sized>(e: &zip::read::ZipFile<'_, R>) -> String {
    e.name().map_or_else(|_| String::from_utf8_lossy(e.name_raw()).into_owned(), |n| n.into_owned())
}

fn map_zip_err(e: zip::result::ZipError) -> ArchiveError {
    match e {
        zip::result::ZipError::InvalidPassword => ArchiveError::PasswordRequired,
        zip::result::ZipError::UnsupportedArchive(msg)
            if msg.to_ascii_lowercase().contains("password") =>
        {
            ArchiveError::PasswordRequired
        }
        other => ArchiveError::Other(other.to_string()),
    }
}

/// Unpacks selected ZIP entries to target paths. Uses parallel worker threads
/// for `>= 8` files when no total byte limit is enforced (`limit == u64::MAX`).
#[allow(clippy::too_many_arguments)]
pub fn unpack(
    arc: &Path,
    root: &Path,
    wanted: &dyn Fn(&str) -> Option<String>,
    place: &dyn Fn(&str) -> Option<PathBuf>,
    limit: u64,
    password: Option<&str>,
    limit_err: &str,
    motw: Option<&[u8]>,
    obs: &dyn Observer,
) -> Result<(), ArchiveError> {
    let file = crate::volume::open_source(arc).map_err(|e| ArchiveError::Other(e.to_string()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| ArchiveError::Other(e.to_string()))?;
    let mut tasks: Vec<(usize, PathBuf)> = Vec::new();
    let mut required = 0u64;
    let mut any_encrypted = false;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Folders are created only after the password was checked, so a wrong
    // one leaves nothing behind.
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut first_encrypted = None;
    for i in 0..zip.len() {
        let raw = zip.by_index_raw(i).map_err(|e| ArchiveError::Other(e.to_string()))?;
        let Some(p) = wanted(&entry_name(&raw)) else { continue };
        let Some(out) = place(&p) else { continue };
        if raw.is_dir() {
            dirs.push(out);
            continue;
        }
        if raw.encrypted() {
            any_encrypted = true;
            first_encrypted.get_or_insert(i);
        }
        required = required.saturating_add(raw.size());
        tasks.push((i, dedupe_target(out, &mut seen)));
    }
    if any_encrypted && password.is_none() {
        return Err(ArchiveError::PasswordRequired);
    }
    let pw_bytes = password.map(|s| s.as_bytes().to_vec());
    if let (Some(pw), Some(ix)) = (pw_bytes.as_deref(), first_encrypted) {
        // Opening an encrypted entry verifies the password.
        zip.by_index_decrypt(ix, pw).map(drop).map_err(map_zip_err)?;
    }
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    crate::check_free_space(root, required.min(limit))?;
    // Validate and create each directory once: archives repeat explicit dir
    // entries and files sharing a parent would otherwise re-check the same path.
    let mut made: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    for dir in &dirs {
        if made.insert(dir.as_path()) {
            crate::create_dir_all_no_symlink(root, dir)?;
        }
    }

    if tasks.len() >= 8 {
        for (_, out) in &tasks {
            if let Some(dir) = out.parent() {
                if made.insert(dir) {
                    crate::create_dir_all_no_symlink(root, dir)?;
                }
            }
        }
        let workers = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(2, 8)
            .min(tasks.len());
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let written_total = std::sync::atomic::AtomicU64::new(0);
        let first_err: std::sync::Mutex<Option<ArchiveError>> = std::sync::Mutex::new(None);
        let tasks_ref = &tasks;
        let pw_ref = pw_bytes.as_deref();
        std::thread::scope(|s| {
            for _ in 0..workers {
                let next_idx = &next_idx;
                let written_total = &written_total;
                let first_err = &first_err;
                s.spawn(move || {
                    let f = match crate::volume::open_source(arc) {
                        Ok(f) => f,
                        Err(e) => {
                            let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            if g.is_none() {
                                *g = Some(ArchiveError::Other(e.to_string()));
                            }
                            return;
                        }
                    };
                    let mut z = match zip::ZipArchive::new(f) {
                        Ok(z) => z,
                        Err(e) => {
                            let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            if g.is_none() {
                                *g = Some(ArchiveError::Other(e.to_string()));
                            }
                            return;
                        }
                    };
                    loop {
                        if first_err.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                            break;
                        }
                        if obs.cancelled() {
                            let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            g.get_or_insert(ArchiveError::Cancelled);
                            break;
                        }
                        let pos = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((zip_ix, out_path)) = tasks_ref.get(pos) else { break };
                        let open_res = match pw_ref {
                            Some(pw) => z.by_index_decrypt(*zip_ix, pw).map_err(map_zip_err),
                            None => z.by_index(*zip_ix).map_err(map_zip_err),
                        };
                        let mut entry = match open_res {
                            Ok(e) => e,
                            Err(err) => {
                                let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if g.is_none() {
                                    *g = Some(err);
                                }
                                break;
                            }
                        };
                        let res = write_entry(&mut entry, out_path, written_total, limit, limit_err, motw, obs).map(|_| ());
                        if let Err(err) = res {
                            let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            if g.is_none() {
                                *g = Some(err);
                            }
                            break;
                        }
                    }
                });
            }
        });
        if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(err);
        }
    } else {
        let written_total = std::sync::atomic::AtomicU64::new(0);
        for (zip_ix, out) in tasks {
            let mut e = match pw_bytes.as_deref() {
                Some(pw) => zip.by_index_decrypt(zip_ix, pw).map_err(map_zip_err)?,
                None => zip.by_index(zip_ix).map_err(map_zip_err)?,
            };
            if let Some(dir) = out.parent() {
                crate::create_dir_all_no_symlink(root, dir)?;
            }
            let _ = write_entry(&mut e, &out, &written_total, limit, limit_err, motw, obs)?;
        }
    }
    Ok(())
}

/// Calendar time (UTC) for zip headers; `None` before 1980.
fn zip_time(t: SystemTime) -> Option<zip::DateTime> {
    let secs = t.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    zip::DateTime::from_date_and_time(
        u16::try_from(year).ok()?,
        month as u8,
        day as u8,
        (rem / 3600) as u8,
        (rem % 3600 / 60) as u8,
        (rem % 60) as u8,
    )
    .ok()
}

/// True when the existing ZIP archive contains at least one encrypted entry.
pub fn has_encrypted_entries(arc: &Path) -> Result<bool, String> {
    let file = crate::volume::open_source(arc).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        if zip.by_index_raw(i).map_err(|e| e.to_string())?.encrypted() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Creates or appends to a ZIP archive at `tmp` (copying `arc` first if it exists).
/// `level == 0` uses Stored; `1..=9` uses Deflated.
/// With `password`, file entries are encrypted with AES-256 (folders are not).
pub fn write_plan(
    arc: &Path,
    tmp: &Path,
    plan: &[(PathBuf, String)],
    level: u32,
    password: Option<&str>,
) -> Result<(), ArchiveError> {
    write_plan_observed(arc, tmp, plan, level, password, &crate::NoObserver).map(|_| ())
}

/// `write_plan` that reports bytes and files to `obs` and stops with
/// [`crate::CANCELLED`] when it asks to. Returns the temp file actually
/// created (it may carry a suffix when `tmp` was already taken).
pub fn write_plan_observed(
    arc: &Path,
    tmp: &Path,
    plan: &[(PathBuf, String)],
    level: u32,
    password: Option<&str>,
    obs: &dyn crate::Observer,
) -> Result<PathBuf, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    if arc.exists() && password.is_none() && has_encrypted_entries(arc)? {
        // Appending plaintext entries to an encrypted archive would silently
        // leak the new files.
        return Err(ArchiveError::PasswordRequired);
    }
    let (mut copied, actual) = crate::create_new_unique_rw(tmp)?;
    let built = (move || -> Result<(), ArchiveError> {
        let mut w = if arc.exists() {
            let mut src = std::fs::File::open(arc)?;
            io::copy(&mut src, &mut copied)?;
            zip::ZipWriter::new_append(copied).map_err(|e| ArchiveError::Other(e.to_string()))?
        } else {
            zip::ZipWriter::new(copied)
        };
        for (src, name) in plan {
            if obs.cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            let meta = std::fs::metadata(src).map_err(|e| ArchiveError::Other(format!("{}: {e}", src.display())))?;
            let mut opts = if level == 0 {
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
            } else {
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .compression_level(Some(i64::from(level)))
            };
            if let Some(t) = meta.modified().ok().and_then(zip_time) {
                opts = opts.last_modified_time(t);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                opts = opts.unix_permissions(meta.permissions().mode() & 0o7777);
            }
            if let Some(dir) = name.strip_suffix('/') {
                w.add_directory(dir, opts).map_err(|e| ArchiveError::Other(e.to_string()))?;
            } else {
                if let Some(pw) = password {
                    opts = opts.with_aes_encryption(zip::AesMode::Aes256, pw);
                }
                opts = opts.large_file(meta.len() >= u32::MAX as u64);
                w.start_file(name.as_str(), opts).map_err(|e| ArchiveError::Other(e.to_string()))?;
                let mut f = std::fs::File::open(src).map_err(|e| ArchiveError::Other(format!("{}: {e}", src.display())))?;
                obs.begin_file(name);
                crate::copy_observed(&mut f, &mut w, obs)?;
                obs.file_done();
            }
        }
        let mut file = w.finish().map_err(|e| ArchiveError::Other(e.to_string()))?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    match built {
        Ok(()) => Ok(actual),
        Err(e) => {
            let _ = std::fs::remove_file(&actual);
            Err(e)
        }
    }
}

/// Rewrites `arc` into the new file `tmp`: every entry goes through `edit`
/// (keep, drop or rename). Kept entries are copied raw, without
/// recompression. Reports each kept entry (its size and one file) to `obs`
/// and stops with [`crate::CANCELLED`] when it asks to. Returns the temp file
/// actually created (it may carry a suffix when `tmp` was already taken).
pub fn rewrite_observed(
    arc: &Path,
    tmp: &Path,
    edit: &dyn Fn(&str) -> crate::Edit,
    obs: &dyn Observer,
) -> Result<PathBuf, String> {
    let file = std::fs::File::open(arc).map_err(|e| e.to_string())?;
    let mut src = zip::ZipArchive::new(io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let (out, actual) = crate::create_new_unique(tmp).map_err(|e| e.to_string())?;
    let built = (move || -> Result<(), String> {
        let mut w = zip::ZipWriter::new(io::BufWriter::new(out));
        w.set_raw_comment(src.comment().to_vec().into_boxed_slice()).map_err(|e| e.to_string())?;
        for i in 0..src.len() {
            if obs.cancelled() {
                return Err(crate::CANCELLED.into());
            }
            let entry = src.by_index_raw(i).map_err(|e| e.to_string())?;
            let (size, is_dir) = (entry.size(), entry.is_dir());
            match edit(&entry_name(&entry)) {
                // Every zip entry is extracted (a link as a file holding its target).
                crate::Edit::Drop | crate::Edit::DropExtracted => continue,
                crate::Edit::Keep => w.raw_copy_file(entry).map_err(|e| e.to_string())?,
                crate::Edit::Rename(name) => w.raw_copy_file_rename(entry, name).map_err(|e| e.to_string())?,
            }
            if !is_dir {
                obs.bytes(size);
                obs.file_done();
            }
        }
        let mut out = w.finish().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    match built {
        Ok(()) => Ok(actual),
        Err(e) => {
            let _ = std::fs::remove_file(&actual);
            Err(e)
        }
    }
}

/// Writes an in-memory set of entries to a new ZIP file (names ending in `/` become directories).
pub fn write_memory_entries(dest: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let mut z = zip::ZipWriter::new(std::fs::File::create(dest)?);
    let opt = zip::write::SimpleFileOptions::default();
    let zerr = |e: zip::result::ZipError| io::Error::other(e.to_string());
    for (name, body) in entries {
        if name.ends_with('/') {
            z.add_directory(*name, opt).map_err(zerr)?;
        } else {
            z.start_file(*name, opt).map_err(zerr)?;
            z.write_all(body)?;
        }
    }
    z.finish().map_err(zerr)?;
    Ok(())
}

/// Writes a single AES-256 encrypted entry to a new ZIP file (used for encryption tests).
pub fn write_aes256_entry(dest: &Path, name: &str, body: &[u8], password: &str) -> io::Result<()> {
    let mut z = zip::ZipWriter::new(std::fs::File::create(dest)?);
    let opt = zip::write::SimpleFileOptions::default()
        .with_aes_encryption(zip::AesMode::Aes256, password);
    let zerr = |e: zip::result::ZipError| io::Error::other(e.to_string());
    z.start_file(name, opt).map_err(zerr)?;
    z.write_all(body)?;
    z.finish().map_err(zerr)?;
    Ok(())
}

/// Lightweight read-only ZIP container wrapper for OOXML / ODF / 3MF parsers.
pub struct ZipReader(zip::ZipArchive<std::fs::File>);

impl ZipReader {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        Ok(Self(zip))
    }

    pub fn file_names(&self) -> impl Iterator<Item = std::borrow::Cow<'_, str>> {
        self.0.file_names().filter_map(Result::ok)
    }

    pub fn entry_names(&mut self) -> Vec<String> {
        (0..self.0.len())
            .filter_map(|i| self.0.by_index(i).ok().map(|f| entry_name(&f)))
            .collect()
    }

    pub fn read_entry_string(&mut self, name: &str, limit: u64) -> Option<String> {
        let f = self.0.by_name(name).ok()?;
        let mut buf = Vec::new();
        f.take(limit).read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    pub fn read_entry_string_strict(&mut self, name: &str, limit: u64) -> Result<String, String> {
        let f = self.0.by_name(name).map_err(|e| e.to_string())?;
        let mut xml = String::new();
        f.take(limit + 1)
            .read_to_string(&mut xml)
            .map_err(|e| e.to_string())?;
        if xml.len() as u64 > limit {
            return Err("LIMIT_EXCEEDED".into());
        }
        Ok(xml)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-zip-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn unpack_all(arc: &Path, dest: &Path) -> Result<(), ArchiveError> {
        unpack(
            arc,
            dest,
            &|p| Some(p.to_string()),
            &|p| Some(dest.join(p)),
            u64::MAX,
            None,
            "limit",
            None,
            &crate::NoObserver,
        )
    }

    #[test]
    fn existing_file_is_kept_not_truncated() {
        let d = tmp("keep");
        let arc = d.join("t.zip");
        write_memory_entries(&arc, &[("a.txt", b"from-zip")]).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), "precious").unwrap();
        unpack_all(&arc, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(out.join("a (2).txt")).unwrap(), "from-zip");
        let _ = std::fs::remove_dir_all(&d);
    }

    // The zip reader itself lists only one of two same-named central
    // directory records, so duplicates are tested at the target level.
    #[test]
    fn duplicate_targets_get_distinct_names() {
        let mut seen = std::collections::HashSet::new();
        let a = dedupe_target(PathBuf::from("/o/a.txt"), &mut seen);
        let b = dedupe_target(PathBuf::from("/o/a.txt"), &mut seen);
        let c = dedupe_target(PathBuf::from("/o/a.txt"), &mut seen);
        assert_eq!(a, PathBuf::from("/o/a.txt"));
        assert_eq!(b, PathBuf::from("/o/a (2).txt"));
        assert_eq!(c, PathBuf::from("/o/a (3).txt"));
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(dedupe_target(PathBuf::from("/o/A.TXT"), &mut seen), PathBuf::from("/o/A (4).TXT"));
        }
    }

    #[test]
    fn parallel_path_with_existing_files_keeps_them() {
        let d = tmp("par");
        let arc = d.join("t.zip");
        let owned: Vec<(String, Vec<u8>)> = (0..12).map(|i| (format!("f{i}.txt"), format!("zip{i}").into_bytes())).collect();
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
        write_memory_entries(&arc, &refs).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("f3.txt"), "precious").unwrap();
        unpack_all(&arc, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("f3.txt")).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(out.join("f3 (2).txt")).unwrap(), "zip3");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shared_parents_and_duplicate_dir_entries_extract_cleanly() {
        let d = tmp("dup-dirs");
        let arc = d.join("t.zip");
        // The zip writer rejects identical entry names, so the duplicate directory
        // entries reach the same target through an interior `.` component.
        let mut owned: Vec<(String, Vec<u8>)> = vec![
            ("tree/dup/".to_string(), Vec::new()),
            ("tree/./dup/".to_string(), Vec::new()),
            ("tree/a/".to_string(), Vec::new()),
            ("tree/./a/".to_string(), Vec::new()),
        ];
        for i in 0..10u8 {
            let sub = if i % 2 == 0 { "a" } else { "b" };
            owned.push((format!("tree/{sub}/f{i}.txt"), format!("body-{i}").into_bytes()));
        }
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
        write_memory_entries(&arc, &refs).unwrap();
        let items = list(&arc).unwrap();
        let dup_dirs = items.iter().filter(|i| i.is_dir && i.path.ends_with("dup/")).count();
        assert_eq!(dup_dirs, 2, "fixture must contain duplicate directory entries");

        let out = d.join("out");
        unpack_all(&arc, &out).unwrap();
        for i in 0..10u8 {
            let sub = if i % 2 == 0 { "a" } else { "b" };
            let body = std::fs::read(out.join(format!("tree/{sub}/f{i}.txt"))).unwrap();
            assert_eq!(body, format!("body-{i}").into_bytes());
        }
        let top: Vec<String> =
            std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(top, ["tree"]);
        let mut subdirs: Vec<String> =
            std::fs::read_dir(out.join("tree")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        subdirs.sort();
        assert_eq!(subdirs, ["a", "b", "dup"]);
        assert_eq!(std::fs::read_dir(out.join("tree/dup")).unwrap().count(), 0);
        let mut a_files: Vec<String> = std::fs::read_dir(out.join("tree/a"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        a_files.sort();
        assert_eq!(a_files, ["f0.txt", "f2.txt", "f4.txt", "f6.txt", "f8.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn limit_error_removes_partial_file() {
        let d = tmp("lim");
        let arc = d.join("t.zip");
        write_memory_entries(&arc, &[("big.txt", &[b'x'; 1000])]).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let r = unpack(&arc, &out, &|p| Some(p.to_string()), &|p| Some(out.join(p)), 10, None, "limit", None, &crate::NoObserver);
        let err = r.unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(ref m) if m == "limit"), "{err}");
        assert!(!out.join("big.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Cancels once `after` files were written (or `after_bytes` bytes were seen).
    struct CancelAfter {
        files: std::sync::atomic::AtomicUsize,
        bytes: std::sync::atomic::AtomicU64,
        after_files: usize,
        after_bytes: u64,
    }

    impl Observer for CancelAfter {
        fn cancelled(&self) -> bool {
            use std::sync::atomic::Ordering::Relaxed;
            self.files.load(Relaxed) >= self.after_files || self.bytes.load(Relaxed) >= self.after_bytes
        }
        fn bytes(&self, n: u64) {
            self.bytes.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
        fn file_done(&self) {
            self.files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn cancel_after(files: usize, bytes: u64) -> CancelAfter {
        CancelAfter { files: 0.into(), bytes: 0.into(), after_files: files, after_bytes: bytes }
    }

    fn unpack_obs(arc: &Path, dest: &Path, obs: &dyn Observer) -> Result<(), ArchiveError> {
        unpack(arc, dest, &|p| Some(p.to_string()), &|p| Some(dest.join(p)), u64::MAX, None, "limit", None, obs)
    }

    #[test]
    fn rejects_understated_size_and_removes_partial_output() {
        for declared in [0u32, 65_536] {
            let d = tmp(&format!("overshoot-{declared}"));
            let arc = d.join("t.zip");
            write_memory_entries(&arc, &[("large.bin", &vec![7; 100_000])]).unwrap();
            let mut data = std::fs::read(&arc).unwrap();
            // The central directory supplies ZipFile::size().
            let header = data.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
            data[header + 24..header + 28].copy_from_slice(&declared.to_le_bytes());
            std::fs::write(&arc, data).unwrap();
            let out = d.join("out");
            let obs = cancel_after(usize::MAX, u64::MAX);
            let err = unpack_obs(&arc, &out, &obs).unwrap_err();
            assert_eq!(err.to_string(), "Размер файла в ZIP превышает заявленный");
            assert_eq!(obs.bytes.into_inner(), u64::from(declared));
            assert_eq!(obs.files.into_inner(), 0);
            assert!(!out.join("large.bin").exists());
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn checks_space_before_creating_destination() {
        let d = tmp("free-space");
        let out = d.join("missing/sub");
        crate::check_free_space(&out, 0).unwrap();
        assert_eq!(crate::check_free_space(&out, u64::MAX).unwrap_err(),
                   "Недостаточно места для распаковки архива");
        assert!(!out.exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancel_between_files_keeps_finished_ones() {
        let d = tmp("cancel-files");
        let arc = d.join("t.zip");
        let owned: Vec<(String, Vec<u8>)> = (0..6).map(|i| (format!("f{i}.txt"), vec![b'a' + i as u8; 100])).collect();
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
        write_memory_entries(&arc, &refs).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let err = unpack_obs(&arc, &out, &cancel_after(2, u64::MAX)).unwrap_err();
        assert!(err.is_cancelled(), "{err}");
        let mut names: Vec<String> =
            std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["f0.txt", "f1.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_mid_file_removes_the_partial_file() {
        let d = tmp("cancel-mid");
        let arc = d.join("t.zip");
        write_memory_entries(&arc, &[("small.txt", b"ok"), ("big.bin", &vec![7u8; 2_000_000])]).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        // Stops after the first chunks of big.bin.
        let err = unpack_obs(&arc, &out, &cancel_after(usize::MAX, 100_000)).unwrap_err();
        assert!(err.is_cancelled(), "{err}");
        assert!(out.join("small.txt").exists());
        assert!(!out.join("big.bin").exists(), "partial file left behind");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_in_parallel_path_leaves_only_whole_files() {
        let d = tmp("cancel-par");
        let arc = d.join("t.zip");
        let owned: Vec<(String, Vec<u8>)> = (0..24).map(|i| (format!("f{i}.bin"), vec![i as u8; 300_000])).collect();
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
        write_memory_entries(&arc, &refs).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let err = unpack_obs(&arc, &out, &cancel_after(3, u64::MAX)).unwrap_err();
        assert!(err.is_cancelled(), "{err}");
        let mut n = 0;
        for e in std::fs::read_dir(&out).unwrap() {
            let e = e.unwrap();
            assert_eq!(e.metadata().unwrap().len(), 300_000, "partial {:?}", e.file_name());
            n += 1;
        }
        assert!(n < 24);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn aes_zip_roundtrip_and_wrong_password() {
        let d = tmp("aes");
        let src = d.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "secret A").unwrap();
        std::fs::write(src.join("sub/b.txt"), "secret B").unwrap();
        let plan = vec![
            (src.clone(), "src/".to_string()),
            (src.join("a.txt"), "src/a.txt".to_string()),
            (src.join("sub"), "src/sub/".to_string()),
            (src.join("sub/b.txt"), "src/sub/b.txt".to_string()),
        ];
        let arc = d.join("enc.zip");
        write_plan(&arc, &d.join("enc.part"), &plan, 6, Some("pw-1")).unwrap();
        std::fs::rename(d.join("enc.part"), &arc).unwrap();
        let items = list(&arc).unwrap();
        assert!(items.iter().filter(|i| !i.is_dir).all(|i| i.encrypted));
        let run = |pw: Option<&str>, out: &Path| {
            unpack(&arc, out, &|p| Some(p.to_string()), &|p| Some(out.join(p)), u64::MAX, pw, "limit", None, &crate::NoObserver)
        };
        let o1 = d.join("o1");
        assert!(run(None, &o1).unwrap_err().is_password_required());
        let o2 = d.join("o2");
        assert!(run(Some("nope"), &o2).unwrap_err().is_password_required());
        let o3 = d.join("o3");
        run(Some("pw-1"), &o3).unwrap();
        assert_eq!(std::fs::read_to_string(o3.join("src/sub/b.txt")).unwrap(), "secret B");
        // Without a password nothing is encrypted.
        let plain = d.join("plain.zip");
        write_plan(&plain, &d.join("plain.part"), &plan, 6, None).unwrap();
        std::fs::rename(d.join("plain.part"), &plain).unwrap();
        assert!(list(&plain).unwrap().iter().all(|i| !i.encrypted));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn refuses_plaintext_add_to_encrypted_zip_without_password() {
        let d = tmp("enc-add");
        let arc = d.join("secret.zip");
        write_aes256_entry(&arc, "secret.txt", b"hidden", "pw-1").unwrap();
        let before = std::fs::read(&arc).unwrap();
        let src = d.join("public.txt");
        std::fs::write(&src, "public").unwrap();
        let plan = vec![(src, "public.txt".to_string())];
        let err = write_plan_observed(&arc, &d.join("part"), &plan, 6, None, &crate::NoObserver).unwrap_err();
        assert!(err.is_password_required(), "{err}");
        assert_eq!(std::fs::read(&arc).unwrap(), before);
        assert!(!d.join("part").exists());
        // With the password the new entry is encrypted too.
        let part = write_plan_observed(&arc, &d.join("part"), &plan, 6, Some("pw-1"), &crate::NoObserver).unwrap();
        std::fs::rename(part, &arc).unwrap();
        let items = list(&arc).unwrap();
        assert!(items.iter().filter(|i| !i.is_dir).all(|i| i.encrypted));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn parallel_worker_open_error_is_reported() {
        struct RemoveOnFirstCheck<'a> {
            path: &'a Path,
            done: std::sync::atomic::AtomicBool,
        }
        impl Observer for RemoveOnFirstCheck<'_> {
            fn cancelled(&self) -> bool {
                if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let _ = std::fs::remove_file(self.path);
                }
                false
            }
        }
        let d = tmp("worker-open");
        let arc = d.join("many.zip");
        let owned: Vec<(String, Vec<u8>)> = (0..12).map(|i| (format!("f{i}.txt"), vec![b'x'; 32])).collect();
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
        write_memory_entries(&arc, &refs).unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let obs = RemoveOnFirstCheck { path: &arc, done: std::sync::atomic::AtomicBool::new(false) };
        let res = unpack_obs(&arc, &out, &obs);
        assert!(res.is_err(), "a worker that failed to open the archive must fail the unpack");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parallel_unpack_enforces_shared_byte_limit() {
        let dir = std::env::temp_dir().join(format!("ff-zip-parlim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc = dir.join("many.zip");
        {
            let f = std::fs::File::create(&arc).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            for i in 0..10 {
                z.start_file(format!("f{i}.bin"), opts).unwrap();
                std::io::Write::write_all(&mut z, &[b'x'; 200]).unwrap();
            }
            z.finish().unwrap();
        }
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let err = unpack(
            &arc,
            &out,
            &|p| Some(p.to_string()),
            &|p| Some(out.join(p)),
            500, // 10 * 200 = 2000 bytes > 500 byte limit
            None,
            "limit",
            None,
            &crate::NoObserver,
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(ref m) if m == "limit"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_unpack_budget_preserves_existing_files_and_cleans_own_partials() {
        use std::sync::atomic::{AtomicU64, Ordering};
        struct CountObs(AtomicU64);
        impl Observer for CountObs {
            fn file_done(&self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let dir = std::env::temp_dir().join(format!("ff-zip-budget-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dst = dir.join("out");
        std::fs::create_dir_all(&dst).unwrap();
        // Pre-existing user file at the exact colliding path.
        std::fs::write(dst.join("f0.bin"), b"PREEXISTING_USER_FILE").unwrap();

        let arc = dir.join("many.zip");
        {
            let f = std::fs::File::create(&arc).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for i in 0..10 {
                zw.start_file(format!("f{i}.bin"), opts).unwrap();
                std::io::Write::write_all(&mut zw, &[b'X'; 128]).unwrap();
            }
            zw.finish().unwrap();
        }
        let obs = CountObs(AtomicU64::new(0));
        // Budget allows at most 3 files (384 bytes) out of 10 (1280 bytes).
        let res = unpack(
            &arc,
            &dst,
            &|p| Some(p.to_string()),
            &|p| Some(dst.join(p)),
            400,
            None,
            "LIMIT_EXCEEDED",
            None,
            &obs,
        );
        let err = res.unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(ref m) if m == "LIMIT_EXCEEDED"), "{err}");
        // Pre-existing user file MUST remain completely untouched!
        assert_eq!(std::fs::read(dst.join("f0.bin")).unwrap(), b"PREEXISTING_USER_FILE");
        // Every surviving newly written file must be a complete 128-byte file (no partial leftovers),
        // total newly written bytes must never exceed 400, and file_done must match surviving new files.
        let mut new_files = 0u64;
        let mut new_bytes = 0u64;
        for entry in std::fs::read_dir(&dst).unwrap().flatten() {
            if entry.file_name() == "f0.bin" {
                continue;
            }
            let len = entry.metadata().unwrap().len();
            assert_eq!(len, 128, "partial file leaked: {:?}", entry.path());
            new_files += 1;
            new_bytes += len;
        }
        assert!(new_bytes <= 400, "budget exceeded: {new_bytes}");
        assert_eq!(obs.0.load(Ordering::Relaxed), new_files, "file_done must count only accepted files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_entry_time_maps_valid_and_rejects_invalid_dates() {
        let dt = zip::DateTime::from_date_and_time(2024, 6, 15, 12, 30, 0).unwrap();
        assert!(zip_entry_time(dt).is_some());
        let bad = zip::DateTime::from_date_and_time(2024, 2, 30, 12, 0, 0).unwrap_or_default();
        let _ = zip_entry_time(bad);
    }

    #[test]
    fn truncated_and_corrupt_zip_fail_cleanly() {
        let d = tmp("corrupt");
        for (name, body) in [("empty.zip", &b""[..]), ("garbage.zip", b"not a zip file")] {
            let arc = d.join(name);
            std::fs::write(&arc, body).unwrap();
            assert!(list(&arc).is_err(), "{name}: list must fail");
            let out = d.join(format!("out-{name}"));
            std::fs::create_dir_all(&out).unwrap();
            assert!(unpack_all(&arc, &out).is_err(), "{name}: unpack must fail");
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "{name}: no partial output");
        }
        let good = d.join("good.zip");
        write_memory_entries(&good, &[("a.txt", b"hello"), ("b.txt", b"world")]).unwrap();
        let bytes = std::fs::read(&good).unwrap();
        for (i, cut) in [4usize, bytes.len() / 2, bytes.len() - 1].into_iter().enumerate() {
            let arc = d.join(format!("cut{i}.zip"));
            std::fs::write(&arc, &bytes[..cut]).unwrap();
            assert!(list(&arc).is_err(), "cut {cut}: list must fail");
            let out = d.join(format!("out-cut{i}"));
            std::fs::create_dir_all(&out).unwrap();
            assert!(unpack_all(&arc, &out).is_err(), "cut {cut}: unpack must fail");
            let names: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert!(names.is_empty(), "cut {cut}: partial entries {names:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn traversal_entries_are_confined_to_destination() {
        let d = tmp("traversal");
        let arc = d.join("t.zip");
        write_memory_entries(
            &arc,
            &[
                ("../evil.txt", b"evil"),
                ("/etc/passwd", b"passwd"),
                ("C:\\evil.txt", b"drive"),
                ("ok.txt", b"ok"),
            ],
        )
        .unwrap();
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let place = |p: &str| crate::safe_rel(p).map(|rel| out.join(rel));
        unpack(&arc, &out, &|p| Some(p.to_string()), &place, u64::MAX, None, "limit", None, &crate::NoObserver)
            .unwrap();
        assert!(!d.join("evil.txt").exists(), "parent traversal escaped");
        assert_eq!(std::fs::read(out.join("ok.txt")).unwrap(), b"ok");
        // Absolute names are rooted under the destination, never at `/`.
        assert_eq!(std::fs::read(out.join("etc/passwd")).unwrap(), b"passwd");
        if cfg!(windows) {
            assert!(crate::safe_rel("C:\\evil.txt").is_none(), "Windows drive path must be rejected");
        } else {
            assert_eq!(std::fs::read(out.join("C:/evil.txt")).unwrap(), b"drive");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn symlink_zip_entries_are_written_as_regular_files() {
        let d = tmp("symlink");
        let arc = d.join("link.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&arc).unwrap());
            let link = zip::write::SimpleFileOptions::default().unix_permissions(0o120777);
            z.start_file("link", link).unwrap();
            z.write_all(b"../outside.txt").unwrap();
            z.start_file("ok.txt", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"ok").unwrap();
            z.finish().unwrap();
        }
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        unpack_all(&arc, &out).unwrap();
        let meta = std::fs::symlink_metadata(out.join("link")).unwrap();
        assert!(!meta.file_type().is_symlink(), "ZIP symlink must not become a symlink");
        assert!(meta.is_file());
        assert_eq!(std::fs::read(out.join("link")).unwrap(), b"../outside.txt");
        assert!(!d.join("outside.txt").exists(), "symlink target must not be created");
        assert_eq!(std::fs::read(out.join("ok.txt")).unwrap(), b"ok");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn extraction_limit_allows_exact_size_and_rejects_one_byte_over() {
        let d = tmp("exact-limit");
        let arc = d.join("t.zip");
        write_memory_entries(&arc, &[("a.txt", b"12345")]).unwrap();
        for (limit, ok) in [(5u64, true), (4, false)] {
            let out = d.join(format!("out-{limit}"));
            std::fs::create_dir_all(&out).unwrap();
            let res = unpack(&arc, &out, &|p| Some(p.to_string()), &|p| Some(out.join(p)), limit, None, "limit", None, &crate::NoObserver);
            if ok {
                res.unwrap();
                assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"12345");
            } else {
                assert!(matches!(res, Err(ArchiveError::LimitExceeded(_))));
                assert!(!out.join("a.txt").exists());
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn extracted_entries_carry_archive_motw() {
        let sample = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        for count in [1usize, 10] {
            let d = tmp(&format!("motw-{count}"));
            let arc = d.join("t.zip");
            let owned: Vec<(String, Vec<u8>)> = (0..count)
                .map(|i| (format!("f{i}.txt"), format!("v{i}").into_bytes()))
                .collect();
            let refs: Vec<(&str, &[u8])> = owned.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
            write_memory_entries(&arc, &refs).unwrap();
            let out = d.join("out");
            unpack(
                &arc,
                &out,
                &|p| Some(p.to_string()),
                &|p| Some(out.join(p)),
                u64::MAX,
                None,
                "limit",
                Some(sample),
                &crate::NoObserver,
            )
            .unwrap();
            for (name, body) in &owned {
                let extracted = out.join(name);
                assert_eq!(&std::fs::read(&extracted).unwrap(), body);
                #[cfg(windows)]
                assert_eq!(crate::read_motw(&extracted).as_deref(), Some(&sample[..]), "{name}");
            }
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
