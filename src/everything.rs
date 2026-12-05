//! Whole-disk search through a running Everything (voidtools) instance, over
//! its WM_COPYDATA IPC (the protocol of the Everything SDK, without its DLL).
//!
//! A query goes out as EVERYTHING_IPC_QUERY2; Everything answers with a
//! WM_COPYDATA message carrying an EVERYTHING_IPC_LIST2 to our hidden window,
//! which lives on its own thread with a message loop.

use crate::fs::Entry;

/// Results at most per query.
pub const MAX_RESULTS: u32 = 2000;

pub type SearchResult = Result<Vec<Entry>, String>;

/// Where whole-disk search looks.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Engine {
    /// The system index (Everything / locate), else the folder walk.
    Auto,
    /// Only the system index.
    Index,
    /// FolderFox walks the current folder and everything below it.
    Builtin,
    /// The walk of the current folder ranked by `fzf --filter` (fuzzy).
    Fzf,
    /// FolderFox's own index of the whole disk (`index.rs`, plocate's method).
    FolderFox,
}

pub fn search(query: String, root: std::path::PathBuf, engine: Engine) -> futures::channel::oneshot::Receiver<SearchResult> {
    let (tx, rx) = futures::channel::oneshot::channel();
    match engine {
        Engine::Builtin => builtin(query, root, tx),
        Engine::Fzf => fzf(query, root, tx),
        Engine::FolderFox => own_index(query, tx),
        Engine::Index => imp::search(query, tx),
        Engine::Auto => {
            // Priority:
            // 1. FolderFox's own live NTFS MFT+USN daemon if running;
            // 2. Live system index (Everything on Windows, locate on Linux);
            // 3. FolderFox's live-watcher + trigram index if built;
            // 4. fzf or plain folder walk.
            if crate::index::config().mode == crate::index::IndexMode::NtfsMft
                && crate::mft_daemon::is_running()
            {
                own_index(query, tx);
                return rx;
            }
            let (itx, irx) = futures::channel::oneshot::channel();
            imp::search(query.clone(), itx);
            std::thread::spawn(move || {
                let res = futures::executor::block_on(irx);
                if tx.is_canceled() {
                    return;
                }
                match res {
                    Ok(Ok(found)) => {
                        let _ = tx.send(Ok(found));
                    }
                    _ if crate::index::exists() => own_index(query, tx),
                    _ if fzf_available() => fzf(query, root, tx),
                    _ => builtin(query, root, tx),
                }
            });
        }
    }
    rx
}

/// Case-insensitive match of a name: substring, or a wildcard pattern when
/// the query has `*` or `?`.
pub(crate) fn name_matches(query: &str, name: &str) -> bool {
    if !query.contains(['*', '?']) {
        return name.contains(query);
    }
    crate::util::glob_match(query, name)
}

/// Walks `root` without following links, skipping network mounts, GVfs and
/// kernel trees; `visit` gets each item and returns false to stop.
fn walk(root: std::path::PathBuf, mut visit: impl FnMut(&std::path::Path, &Entry) -> bool) {
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        if crate::gvfs::is_uri(&dir)
            || crate::fs::is_gvfs_mount(&dir)
            || crate::fs::is_network(&dir)
            || ["/proc", "/sys", "/dev", "/run/user"].iter().any(|p| dir == std::path::Path::new(p))
        {
            continue;
        }
        let Ok(entries) = crate::fs::list_dir(&dir) else { continue };
        for e in entries {
            let path = dir.join(&e.name);
            if !visit(&path, &e) {
                return;
            }
            if e.is_dir && !e.link {
                stack.push(path);
            }
        }
    }
}

fn resolve_walk_root(root: std::path::PathBuf) -> std::path::PathBuf {
    if crate::fs::is_home(&root) {
        dirs::home_dir().unwrap_or(root)
    } else {
        root
    }
}

/// Walks `root` for names matching `query`; stops at MAX_RESULTS or when
/// nobody waits for the answer any more.
fn builtin(query: String, root: std::path::PathBuf, reply: futures::channel::oneshot::Sender<SearchResult>) {
    let root = resolve_walk_root(root);
    std::thread::Builder::new()
        .name("folderfox-search".into())
        .spawn(move || {
            let query = query.to_lowercase();
            let mut found = Vec::new();
            walk(root, |path, e| {
                if reply.is_canceled() {
                    return false;
                }
                if name_matches(&query, &e.name_lower) {
                    found.push(Entry::found(path.to_path_buf(), e.is_dir, e.hidden, e.size, e.modified));
                }
                found.len() < MAX_RESULTS as usize
            });
            let _ = reply.send(Ok(found));
        })
        .ok();
}

