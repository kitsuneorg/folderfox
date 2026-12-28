//! `folderfox-archive`: extended archive engines for FolderFox.
//!
//! Adds pure-Rust RAR 1.5–5 (`rarchive`), ISO 9660 / UDF (`hadris-iso` /
//! `hadris-udf`), and split-volume chaining (`.001`).

pub mod iso;
pub mod rar;
pub mod sevenz;
pub mod streams;
pub mod tar_arc;
pub mod volume;
pub mod zip_arc;

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Best-effort preflight. The destination may not exist yet, and some
/// filesystems do not report space. Writes still have to handle disk-full errors.
pub fn check_free_space(dest: &Path, required: u64) -> Result<(), String> {
    if required == 0 {
        return Ok(());
    }
    let path = std::path::absolute(dest).map_err(|e| e.to_string())?;
    if let Some(dir) = path.ancestors().find(|p| p.is_dir())
        && let Some(free) = available_bytes(dir)
        && free < required
    {
        return Err("Недостаточно места для распаковки архива".into());
    }
    Ok(())
}

#[cfg(windows)]
fn available_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, unused: *mut u64) -> i32;
    }
    let wide: Vec<_> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: wide is NUL-terminated, free is writable and both optional outputs are null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(unix)]
fn available_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs is a plain C struct; zeroed is a valid initial value that
    // statvfs fully writes on success.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and st is writable.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let block = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    // Pseudo-filesystems may report no space at all (df shows '-'/'*'): unknown.
    if st.f_blocks == 0 || block == 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(block))
}

#[cfg(not(any(unix, windows)))]
fn available_bytes(_: &Path) -> Option<u64> {
    None
}

#[derive(Clone, Debug)]
pub struct ArchiveItem {
    /// Forward-slash relative path inside the archive, no leading/trailing slash.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    /// Compressed byte size inside the archive when known (ZIP central directory).
    pub compressed_size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub encrypted: bool,
}

/// Largest Mark-of-the-Web (`Zone.Identifier`) stream copied along on
/// extraction.
pub const MAX_MOTW_BYTES: usize = 4096;

/// Checks a Mark-of-the-Web stream before it is written to an extracted file:
/// it must be non-empty, free of NUL bytes, carry a `[ZoneTransfer]` section
/// header with at least one line after it, and is capped at [`MAX_MOTW_BYTES`].
pub fn sanitize_motw(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    fn trim_ascii(line: &[u8]) -> &[u8] {
        let start = line.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(line.len());
        let end = line.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(start, |i| i + 1);
        &line[start..end]
    }
    let out = &bytes[..bytes.len().min(MAX_MOTW_BYTES)];
    let mut in_zone = false;
    let mut has_value = false;
    for line in out.split(|&b| b == b'\n') {
        let line = trim_ascii(line);
        if line.is_empty() {
            continue;
        }
        if line.starts_with(b"[") && line.ends_with(b"]") {
            in_zone = line.eq_ignore_ascii_case(b"[ZoneTransfer]");
            continue;
        }
        if in_zone {
            has_value = true;
            break;
        }
    }
    has_value.then(|| out.to_vec())
}

#[cfg(windows)]
fn motw_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(":Zone.Identifier");
    PathBuf::from(name)
}

/// Reads the archive's Mark-of-the-Web (`Zone.Identifier`) stream so extracted
/// files can carry it along. `None` off Windows, or when the archive has none.
#[cfg(windows)]
pub fn read_motw(archive: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let path = motw_path(archive);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    let mut buf = Vec::new();
    file.take((MAX_MOTW_BYTES as u64).saturating_add(1)).read_to_end(&mut buf).ok()?;
    sanitize_motw(&buf)
}

/// Reads the archive's Mark-of-the-Web stream (a no-op off Windows).
#[cfg(not(windows))]
pub fn read_motw(_archive: &Path) -> Option<Vec<u8>> {
    None
}

