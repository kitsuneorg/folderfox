//! WSL distributions on Windows, shown in the sidebar as `\\wsl$\<name>\`.
//!
//! The list comes from the registry (`HKCU\...\Lxss\{guid}\DistributionName`),
//! which needs no running WSL; `wsl.exe -l -q` is only a fallback because it
//! may start the WSL service. Opening a distro's path boots it, so nothing
//! here touches the paths themselves.

use std::path::PathBuf;

/// The UNC root of a distribution. `\\wsl$` works on every Windows version
/// that has WSL 2 (`\\wsl.localhost` needs newer builds).
pub fn root_of(name: &str) -> PathBuf {
    PathBuf::from(format!(r"\\wsl$\{name}\"))
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Installed distributions, sorted, without duplicates. Empty off Windows or
/// without WSL.
pub fn distros() -> Vec<String> {
    #[cfg(windows)]
    {
        let mut names = from_registry();
        if names.is_empty() {
            names = from_wsl_exe();
        }
        tidy(names)
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn tidy(mut names: Vec<String>) -> Vec<String> {
    names.retain(|n| valid_name(n));
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// A distribution name usable as one UNC path component.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn valid_name(name: &str) -> bool {
    // `wsl --install`/`--import` accept letters, digits, '.', '_' and '-'
    // only; anything else (a sentence from wsl.exe) is not a distro.
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && name != "."
        && name != ".."
}

/// `wsl.exe -l -q` writes UTF-16LE (sometimes with a BOM) and CRLF lines.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn parse_wsl_list(bytes: &[u8]) -> Vec<String> {
    let zeros = bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
    let utf16 = bytes.len() >= 2 && bytes.len().is_multiple_of(2) && zeros * 2 >= bytes.len() / 2;
    let text = if utf16 {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0').to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[cfg(windows)]
fn from_wsl_exe() -> Vec<String> {
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(mut child) = Command::new("wsl.exe")
        .args(["-l", "-q"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return Vec::new();
    };
    // wsl.exe can hang while the service starts; never wait long. Its output
    // is a few lines, so it cannot fill the pipe before exiting.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Vec::new(),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
    let mut out = Vec::new();
    if let Some(mut s) = child.stdout.take() {
        use std::io::Read as _;
        let _ = s.read_to_end(&mut out);
    }
    parse_wsl_list(&out)
}

#[cfg(windows)]
fn from_registry() -> Vec<String> {
    use crate::winutil::str_to_wide;
    use std::os::windows::ffi::OsStringExt as _;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };
    use windows::core::{PCWSTR, PWSTR};

    let sub = str_to_wide(r"Software\Microsoft\Windows\CurrentVersion\Lxss");
    let mut key = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, KEY_READ, &mut key) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let value = str_to_wide("DistributionName");
    let mut names = Vec::new();
    for index in 0..256u32 {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let st = unsafe { RegEnumKeyExW(key, index, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if st != ERROR_SUCCESS {
            break;
        }
        let mut child = buf[..(len as usize).min(buf.len())].to_vec();
        child.push(0);
        let mut out = [0u16; 256];
        let mut bytes = (out.len() * 2) as u32;
        let st = unsafe {
            RegGetValueW(
                key,
                PCWSTR(child.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(out.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if st != ERROR_SUCCESS {
            continue;
        }
        let chars = (bytes as usize / 2).min(out.len());
        let end = out[..chars].iter().position(|&c| c == 0).unwrap_or(chars);
        names.push(std::ffi::OsString::from_wide(&out[..end]).to_string_lossy().into_owned());
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str, bom: bool) -> Vec<u8> {
        let mut v: Vec<u8> = Vec::new();
        if bom {
            v.extend_from_slice(&[0xff, 0xfe]);
        }
        for u in s.encode_utf16() {
            v.extend_from_slice(&u.to_le_bytes());
        }
        v
    }

    #[test]
    fn parses_utf16_list() {
        assert_eq!(parse_wsl_list(&utf16("Ubuntu\r\ndocker-desktop\r\n\r\n", false)), ["Ubuntu", "docker-desktop"]);
        assert_eq!(parse_wsl_list(&utf16("Debian\r\n", true)), ["Debian"]);
    }

    #[test]
    fn parses_utf8_list() {
        assert_eq!(parse_wsl_list(b"Arch\nUbuntu-22.04\n"), ["Arch", "Ubuntu-22.04"]);
        assert!(parse_wsl_list(b"").is_empty());
    }

    #[test]
    fn tidy_sorts_and_drops_bad_names() {
        let names = vec!["ubuntu".into(), "Arch".into(), "Ubuntu".into(), "bad\\name".into(), "".into(), "..".into()];
        assert_eq!(tidy(names), ["Arch", "ubuntu"]);
        assert!(!valid_name("Windows Subsystem for Linux has no installed distributions."));
    }

    #[test]
    fn root_is_unc() {
        assert_eq!(root_of("Ubuntu"), PathBuf::from(r"\\wsl$\Ubuntu\"));
    }
}