/// Search in FolderFox's own index; results are stat'ed for size and date.
fn own_index(query: String, reply: futures::channel::oneshot::Sender<SearchResult>) {
    std::thread::Builder::new()
        .name("folderfox-index-search".into())
        .spawn(move || {
            let found = crate::index::search(&query, MAX_RESULTS as usize, &|| reply.is_canceled()).map(|hits| {
                hits.into_iter()
                    .map(|(path, is_dir)| {
                        let meta = std::fs::metadata(&path).ok();
                        let size = meta.as_ref().map_or(0, |m| m.len());
                        let modified = meta.and_then(|m| m.modified().ok());
                        let hidden = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
                        Entry::found(path, is_dir, hidden, size, modified)
                    })
                    .collect()
            });
            let _ = reply.send(found);
        })
        .ok();
}

/// Whether `fzf` is on PATH.
pub fn fzf_available() -> bool {
    crate::util::find_executable("fzf").is_some()
}

/// Paths fed to fzf at most (bounds the walk and fzf's memory).
const FZF_MAX_INPUT: usize = 3_000_000;

/// Fuzzy search: the paths under `root` (relative to it) go into
/// `fzf --filter`, which prints the matches best first.
fn fzf(query: String, root: std::path::PathBuf, reply: futures::channel::oneshot::Sender<SearchResult>) {
    use std::io::{BufRead as _, Write as _};
    use std::process::{Command, Stdio};
    let root = resolve_walk_root(root);
    std::thread::Builder::new()
        .name("folderfox-fzf".into())
        .spawn(move || {
            let mut cmd = Command::new("fzf");
            cmd.arg(format!("--filter={query}")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt as _;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = reply.send(Err(crate::i18n::trf("fzf не запустился: {}", &[&e])));
                    return;
                }
            };
            let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
                let _ = child.kill();
                let _ = child.wait();
                return;
            };
            // fzf answers after the end of its input; read on the side anyway.
            let reader = std::thread::spawn(move || {
                std::io::BufReader::new(stdout)
                    .lines()
                    .map_while(Result::ok)
                    .take(MAX_RESULTS as usize)
                    .collect::<Vec<String>>()
            });
            let mut input = std::io::BufWriter::new(stdin);
            let (mut fed, mut cancelled) = (0usize, false);
            walk(root.clone(), |path, _| {
                if fed % 4096 == 0 && reply.is_canceled() {
                    cancelled = true;
                    return false;
                }
                // Lines must map back to paths: skip non-UTF-8 and newlines.
                let Some(rel) = path.strip_prefix(&root).ok().and_then(|r| r.to_str()) else { return true };
                if rel.contains('\n') {
                    return true;
                }
                fed += 1;
                input.write_all(rel.as_bytes()).and_then(|()| input.write_all(b"\n")).is_ok() && fed < FZF_MAX_INPUT
            });
            if cancelled {
                let _ = child.kill();
            }
            drop(input);
            let lines = reader.join().unwrap_or_default();
            let _ = child.kill();
            let _ = child.wait();
            if cancelled {
                return;
            }
            let found = lines
                .into_iter()
                .map(|line| {
                    let path = root.join(line);
                    let meta = std::fs::symlink_metadata(&path).ok();
                    let is_dir = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
                    let size = meta.as_ref().map_or(0, |m| m.len());
                    let modified = meta.and_then(|m| m.modified().ok());
                    let hidden = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
                    Entry::found(path, is_dir, hidden, size, modified)
                })
                .collect();
            let _ = reply.send(Ok(found));
        })
        .ok();
}

