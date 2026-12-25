//! Single running instance: a second `folderfox <dir>` hands its folders to the
//! first one and exits.
//!
//! Transport (std only, same on every OS): the primary listens on
//! `127.0.0.1:<port chosen by the OS>` and writes `{"port","token","pid"}` to
//! a file in the per-user runtime dir (Linux `$XDG_RUNTIME_DIR/folderfox-instance.json`,
//! mode 0600; Windows `%LOCALAPPDATA%\FolderFox\instance.json`). A client reads
//! the file, connects (300 ms timeout), sends one JSON line
//! `{"token":..,"paths":[..],"new_window":false}` and waits for `ok\n`. A stale
//! file (nothing answers, wrong reply) simply makes the new process the primary.
//!
//! Not used by `--portal`, `--pick`, `--test-data`, `--new-instance` or when
//! `FOLDERFOX_NEW_INSTANCE=1`.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::{Deserialize, Serialize};

/// A request line (and so a request) never exceeds this.
const MAX_REQUEST: u64 = 64 * 1024;
const MAX_PATHS: usize = 256;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 16;

/// Contents of the instance file.
#[derive(Serialize, Deserialize)]
struct Info {
    port: u16,
    token: String,
    pid: u32,
}

/// What a second launch asks the first one to do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub token: String,
    /// Absolute folders (or files: then their folder is opened).
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    /// Open in a new window whatever the setting says.
    #[serde(default)]
    pub new_window: bool,
    /// A plugin has something new in its data folder (`--wake-plugin=<id>`).
    #[serde(default)]
    pub plugin: Option<String>,
    /// Optional unified local JSON API payload (`folderfox --api '<json>'`).
    #[serde(default)]
    pub api: Option<String>,
}

pub type ApiCall = (String, std::sync::mpsc::SyncSender<String>);

pub enum Role {
    /// A running FolderFox took the request; this process should exit.
    Handed,
    /// This process is the first one; handoff requests & JSON API calls arrive on the receivers.
    Primary(UnboundedReceiver<Request>, UnboundedReceiver<ApiCall>, UnboundedSender<ApiCall>),
    /// Single-instance logic is off or unavailable.
    Alone,
}

static PRIMARY: AtomicBool = AtomicBool::new(false);
/// Token of the file this process wrote, to remove it on exit.
static OWN: OnceLock<(PathBuf, String)> = OnceLock::new();

/// This process listens for other launches.
pub fn is_primary() -> bool {
    PRIMARY.load(Ordering::Relaxed)
}

fn flag(name: &str) -> bool {
    std::env::args_os().skip(1).any(|a| a == name)
}

/// Command line other than the instance flags: FolderFox was started "with a task".
pub fn has_start_args() -> bool {
    std::env::args_os().skip(1).any(|a| a != "--new-instance" && a != "--new-window" && !a.to_string_lossy().starts_with("--wake-plugin="))
}

/// Non-flag arguments as absolute paths (URIs like `sftp://` stay as typed).
pub fn arg_paths() -> Vec<PathBuf> {
    std::env::args_os()
        .skip(1)
        .filter(|a| !a.to_string_lossy().starts_with("--"))
        .map(|a| absolute(PathBuf::from(fix_quote(a))))
        .collect()
}

/// The first non-flag argument, as typed.
pub fn arg_path() -> Option<OsString> {
    std::env::args_os().skip(1).find(|a| !a.to_string_lossy().starts_with("--")).map(fix_quote)
}

/// Explorer passes a drive as `"C:\"`, and the backslash escapes the quote:
/// the argument arrives as `C:"`. A Windows path can't hold '"'.
fn fix_quote(a: OsString) -> OsString {
    if cfg!(windows)
        && let Some(fixed) = a.to_str().and_then(unquote)
    {
        return fixed.into();
    }
    a
}

fn unquote(s: &str) -> Option<String> {
    s.strip_suffix('"').map(|t| format!("{}\\", t.trim_end_matches('\\')))
}

