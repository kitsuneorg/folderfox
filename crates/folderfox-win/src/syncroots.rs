//! Auto-discovery of Windows Cloud Files sync roots (OneDrive, Proton Drive,
//! Nextcloud Desktop, pCloud, Box, Dropbox, MEGA) + cloud placeholder protection.
//!
//! Reads `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager`
//! and `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace`
//! (no WinRT or package identity required).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::localized::{expand_env, resolve_indirect};
use crate::wide::{from_wide, wide};

// Windows Cloud Files placeholder & pin attributes.
pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const FILE_ATTRIBUTE_PINNED: u32 = 0x0008_0000;
pub const FILE_ATTRIBUTE_UNPINNED: u32 = 0x0010_0000;
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Sync state of an item inside a Windows Cloud Files sync root (OneDrive, etc.),
/// decoded purely from Win32 file attributes without triggering cloud recall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudSyncState {
    /// Not a cloud placeholder or pinned sync file.
    Local,
    /// Online-only stub: opening data would download from the cloud.
    OnlineOnly,
    /// Hydrated locally on disk (may be freed by Storage Sense).
    AvailableLocally,
    /// Explicitly pinned ("Always keep on this device").
    AlwaysKeepOnDevice,
}

/// True when `reparse_tag` (`WIN32_FIND_DATAW.dwReserved0` when
/// `FILE_ATTRIBUTE_REPARSE_POINT` is set) is a Windows Cloud Files placeholder
/// tag (`IO_REPARSE_TAG_CLOUD`..`IO_REPARSE_TAG_CLOUD_F`, `0x9000_001A`..`0x9000_F01A`).
pub fn is_cloud_reparse_tag(reparse_tag: u32) -> bool {
    (reparse_tag & 0xF000_0FFF) == 0x9000_001A
}

/// Classifies `win32_attrs` (and optional reparse tag + sync-root membership)
/// into [`CloudSyncState`] without triggering cloud recall.
///
/// Per Microsoft's Files On-Demand semantics, `FILE_ATTRIBUTE_UNPINNED` is NOT
/// "Available locally" (it marks items eligible for dehydration / online-only);
/// a hydrated file inside a Cloud Files sync root without `OFFLINE`/`RECALL_*`
/// and without `PINNED` is `AvailableLocally`.
pub fn cloud_sync_state_in_root(win32_attrs: u32, reparse_tag: u32, in_sync_root: bool) -> CloudSyncState {
    const ATTR_REPARSE: u32 = 0x0000_0400;
    if is_cloud_placeholder(win32_attrs) {
        CloudSyncState::OnlineOnly
    } else if win32_attrs & FILE_ATTRIBUTE_PINNED != 0 {
        CloudSyncState::AlwaysKeepOnDevice
    } else if (win32_attrs & ATTR_REPARSE != 0 && is_cloud_reparse_tag(reparse_tag)) || in_sync_root {
        CloudSyncState::AvailableLocally
    } else {
        CloudSyncState::Local
    }
}

/// Classifies `win32_attrs` into [`CloudSyncState`] without triggering recall.
pub fn cloud_sync_state(win32_attrs: u32) -> CloudSyncState {
    cloud_sync_state_in_root(win32_attrs, 0, false)
}

/// Inspects [`CloudSyncState`] via `symlink_metadata` (never triggers recall).
pub fn cloud_sync_state_path(path: &Path) -> CloudSyncState {
    use std::os::windows::fs::MetadataExt as _;
    std::fs::symlink_metadata(path)
        .map(|m| cloud_sync_state(m.file_attributes()))
        .unwrap_or(CloudSyncState::Local)
}

/// True when reading file contents would trigger an unwanted cloud download
/// (OneDrive / Proton Drive / iCloud / Dropbox online-only placeholder).
pub fn is_cloud_placeholder(win32_attrs: u32) -> bool {
    win32_attrs
        & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

/// Checks via `symlink_metadata` (never triggers recall) whether `path` is an
/// online-only cloud placeholder.
pub fn is_placeholder_path(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    std::fs::symlink_metadata(path)
        .map(|m| is_cloud_placeholder(m.file_attributes()))
        .unwrap_or(false)
}

// Windows Cloud Files API (`CfSetPinState`) pin state and flag values.
pub const CF_PIN_STATE_UNSPECIFIED: u32 = 0;
pub const CF_PIN_STATE_PINNED: u32 = 1;
pub const CF_PIN_STATE_UNPINNED: u32 = 2;
pub const CF_SET_PIN_FLAG_NONE: u32 = 0;
pub const CF_SET_PIN_FLAG_RECURSE: u32 = 1;

/// Pin state requested from the Cloud Files API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinState {
    Unspecified,
    Pinned,
    Unpinned,
}

