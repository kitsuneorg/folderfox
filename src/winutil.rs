//! Shared Windows COM, OLE, PIDL, registry, RNG, and elevation helpers.

use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, KEY_WRITE, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, REG_OPTION_NON_VOLATILE,
    REG_SZ,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::PCWSTR;

/// Null-terminated UTF-16 buffer for Win32 `*W` APIs.
pub fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

pub fn str_to_wide(s: &str) -> Vec<u16> {
    to_wide(OsStr::new(s))
}

/// Calls `CoUninitialize()` on drop iff `CoInitializeEx` succeeded.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn sta() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        Self(ok)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Calls `OleUninitialize()` on drop iff `OleInitialize` succeeded.
pub struct OleGuard(bool);

impl OleGuard {
    pub fn new() -> Self {
        let ok = unsafe { OleInitialize(None) }.is_ok();
        Self(ok)
    }
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { OleUninitialize() };
        }
    }
}

/// Owns a shell-allocated `ITEMIDLIST` (`CoTaskMemFree` on drop).
pub struct OwnedPidl(*mut ITEMIDLIST);

impl OwnedPidl {
    /// # Safety
    /// `ptr` must be null or allocated via COM task allocator (`CoTaskMemAlloc`).
    pub unsafe fn from_raw(ptr: *mut ITEMIDLIST) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub fn as_ptr(&self) -> *mut ITEMIDLIST {
        self.0
    }

    pub fn as_const(&self) -> *const ITEMIDLIST {
        self.0 as *const ITEMIDLIST
    }
}

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
        }
    }
}

/// Cryptographically strong random hex string via Windows CNG (`BCryptGenRandom`).
pub fn random_hex(n_bytes: usize) -> Option<String> {
    let mut buf = vec![0u8; n_bytes];
    let status = unsafe { BCryptGenRandom(None, &mut buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_err() {
        return None;
    }
    let mut hex = String::with_capacity(n_bytes * 2);
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Some(hex)
}

/// True when the current process token is actually elevated (UAC elevation).
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// Reads the `(Default)` `REG_SZ` string value of `HKCU\<subkey>`, returning
/// `None` if the key/value does not exist or is empty.
pub fn reg_get_default_hkcu(subkey: &str) -> Option<String> {
    let sub = str_to_wide(subkey);
    let mut bytes = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut read_bytes = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut read_bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let chars = (read_bytes as usize / 2).min(buf.len());
    let len = buf[..chars].iter().position(|&c| c == 0).unwrap_or(chars);
    let s = std::ffi::OsString::from_wide(&buf[..len]).to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

/// Creates `HKCU\<subkey>` (if missing) and sets its `(Default)` `REG_SZ` value.
pub fn reg_set_default_hkcu(subkey: &str, value: &str) -> Result<(), String> {
    let sub = str_to_wide(subkey);
    let val = str_to_wide(value);
    let mut hkey = HKEY::default();
    let st = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if st != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW({subkey}): {st:?}"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(val.as_ptr().cast::<u8>(), val.len() * 2) };
    let res = unsafe { RegSetValueExW(hkey, PCWSTR::null(), None, REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if res != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({subkey}): {res:?}"));
    }
    Ok(())
}

/// Deletes the `(Default)` value of `HKCU\<subkey>` (leaving the key intact).
pub fn reg_delete_default_hkcu(subkey: &str) -> Result<(), String> {
    let sub = str_to_wide(subkey);
    let mut hkey = HKEY::default();
    let st = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, KEY_SET_VALUE, &mut hkey) };
    if st != ERROR_SUCCESS {
        return Ok(());
    }
    let _ = unsafe { RegDeleteValueW(hkey, PCWSTR::null()) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    Ok(())
}

/// Recursively deletes `HKCU\<subkey>` if present.
pub fn reg_delete_tree_hkcu(subkey: &str) -> Result<(), String> {
    let sub = str_to_wide(subkey);
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr())) };
    Ok(())
}

/// Notifies Explorer that file/folder verb associations changed.
pub fn notify_shell_assoc_changed() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}
