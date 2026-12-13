//! UTF-16 and Windows extended-length path (`\\?\`) helpers.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

/// NUL-terminated UTF-16 encoding of any OS string.
pub fn wide<S: AsRef<OsStr>>(s: S) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Decodes a NUL-terminated UTF-16 slice into a `String`.
pub fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Encodes `path` as NUL-terminated UTF-16, adding `\\?\` or `\\?\UNC\` when
/// needed for long (>260 char) paths without breaking shell namespace paths.
/// Normalizes `/` to `\` because `\\?\` disables Win32 separator normalization.
pub fn long_path(path: &Path) -> Vec<u16> {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") || s.starts_with("::") {
        return wide(path);
    }
    let norm = s.replace('/', "\\");
    if let Some(rest) = norm.strip_prefix(r"\\") {
        let mut out = String::with_capacity(norm.len() + 8);
        out.push_str(r"\\?\UNC\");
        out.push_str(rest);
        return wide(out);
    }
    let bytes = norm.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        let mut out = String::with_capacity(norm.len() + 4);
        out.push_str(r"\\?\");
        out.push_str(&norm);
        return wide(out);
    }
    wide(norm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_path_prefixes_local_and_unc() {
        assert_eq!(from_wide(&long_path(Path::new(r"C:\test\a.txt"))), r"\\?\C:\test\a.txt");
        assert_eq!(from_wide(&long_path(Path::new(r"\\nas\share\a"))), r"\\?\UNC\nas\share\a");
        assert_eq!(from_wide(&long_path(Path::new(r"\\?\D:\x"))), r"\\?\D:\x");
    }
}