/// Maps [`PinState`] to its `CF_PIN_STATE` value.
pub fn pin_state_code(state: PinState) -> u32 {
    match state {
        PinState::Unspecified => CF_PIN_STATE_UNSPECIFIED,
        PinState::Pinned => CF_PIN_STATE_PINNED,
        PinState::Unpinned => CF_PIN_STATE_UNPINNED,
    }
}

/// `CF_SET_PIN_FLAGS` for [`set_pin_state`]; only directories can recurse.
pub fn set_pin_flags(is_dir: bool, recurse: bool) -> u32 {
    if is_dir && recurse { CF_SET_PIN_FLAG_RECURSE } else { CF_SET_PIN_FLAG_NONE }
}

fn normalize_sync_path(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while s.len() > 1 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// True when `path` is one of the `roots` or lies inside one of them.
/// Case-insensitive with a path-component boundary (`C:\OneDrive2` is not
/// inside `C:\OneDrive`).
pub fn is_path_in_sync_roots(path: &Path, roots: &[SyncRoot]) -> bool {
    let p = normalize_sync_path(path);
    roots.iter().any(|r| {
        let root = normalize_sync_path(&r.path);
        if root.is_empty() {
            return false;
        }
        p == root || p.strip_prefix(&root).is_some_and(|rest| rest.starts_with('\\'))
    })
}

type CfSetPinStateFn =
    unsafe extern "system" fn(windows::Win32::Foundation::HANDLE, u32, u32, *mut *mut core::ffi::c_void) -> i32;

fn cf_set_pin_state_fn() -> Option<CfSetPinStateFn> {
    static FN: OnceLock<Option<CfSetPinStateFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        use windows::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        use windows::core::{s, w};
        // Restrict to System32 so portable builds in Downloads cannot load a
        // rogue `cldapi.dll` placed next to the executable.
        let module = LoadLibraryExW(w!("cldapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let proc = GetProcAddress(module, s!("CfSetPinState"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, CfSetPinStateFn>(proc))
    })
}

/// Sets the Cloud Files pin state of `path` ("Always keep on this device" /
/// "Free up space") without following symlinks or triggering cloud recall.
pub fn set_pin_state(path: &Path, state: PinState, recurse: bool) -> std::io::Result<()> {
    use crate::wide::long_path;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL,
    };

    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to change the pin state of a symlink",
        ));
    }
    let is_dir = meta.is_dir();
    let Some(cf_set_pin_state) = cf_set_pin_state_fn() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Cloud Files API (cldapi.dll) is unavailable",
        ));
    };

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    let wide = long_path(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_READ_DATA | READ_CONTROL).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
            None,
        )
    }
    .map(HandleGuard)
    .map_err(|e| std::io::Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32))?;

    let hr = unsafe {
        cf_set_pin_state(
            handle.0,
            pin_state_code(state),
            set_pin_flags(is_dir, recurse),
            std::ptr::null_mut(),
        )
    };
    if hr < 0 {
        return Err(std::io::Error::from_raw_os_error(hr));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncRoot {
    pub name: String,
    pub path: PathBuf,
    pub provider: String,
}

/// Cached Cloud Files sync roots registered under `SyncRootManager` (60 s TTL).
/// Deliberately excludes non-CFAPI pinned Explorer namespace folders so right-click
/// context menus never hit the registry on every click or offer `CfSetPinState`
/// where Cloud Files is not registered.
pub fn discover_cfapi_roots_cached() -> Vec<SyncRoot> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static CACHE: OnceLock<Mutex<(Option<Instant>, Vec<SyncRoot>)>> = OnceLock::new();
    const TTL: Duration = Duration::from_secs(60);
    let cell = CACHE.get_or_init(|| Mutex::new((None, Vec::new())));
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    if guard.0.is_none_or(|at| at.elapsed() >= TTL) {
        guard.1 = list_sync_root_manager();
        guard.0 = Some(Instant::now());
    }
    guard.1.clone()
}