/// Parses an EVERYTHING_IPC_LIST2 reply. Fields of each item follow in the
/// order of the request flag bits: text as DWORD length + UTF-16 + NUL,
/// sizes and dates as 8 bytes, attributes as a DWORD.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_list2(data: &[u8]) -> Option<Vec<Entry>> {
    const FOLDER: u32 = 0x1;
    let u32_at = |off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        data.get(off..end).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let u64_at = |off: usize| -> Option<u64> {
        let end = off.checked_add(8)?;
        data.get(off..end).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    };
    let num = u32_at(4)? as usize;
    let flags = u32_at(12)?;
    // `num` comes from another process: don't trust it for allocation.
    let mut out = Vec::with_capacity(num.min(data.len() / 8));
    for i in 0..num {
        let item = i.checked_mul(8)?.checked_add(20)?;
        let item_flags = u32_at(item)?;
        let mut p = u32_at(item.checked_add(4)?)? as usize;
        let (mut path, mut size, mut modified, mut attrs) = (None, 0u64, None, 0u32);
        for bit in 0..32 {
            let flag = 1u32 << bit;
            if flags & flag == 0 {
                continue;
            }
            match flag {
                // FILE_NAME, PATH, FULL_PATH_AND_FILE_NAME, EXTENSION: text.
                0x1 | 0x2 | 0x4 | 0x8 => {
                    let len = u32_at(p)? as usize;
                    let start = p.checked_add(4)?;
                    let byte_len = len.checked_mul(2)?;
                    let end = start.checked_add(byte_len)?;
                    let bytes = data.get(start..end)?;
                    if flag == 0x4 {
                        let units: Vec<u16> =
                            bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                        path = Some(String::from_utf16_lossy(&units));
                    }
                    p = start.checked_add(len.checked_add(1)?.checked_mul(2)?)?;
                }
                // SIZE (-1 when unknown, e.g. folders) and the three dates.
                0x10 | 0x20 | 0x40 | 0x80 => {
                    let value = u64_at(p)?;
                    if flag == 0x10 {
                        size = if value == u64::MAX { 0 } else { value };
                    } else if flag == 0x40 {
                        modified = crate::fs::filetime_to_system(value);
                    }
                    p = p.checked_add(8)?;
                }
                // ATTRIBUTES.
                0x100 => {
                    attrs = u32_at(p)?;
                    p = p.checked_add(4)?;
                }
                // Other fields are not requested; stop rather than misparse.
                _ => return None,
            }
        }
        let Some(path) = path else { continue };
        let is_dir = item_flags & FOLDER != 0;
        let hidden = attrs & 0x6 != 0;
        out.push(Entry::found(std::path::PathBuf::from(path), is_dir, hidden, size, modified));
    }
    Some(out)
}

