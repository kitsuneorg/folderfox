//! Native Windows DPAPI secret protection for cloud/FTP credentials (`FEN-014.3`).
//!
//! Encrypts secrets under the current Windows user account via `CryptProtectData`
//! (`CRYPTPROTECT_UI_FORBIDDEN`) and stores them with a `dpapi:` hex prefix.
//! Legacy plaintext values are transparently accepted by [`unprotect_secret`] so
//! existing `clouds.json` profiles migrate without losing access.

use windows::Win32::Foundation::LocalFree;
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

pub const DPAPI_PREFIX: &str = "dpapi:";

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Encrypts `plaintext` with Windows DPAPI for the current user.
/// Empty strings or already-protected `dpapi:` strings are returned unchanged.
pub fn protect_secret(plaintext: &str) -> Result<String, String> {
    if plaintext.is_empty() || plaintext.starts_with(DPAPI_PREFIX) {
        return Ok(plaintext.to_string());
    }
    let mut raw = plaintext.as_bytes().to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptProtectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let encoded = format!("{DPAPI_PREFIX}{}", hex_encode(slice));
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(out_blob.pbData.cast())));
        Ok(encoded)
    }
}

/// Decrypts a `dpapi:`-protected string; returns legacy plaintext values unchanged.
pub fn unprotect_secret(stored: &str) -> Result<String, String> {
    let Some(hex_body) = stored.strip_prefix(DPAPI_PREFIX) else {
        return Ok(stored.to_string());
    };
    let mut cipher = hex_decode(hex_body).ok_or_else(|| "corrupt dpapi hex payload".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let res = String::from_utf8(slice.to_vec()).map_err(|e| e.to_string());
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(out_blob.pbData.cast())));
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_and_legacy_plaintext_passthrough() {
        let secret = "s3cr3t-api-token-тест";
        let enc = protect_secret(secret).unwrap();
        assert!(enc.starts_with(DPAPI_PREFIX));
        assert_ne!(enc, secret);
        assert_eq!(unprotect_secret(&enc).unwrap(), secret);
        // Already-protected input is idempotent.
        assert_eq!(protect_secret(&enc).unwrap(), enc);
        // Legacy plaintext passes through safely.
        assert_eq!(unprotect_secret("legacy-plain").unwrap(), "legacy-plain");
    }
}
