//! Move/rename that never replaces an existing destination.
//!
//! A dry-run plan can be stale by the time it is applied; a plain
//! `std::fs::rename` would silently replace a file that appeared at the
//! destination in between. [`rename_no_replace`] fails with
//! `ErrorKind::AlreadyExists` instead.

use std::io;
use std::path::Path;

/// Renames `src` to `dst`, failing with `AlreadyExists` if `dst` exists.
///
/// - Linux: `renameat2(RENAME_NOREPLACE)` (atomic); falls back to an
///   existence check + rename when the kernel or filesystem lacks support.
/// - Other Unix: existence check + rename (small race window).
/// - Windows: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`
///   (`MOVEFILE_COPY_ALLOWED` so cross-volume moves of files work).
pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    imp::rename_no_replace(src, dst)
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
    use std::os::windows::ffi::OsStrExt as _;

    const MOVEFILE_COPY_ALLOWED: u32 = 0x2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
        let (s, d) = (wide(src), wide(dst));
        // SAFETY: both buffers are NUL-terminated UTF-16 and outlive the call.
        let ok = unsafe { MoveFileExW(s.as_ptr(), d.as_ptr(), MOVEFILE_COPY_ALLOWED) };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        // ERROR_FILE_EXISTS (80) / ERROR_ALREADY_EXISTS (183)
        if matches!(err.raw_os_error(), Some(80 | 183)) {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        Err(err)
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
}
