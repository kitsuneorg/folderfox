//! The operating system's accent colour (0xRRGGBB), used as the default
//! accent of the interface. Read once and cached: the lookups may start
//! external programs, so they run under a short total time budget.

use std::sync::OnceLock;

/// The OS accent colour as 0xRRGGBB, or `None` when the system gives none.
pub fn system_accent() -> Option<u32> {
    static CACHE: OnceLock<Option<u32>> = OnceLock::new();
    *CACHE.get_or_init(read_system_accent)
}

#[cfg(windows)]
fn read_system_accent() -> Option<u32> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    use windows::core::PCWSTR;

    fn dword(name: &str) -> Option<u32> {
        let sub: Vec<u16> = "Software\\Microsoft\\Windows\\DWM\0".encode_utf16().collect();
        let val: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut data = 0u32;
        let mut len = 4u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(val.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut data as *mut u32).cast()),
                Some(&mut len),
            )
        };
        (status == ERROR_SUCCESS).then_some(data)
    }

    dword("AccentColor").map(abgr_to_rgb).or_else(|| dword("ColorizationColor").map(argb_to_rgb))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn read_system_accent() -> Option<u32> {
    use std::time::{Duration, Instant};
    // Total budget for everything below; the UI thread may wait for it once.
    let deadline = Instant::now() + Duration::from_millis(300);
    // kdeglobals can linger on other desktops (KDE apps installed); trust it
    // only in a KDE session.
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_uppercase().contains("KDE"));
    if kde && let Some(c) = kde_accent() {
        return Some(c);
    }
    if let Some(out) = run_with_deadline(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.Settings.ReadOne",
            "org.freedesktop.appearance",
            "accent-color",
        ],
        deadline,
    ) && let Some(c) = parse_gdbus_accent(&out)
    {
        return Some(c);
    }
    run_with_deadline("gsettings", &["get", "org.gnome.desktop.interface", "accent-color"], deadline)
        .and_then(|out| gnome_accent(&out))
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
fn read_system_accent() -> Option<u32> {
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn kde_accent() -> Option<u32> {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    let text = std::fs::read_to_string(home.join("kdeglobals")).ok()?;
    parse_kdeglobals(&text)
}

/// Runs `prog` (only if it is on PATH) and returns its stdout when it exits
/// successfully before `deadline`; the process is killed otherwise.
#[cfg(all(unix, not(target_os = "macos")))]
fn run_with_deadline(prog: &str, args: &[&str], deadline: std::time::Instant) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let found = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.is_absolute() && d.join(prog).is_file()));
    if !found {
        return None;
    }
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return Some(out);
            }
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Windows `AccentColor` DWORD is 0xAABBGGRR.
#[cfg_attr(not(windows), allow(dead_code))]
fn abgr_to_rgb(v: u32) -> u32 {
    let (r, g, b) = (v & 0xff, (v >> 8) & 0xff, (v >> 16) & 0xff);
    (r << 16) | (g << 8) | b
}

/// Windows `ColorizationColor` DWORD is 0xAARRGGBB.
#[cfg_attr(not(windows), allow(dead_code))]
fn argb_to_rgb(v: u32) -> u32 {
    v & 0x00ff_ffff
}

/// `AccentColor=r,g,b` of the `[General]` section of `kdeglobals`.
#[cfg_attr(windows, allow(dead_code))]
fn parse_kdeglobals(text: &str) -> Option<u32> {
    let mut in_general = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_general = line == "[General]";
        } else if in_general && let Some(v) = line.strip_prefix("AccentColor=") {
            let mut it = v.split(',').map(|p| p.trim().parse::<u8>());
            let (r, g, b) = (it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?);
            return Some(((r as u32) << 16) | ((g as u32) << 8) | b as u32);
        }
    }
    None
}

/// Output of the portal call, e.g. `(<(0.2, 0.5, 0.9)>,)`. Components outside
/// 0..=1 mean "no accent set".
#[cfg_attr(windows, allow(dead_code))]
fn parse_gdbus_accent(out: &str) -> Option<u32> {
    let start = out.find("((").map(|i| i + 2).or_else(|| out.rfind('(').map(|i| i + 1))?;
    let rest = &out[start..];
    let end = rest.find(')')?;
    let vals: Vec<f64> = rest[..end].split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().ok()?;
    let [r, g, b] = vals[..] else { return None };
    if ![r, g, b].iter().all(|c| (0.0..=1.0).contains(c)) {
        return None;
    }
    let q = |c: f64| (c * 255.0).round() as u32;
    Some((q(r) << 16) | (q(g) << 8) | q(b))
}

/// `gsettings get ... accent-color` output, e.g. `'blue'`.
#[cfg_attr(windows, allow(dead_code))]
fn gnome_accent(out: &str) -> Option<u32> {
    Some(match out.trim().trim_matches('\'') {
        "blue" => 0x3584e4,
        "teal" => 0x2190a4,
        "green" => 0x3a944a,
        "yellow" => 0xc88800,
        "orange" => 0xed5b00,
        "red" => 0xe62d42,
        "pink" => 0xd56199,
        "purple" => 0x9141ac,
        "slate" => 0x6f8396,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_dwords() {
        // AccentColor is ABGR: R=0x12 G=0x34 B=0x56.
        assert_eq!(abgr_to_rgb(0xff56_3412), 0x123456);
        assert_eq!(argb_to_rgb(0xc412_3456), 0x123456);
    }

    #[test]
    fn kdeglobals() {
        let t = "[Colors:View]\nAccentColor=1,2,3\n[General]\nname=x\nAccentColor=61, 174,233\n";
        assert_eq!(parse_kdeglobals(t), Some(0x3daee9));
        assert_eq!(parse_kdeglobals("[General]\nAccentColor=300,0,0\n"), None);
        assert_eq!(parse_kdeglobals("[General]\nname=x\n"), None);
    }

    #[test]
    fn gdbus() {
        assert_eq!(parse_gdbus_accent("(<(1.0, 0.0, 0.5)>,)\n"), Some(0xff0080));
        assert_eq!(parse_gdbus_accent("(<(-1.0, -1.0, -1.0)>,)"), None);
        assert_eq!(parse_gdbus_accent("garbage"), None);
    }

    #[test]
    fn gnome_names() {
        assert_eq!(gnome_accent("'teal'\n"), Some(0x2190a4));
        assert_eq!(gnome_accent("'unknown'"), None);
    }
}