/// Copies a Mark-of-the-Web stream onto an extracted file. Best-effort: errors
/// (such as on FAT32/exFAT volumes without alternate data streams) are ignored.
#[cfg(windows)]
pub fn write_motw(file: &Path, data: &[u8]) {
    let Some(clean) = sanitize_motw(data) else { return };
    let _ = std::fs::write(motw_path(file), &clean);
}

/// Copies a Mark-of-the-Web stream onto an extracted file (a no-op off Windows).
#[cfg(not(windows))]
pub fn write_motw(_file: &Path, _data: &[u8]) {}

/// Error text of an operation stopped by the user (see [`Observer`]).
pub const CANCELLED: &str = "CANCELLED";

/// True when `err` reports a cancelled operation.
pub fn is_cancelled(err: &str) -> bool {
    err.contains(CANCELLED)
}

/// Typed archive error, so callers can tell an encrypted archive from an
/// ordinary failure whose message merely mentions a file named "password".
#[derive(Debug)]
pub enum ArchiveError {
    /// The archive or entry is encrypted and needs a password (or the given
    /// password was wrong).
    PasswordRequired,
    /// The operation was cancelled through its [`Observer`].
    Cancelled,
    /// An extraction or packing limit was exceeded (the localized message).
    LimitExceeded(String),
    /// An I/O failure.
    Io(std::io::Error),
    /// Any other failure (the message).
    Other(String),
}

impl ArchiveError {
    /// True when the error means the archive needs a password or the password
    /// was wrong.
    pub fn is_password_required(&self) -> bool {
        matches!(self, Self::PasswordRequired)
    }

    /// True when the operation was cancelled.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PasswordRequired => f.write_str("Архив защищён паролем"),
            Self::Cancelled => f.write_str(CANCELLED),
            Self::LimitExceeded(message) => f.write_str(message),
            Self::Io(e) => write!(f, "{e}"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ArchiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ArchiveError {
    fn from(e: std::io::Error) -> Self {
        if e.to_string() == CANCELLED {
            Self::Cancelled
        } else {
            Self::Io(e)
        }
    }
}

impl From<String> for ArchiveError {
    fn from(message: String) -> Self {
        if message == CANCELLED {
            Self::Cancelled
        } else {
            Self::Other(message)
        }
    }
}

impl From<&str> for ArchiveError {
    fn from(message: &str) -> Self {
        if message == CANCELLED {
            Self::Cancelled
        } else {
            Self::Other(message.to_string())
        }
    }
}

impl From<ArchiveError> for String {
    fn from(err: ArchiveError) -> Self {
        err.to_string()
    }
}

/// What a rewrite of an archive (see `zip_arc::rewrite_observed`,
/// `tar_arc::rewrite_observed`) does with one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Copied as it is (zip: raw, without recompression).
    Keep,
    /// Left out of the new archive.
    Drop,
    /// Left out only if extraction handles the entry (a file or folder); in a
    /// tar, links and special entries stay, and so does a folder that still
    /// has such an entry inside. For moving out of an archive.
    DropExtracted,
    /// Copied under this path.
    Rename(String),
}

/// Progress and cancel hooks of an extraction. Calls may come from several
/// worker threads at once.
pub trait Observer: Sync {
    /// True once the user cancelled; may block while the job is paused.
    fn cancelled(&self) -> bool {
        false
    }
    /// Total work is known (or grew): bytes and files still to process.
    fn set_total(&self, _bytes: u64, _files: u64) {}
    /// An entry is about to be written.
    fn begin_file(&self, _name: &str) {}
    /// `n` more bytes were written.
    fn bytes(&self, _n: u64) {}
    /// An entry was written completely.
    fn file_done(&self) {}
    /// Something the user should know that does not stop the work: "path: what".
    fn warning(&self, _message: &str) {}
}

/// An [`Observer`] that never cancels and ignores progress.
pub struct NoObserver;
impl Observer for NoObserver {}

/// `io::copy` that reports progress and stops with [`CANCELLED`] once the
/// observer asks for it (checked before every chunk).
pub fn copy_observed(
    r: &mut dyn std::io::Read,
    w: &mut dyn std::io::Write,
    obs: &dyn Observer,
) -> std::io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if obs.cancelled() {
            return Err(std::io::Error::other(CANCELLED));
        }
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..n])?;
        total += n as u64;
        obs.bytes(n as u64);
    }
}