fn absolute(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if s.contains("://")
        || matches!(crate::location::Location::parse(&p), crate::location::Location::Shell(_))
    {
        return p;
    }
    if s == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    std::path::absolute(&p).unwrap_or(p)
}

/// Cross-process lock protecting `hand_off` + `listen` races during simultaneous startup.
struct AcquireLock {
    #[cfg(windows)]
    handle: isize,
    #[cfg(not(windows))]
    path: Option<PathBuf>,
}

impl AcquireLock {
    fn lock(info_path: &Path) -> Self {
        #[cfg(windows)]
        {
            let _ = info_path;
            use windows::Win32::System::Threading::{CreateMutexW, INFINITE, WaitForSingleObject};
            use windows::core::w;
            let handle = unsafe {
                match CreateMutexW(None, false, w!("Local\\FolderFoxSingleInstanceLock")) {
                    Ok(h) => {
                        let _ = WaitForSingleObject(h, INFINITE);
                        h.0 as isize
                    }
                    Err(_) => 0,
                }
            };
            Self { handle }
        }
        #[cfg(not(windows))]
        {
            let lock_path = info_path.with_extension("lock");
            if let Some(dir) = lock_path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let deadline = std::time::Instant::now() + Duration::from_millis(800);
            loop {
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock_path) {
                    Ok(_) => return Self { path: Some(lock_path) },
                    Err(_) => {
                        if let Ok(m) = std::fs::metadata(&lock_path)
                            && m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e > Duration::from_secs(10))
                        {
                            let _ = std::fs::remove_file(&lock_path);
                        }
                        if std::time::Instant::now() >= deadline {
                            return Self { path: None };
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }
}

impl Drop for AcquireLock {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.handle != 0 {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::Threading::ReleaseMutex;
            let h = HANDLE(self.handle as *mut _);
            unsafe {
                let _ = ReleaseMutex(h);
                let _ = CloseHandle(h);
            }
        }
        #[cfg(not(windows))]
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// False for the modes that must keep their own process.
fn enabled() -> bool {
    std::env::var_os("FOLDERFOX_NEW_INSTANCE").is_none_or(|v| v != "1")
        && !flag("--new-instance")
        && !flag("--test-data")
        && !flag("--portal")
        && !flag("--pick")
}

/// The plugin named by `--wake-plugin=<id>`.
pub fn plugin_arg() -> Option<String> {
    std::env::args_os().skip(1).find_map(|a| a.to_str()?.strip_prefix("--wake-plugin=").map(str::to_string))
}

/// Hands the command line to a running FolderFox, or becomes the primary.
pub fn acquire() -> Role {
    if !enabled() {
        return Role::Alone;
    }
    let Some(file) = info_file() else { return Role::Alone };
    let _guard = AcquireLock::lock(&file);
    let request = Request {
        token: String::new(),
        paths: arg_paths(),
        new_window: flag("--new-window"),
        plugin: plugin_arg(),
        api: None,
    };
    if hand_off(&file, &request) {
        return Role::Handed;
    }
    match listen_with_api(&file) {
        Ok((rx, api_rx, api_tx)) => {
            PRIMARY.store(true, Ordering::Relaxed);
            Role::Primary(rx, api_rx, api_tx)
        }
        Err(_) => Role::Alone,
    }
}

/// Sends a JSON API request to the running primary FolderFox instance and returns its JSON reply.
pub fn send_api(json: &str) -> Result<String, String> {
    let file = info_file().ok_or_else(|| "cannot locate instance info file".to_string())?;
    let info: Info = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| "FolderFox is not running".to_string())?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|_| "FolderFox is not running (stale instance file)".to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let msg = Request {
        token: info.token,
        paths: Vec::new(),
        new_window: false,
        plugin: None,
        api: Some(json.to_string()),
    };
    let mut line = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    BufReader::new(stream.take(1024 * 1024))
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return Err("empty reply from FolderFox".into());
    }
    Ok(trimmed.to_string())
}

/// Removes our instance file (when it is still ours); call on exit.
pub fn release() {
    let Some((file, token)) = OWN.get() else { return };
    let ours = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Info>(&t).ok())
        .is_some_and(|i| &i.token == token);
    if ours {
        let _ = std::fs::remove_file(file);
    }
}

/// Per-user location of the instance file.
pub fn info_file() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_dir()) {
            return Some(dir.join("folderfox-instance.json"));
        }
        dirs::cache_dir().map(|d| d.join("FolderFox").join("instance.json"))
    }
    #[cfg(not(unix))]
    {
        dirs::data_local_dir().map(|d| d.join("FolderFox").join("instance.json"))
    }
}