/// Discovers all cloud sync folders registered for this Windows account.
pub fn discover_all() -> Vec<SyncRoot> {
    let mut out = list_sync_root_manager();
    for item in list_pinned_namespace_folders() {
        if !out
            .iter()
            .any(|r| r.path.to_string_lossy().eq_ignore_ascii_case(&item.path.to_string_lossy()))
        {
            out.push(item);
        }
    }
    out
}

fn list_sync_root_manager() -> Vec<SyncRoot> {
    let mut out = Vec::new();
    let base = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let Some(root_key) = reg_open(HKEY_LOCAL_MACHINE, base) else {
        return out;
    };
    for id in reg_enum_subkeys(root_key) {
        let Some(sub) = reg_open(root_key, &id) else {
            continue;
        };
        let display = reg_get_string(sub, "DisplayNameResource").and_then(|d| {
            if d.starts_with('@') {
                resolve_indirect(&d)
            } else {
                Some(d)
            }
        });
        let provider = id.split('!').next().unwrap_or(&id).to_string();
        if let Some(user_roots) = reg_open(sub, "UserSyncRoots") {
            for (_sid, raw_path) in reg_enum_string_values(user_roots) {
                let p = PathBuf::from(expand_env(&raw_path));
                if p.is_dir()
                    && !out
                        .iter()
                        .any(|r| r.path.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()))
                {
                    let name = display
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| provider.clone());
                    out.push(SyncRoot { name, path: p, provider: provider.clone() });
                }
            }
            unsafe {
                let _ = RegCloseKey(user_roots);
            }
        }
        unsafe {
            let _ = RegCloseKey(sub);
        }
    }
    unsafe {
        let _ = RegCloseKey(root_key);
    }
    out
}

fn list_pinned_namespace_folders() -> Vec<SyncRoot> {
    let mut out = Vec::new();
    let ns_path = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
    let Some(ns) = reg_open(HKEY_CURRENT_USER, ns_path) else {
        return out;
    };
    let Some(clsid_root) = reg_open(HKEY_CLASSES_ROOT, "CLSID") else {
        unsafe {
            let _ = RegCloseKey(ns);
        }
        return out;
    };
    for id in reg_enum_subkeys(ns) {
        let Some(class_key) = reg_open(clsid_root, &id) else {
            continue;
        };
        let pinned = reg_get_u32(class_key, "System.IsPinnedToNameSpaceTree") == Some(1);
        if pinned
            && let Some(bag) = reg_open(class_key, r"Instance\InitPropertyBag")
        {
            if let Some(target) = reg_get_string(bag, "TargetFolderPath") {
                let p = PathBuf::from(expand_env(&target));
                if p.is_dir() {
                    let label = reg_get_string(class_key, "").unwrap_or_default();
                    let folder_name = p
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.display().to_string());
                    let name = if label.trim().is_empty() {
                        folder_name
                    } else if label.eq_ignore_ascii_case("MEGA")
                        && !folder_name.eq_ignore_ascii_case("MEGA")
                    {
                        format!("MEGA ({folder_name})")
                    } else {
                        label.trim().to_string()
                    };
                    out.push(SyncRoot {
                        provider: name.clone(),
                        name,
                        path: p,
                    });
                }
            }
            unsafe {
                let _ = RegCloseKey(bag);
            }
        }
        unsafe {
            let _ = RegCloseKey(class_key);
        }
    }
    unsafe {
        let _ = RegCloseKey(clsid_root);
        let _ = RegCloseKey(ns);
    }
    out
}

fn reg_open(parent: HKEY, sub: &str) -> Option<HKEY> {
    let w = wide(sub);
    let mut h = HKEY::default();
    unsafe { RegOpenKeyExW(parent, PCWSTR(w.as_ptr()), Some(0), KEY_READ, &mut h) }
        .ok()
        .ok()?;
    Some(h)
}