#[cfg(windows)]
mod imp {
    use crate::i18n::tr;
    use super::{MAX_RESULTS, SearchResult, parse_list2};
    use futures::channel::oneshot::Sender;
    use std::cell::{Cell, RefCell};
    use std::sync::OnceLock;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
        EnumWindows, FindWindowW, GetClassNameW, GetMessageW, HWND_MESSAGE, KillTimer,
        MSG, MSGFLT_ALLOW, PostMessageW, RegisterClassW, SendMessageTimeoutW, SMTO_ABORTIFHUNG,
        SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COPYDATA, WM_TIMER,
        WNDCLASSW,
    };
    use windows::core::{BOOL, PCWSTR, w};

    const WM_SEARCH: u32 = WM_APP + 2;
    /// EVERYTHING_IPC_COPYDATA_QUERY2W.
    const COPYDATA_QUERY2W: usize = 18;
    /// Base of our reply message ids; each query gets the next one, so a
    /// late reply to an older query can be told apart and ignored.
    const REPLY_BASE: u32 = 0x4645_0000;
    /// FULL_PATH_AND_FILE_NAME | SIZE | DATE_MODIFIED | ATTRIBUTES.
    const REQUEST: u32 = 0x4 | 0x10 | 0x40 | 0x100;
    /// EVERYTHING_IPC_SORT_NAME_ASCENDING.
    const SORT_NAME: u32 = 1;
    const TIMEOUT_TIMER: usize = 1;

    static HOST: OnceLock<isize> = OnceLock::new();
    static QUEUE: std::sync::Mutex<std::collections::VecDeque<Job>> = std::sync::Mutex::new(std::collections::VecDeque::new());

    thread_local! {
        static PENDING: RefCell<Option<Sender<SearchResult>>> = const { RefCell::new(None) };
        /// Reply id of the query PENDING waits for.
        static CURRENT_ID: Cell<u32> = const { Cell::new(0) };
        static NEXT_ID: Cell<u32> = const { Cell::new(0) };
    }

    struct Job {
        query: String,
        reply: Sender<SearchResult>,
    }

    pub fn search(query: String, reply: Sender<SearchResult>) {
        let host = *HOST.get_or_init(start_thread);
        if host == 0 {
            let _ = reply.send(Err(tr("не удалось запустить поток поиска").into()));
            return;
        }
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push_back(Job { query, reply });
        let posted = unsafe { PostMessageW(Some(HWND(host as _)), WM_SEARCH, WPARAM(0), LPARAM(0)) };
        if posted.is_err()
            && let Some(job) = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).pop_back() {
                let _ = job.reply.send(Err(tr("не удалось отправить запрос").into()));
            }
    }

    fn start_thread() -> isize {
        let (tx, rx) = mpsc::channel::<isize>();
        let spawned = std::thread::Builder::new().name("folderfox-everything".into()).spawn(move || unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let class = WNDCLASSW {
                lpfnWndProc: Some(host_proc),
                hInstance: instance.into(),
                lpszClassName: w!("FolderFoxEverythingClient"),
                ..Default::default()
            };
            RegisterClassW(&class);
            // A message-only window is enough to receive WM_COPYDATA.
            let host = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("FolderFoxEverythingClient"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            );
            let Ok(host) = host else {
                let _ = tx.send(0);
                return;
            };
            // Allow WM_COPYDATA replies even when Everything runs elevated (UIPI).
            let _ = ChangeWindowMessageFilterEx(host, WM_COPYDATA, MSGFLT_ALLOW, None);
            let _ = tx.send(host.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        if spawned.is_err() {
            return 0;
        }
        rx.recv().unwrap_or(0)
    }

    /// Everything's IPC window: 1.4, 1.5 alpha, or any custom Everything 1.5 named instance.
    fn everything_window() -> Option<HWND> {
        unsafe {
            if let Some(h) = [
                w!("EVERYTHING_TASKBAR_NOTIFICATION"),
                w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)"),
            ]
            .into_iter()
            .find_map(|class| FindWindowW(class, PCWSTR::null()).ok().filter(|h| !h.is_invalid()))
            {
                return Some(h);
            }
            // Fallback for custom Everything 1.5 named instances (`EVERYTHING_TASKBAR_NOTIFICATION_(...)`).
            unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
                let mut buf = [0u16; 128];
                let len = unsafe { GetClassNameW(hwnd, &mut buf) };
                if len > 0 {
                    let name = String::from_utf16_lossy(&buf[..len as usize]);
                    if name.starts_with("EVERYTHING_TASKBAR_NOTIFICATION") {
                        unsafe { *(lparam.0 as *mut isize) = hwnd.0 as isize };
                        return BOOL(0);
                    }
                }
                BOOL(1)
            }
            let mut found: isize = 0;
            let _ = EnumWindows(Some(enum_proc), LPARAM(&mut found as *mut isize as isize));
            (found != 0).then_some(HWND(found as _))
        }
    }

    fn finish(result: SearchResult) {
        if let Some(reply) = PENDING.with(|p| p.borrow_mut().take()) {
            let _ = reply.send(result);
        }
    }

    unsafe fn send_query(host: HWND, job: Job) {
        // A newer query replaces one still waiting for its reply.
        finish(Err(tr("отменено").into()));
        let Some(everything) = everything_window() else {
            let _ = job.reply.send(Err(tr("Everything не запущен").into()));
            return;
        };
        let id = REPLY_BASE | (NEXT_ID.get() & 0xFFFF);
        NEXT_ID.set(NEXT_ID.get().wrapping_add(1));
        // EVERYTHING_IPC_QUERY2: seven DWORDs, then the NUL-terminated query.
        let mut buf: Vec<u8> = Vec::new();
        for v in [host.0 as usize as u32, id, 0, 0, MAX_RESULTS, REQUEST, SORT_NAME] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for unit in job.query.encode_utf16().chain(Some(0)) {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_QUERY2W,
            cbData: buf.len() as u32,
            lpData: buf.as_mut_ptr() as *mut _,
        };
        // Register before sending: Everything may answer from inside the send.
        PENDING.with(|p| *p.borrow_mut() = Some(job.reply));
        CURRENT_ID.set(id);
        unsafe { SetTimer(Some(host), TIMEOUT_TIMER, 10_000, None) };
        let mut accepted = 0usize;
        let sent = unsafe {
            SendMessageTimeoutW(
                everything,
                WM_COPYDATA,
                WPARAM(host.0 as usize),
                LPARAM(&cds as *const COPYDATASTRUCT as isize),
                SMTO_ABORTIFHUNG,
                3000,
                Some(&mut accepted),
            )
        };
        if sent.0 == 0 || accepted == 0 {
            let _ = unsafe { KillTimer(Some(host), TIMEOUT_TIMER) };
            finish(Err(tr("Everything не принял запрос").into()));
        }
    }

    unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_SEARCH => {
                    while let Some(job) = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).pop_front() {
                        send_query(hwnd, job);
                    }
                    LRESULT(0)
                }
                WM_COPYDATA => {
                    if lp.0 == 0 {
                        return LRESULT(0);
                    }
                    let cds = &*(lp.0 as *const COPYDATASTRUCT);
                    // Only the reply to the query still waited for.
                    if cds.dwData != CURRENT_ID.get() as usize || cds.lpData.is_null() {
                        return LRESULT(0);
                    }
                    let _ = KillTimer(Some(hwnd), TIMEOUT_TIMER);
                    let data = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                    finish(parse_list2(data).ok_or_else(|| tr("неожиданный ответ Everything").to_string()));
                    LRESULT(1)
                }
                WM_TIMER if wp.0 == TIMEOUT_TIMER => {
                    let _ = KillTimer(Some(hwnd), TIMEOUT_TIMER);
                    finish(Err(tr("Everything не ответил").into()));
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }
}

