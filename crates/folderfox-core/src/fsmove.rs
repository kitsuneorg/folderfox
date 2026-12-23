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

/// Rewrites an absolute Windows drive or UNC path (UTF-16 units) into the
/// extended-length form when it is long enough to approach `MAX_PATH`. That
/// form is taken literally by the system, so `/` becomes `\` in it. Short
/// paths, relative paths, and already-extended/device (`\\?\`, `\\.\`) paths
/// stay unchanged.
#[cfg(any(windows, test))]
fn windows_long_path(path: Vec<u16>) -> Vec<u16> {
    const SEP: u16 = b'\\' as u16;
    if path.len() < WIN_LONG_PATH_LIMIT {
        return path;
    }
    let full: Vec<u16> = path.iter().map(|&u| if u == u16::from(b'/') { SEP } else { u }).collect();
    let extended = |prefix: &str, rest: &[u16]| prefix.encode_utf16().chain(rest.iter().copied()).collect();
    match full.as_slice() {
        // `\\?\...` and `\\.\...`
        [SEP, SEP, kind, SEP, ..] if [u16::from(b'?'), u16::from(b'.')].contains(kind) => path,
        [SEP, SEP, rest @ ..] => {
            let mut parts = rest.split(|&u| u == SEP);
            let mut named = || parts.next().is_some_and(|p| !p.is_empty());
            if named() && named() { extended(r"\\?\UNC\", rest) } else { path }
        }
        [drive, colon, SEP, ..]
            if u8::try_from(*drive).is_ok_and(|d| d.is_ascii_alphabetic()) && *colon == u16::from(b':') =>
        {
            extended(r"\\?\", &full)
        }
        _ => path,
    }
}

/// `path` for a wide system call: extended when long, NUL-terminated. Names
/// that are not valid Unicode (unpaired surrogates) are kept as they are.
#[cfg(windows)]
fn wide_long(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    let mut wide = windows_long_path(path.as_os_str().encode_wide().collect());
    wide.push(0);
    wide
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

    fn long(path: &str) -> String {
        String::from_utf16(&windows_long_path(path.encode_utf16().collect())).unwrap()
    }

    #[test]
    fn long_windows_paths_get_extended_prefix() {
        let tail = "a\\".repeat(120) + "file.txt";
        let drive = format!(r"C:\{tail}");
        assert_eq!(long(&drive), format!(r"\\?\{drive}"));
        let unc = format!(r"\\server\share\{tail}");
        assert_eq!(long(&unc), format!(r"\\?\UNC\server\share\{tail}"));
        // Short, relative, already-extended, device and malformed paths stay unchanged.
        for same in [
            r"C:\temp\a.txt".to_string(),
            "C:/temp/a.txt".to_string(),
            format!(r"relative\{tail}"),
            format!(r"C:{tail}"),
            format!(r"\{tail}"),
            format!(r"\\?\{drive}"),
            format!(r"\\.\{tail}"),
            format!(r"\\\share\{tail}"),
        ] {
            assert_eq!(long(&same), same);
        }
        // Threshold is 240 UTF-16 units.
        let below = format!(r"C:\{}", "b".repeat(236));
        assert_eq!(long(&below), below);
        let at_limit = format!(r"C:\{}", "b".repeat(237));
        assert_eq!(long(&at_limit), format!(r"\\?\{at_limit}"));
    }

    #[test]
    fn long_windows_paths_get_backslashes() {
        let (slashes, tail) = ("a/".repeat(120) + "file.txt", "a\\".repeat(120) + "file.txt");
        assert_eq!(long(&format!("C:/{slashes}")), format!(r"\\?\C:\{tail}"));
        assert_eq!(long(&format!(r"C:\{slashes}")), format!(r"\\?\C:\{tail}"));
        assert_eq!(long(&format!("//server/share/{slashes}")), format!(r"\\?\UNC\server\share\{tail}"));
        assert_eq!(long(&format!(r"\\server\share/{slashes}")), format!(r"\\?\UNC\server\share\{tail}"));
        // Without the prefix the system reads `/` itself: nothing is changed.
        let relative = format!("dir/{slashes}");
        assert_eq!(long(&relative), relative);
    }

    #[test]
    fn long_windows_paths_keep_unpaired_surrogates() {
        let mut path: Vec<u16> = format!("C:/{}/", "b".repeat(240)).encode_utf16().collect();
        path.extend([0xD800, u16::from(b'x')]);
        let got = windows_long_path(path);
        assert!(got.starts_with(&r"\\?\C:\b".encode_utf16().collect::<Vec<_>>()));
        assert_eq!(got[got.len() - 3..], [u16::from(b'\\'), 0xD800, u16::from(b'x')]);
    }

    #[cfg(windows)]
    #[test]
    fn wide_paths_are_nul_terminated_and_lossless() {
        use std::os::windows::ffi::OsStringExt as _;
        let name: Vec<u16> = r"C:\x".encode_utf16().chain([0xDC00]).collect();
        let mut want = name.clone();
        want.push(0);
        assert_eq!(wide_long(Path::new(&std::ffi::OsString::from_wide(&name))), want);
    }
}