/// 32 random hex characters.
fn random_token() -> String {
    #[cfg(windows)]
    if let Some(hex) = crate::winutil::random_hex(16) {
        return hex;
    }
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok();
    #[cfg(not(unix))]
    let ok = false;
    if !ok {
        // RandomState keys come from the OS random generator; mixing time
        // and pid in is only extra.
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
            h.write_u32(std::process::id());
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A request line when it parses and carries the right token.
fn parse_request(line: &str, token: &str) -> Option<Request> {
    let mut req: Request = serde_json::from_str(line.trim()).ok()?;
    if token.is_empty() || !token_eq(&req.token, token) || req.paths.len() > MAX_PATHS {
        return None;
    }
    req.token.clear();
    Some(req)
}

/// Sends `request` to the instance described by `file`; true when it answered "ok".
fn hand_off(file: &Path, request: &Request) -> bool {
    let Some(info) = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<Info>(&t).ok()) else {
        return false;
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) else { return false };
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let msg = Request { token: info.token, ..request.clone() };
    let Ok(mut line) = serde_json::to_string(&msg) else { return false };
    line.push('\n');
    if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut answer = String::new();
    BufReader::new(stream.take(16)).read_line(&mut answer).is_ok() && answer == "ok\n"
}

/// Starts listening and publishes the port in `file`.
#[cfg(test)]
fn listen(file: &Path) -> std::io::Result<UnboundedReceiver<Request>> {
    listen_with_api(file).map(|(rx, _, _)| rx)
}

fn listen_with_api(
    file: &Path,
) -> std::io::Result<(UnboundedReceiver<Request>, UnboundedReceiver<ApiCall>, UnboundedSender<ApiCall>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let token = random_token();
    let info = Info { port: listener.local_addr()?.port(), token: token.clone(), pid: std::process::id() };
    write_info(file, &info)?;
    let _ = OWN.set((file.to_path_buf(), token.clone()));
    let (tx, rx) = unbounded();
    let (api_tx, api_rx) = unbounded();
    let api_tx_loop = api_tx.clone();
    std::thread::Builder::new()
        .name("instance-listener".into())
        .spawn(move || accept_loop(listener, token, tx, api_tx_loop))?;
    Ok((rx, api_rx, api_tx))
}

fn write_info(file: &Path, info: &Info) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(info).map_err(std::io::Error::other)?;
    crate::util::write_bytes_atomic(file, &bytes, true).map_err(std::io::Error::other)
}