fn reg_enum_subkeys(key: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut buf = [0u16; 512];
    loop {
        let mut len = buf.len() as u32;
        let r = unsafe {
            RegEnumKeyExW(
                key,
                idx,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if r.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
        idx += 1;
    }
    out
}

fn reg_enum_string_values(key: HKEY) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut name_buf = [0u16; 256];
    let mut data_buf = vec![0u8; 2048];
    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut ty = 0u32;
        let r = unsafe {
            RegEnumValueW(
                key,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if r.is_err() {
            break;
        }
        if ty == 1 || ty == 2 {
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let words: Vec<u16> = data_buf[..data_len as usize]
                .as_chunks::<2>().0.iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            out.push((name, from_wide(&words)));
        }
        idx += 1;
    }
    out
}

fn reg_get_string(key: HKEY, val: &str) -> Option<String> {
    let w = wide(val);
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    unsafe { RegQueryValueExW(key, PCWSTR(w.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) }
        .ok()
        .ok()?;
    if len < 2 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    let words: Vec<u16> = buf
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(from_wide(&words))
}

fn reg_get_u32(key: HKEY, val: &str) -> Option<u32> {
    let w = wide(val);
    let mut ty = REG_VALUE_TYPE::default();
    let mut data = 0u32;
    let mut len = 4u32;
    unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(w.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(path: &str) -> SyncRoot {
        SyncRoot { name: "OneDrive".into(), path: PathBuf::from(path), provider: "OneDrive".into() }
    }

    #[test]
    fn placeholder_flag_detection() {
        assert!(is_cloud_placeholder(FILE_ATTRIBUTE_OFFLINE));
        assert!(is_cloud_placeholder(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS));
        assert!(!is_cloud_placeholder(0x20)); // ARCHIVE
    }

    #[test]
    fn cloud_sync_state_attributes() {
        assert_eq!(cloud_sync_state(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS), CloudSyncState::OnlineOnly);
        assert_eq!(cloud_sync_state(FILE_ATTRIBUTE_RECALL_ON_OPEN), CloudSyncState::OnlineOnly);
        assert_eq!(cloud_sync_state(FILE_ATTRIBUTE_PINNED), CloudSyncState::AlwaysKeepOnDevice);
        assert_eq!(cloud_sync_state(FILE_ATTRIBUTE_UNPINNED), CloudSyncState::Local);
        assert_eq!(
            cloud_sync_state_in_root(0x400, 0x9000_001A, false),
            CloudSyncState::AvailableLocally
        );
        assert_eq!(cloud_sync_state_in_root(0x20, 0, true), CloudSyncState::AvailableLocally);
        assert_eq!(cloud_sync_state(0x20), CloudSyncState::Local);
    }

    #[test]
    fn pin_state_codes_and_flags() {
        assert_eq!(pin_state_code(PinState::Unspecified), CF_PIN_STATE_UNSPECIFIED);
        assert_eq!(pin_state_code(PinState::Pinned), CF_PIN_STATE_PINNED);
        assert_eq!(pin_state_code(PinState::Unpinned), CF_PIN_STATE_UNPINNED);
        assert_eq!(set_pin_flags(true, false), CF_SET_PIN_FLAG_NONE);
        assert_eq!(set_pin_flags(false, false), CF_SET_PIN_FLAG_NONE);
        assert_eq!(set_pin_flags(true, true), CF_SET_PIN_FLAG_RECURSE);
        assert_eq!(set_pin_flags(false, true), CF_SET_PIN_FLAG_NONE);
    }

    #[test]
    fn path_in_sync_root_boundary() {
        let roots = vec![root(r"C:\Users\me\OneDrive")];
        assert!(is_path_in_sync_roots(Path::new(r"C:\Users\me\OneDrive"), &roots));
        assert!(is_path_in_sync_roots(Path::new(r"c:\users\ME\onedrive\Documents\a.txt"), &roots));
        assert!(is_path_in_sync_roots(Path::new(r"C:\Users\me\OneDrive\"), &roots));
        assert!(!is_path_in_sync_roots(Path::new(r"C:\Users\me\OneDrive2\a.txt"), &roots));
        assert!(!is_path_in_sync_roots(Path::new(r"C:\Users\me\OneDrive.bak"), &roots));
        assert!(!is_path_in_sync_roots(Path::new(r"C:\Other"), &roots));
        assert!(!is_path_in_sync_roots(Path::new(r"C:\Users\me\OneDrive"), &[]));
        let drive = vec![root(r"C:\")];
        assert!(is_path_in_sync_roots(Path::new(r"C:\anything"), &drive));
        assert!(is_path_in_sync_roots(Path::new(r"C:\"), &drive));
    }
}