/// Reserves `n` bytes atomically from a shared `used` counter without exceeding `limit`.
pub fn reserve_budget(used: &std::sync::atomic::AtomicU64, n: u64, limit: u64) -> bool {
    use std::sync::atomic::Ordering;
    if limit == u64::MAX {
        used.fetch_add(n, Ordering::Relaxed);
        return true;
    }
    let mut cur = used.load(Ordering::Acquire);
    loop {
        let Some(next) = cur.checked_add(n).filter(|&v| v <= limit) else {
            return false;
        };
        match used.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

/// Like [`copy_observed`], reserving every chunk against a shared atomic byte
/// budget BEFORE writing it to disk so parallel extractors can never overshoot `limit`.
pub fn copy_observed_limited(
    r: &mut dyn std::io::Read,
    w: &mut dyn std::io::Write,
    used: &std::sync::atomic::AtomicU64,
    limit: u64,
    limit_err: &str,
    obs: &dyn Observer,
) -> Result<u64, ArchiveError> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ArchiveError::Io(e)),
        };
        if !reserve_budget(used, n as u64, limit) {
            return Err(ArchiveError::LimitExceeded(limit_err.to_string()));
        }
        w.write_all(&buf[..n]).map_err(ArchiveError::Io)?;
        total += n as u64;
        obs.bytes(n as u64);
    }
}

/// A reader that reports to an [`Observer`] and fails with [`CANCELLED`] once
/// it asks for it (checked before every read). With `count` the bytes read are
/// reported as progress; without, only cancel/pause is honoured (for data that
/// is copied along and not part of the totals).
pub struct ObservedReader<'a, R> {
    inner: R,
    obs: &'a dyn Observer,
    count: bool,
}

impl<'a, R> ObservedReader<'a, R> {
    pub fn new(inner: R, obs: &'a dyn Observer, count: bool) -> Self {
        Self { inner, obs, count }
    }
}

impl<R: std::io::Read> std::io::Read for ObservedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.obs.cancelled() {
            return Err(std::io::Error::other(CANCELLED));
        }
        let n = self.inner.read(buf)?;
        if self.count {
            self.obs.bytes(n as u64);
        }
        Ok(n)
    }
}

/// Maximum directory nesting depth allowed for archive entry paths.
pub const MAX_ARCHIVE_DEPTH: usize = 64;

/// Returns `true` if `seg` is a safe single path component for archive extraction:
/// rejects empty segments, `.`/`..` (also with trailing spaces/dots that Windows
/// strips), and NUL bytes everywhere. On Windows it also rejects illegal
/// characters (`:`, `<`, `>`, `"`, `|`, `?`, `*`, control characters), trailing
/// dots or spaces, and reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1`–`COM9`, `LPT1`–`LPT9`). On Unix those are ordinary file name bytes
/// (`log 12:30.txt` is a valid Unix name).
pub fn is_safe_component(seg: &str) -> bool {
    if seg.is_empty() || seg.contains('\0') {
        return false;
    }
    let trimmed = seg.trim_end_matches([' ', '.']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return false;
    }
    if cfg!(windows) {
        if seg.ends_with([' ', '.'])
            || seg.chars().any(|c| {
                matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 0x20
            })
        {
            return false;
        }
        let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit()
                && stem.as_bytes()[3] != b'0');
        if reserved {
            return false;
        }
    }
    true
}