fn accept_loop(
    listener: TcpListener,
    token: String,
    tx: UnboundedSender<Request>,
    api_tx: UnboundedSender<ApiCall>,
) {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    struct ActiveGuard;
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
        }
    }
    for stream in listener.incoming() {
        if tx.is_closed() {
            break;
        }
        let Ok(stream) = stream else { continue };
        if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (token, tx, api_tx) = (token.clone(), tx.clone(), api_tx.clone());
        // One short-lived thread per connection: a slow client blocks nobody.
        let spawned = std::thread::Builder::new().spawn(move || {
            let _guard = ActiveGuard;
            serve(stream, &token, &tx, &api_tx);
        });
        if spawned.is_err() {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn serve(
    mut stream: TcpStream,
    token: &str,
    tx: &UnboundedSender<Request>,
    api_tx: &UnboundedSender<ApiCall>,
) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok(read_half) = stream.try_clone() else { return };
    let mut line = String::new();
    // One byte over the limit tells "too long" from "exactly at it".
    let mut reader = BufReader::new(read_half.take(MAX_REQUEST + 1));
    if reader.read_line(&mut line).is_err() || line.len() as u64 > MAX_REQUEST || !line.ends_with('\n') {
        return;
    }
    let Some(mut req) = parse_request(&line, token) else { return };
    if let Some(raw_api) = req.api.take() {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if api_tx.unbounded_send((raw_api, reply_tx)).is_ok()
            && let Ok(reply) = reply_rx.recv_timeout(Duration::from_secs(4))
        {
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.write_all(b"\n");
        }
        return;
    }
    if tx.unbounded_send(req).is_ok() {
        let _ = stream.write_all(b"ok\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn unquotes_drive_arguments() {
        assert_eq!(unquote("C:\""), Some("C:\\".to_string()));
        assert_eq!(unquote("D:\\dir\""), Some("D:\\dir\\".to_string()));
        assert_eq!(unquote("C:\\x"), None);
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-instance-test-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("instance.json")
    }

    #[test]
    fn parse_checks_token_and_limits() {
        let ok = r#"{"token":"abc","paths":["/a","/b"]}"#;
        let req = parse_request(ok, "abc").unwrap();
        assert_eq!(req.paths, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
        assert!(!req.new_window);
        assert!(parse_request(ok, "abd").is_none());
        assert!(parse_request(ok, "").is_none());
        assert!(parse_request("not json", "abc").is_none());
        assert!(parse_request(r#"{"paths":["/a"]}"#, "abc").is_none());
        let many: Vec<String> = (0..300).map(|i| format!("\"/p{i}\"")).collect();
        assert!(parse_request(&format!(r#"{{"token":"abc","paths":[{}]}}"#, many.join(",")), "abc").is_none());
    }

    #[test]
    fn tokens_are_hex_and_differ() {
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn handoff_delivers_paths() {
        let file = temp_file("ok");
        let mut rx = listen(&file).unwrap();
        let req = Request { token: String::new(), paths: vec![PathBuf::from("/tmp"), PathBuf::from("/var")], new_window: true, plugin: None, api: None };
        assert!(hand_off(&file, &req));
        let got = rx.try_recv().unwrap();
        assert_eq!(got.paths, req.paths);
        assert!(got.new_window);
        // The token never leaks into the forwarded request.
        assert!(got.token.is_empty());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn wrong_token_and_stale_file_are_refused() {
        let file = temp_file("bad");
        let rx = listen(&file).unwrap();
        // Raw client with a wrong token gets no "ok" and nothing is forwarded.
        let info: Info = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, info.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        s.write_all(b"{\"token\":\"nope\",\"paths\":[\"/x\"]}\n").unwrap();
        let mut answer = String::new();
        let _ = BufReader::new(s).read_line(&mut answer);
        assert_ne!(answer, "ok\n");
        drop(rx);

        // A file pointing at a closed port: hand-off fails, caller becomes primary.
        let stale = temp_file("stale");
        let port = {
            let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        write_info(&stale, &Info { port, token: "t".into(), pid: 1 }).unwrap();
        assert!(!hand_off(&stale, &Request::default()));
        // No file at all.
        assert!(!hand_off(&stale.with_file_name("missing.json"), &Request::default()));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
        let _ = std::fs::remove_dir_all(stale.parent().unwrap());
    }

    #[test]
    fn oversized_request_is_dropped() {
        let file = temp_file("big");
        let mut rx = listen(&file).unwrap();
        let info: Info = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, info.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let pad = "x".repeat(70 * 1024);
        let _ = s.write_all(format!("{{\"token\":\"{}\",\"paths\":[\"/{pad}\"]}}\n", info.token).as_bytes());
        let mut answer = String::new();
        let _ = BufReader::new(s).read_line(&mut answer);
        assert_ne!(answer, "ok\n");
        assert!(rx.try_recv().is_err());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}
