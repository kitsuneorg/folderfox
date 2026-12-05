//! Detects whether the host process runs elevated / at High+ integrity.
//!
//! The DLL is registered per user (HKCU) in a user-writable folder, so an
//! elevated process of the same user must never load FolderFox code from it.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_ELEVATION,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation, TokenIntegrityLevel,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `SECURITY_MANDATORY_HIGH_RID`.
const HIGH_RID: u32 = 0x3000;

/// True when the host token is elevated or at High/System integrity.
/// Fails closed: if the token cannot be inspected, the host counts as elevated.
pub fn host_is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let elevated = token_elevated(token).unwrap_or(true) || token_integrity_high(token).unwrap_or(true);
        let _ = CloseHandle(token);
        elevated
    }
}

unsafe fn token_elevated(token: HANDLE) -> Option<bool> {
    let mut elev = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .ok()?;
    }
    Some(elev.TokenIsElevated != 0)
}

unsafe fn token_integrity_high(token: HANDLE) -> Option<bool> {
    let mut needed = 0u32;
    // First call only reports the required buffer size (it fails by design).
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed == 0 || needed > 4096 {
        return None;
    }
    // u64 elements keep the buffer 8-byte aligned for TOKEN_MANDATORY_LABEL.
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut needed,
        )
        .ok()?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        if sid.0.is_null() {
            return None;
        }
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        let rid = *GetSidSubAuthority(sid, u32::from(count) - 1);
        Some(rid >= HIGH_RID)
    }
}
