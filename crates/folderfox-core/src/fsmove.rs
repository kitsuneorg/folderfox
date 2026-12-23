//! Move/rename that never replaces an existing destination.
//!
//! A dry-run plan can be stale by the time it is applied; a plain
//! `std::fs::rename` would silently replace a file that appeared at the
//! destination in between. [`rename_no_replace`] fails with
//! `ErrorKind::AlreadyExists` instead.

use std::io;
use std::path::Path;

/// Windows paths at or above this many UTF-16 units use the extended-length
/// (`\\?\`) form so paths near/over `MAX_PATH` still work.
#[cfg(any(windows, test))]
const WIN_LONG_PATH_LIMIT: usize = 240;

/// Rewrites an absolute Windows drive or UNC path into the extended-length
/// form when it is long enough to approach `MAX_PATH`. Short paths, relative
/// paths, and already-extended/device (`\\?\`, `\\.\`) paths stay unchanged.
#[cfg(any(windows, test))]
fn windows_long_path(path: &str) -> String {
    if path.encode_utf16().count() < WIN_LONG_PATH_LIMIT
        || path.starts_with(r"\\?\")
        || path.starts_with(r"\\.\")
    {
        return path.to_string();
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return format!(r"\\?\{}", path);
    }
    if let Some(rest) = path.strip_prefix(r"\\") {
        let mut parts = rest.splitn(3, '\\');
        let server = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        if !server.is_empty() && !share.is_empty() {
            return format!(r"\\?\UNC\{}", rest);
        }
    }
    path.to_string()
}

#[cfg(any(windows, test))]
fn wide_long(path: &Path) -> Vec<u16> {
    let path = path.to_string_lossy();
    windows_long_path(&path)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// Renames `src` to `dst` within the same filesystem/volume, failing with
/// `AlreadyExists` if `dst` exists and `CrossesDevices` across volumes.
///
/// - Linux: `renameat2(RENAME_NOREPLACE)` (atomic); falls back to an
///   existence check + rename when the kernel or filesystem lacks support.
/// - Other Unix: existence check + rename (small race window).
/// - Windows: `MoveFileExW` with flags `0` (strictly same-volume, never
///   replaces and never silently falls back to copy+delete).
pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    imp::rename_no_replace(src, dst)
}

/// True when `err` indicates a cross-device / cross-volume rename failure
/// (`EXDEV` on Unix, `ERROR_NOT_SAME_DEVICE` on Windows).
pub fn is_cross_device(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::EXDEV) {
        return true;
    }
    #[cfg(windows)]
    if err.raw_os_error() == Some(17) {
        return true;
    }
    false
}

#[cfg(unix)]
fn check_then_rename(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.symlink_metadata().is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    std::fs::rename(src, dst)
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
        let (Ok(s), Ok(d)) = (CString::new(src.as_os_str().as_bytes()), CString::new(dst.as_os_str().as_bytes()))
        else {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        };
        // SAFETY: both pointers are valid NUL-terminated strings for the call.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                s.as_ptr(),
                libc::AT_FDCWD,
                d.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EEXIST) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
            Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) => check_then_rename(src, dst),
            _ => Err(err),
        }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod imp {
    use super::*;

    pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
        check_then_rename(src, dst)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
        let (s, d) = (wide_long(src), wide_long(dst));
        // SAFETY: both buffers are NUL-terminated UTF-16 and outlive the call.
        // Flags = 0: strictly same-volume, never replaces, never copies.
        let ok = unsafe { MoveFileExW(s.as_ptr(), d.as_ptr(), 0) };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            // ERROR_FILE_EXISTS (80) / ERROR_ALREADY_EXISTS (183)
            Some(80 | 183) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
            // ERROR_NOT_SAME_DEVICE (17)
            Some(17) => Err(io::Error::from(io::ErrorKind::CrossesDevices)),
            _ => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-fsmove-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn moves_when_free_and_refuses_existing() {
        let d = tmp("a");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let e = rename_no_replace(&d.join("a"), &d.join("b")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
        assert!(d.join("a").exists());
        rename_no_replace(&d.join("a"), &d.join("c")).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("c")).unwrap(), "A");
        assert!(!d.join("a").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn refuses_existing_dir_and_dangling_symlink() {
        let d = tmp("b");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::create_dir(d.join("dir")).unwrap();
        assert_eq!(
            rename_no_replace(&d.join("a"), &d.join("dir")).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/nonexistent-target", d.join("link")).unwrap();
            assert_eq!(
                rename_no_replace(&d.join("a"), &d.join("link")).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
        }
        assert!(d.join("a").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn long_windows_paths_get_extended_prefix() {
        let tail = "a\\".repeat(120) + "file.txt";
        let drive = format!(r"C:\{}", tail);
        assert_eq!(windows_long_path(&drive), format!(r"\\?\{}", drive));
        let unc = format!(r"\\server\share\{}", tail);
        assert_eq!(windows_long_path(&unc), format!(r"\\?\UNC\server\share\{}", tail));
        // Short, relative, already-extended and device paths stay unchanged.
        assert_eq!(windows_long_path(r"C:\temp\a.txt"), r"C:\temp\a.txt");
        assert_eq!(
            windows_long_path(&format!(r"relative\{}", tail)),
            format!(r"relative\{}", tail)
        );
        assert_eq!(
            windows_long_path(&format!(r"\\?\{}", drive)),
            format!(r"\\?\{}", drive)
        );
        assert_eq!(
            windows_long_path(&format!(r"\\.\{}", tail)),
            format!(r"\\.\{}", tail)
        );
        // Threshold is 240 UTF-16 units.
        let below = format!(r"C:\{}", "b".repeat(236));
        assert_eq!(windows_long_path(&below), below);
        let at_limit = format!(r"C:\{}", "b".repeat(237));
        assert_eq!(windows_long_path(&at_limit), format!(r"\\?\{}", at_limit));
        // wide_long is NUL-terminated UTF-16 of the extended path.
        let wide = wide_long(Path::new(&drive));
        assert_eq!(wide.last(), Some(&0));
        let text = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        assert_eq!(text, format!(r"\\?\{}", drive));
        let short = wide_long(Path::new(r"C:\short"));
        assert_eq!(short.last(), Some(&0));
        assert_eq!(String::from_utf16(&short[..short.len() - 1]).unwrap(), r"C:\short");
    }
}