/// Linux and other systems: the `locate` database (plocate or mlocate),
/// case-insensitive substring match.
#[cfg(not(windows))]
mod imp {
    use crate::i18n::tr;
    use super::{MAX_RESULTS, SearchResult};
    use crate::fs::Entry;
    use futures::channel::oneshot::Sender;
    use std::path::PathBuf;
    use std::process::Command;

    pub fn search(query: String, reply: Sender<SearchResult>) {
        std::thread::spawn(move || {
            let _ = reply.send(locate(&query));
        });
    }

    fn locate(query: &str) -> SearchResult {
        use std::os::unix::ffi::OsStrExt as _;
        let limit = MAX_RESULTS.to_string();
        let output = ["plocate", "locate"].iter().find_map(|cmd| {
            Command::new(cmd).args(["-i", "-0", "-l", &limit, "--", query]).output().ok()
        });
        let Some(output) = output else {
            return Err(tr("нет plocate/locate (пакет plocate, затем sudo updatedb)").into());
        };
        // Exit code 1 with no output just means nothing was found.
        if !output.status.success() && !output.stderr.is_empty() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
        }
        Ok(output
            .stdout
            .split(|&b| b == 0)
            .filter(|raw| !raw.is_empty())
            .map(|raw| {
                let path = PathBuf::from(std::ffi::OsStr::from_bytes(raw));
                let meta = std::fs::metadata(&path).ok();
                let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                let size = meta.as_ref().map_or(0, |m| m.len());
                let modified = meta.and_then(|m| m.modified().ok());
                let hidden = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
                Entry::found(path, is_dir, hidden, size, modified)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(out: &mut Vec<u8>, s: &str) {
        let units: Vec<u16> = s.encode_utf16().collect();
        out.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in units.iter().chain(Some(&0)) {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }

    #[test]
    fn fzf_ranks_matches() {
        if !fzf_available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("folderfox-fzf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("projects/folderfox/src")).unwrap();
        std::fs::write(dir.join("projects/folderfox/src/main.rs"), "").unwrap();
        std::fs::write(dir.join("other.txt"), "").unwrap();
        let found = futures::executor::block_on(search("fenmain".into(), dir.clone(), Engine::Fzf)).unwrap().unwrap();
        let first = found.first().unwrap();
        assert_eq!(first.dir().unwrap().join(&first.name), dir.join("projects/folderfox/src/main.rs"));
        assert!(found.iter().all(|e| e.name != "other.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wildcard_names() {
        assert!(name_matches("rep", "report.txt"));
        assert!(name_matches("*.txt", "report.txt"));
        assert!(name_matches("r?port*", "report.txt"));
        assert!(!name_matches("*.jpg", "report.txt"));
        assert!(name_matches("*", ""));
    }

    #[test]
    fn parses_list2() {
        // Header: totitems, numitems, offset, request_flags, sort_type.
        let flags = 0x4 | 0x10 | 0x40 | 0x100u32;
        let mut d = Vec::new();
        for v in [2u32, 2, 0, flags, 1] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        let items_end = 20 + 2 * 8;
        let mut data = Vec::new();
        let first = items_end + data.len();
        text(&mut data, "C:\\dir\\a.txt");
        data.extend_from_slice(&42u64.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        data.extend_from_slice(&0x2u32.to_le_bytes());
        let second = items_end + data.len();
        text(&mut data, "C:\\dir\\sub");
        data.extend_from_slice(&u64::MAX.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        data.extend_from_slice(&0x10u32.to_le_bytes());
        for (flags, off) in [(0u32, first), (1u32, second)] {
            d.extend_from_slice(&flags.to_le_bytes());
            d.extend_from_slice(&(off as u32).to_le_bytes());
        }
        d.extend_from_slice(&data);

        let out = parse_list2(&d).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "a.txt");
        assert_eq!(out[0].size, 42);
        assert!(out[0].hidden && !out[0].is_dir);
        assert!(out[1].is_dir);
        assert_eq!(out[1].size, 0);
    }

    #[test]
    fn parse_list2_rejects_overflow_and_bad_offsets() {
        let mut d = Vec::new();
        for v in [u32::MAX, u32::MAX, 0, 0x10u32, 1] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        assert!(parse_list2(&d).is_none());
        assert!(parse_list2(&[0u8; 8]).is_none());
    }
}
