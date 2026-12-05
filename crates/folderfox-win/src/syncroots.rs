//! Auto-discovery of Windows Cloud Files sync roots (OneDrive, Proton Drive,
//! Nextcloud Desktop, pCloud, Box, Dropbox, MEGA) + cloud placeholder protection.
//!
//! Reads `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager`
//! and `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace`
//! (no WinRT or package identity required).

use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::localized::{expand_env, resolve_indirect};
use crate::wide::{from_wide, wide};

// Windows Cloud Files placeholder attributes.
pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncRoot {
    pub name: String,
    pub path: PathBuf,
    pub provider: String,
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

    #[test]
    fn placeholder_flag_detection() {
        assert!(is_cloud_placeholder(FILE_ATTRIBUTE_OFFLINE));
        assert!(is_cloud_placeholder(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS));
        assert!(!is_cloud_placeholder(0x20)); // ARCHIVE
    }
}
