//! Instant local-drive Windows Recycle Bin move (`$Recycle.Bin\<SID>`).
//!
//! Moves eligible local NTFS/exFAT files and directories straight into
//! `<Drive>:\$Recycle.Bin\<SID>\$R<id><ext>` with a standard Windows v2
//! `$I<id><ext>` metadata header, bypassing Shell COM / `IFileOperation`
//! overhead. Any ineligible item (network share, removable drive, OneDrive
//! cloud placeholder, symlink/junction, locked file, missing bin folder, or
//! `NukeOnDelete` volume policy) is returned in `failed` so the caller can
//! fall back to `IFileOperation`.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW, GetFileAttributesW,
    GetVolumeNameForVolumeMountPointW, INVALID_FILE_ATTRIBUTES, MOVEFILE_WRITE_THROUGH,
    MoveFileExW,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegGetValueW, RegOpenKeyExW, RegCloseKey, HKEY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify};
use windows::core::{PCWSTR, PWSTR};

use crate::wide::{long_path, wide};

const DRIVE_FIXED: u32 = 3;
/// Difference between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01) in 100ns ticks.
const EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;

static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
pub struct RecycleOutcome {
    pub recycled: usize,
    /// Items that could not be fast-recycled and should fall back to `IFileOperation`.
    pub fallback: Vec<PathBuf>,
}

/// Attempts fast local-drive Recycle Bin moves for `paths`.
/// Any path that cannot safely use the fast path is returned in `outcome.fallback`.
pub fn recycle_many(paths: &[PathBuf]) -> RecycleOutcome {
    let mut out = RecycleOutcome::default();
    let Some(sid) = current_user_sid() else {
        out.fallback = paths.to_vec();
        return out;
    };

    let mut touched_bins: Vec<PathBuf> = Vec::new();
    for path in paths {
        match recycle_one(path, sid) {
            Ok(bin_dir) => {
                out.recycled += 1;
                if !touched_bins.iter().any(|b| b == &bin_dir) {
                    touched_bins.push(bin_dir);
                }
            }
            Err(()) => out.fallback.push(path.clone()),
        }
    }

    for bin_dir in touched_bins {
        let w = wide(&bin_dir);
        unsafe {
            SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, Some(w.as_ptr() as *const _), None);
        }
    }
    out
}

/// Encodes a Windows Vista/10/11 Recycle Bin `$I` metadata header (version 2).
///
/// Format:
/// - `u64` LE: `2` (header version)
/// - `u64` LE: original file/directory size in bytes
/// - `i64` LE: deletion timestamp as Windows FILETIME (100ns since 1601-01-01 UTC)
/// - `u32` LE: length of original path in UTF-16 code units **including** NUL terminator
/// - `[u16]` LE: original path UTF-16LE + `0x0000`
pub fn encode_info_v2(original_path: &str, size_bytes: u64, filetime: i64) -> Vec<u8> {
    let clean = strip_extended_prefix(original_path);
    let mut utf16: Vec<u16> = clean.encode_utf16().collect();
    utf16.push(0);
    let mut buf = Vec::with_capacity(28 + utf16.len() * 2);
    buf.extend_from_slice(&2u64.to_le_bytes());
    buf.extend_from_slice(&size_bytes.to_le_bytes());
    buf.extend_from_slice(&filetime.to_le_bytes());
    buf.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
    for u in utf16 {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf
}

fn strip_extended_prefix(p: &str) -> String {
    let s = p.replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

fn now_filetime() -> i64 {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let ticks = (dur.as_secs() as i64)
        .saturating_mul(10_000_000)
        .saturating_add((dur.subsec_nanos() / 100) as i64);
    ticks.saturating_add(EPOCH_DIFF_100NS)
}

fn current_user_sid() -> Option<&'static str> {
    static SID: OnceLock<Option<String>> = OnceLock::new();
    SID.get_or_init(|| unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err()
            || token == INVALID_HANDLE_VALUE
        {
            return None;
        }
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            len,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut raw = PWSTR::null();
        if ConvertSidToStringSidW(tu.User.Sid, &mut raw).is_err() || raw.is_null() {
            return None;
        }
        let s = raw.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut _)));
        s
    })
    .as_deref()
}

