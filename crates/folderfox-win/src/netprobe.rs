//! Fast TCP reachability probe for SMB network paths.
//!
//! Windows' SMB redirector stalls for ~21 seconds when listing an offline or
//! sleeping server. Before calling `FindFirstFileExW` on an SMB path, we probe
//! TCP ports 445 / 139 with a 2-second cap and cache the answer briefly.
//!
//! Non-SMB network drives (WinFsp / rclone / WebDAV / WSL / localhost) are
//! never probed so virtual filesystems with synthetic server names are never
//! falsely rejected.

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows::core::{PCWSTR, PWSTR};

use crate::wide::{from_wide, wide};

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const KEEP_SILENT: Duration = Duration::from_secs(5);
const KEEP_ANSWERED: Duration = Duration::from_secs(60);
const PORTS: [u16; 2] = [445, 139];

static CACHE: Mutex<Option<HashMap<String, (Instant, bool)>>> = Mutex::new(None);

/// Returns the SMB server hostname for a UNC path or SMB-backed mapped drive,
/// or `None` if the path is local / WSL / WebDAV / WinFsp / loopback.
pub fn server_of(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    let unc = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        rest.to_string()
    } else if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        drive_target(s.get(4..)?)?
    } else if let Some(rest) = s.strip_prefix(r"\\") {
        rest.to_string()
    } else {
        drive_target(&s)?
    };
    let server = unc.split(['\\', '/']).next()?.to_string();
    worth_probing(&server).then_some(server)
}

fn worth_probing(server: &str) -> bool {
    let low = server.to_ascii_lowercase();
    !(low.is_empty()
        || low.contains('@')
        || matches!(
            low.as_str(),
            "wsl$" | "wsl.localhost" | "tsclient" | "localhost" | "127.0.0.1" | "::1" | "." | "?"
        ))
}

fn drive_target(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() < 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
        return None;
    }
    let letter = b[0] as char;
    if !is_smb_drive(letter) {
        return None;
    }
    let local = wide(format!("{letter}:"));
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let r = unsafe {
        WNetGetConnectionW(
            PCWSTR(local.as_ptr()),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if r.0 != 0 {
        return None;
    }
    let remote = from_wide(&buf);
    remote.strip_prefix(r"\\").map(str::to_string)
}

fn is_smb_drive(letter: char) -> bool {
    let name = wide(format!("{letter}:"));
    let mut buf = vec![0u16; 1024];
    let n = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 {
        return false;
    }
    let target = from_wide(&buf[..n.min(buf.len())]);
    target.to_ascii_lowercase().starts_with(r"\device\lanmanredirector")
}

/// Checks if `server` responds on SMB port 445 or 139 within 2 seconds.
pub fn answers(server: &str) -> bool {
    let key = server.to_ascii_lowercase();
    if let Ok(guard) = CACHE.lock()
        && let Some((at, ok)) = guard.as_ref().and_then(|m| m.get(&key).copied())
        && at.elapsed() < if ok { KEEP_ANSWERED } else { KEEP_SILENT }
    {
        return ok;
    }
    let ok = probe_once(server);
    if let Ok(mut guard) = CACHE.lock() {
        guard.get_or_insert_with(HashMap::new).insert(key, (Instant::now(), ok));
    }
    ok
}

/// Convenience check for any path: returns `false` ONLY when `path` is an SMB
/// share whose server demonstrably failed to answer within 2 seconds.
pub fn path_reachable(path: &Path) -> bool {
    match server_of(path) {
        Some(server) => answers(&server),
        None => true,
    }
}

/// Clears the cached reachability status for `server` (e.g. on F5 refresh).
pub fn invalidate(path: &Path) {
    if let Some(server) = server_of(path)
        && let Ok(mut guard) = CACHE.lock()
        && let Some(m) = guard.as_mut()
    {
        m.remove(&server.to_ascii_lowercase());
    }
}

fn probe_once(server: &str) -> bool {
    let (tx, rx) = mpsc::channel();
    let host = server.to_string();
    let resolved = Arc::new(AtomicBool::new(false));
    let resolved_bg = resolved.clone();

    let _ = std::thread::Builder::new().name("folderfox-netprobe".into()).spawn(move || {
        let mut addrs = Vec::new();
        for port in PORTS {
            if let Ok(iter) = (host.as_str(), port).to_socket_addrs() {
                addrs.extend(iter);
            }
        }
        if addrs.is_empty() {
            // Unresolvable names go straight to Windows so the OS returns its own error.
            let _ = tx.send(true);
            return;
        }
        resolved_bg.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + PROBE_TIMEOUT;
        for addr in addrs {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            if TcpStream::connect_timeout(&addr, rem.min(Duration::from_millis(900))).is_ok() {
                let _ = tx.send(true);
                return;
            }
        }
        let _ = tx.send(false);
    });

    match rx.recv_timeout(PROBE_TIMEOUT) {
        Ok(ans) => ans,
        // If DNS didn't even finish, don't falsely claim the server is dead.
        Err(_) => !resolved.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_wsl_webdav_and_loopback() {
        assert_eq!(server_of(Path::new(r"\\wsl.localhost\Ubuntu\home")), None);
        assert_eq!(server_of(Path::new(r"\\wsl$\Ubuntu\home")), None);
        assert_eq!(server_of(Path::new(r"\\localhost\c$")), None);
        assert_eq!(server_of(Path::new(r"\\host@SSL\DavWWWRoot")), None);
        assert_eq!(server_of(Path::new(r"\\fileserver\media\clip.mp4")), Some("fileserver".into()));
    }
}