/// Validates an archive entry path to prevent Zip-Slip / directory traversal,
/// NTFS ADS / drive-relative injection, reserved device names, and excessive nesting.
pub fn safe_rel(s: &str) -> Option<PathBuf> {
    if s.contains('\0') {
        return None;
    }
    let clean = s.replace('\\', "/");
    let trimmed = clean.trim_start_matches("./").trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let rel = Path::new(trimmed);
    let mut depth = 0usize;
    for c in rel.components() {
        let Component::Normal(os) = c else {
            return None;
        };
        let seg = os.to_str()?;
        if !is_safe_component(seg) {
            return None;
        }
        depth += 1;
        if depth > MAX_ARCHIVE_DEPTH {
            return None;
        }
    }
    (depth > 0).then(|| rel.to_path_buf())
}

/// Returns true if `lower` is an archive format handled by `folderfox-archive`.
pub fn is_extra_archive(lower: &str) -> bool {
    lower.ends_with(".rar")
        || lower.ends_with(".iso")
        || lower.ends_with(".udf")
        || lower.ends_with(".001")
}

/// `name (n).ext` for `n >= 2` (the extension of a dotfile is not split off).
pub fn numbered_path(path: &Path, n: u32) -> PathBuf {
    let name = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let numbered = match name.rfind('.') {
        Some(dot) if dot > 0 => {
            let (stem, ext) = name.split_at(dot);
            format!("{stem} ({n}){ext}")
        }
        _ => format!("{name} ({n})"),
    };
    path.with_file_name(numbered)
}

/// Creates `dir` and any missing parent directories under `root`, refusing to
/// traverse or create through any pre-existing symbolic link (or Windows
/// junction/reparse point) below `root`. `root` itself may be a symlink when
/// the user explicitly extracts into a symlinked folder.
pub fn create_dir_all_no_symlink(root: &Path, dir: &Path) -> std::io::Result<()> {
    let rel = dir.strip_prefix(root).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("extract path escapes destination root: {}", dir.display()),
        )
    })?;
    match std::fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(root)?;
        }
        Err(e) => return Err(e),
    }
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unsafe path component in {}", dir.display()),
            ));
        };
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("refusing to extract through symlink: {}", cur.display()),
                    ));
                }
                if !m.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        format!("expected directory, found file: {}", cur.display()),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::create_dir(&cur) {
                    Ok(()) => {}
                    Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {
                        let m = std::fs::symlink_metadata(&cur)?;
                        if m.file_type().is_symlink() || !m.is_dir() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                format!("refusing to extract through symlink: {}", cur.display()),
                            ));
                        }
                    }
                    Err(ce) => return Err(ce),
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) const O_NOFOLLOW: i32 = if cfg!(all(
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "arm", target_arch = "aarch64")
)) {
    0o100000
} else if cfg!(any(target_os = "linux", target_os = "android")) {
    0o400000
} else if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
)) {
    0x0100
} else {
    0
};

fn open_new_exclusive(path: &Path, read: bool) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(read).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(O_NOFOLLOW);
    }
    opts.open(path)
}