/// Extracts uppercase drive letter `X` for local drive paths (`X:\...` or `\\?\X:\...`).
fn local_drive_letter(path: &Path) -> Option<char> {
    let s = strip_extended_prefix(&path.to_string_lossy());
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        Some((b[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

/// Returns `true` if Windows Registry marks this volume as "Don't move files to Recycle Bin".
fn is_nuke_on_delete(drive_root: &str) -> bool {
    let wroot = wide(drive_root);
    let mut vol_buf = [0u16; 128];
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wroot.as_ptr()), &mut vol_buf) }.is_ok();
    if !ok {
        return false;
    }
    let vol_name = crate::wide::from_wide(&vol_buf);
    // Format is `\\?\Volume{GUID}\` -> extract `{GUID}`.
    let Some(start) = vol_name.find('{') else {
        return false;
    };
    let Some(end) = vol_name[start..].find('}') else {
        return false;
    };
    let guid = &vol_name[start..=start + end];
    let subkey = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"
    );
    let wkey = wide(&subkey);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wkey.as_ptr()), Some(0), KEY_READ, &mut hkey) }
        .is_err()
    {
        return false;
    }
    let val_name = wide("NukeOnDelete");
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        RegGetValueW(
            hkey,
            PCWSTR::null(),
            PCWSTR(val_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };
    res.is_ok() && data != 0
}

fn generate_id() -> String {
    const ALPHABET: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = std::process::id() as u64;
    let mut x = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ pid.rotate_left(17);
    let mut out = String::with_capacity(6);
    for _ in 0..6 {
        // SplitMix64 step
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        out.push(ALPHABET[(z % 36) as usize] as char);
    }
    out
}

/// Fast bounded size estimate for `$I` metadata (exact for files, bounded walk for dirs).
fn estimate_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited > 2000 {
                return total;
            }
            if let Ok(m) = entry.metadata() {
                if m.is_dir() {
                    stack.push(entry.path());
                } else {
                    total = total.saturating_add(m.len());
                }
            }
        }
    }
    total
}

// Keep both directories open without delete sharing until the move completes.
fn open_bin_directory(path: &Path) -> Result<std::fs::File, ()> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let dir = OpenOptions::new()
        .access_mode(0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)
        .map_err(|_| ())?;
    let meta = dir.metadata().map_err(|_| ())?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(());
    }
    Ok(dir)
}

fn check_bin_owner(path: &Path, sid: &str) -> Result<(), ()> {
    use windows::Win32::Security::Authorization::{
        ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        EqualSid, IsValidSid, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    };
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let mut user = PSID::default();
    // The owner SID borrows the descriptor. Free both LocalAlloc buffers after comparison.
    unsafe {
        ConvertStringSidToSidW(PCWSTR(wide(sid).as_ptr()), &mut user).map_err(|_| ())?;
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide(path).as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut descriptor,
        );
        let trusted = status.is_ok()
            && !owner.0.is_null()
            && IsValidSid(owner).as_bool()
            && (EqualSid(owner, user).is_ok()
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
                || IsWellKnownSid(owner, WinLocalSystemSid).as_bool());
        let _ = LocalFree(Some(HLOCAL(user.0)));
        if status.is_ok() {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        trusted.then_some(()).ok_or(())
    }
}

