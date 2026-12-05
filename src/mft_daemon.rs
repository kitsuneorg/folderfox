//! Lightweight elevated NTFS MFT + USN Journal helper daemon (`folderfox --mft-daemon`)
//! and its unprivileged loopback client (Option 2 built-in Everything analog on Windows).
//!
//! Architecture:
//! - `folderfox.exe --mft-daemon` runs headlessly (before GPUI starts, low RAM),
//!   enumerates all local NTFS volumes via `FSCTL_ENUM_USN_DATA` in ~1–3 s, and polls
//!   `FSCTL_READ_USN_JOURNAL` every 500 ms so changes appear in real time.
//! - Exposes a token-authenticated JSON-lines API on `127.0.0.1:<ephemeral_port>`
//!   recorded in `<data_local_dir>/FolderFox/index/mft_daemon.json`.
//! - Users start/stop it with 1 click from Settings (single UAC prompt via `ShellExecuteW("runas")`)
//!   and can optionally enable logon autostart via Windows Task Scheduler (`FolderFoxMftIndex`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MftStatus {
    pub running: bool,
    pub building: bool,
    pub records: u64,
    pub volumes: usize,
    pub autostart: bool,
    pub error: Option<String>,
}

/// Shown when autostart is refused (also used by the Settings UI).
pub const AUTOSTART_DENIED: &str = "Автозапуск недоступен: FolderFox установлен для одного пользователя, папка с exe доступна этому пользователю на запись, а задача запускается с правами администратора. Установите FolderFox в Program Files, чтобы включить автозапуск.";

/// True when `exe` lives under one of `dirs` (admin-only install locations such
/// as `%ProgramFiles%`). Empty or root-only entries in `dirs` are ignored so a
/// bad environment value can never match everything.
pub fn exe_in_admin_dirs(exe: &std::path::Path, dirs: &[std::path::PathBuf]) -> bool {
    dirs.iter()
        .filter(|d| d.components().count() >= 3)
        .any(|d| crate::util::path_starts_with(exe, d))
}

/// Whether logon autostart (a task running FolderFox with the highest privileges)
/// may be offered: only for an exe inside an admin-writable folder. A per-user
/// install is user-writable, so any same-user process could replace the exe and
/// get it started elevated at logon.
pub fn autostart_allowed() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let canon = |p: std::path::PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let dirs: Vec<std::path::PathBuf> = ["ProgramFiles", "ProgramW6432"]
        .iter()
        .filter_map(|k| std::env::var_os(k))
        .filter(|v| !v.is_empty())
        .map(|v| canon(std::path::PathBuf::from(v)))
        .collect();
    exe_in_admin_dirs(&canon(exe), &dirs)
}

#[cfg(windows)]
mod imp {
    use super::MftStatus;
    use crate::i18n::tr;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::Duration;

    use serde::{Deserialize, Serialize};

    const MAX_LINE_BYTES: usize = 16 * 1024;
    const TASK_NAME: &str = "FolderFoxMftIndex";
    use super::AUTOSTART_DENIED;

    #[derive(Serialize, Deserialize)]
    struct Endpoint {
        port: u16,
        token: String,
        pid: u32,
    }

    #[derive(Serialize, Deserialize)]
    struct Request {
        token: String,
        cmd: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        limit: usize,
    }

    #[derive(Serialize, Deserialize)]
    struct Response {
        ok: bool,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        status: Option<MftStatus>,
        #[serde(default)]
        hits: Vec<(String, bool)>,
    }

    fn endpoint_file() -> Option<PathBuf> {
        dirs::data_local_dir().map(|d| d.join("FolderFox").join("index").join("mft_daemon.json"))
    }