fn create_unique_with(path: &Path, read: bool) -> std::io::Result<(std::fs::File, PathBuf)> {
    let mut candidate = path.to_path_buf();
    for n in 2..10_000u32 {
        match open_new_exclusive(&candidate, read) {
            Ok(f) => return Ok((f, candidate)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => candidate = numbered_path(path, n),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free file name"))
}

/// Creates `path` exclusively (never truncates, never follows a symlink at
/// `path`). If the name is taken, `name (2).ext`, `name (3).ext`... is tried.
/// Returns the open file and the path actually created.
pub fn create_new_unique(path: &Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    create_unique_with(path, false)
}

/// Like [`create_new_unique`], but also opens the file for reading (needed to
/// append to a copied ZIP archive).
pub fn create_new_unique_rw(path: &Path) -> std::io::Result<(std::fs::File, PathBuf)> {
    create_unique_with(path, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn available_bytes_uses_statvfs_on_temp_dir() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        // A normal temporary filesystem reports usable space; pseudo-filesystems
        // that report none are treated as unknown and never block extraction.
        match available_bytes(d.path()) {
            Some(free) => {
                assert!(free > 0);
                assert!(check_free_space(d.path(), 1).is_ok());
                assert!(check_free_space(d.path(), u64::MAX).is_err());
            }
            None => assert!(check_free_space(d.path(), u64::MAX).is_ok()),
        }
        // Paths that do not exist yet fall back to the nearest existing ancestor.
        assert!(check_free_space(&d.path().join("missing/deep"), 1).is_ok());
        // Embedded NUL and missing paths report None (unknown space, so the
        // best-effort preflight does not block extraction).
        assert_eq!(available_bytes(Path::new("bad\0path")), None);
        assert_eq!(available_bytes(Path::new("/nonexistent-folderfox-statvfs-probe")), None);
        // Non-UTF8 paths are passed through as raw bytes.
        let odd = d.path().join(std::ffi::OsStr::from_bytes(b"dir-\xff"));
        std::fs::create_dir(&odd).unwrap();
        if available_bytes(d.path()).is_some() {
            assert!(available_bytes(&odd).is_some());
            assert!(check_free_space(&odd, 1).is_ok());
        }
        assert_eq!(check_free_space(d.path(), 0), Ok(()));
    }

    #[test]
    fn create_new_unique_keeps_existing_files() {
        let d = std::env::temp_dir().join(format!("folderfox-arc-uniq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "old").unwrap();
        let (_f, p) = create_new_unique(&d.join("a.txt")).unwrap();
        assert_eq!(p, d.join("a (2).txt"));
        let (_f2, p2) = create_new_unique(&d.join("a.txt")).unwrap();
        assert_eq!(p2, d.join("a (3).txt"));
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "old");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.join("nowhere"), d.join("link")).unwrap();
            let (_f3, p3) = create_new_unique(&d.join("link")).unwrap();
            assert_eq!(p3, d.join("link (2)"));
            assert!(!d.join("nowhere").exists(), "symlink must not be followed");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn create_dir_all_no_symlink_rejects_existing_dir_symlink() {
        let base = std::env::temp_dir().join(format!("folderfox-arc-dirsym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("dest");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();

        let err = create_dir_all_no_symlink(&root, &root.join("sub/nested")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!outside.join("nested").exists(), "must not create directories through symlink");

        // Normal nested directory under root succeeds.
        create_dir_all_no_symlink(&root, &root.join("real/nested")).unwrap();
        assert!(root.join("real/nested").is_dir());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn create_dir_all_no_symlink_allows_symlinked_root() {
        let base = std::env::temp_dir().join(format!("folderfox-arc-rootsym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let root = base.join("root");
        std::os::unix::fs::symlink(&real, &root).unwrap();

        // The explicitly chosen destination root may be a symlink; relative
        // components below it are created in the real target directory.
        create_dir_all_no_symlink(&root, &root.join("nested/dir")).unwrap();
        assert!(real.join("nested/dir").is_dir());

        // A symlink below the root is still refused.
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, real.join("nested/link")).unwrap();
        let err = create_dir_all_no_symlink(&root, &root.join("nested/link/dir")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!outside.join("dir").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn observed_reader_counts_and_cancels() {
        use std::io::Read as _;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        struct Obs {
            cancel: AtomicBool,
            bytes: AtomicU64,
        }
        impl Observer for Obs {
            fn cancelled(&self) -> bool {
                self.cancel.load(Ordering::Relaxed)
            }
            fn bytes(&self, n: u64) {
                self.bytes.fetch_add(n, Ordering::Relaxed);
            }
        }
        let obs = Obs { cancel: AtomicBool::new(false), bytes: AtomicU64::new(0) };
        let mut out = Vec::new();
        ObservedReader::new(&b"hello"[..], &obs, true).read_to_end(&mut out).unwrap();
        assert_eq!((out.len(), obs.bytes.load(Ordering::Relaxed)), (5, 5));
        // Not counted when `count` is off.
        ObservedReader::new(&b"abc"[..], &obs, false).read_to_end(&mut out).unwrap();
        assert_eq!(obs.bytes.load(Ordering::Relaxed), 5);
        obs.cancel.store(true, Ordering::Relaxed);
        let err = ObservedReader::new(&b"x"[..], &obs, true).read_to_end(&mut out).unwrap_err();
        assert!(is_cancelled(&err.to_string()));
    }

    #[test]
    fn archive_error_classifies_password_and_cancelled() {
        use std::error::Error as _;
        let pw = ArchiveError::PasswordRequired;
        assert!(pw.is_password_required() && !pw.is_cancelled());
        assert!(ArchiveError::Cancelled.is_cancelled());
        // Ordinary messages that merely mention a file named "password" are
        // never classified as a password requirement.
        let named = ArchiveError::Other("/tmp/password.txt: permission denied".into());
        assert!(!named.is_password_required());
        let decrypt = ArchiveError::Other("decrypt failed for password archive".into());
        assert!(!decrypt.is_password_required());
        let limit = ArchiveError::LimitExceeded("too big".into());
        assert_eq!(limit.to_string(), "too big");
        let io: ArchiveError = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied").into();
        assert!(matches!(io, ArchiveError::Io(_)));
        assert!(io.source().is_some());
        let cancelled: ArchiveError = crate::CANCELLED.into();
        assert!(cancelled.is_cancelled());
        assert_eq!(String::from(ArchiveError::PasswordRequired), ArchiveError::PasswordRequired.to_string());
    }

    #[test]
    fn sanitize_motw_checks_header_and_caps_size() {
        let sample = b"[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://example.test/\r\n";
        assert_eq!(sanitize_motw(sample), Some(sample.to_vec()));
        assert_eq!(sanitize_motw(b""), None);
        assert_eq!(sanitize_motw(b"[ZoneTransfer]\r\n"), None);
        assert_eq!(sanitize_motw(b"[Other]\r\nKey=1\r\n"), None);
        assert_eq!(sanitize_motw(b"[ZoneTransfer]\r\nKey=1\0\r\n"), None);
        // Oversize input is truncated to the cap, keeping the header and values.
        let mut big = b"[ZoneTransfer]\nZoneId=4\n".to_vec();
        big.extend(std::iter::repeat_n(b'x', MAX_MOTW_BYTES + 100));
        let out = sanitize_motw(&big).unwrap();
        assert_eq!(out.len(), MAX_MOTW_BYTES);
        assert!(out.starts_with(b"[ZoneTransfer]\nZoneId=4"));
    }

    #[test]
    fn safe_rel_blocks_traversal() {
        assert_eq!(safe_rel("a/b/c.txt"), Some(PathBuf::from("a/b/c.txt")));
        assert_eq!(safe_rel("../evil.exe"), None);
        assert_eq!(safe_rel("/etc/passwd"), Some(PathBuf::from("etc/passwd")));
        assert_eq!(safe_rel("a/../../b"), None);
        assert_eq!(safe_rel("a/\0b.txt"), None);
        let deep = vec!["a"; MAX_ARCHIVE_DEPTH + 1].join("/");
        assert_eq!(safe_rel(&deep), None);
        if cfg!(windows) {
            // NTFS ADS, drive-relative, Windows reserved names.
            assert_eq!(safe_rel("foo.txt:stream"), None);
            assert_eq!(safe_rel("C:evil.txt"), None);
            assert_eq!(safe_rel("dir/CON.txt"), None);
            assert_eq!(safe_rel("dir/nul"), None);
            assert_eq!(safe_rel("dir/COM1"), None);
            for bad in ["a<b", "a>b", "a\"b", "a|b", "a?b", "a*b", "a\nb"] {
                assert_eq!(safe_rel(bad), None, "{bad:?}");
            }
        } else {
            // Unix file names may contain colons and reserved device words.
            assert_eq!(safe_rel("foo.txt:stream"), Some(PathBuf::from("foo.txt:stream")));
            assert_eq!(safe_rel("log 12:30.txt"), Some(PathBuf::from("log 12:30.txt")));
            assert_eq!(safe_rel("C:evil.txt"), Some(PathBuf::from("C:evil.txt")));
            assert_eq!(safe_rel("dir/CON.txt"), Some(PathBuf::from("dir/CON.txt")));
            assert_eq!(safe_rel("dir/nul"), Some(PathBuf::from("dir/nul")));
            assert_eq!(safe_rel("dir/COM1"), Some(PathBuf::from("dir/COM1")));
            assert_eq!(safe_rel("a<b>c|d?e*f"), Some(PathBuf::from("a<b>c|d?e*f")));
        }
    }

    #[test]
    fn safe_rel_rejects_windows_trailing_dots_and_spaces() {
        // Windows strips trailing spaces/dots, so ".. " and "..." must never pass.
        for bad in [".. ", " . ", "...", "a/.. ", "a/ . /b", "a/..."] {
            assert_eq!(safe_rel(bad), None, "{bad:?}");
        }
        for seg in ["..", ".", "", " ", ". ", ".. "] {
            assert!(!is_safe_component(seg), "{seg:?}");
        }
        if cfg!(windows) {
            for bad in ["a.", "a ", "a.. ", "foo.txt."] {
                assert_eq!(safe_rel(bad), None, "{bad:?}");
            }
        } else {
            assert_eq!(safe_rel("a."), Some(PathBuf::from("a.")));
            assert_eq!(safe_rel("..foo"), Some(PathBuf::from("..foo")));
        }
        assert_eq!(safe_rel("a/.hidden"), Some(PathBuf::from("a/.hidden")));
    }

    #[test]
    fn traversal_names_are_confined_or_rejected() {
        assert_eq!(safe_rel("../evil"), None);
        assert_eq!(safe_rel("..\\evil"), None);
        assert_eq!(safe_rel("a/../../evil"), None);
        // An absolute path is reinterpreted as relative to the destination.
        assert_eq!(safe_rel("/etc/passwd"), Some(PathBuf::from("etc/passwd")));
        let drive = safe_rel("C:\\evil");
        if cfg!(windows) {
            assert_eq!(drive, None);
        } else {
            assert_eq!(drive, Some(PathBuf::from("C:/evil")));
        }
        for bad in ["", "/", "///", "./", ".", "..", "\0"] {
            assert_eq!(safe_rel(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn extraction_byte_budget_is_shared_and_never_overshoots() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let used = AtomicU64::new(0);
        // One chunk larger than the limit is rejected before anything is written.
        let mut out = Vec::new();
        let err = copy_observed_limited(&mut &[b'x'; 100][..], &mut out, &used, 64, "limit", &NoObserver)
            .unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(ref m) if m == "limit"), "{err}");
        assert_eq!((out.len(), used.load(Ordering::Relaxed)), (0, 0));
        // An exact fit succeeds and fills the budget.
        let n = copy_observed_limited(&mut &[b'y'; 64][..], &mut out, &used, 64, "limit", &NoObserver).unwrap();
        assert_eq!((n, out.len(), used.load(Ordering::Relaxed)), (64, 64, 64));
        // No more budget for a second entry.
        let err = copy_observed_limited(&mut &b"z"[..], &mut Vec::new(), &used, 64, "full", &NoObserver)
            .unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(ref m) if m == "full"), "{err}");
        assert!(!reserve_budget(&used, 1, 64));
        // A multi-chunk stream stops at the limit, not past it.
        let used = AtomicU64::new(0);
        let data = vec![b'a'; 200_000];
        let mut out = Vec::new();
        let err = copy_observed_limited(&mut &data[..], &mut out, &used, 100_000, "limit", &NoObserver)
            .unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(_)), "{err}");
        assert_eq!(out.len() as u64, used.load(Ordering::Relaxed));
        assert!(out.len() <= 100_000);
        // Unsigned limit means unlimited.
        let free = AtomicU64::new(0);
        assert!(reserve_budget(&free, 500, u64::MAX));
        assert_eq!(free.load(Ordering::Relaxed), 500);
    }
}