fn recycle_one(path: &Path, sid: &str) -> Result<PathBuf, ()> {
    let drive = local_drive_letter(path).ok_or(())?;
    let drive_root = format!("{drive}:\\");
    let clean_str = strip_extended_prefix(&path.to_string_lossy());

    // Refuse drive roots or items already inside `$Recycle.Bin`.
    if clean_str.len() <= 3 || clean_str.to_ascii_lowercase().contains(r"\$recycle.bin\") {
        return Err(());
    }

    // Only fixed local drives (not USB/network/CD).
    let wroot = wide(&drive_root);
    if unsafe { GetDriveTypeW(PCWSTR(wroot.as_ptr())) } != DRIVE_FIXED {
        return Err(());
    }

    // Respect per-volume NukeOnDelete policy (let Shell show its confirmation).
    if is_nuke_on_delete(&drive_root) {
        return Err(());
    }

    // Check attributes: skip reparse points (symlinks/junctions/OneDrive placeholders) & offline cloud files.
    let wsrc = long_path(path);
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wsrc.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(());
    }
    let skip_mask = FILE_ATTRIBUTE_REPARSE_POINT.0
        | FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;
    if (attrs & skip_mask) != 0 {
        return Err(());
    }

    // Ensure `<Drive>:\$Recycle.Bin\<SID>` already exists (so Windows manages its ACLs + desktop.ini).
    let bin_dir = PathBuf::from(format!("{drive}:\\$Recycle.Bin\\{sid}"));

    // Preserve extension for files (matching Explorer's `$Rxxxxxx.ext` / `$Ixxxxxx.ext`).
    let ext_suffix = if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        path.extension()
            .and_then(OsStr::to_str)
            .filter(|e| !e.is_empty() && e.len() <= 32 && !e.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']))
            .map(|e| format!(".{e}"))
            .unwrap_or_default()
    } else {
        String::new()
    };

    let size_bytes = estimate_size(path);
    let info_bytes = encode_info_v2(&clean_str, size_bytes, now_filetime());

    let _root = open_bin_directory(bin_dir.parent().ok_or(())?)?;
    let _bin = open_bin_directory(&bin_dir)?;
    check_bin_owner(&bin_dir, sid)?;

    for _ in 0..16 {
        let id = generate_id();
        let info_path = bin_dir.join(format!("$I{id}{ext_suffix}"));
        let data_path = bin_dir.join(format!("$R{id}{ext_suffix}"));
        if data_path.exists() {
            continue;
        }
        let mut f = match OpenOptions::new().write(true).create_new(true).open(&info_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(()),
        };
        if f.write_all(&info_bytes).is_err() {
            drop(f);
            let _ = std::fs::remove_file(&info_path);
            return Err(());
        }
        drop(f);

        let wdst = long_path(&data_path);
        let moved = unsafe {
            MoveFileExW(
                PCWSTR(wsrc.as_ptr()),
                PCWSTR(wdst.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved.is_ok() {
            return Ok(bin_dir);
        }
        // Roll back metadata file on move failure (locked / access denied / cross-volume).
        let _ = std::fs::remove_file(&info_path);
        return Err(());
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_info_v2_layout_is_valid() {
        let bytes = encode_info_v2(r"\\?\C:\Users\Demo\report.txt", 4096, 133_500_000_000_000_000);
        // Header version == 2
        assert_eq!(u64::from_le_bytes(bytes[0..8].try_into().unwrap()), 2);
        // File size == 4096
        assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 4096);
        // FILETIME preserved
        assert_eq!(i64::from_le_bytes(bytes[16..24].try_into().unwrap()), 133_500_000_000_000_000);
        // UTF-16 path length includes trailing NUL and stripped `\\?\` prefix
        let expected = "C:\\Users\\Demo\\report.txt";
        let utf16_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
        assert_eq!(utf16_len, expected.encode_utf16().count() + 1);
        assert_eq!(bytes.len(), 28 + utf16_len * 2);
        let decoded_units: Vec<u16> = bytes[28..]
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(*decoded_units.last().unwrap(), 0);
        assert_eq!(String::from_utf16(&decoded_units[..decoded_units.len() - 1]).unwrap(), expected);
    }

    #[test]
    fn local_drive_letter_parses_standard_and_extended() {
        assert_eq!(local_drive_letter(Path::new(r"d:\foo\bar.txt")), Some('D'));
        assert_eq!(local_drive_letter(Path::new(r"\\?\c:\temp\x")), Some('C'));
        assert_eq!(local_drive_letter(Path::new(r"\\server\share\a.txt")), None);
    }
}