    fn read_endpoint() -> Option<Endpoint> {
        let p = endpoint_file()?;
        let text = std::fs::read_to_string(p).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn generate_token() -> String {
        let mut bytes = [0u8; 32];
        unsafe {
            let _ = windows::Win32::Security::Cryptography::BCryptGenRandom(
                None,
                &mut bytes,
                windows::Win32::Security::Cryptography::BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            );
        }
        let mut hex = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    fn ct_eq(a: &str, b: &str) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in a.as_bytes().iter().zip(b.as_bytes()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    fn send_req(cmd: &str, query: &str, limit: usize) -> Result<Response, String> {
        let ep = read_endpoint().ok_or_else(|| tr("MFT-движок не запущен").to_string())?;
        let addr = SocketAddr::from(([127, 0, 0, 1], ep.port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(600))
            .map_err(|_| tr("MFT-движок не запущен").to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let req = Request {
            token: ep.token,
            cmd: cmd.into(),
            query: query.into(),
            limit,
        };
        let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        line.push('\n');
        stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        reader.read_line(&mut reply).map_err(|e| e.to_string())?;
        serde_json::from_str(&reply).map_err(|e| e.to_string())
    }

    pub fn is_running() -> bool {
        send_req("status", "", 0).is_ok_and(|r| r.ok)
    }

    pub fn status() -> MftStatus {
        let autostart = is_autostart();
        match send_req("status", "", 0) {
            Ok(resp) if resp.ok => {
                let mut st = resp.status.unwrap_or_default();
                st.running = true;
                st.autostart = autostart;
                st
            }
            _ => MftStatus {
                running: false,
                autostart,
                ..MftStatus::default()
            },
        }
    }

    pub fn search(query: &str, limit: usize) -> Result<Vec<(PathBuf, bool)>, String> {
        let resp = send_req("search", query, limit)?;
        if !resp.ok {
            return Err(resp.error.unwrap_or_else(|| tr("ошибка MFT-поиска").into()));
        }
        Ok(resp.hits.into_iter().map(|(p, d)| (PathBuf::from(p), d)).collect())
    }

    pub fn rebuild() -> Result<(), String> {
        let resp = send_req("rebuild", "", 0)?;
        if resp.ok {
            Ok(())
        } else {
            Err(resp.error.unwrap_or_else(|| tr("ошибка обновления MFT").into()))
        }
    }

    pub fn stop() -> Result<(), String> {
        let _ = send_req("shutdown", "", 0);
        if let Some(p) = endpoint_file() {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }

    fn shell_runas(exe: &str, args: &str) -> Result<(), String> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        use windows::core::{PCWSTR, w};

        let exe_w: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
        let args_w: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                PCWSTR(exe_w.as_ptr()),
                PCWSTR(args_w.as_ptr()),
                PCWSTR::null(),
                SW_HIDE,
            )
        };
        if (h.0 as isize) <= 32 {
            return Err(tr("Не удалось запустить с правами администратора (UAC отменён)").into());
        }
        Ok(())
    }

    pub fn start_elevated() -> Result<(), String> {
        if is_running() {
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_str = exe.to_string_lossy();
        shell_runas(&exe_str, "--mft-daemon")
    }

    pub fn is_autostart() -> bool {
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new("schtasks.exe")
            .args(["/Query", "/TN", TASK_NAME])
            .creation_flags(0x0800_0000)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    pub fn set_autostart(on: bool) -> Result<(), String> {
        if on {
            if !super::autostart_allowed() {
                return Err(tr(AUTOSTART_DENIED).into());
            }
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let tr_cmd = format!("\\\"{}\\\" --mft-daemon", exe.display());
            let args = format!(
                "/Create /F /RL HIGHEST /SC ONLOGON /TN {TASK_NAME} /TR \"{tr_cmd}\""
            );
            shell_runas("schtasks.exe", &args)
        } else {
            let args = format!("/Delete /F /TN {TASK_NAME}");
            shell_runas("schtasks.exe", &args)
        }
    }

    /// Headless entrypoint for `folderfox.exe --mft-daemon`.
    pub fn run_daemon() {
        // If another MFT daemon is already alive, exit quietly.
        if is_running() {
            return;
        }
        let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)) else {
            return;
        };
        let Ok(local) = listener.local_addr() else {
            return;
        };
        let token = generate_token();
        let ep = Endpoint {
            port: local.port(),
            token: token.clone(),
            pid: std::process::id(),
        };
        let Some(ep_path) = endpoint_file() else {
            return;
        };
        if crate::util::write_json_atomic(&ep_path, &ep, false).is_err() {
            return;
        }

        let engine: Arc<RwLock<folderfox_win::mft::MftEngine>> =
            Arc::new(RwLock::new(folderfox_win::mft::MftEngine::default()));
        let building = Arc::new(AtomicBool::new(true));
        let last_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let rebuild_flag = Arc::new(AtomicBool::new(true));
        let stop_flag = Arc::new(AtomicBool::new(false));

        // Background MFT builder + live 500ms USN journal poller.
        {
            let eng = Arc::clone(&engine);
            let bld = Arc::clone(&building);
            let err = Arc::clone(&last_error);
            let rbf = Arc::clone(&rebuild_flag);
            let stp = Arc::clone(&stop_flag);
            let _ = std::thread::Builder::new().name("folderfox-mft-poller".into()).spawn(move || {
                while !stp.load(Ordering::Relaxed) {
                    if rbf.swap(false, Ordering::SeqCst) {
                        bld.store(true, Ordering::SeqCst);
                        match folderfox_win::mft::MftEngine::build_all() {
                            Ok(built) => {
                                if let Ok(mut w) = eng.write() {
                                    *w = built;
                                }
                                if let Ok(mut e) = err.lock() {
                                    *e = None;
                                }
                            }
                            Err(msg) => {
                                if let Ok(mut e) = err.lock() {
                                    *e = Some(msg);
                                }
                            }
                        }
                        bld.store(false, Ordering::SeqCst);
                    } else if let Ok(mut w) = eng.write() {
                        w.poll_all();
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            });
        }

        let _ = listener.set_nonblocking(true);
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    handle_client(stream, &token, &engine, &building, &last_error, &rebuild_flag, &stop_flag);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(30));
                }
                Err(_) => break,
            }
        }
        let _ = std::fs::remove_file(ep_path);
    }

    fn handle_client(
        mut stream: TcpStream,
        expected_token: &str,
        engine: &RwLock<folderfox_win::mft::MftEngine>,
        building: &AtomicBool,
        last_error: &Mutex<Option<String>>,
        rebuild_flag: &AtomicBool,
        stop_flag: &AtomicBool,
    ) {
        let mut raw = Vec::new();
        let mut reader = BufReader::new(&stream).take(MAX_LINE_BYTES as u64);
        let _ = reader.read_until(b'\n', &mut raw);
        let Ok(req) = serde_json::from_slice::<Request>(&raw) else {
            return;
        };
        if !ct_eq(&req.token, expected_token) {
            return;
        }
        let resp = match req.cmd.as_str() {
            "status" => {
                let (records, volumes) = engine
                    .read()
                    .map(|g| (g.total_records(), g.volume_count()))
                    .unwrap_or((0, 0));
                let error = last_error.lock().ok().and_then(|e| e.clone());
                Response {
                    ok: true,
                    error: None,
                    status: Some(MftStatus {
                        running: true,
                        building: building.load(Ordering::Relaxed),
                        records,
                        volumes,
                        autostart: false,
                        error,
                    }),
                    hits: Vec::new(),
                }
            }
            "search" => {
                let limit = req.limit.clamp(1, 10_000);
                let hits = engine
                    .read()
                    .map(|g| {
                        g.search(&req.query, limit)
                            .into_iter()
                            .map(|(p, d)| (p.to_string_lossy().into_owned(), d))
                            .collect()
                    })
                    .unwrap_or_default();
                Response {
                    ok: true,
                    error: None,
                    status: None,
                    hits,
                }
            }
            "rebuild" => {
                rebuild_flag.store(true, Ordering::SeqCst);
                Response {
                    ok: true,
                    error: None,
                    status: None,
                    hits: Vec::new(),
                }
            }
            "shutdown" => {
                stop_flag.store(true, Ordering::SeqCst);
                Response {
                    ok: true,
                    error: None,
                    status: None,
                    hits: Vec::new(),
                }
            }
            _ => Response {
                ok: false,
                error: Some("unknown command".into()),
                status: None,
                hits: Vec::new(),
            },
        };
        if let Ok(mut out) = serde_json::to_string(&resp) {
            out.push('\n');
            let _ = stream.write_all(out.as_bytes());
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::MftStatus;
    use std::path::PathBuf;

    pub fn is_running() -> bool {
        false
    }
    pub fn status() -> MftStatus {
        MftStatus::default()
    }
    pub fn search(_query: &str, _limit: usize) -> Result<Vec<(PathBuf, bool)>, String> {
        Err("NTFS MFT is only available on Windows".into())
    }
    pub fn rebuild() -> Result<(), String> {
        Err("NTFS MFT is only available on Windows".into())
    }
    pub fn stop() -> Result<(), String> {
        Ok(())
    }
    pub fn start_elevated() -> Result<(), String> {
        Err("NTFS MFT is only available on Windows".into())
    }
    pub fn set_autostart(_on: bool) -> Result<(), String> {
        Err("NTFS MFT is only available on Windows".into())
    }
    pub fn run_daemon() {}
}

pub use imp::{is_running, rebuild, run_daemon, search, set_autostart, start_elevated, status, stop};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn exe_must_be_under_admin_dir() {
        let pf = vec![PathBuf::from("/opt/Program Files")];
        assert!(exe_in_admin_dirs(Path::new("/opt/Program Files/FolderFox/folderfox.exe"), &pf));
        assert!(!exe_in_admin_dirs(Path::new("/home/u/AppData/FolderFox/folderfox.exe"), &pf));
        assert!(!exe_in_admin_dirs(Path::new("/opt/Program Files2/x.exe"), &pf));
        // empty / root-only entries never match everything
        assert!(!exe_in_admin_dirs(Path::new("/home/u/x.exe"), &[PathBuf::new(), PathBuf::from("/")]));
    }
}
