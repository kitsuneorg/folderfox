//! Unprivileged NTFS USN Change Journal reader (Windows 10 1709+, no admin rights).
//!
//! Uses `FSCTL_QUERY_USN_JOURNAL` + `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` to
//! collect the `ParentFileReferenceNumber` (FRN) of every directory modified
//! since a saved USN watermark, enabling ~0.2 s index catch-up on startup.

use std::collections::HashSet;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1,
    USN_JOURNAL_DATA_V0, USN_RECORD_V2,
};
use windows::core::PCWSTR;

use crate::wide::long_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalPos {
    pub id: u64,
    pub first: i64,
    pub next: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum JournalGap {
    /// Journal was reset, wrapped past `from`, or exceeded `max_folders`.
    Lost,
    /// Volume has no USN journal (FAT/exFAT/network) or read failed.
    Unreadable,
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_attr_handle(path: &Path) -> Option<OwnedHandle> {
    // `long_path` keeps `\\.\C:` volume paths as they are and prefixes
    // regular file/folder paths for the >260 char long-path limit.
    let w = long_path(path);
    unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()
    .map(OwnedHandle)
}

/// Queries the USN journal state of the volume containing `path`.
pub fn query(path: &Path) -> Option<JournalPos> {
    let h = open_attr_handle(path)?;
    let mut jd = USN_JOURNAL_DATA_V0::default();
    let mut got = 0u32;
    unsafe {
        DeviceIoControl(
            h.0,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut jd as *mut _ as *mut _),
            std::mem::size_of_val(&jd) as u32,
            Some(&mut got),
            None,
        )
    }
    .ok()?;
    Some(JournalPos {
        id: jd.UsnJournalID,
        first: jd.FirstUsn,
        next: jd.NextUsn,
    })
}

/// Returns the NTFS 64-bit File Reference Number (FRN) of `path`.
pub fn file_id(path: &Path) -> Option<u64> {
    let h = open_attr_handle(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h.0, &mut info) }.ok()?;
    Some(((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64)
}

/// The current path of the file or folder with reference number `frn` on
/// the volume of `volume_path` (no admin rights; `None` when it is gone or
/// not accessible).
pub fn path_of_id(volume_path: &Path, frn: u64) -> Option<std::path::PathBuf> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_NAME_NORMALIZED, FileIdType, GetFinalPathNameByHandleW,
        OpenFileById,
    };
    let hint = open_attr_handle(volume_path)?;
    let desc = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: frn as i64 },
    };
    let h = unsafe {
        OpenFileById(
            hint.0,
            &desc,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    }
    .ok()
    .map(OwnedHandle)?;
    let mut buf = vec![0u16; 1024];
    let mut n = unsafe { GetFinalPathNameByHandleW(h.0, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n >= buf.len() {
        buf = vec![0u16; n + 1];
        n = unsafe { GetFinalPathNameByHandleW(h.0, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    }
    if n == 0 || n >= buf.len() {
        return None;
    }
    let text = String::from_utf16_lossy(&buf[..n]);
    // "\\?\C:\dir" -> "C:\dir"; other forms (UNC, volumes without a
    // letter: "\\?\Volume{...}") are left out.
    let plain = text.strip_prefix(r"\\?\")?;
    let b = plain.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return None;
    }
    Some(std::path::PathBuf::from(plain))
}

/// Returns `(changed_parent_frns, new_next_usn)` since `(journal_id, from_usn)`.
pub fn changed_folders(
    path: &Path,
    journal_id: u64,
    from_usn: i64,
    max_folders: usize,
) -> Result<(HashSet<u64>, i64), JournalGap> {
    let h = open_attr_handle(path).ok_or(JournalGap::Unreadable)?;
    let j = query(path).ok_or(JournalGap::Unreadable)?;
    if j.id != journal_id || from_usn < j.first || from_usn > j.next {
        return Err(JournalGap::Lost);
    }
    let mut req = READ_USN_JOURNAL_DATA_V1 {
        StartUsn: from_usn,
        ReasonMask: u32::MAX,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: journal_id,
        MinMajorVersion: 2,
        MaxMajorVersion: 2,
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut folders = HashSet::new();
    let mut at = from_usn;

    while at < j.next {
        let mut got = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                Some(&req as *const _ as *const _),
                std::mem::size_of_val(&req) as u32,
                Some(buf.as_mut_ptr() as *mut _),
                buf.len() as u32,
                Some(&mut got),
                None,
            )
        };
        if ok.is_err() {
            return Err(match query(path) {
                Some(now) if now.id == journal_id && at >= now.first => JournalGap::Unreadable,
                _ => JournalGap::Lost,
            });
        }
        if got < 8 {
            break;
        }
        let next = i64::from_le_bytes(buf[..8].try_into().unwrap());
        let mut off = 8usize;
        while off + std::mem::size_of::<USN_RECORD_V2>() <= got as usize {
            let rec: USN_RECORD_V2 =
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const USN_RECORD_V2) };
            if rec.RecordLength == 0 {
                break;
            }
            if rec.MajorVersion == 2 {
                folders.insert(rec.ParentFileReferenceNumber);
                if folders.len() > max_folders {
                    return Err(JournalGap::Lost);
                }
            }
            off += rec.RecordLength as usize;
        }
        if next <= at {
            break;
        }
        at = next;
        req.StartUsn = next;
    }
    Ok((folders, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_file_appears_in_unprivileged_usn_journal() {
        let dir = std::env::temp_dir().join(format!("folderfox-usn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let Some(j) = query(&dir) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        std::fs::write(dir.join("probe.txt"), b"ok").unwrap();
        let (folders, next) = changed_folders(&dir, j.id, j.next, 100_000).unwrap();
        assert!(next >= j.next);
        if let Some(fid) = file_id(&dir) {
            assert!(folders.contains(&fid));
            let back = path_of_id(&dir, fid).expect("path of the folder id");
            assert!(back.to_string_lossy().eq_ignore_ascii_case(&dir.canonicalize().unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_string()), "{back:?}");
        }
        assert_eq!(changed_folders(&dir, j.id ^ 1, j.next, 10), Err(JournalGap::Lost));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
