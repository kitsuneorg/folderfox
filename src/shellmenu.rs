//! The Explorer context menu (IContextMenu) for files or a folder background.
//!
//! On Windows, third-party shell extensions run inside a short-lived child
//! process (`folderfox.exe --shell-menu`) on an STA thread with a hidden host
//! window. That isolates FolderFox from crashing shell extension DLLs while
//! still letting submenus such as "Send to" and "Open with" populate through
//! `IContextMenu3::HandleMenuMsg2`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Upper bound for the JSON request read from stdin by `--shell-menu` (4 MiB).
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    /// Closed without choosing anything.
    Dismissed,
    /// Could not build or show the shell menu (e.g. archive/virtual path, or helper crash).
    Failed,
    /// The shell ran the command.
    Invoked,
    /// "Rename" was chosen; the app shows its own rename UI.
    Rename,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The folder the items live in (or the folder whose background menu to show).
    pub dir: PathBuf,
    /// Full paths of the items (all inside `dir`); empty for the background menu.
    pub items: Vec<PathBuf>,
    /// Show extended verbs (Shift held).
    pub extended: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn encode_request(request: &Request) -> Result<String, serde_json::Error> {
    serde_json::to_string(request)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn decode_request(input: &str) -> Result<Request, serde_json::Error> {
    serde_json::from_str(input.trim())
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn encode_outcome(outcome: Outcome) -> Result<String, serde_json::Error> {
    serde_json::to_string(&outcome)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn decode_outcome(input: &str) -> Outcome {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Outcome::Failed;
    }
    serde_json::from_str(trimmed).unwrap_or(Outcome::Failed)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_bounded<R: std::io::Read>(reader: R, max_bytes: usize) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    reader.take((max_bytes as u64).saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "shellmenu IPC payload exceeds limit",
        ));
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Shows the menu at the mouse position. The future resolves when the menu
/// closes (the chosen command may still be running).
pub fn show(request: Request) -> futures::channel::oneshot::Receiver<Outcome> {
    let (tx, rx) = futures::channel::oneshot::channel();
    imp::show(request, tx);
    rx
}

/// Entry point for the isolated `folderfox.exe --shell-menu` child process.
#[cfg(windows)]
pub fn run_helper() -> i32 {
    imp::run_helper()
}

#[cfg(windows)]
mod imp {
    use super::{
        MAX_REQUEST_BYTES, Outcome, Request, decode_outcome, decode_request, encode_outcome,
        encode_request, read_bounded,
    };
    use futures::channel::oneshot::Sender;
    use std::cell::RefCell;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Ole::OleFlushClipboard;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        CMF_CANRENAME, CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL, CMINVOKECOMMANDINFO,
        CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3,
        ILFindLastID, IShellFolder, SHBindToParent, SHGetDesktopFolder,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, GetCursorPos,
        GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible, MSG, PM_REMOVE,
        PeekMessageW, PostMessageW, RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE,
        WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_POPUP,
    };
    use windows::core::{BOOL, Interface, PCSTR, PCWSTR, PSTR, w};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const HELPER_ENV_GUARD: &str = "FOLDERFOX_SHELL_MENU_HELPER";
    const MAX_OUTCOME_BYTES: u64 = 64 * 1024;

    // Not exported by the windows crate (they alias SEE_MASK_* values).
    const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
    const CMIC_MASK_NOASYNC: u32 = 0x0010_0000;
    const CMIC_MASK_PTINVOKE: u32 = 0x2000_0000;
    const CMIC_MASK_SHIFT_DOWN: u32 = 0x1000_0000;
    const FIRST_ID: u32 = 1;
    const LAST_ID: u32 = 0x7FFF;

    /// Prevents recursive spawning of `--shell-menu` from inside a helper process.
    static IN_HELPER: AtomicBool = AtomicBool::new(false);
    /// Prevents opening two native context menus concurrently from the parent.
    static MENU_OPEN: AtomicBool = AtomicBool::new(false);

    struct MenuOpenGuard;

    impl Drop for MenuOpenGuard {
        fn drop(&mut self) {
            MENU_OPEN.store(false, Ordering::Release);
        }
    }

    thread_local! {
        /// The menu being shown, for forwarding owner-draw/submenu messages.
        static ACTIVE: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
        /// The last invoked menu is kept alive: some handlers run UI after
        /// InvokeCommand returns and expect their object to stay around.
        static LAST: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
    }

    pub fn show(request: Request, reply: Sender<Outcome>) {
        // Guard against recursive spawning inside the helper process.
        if IN_HELPER.load(Ordering::Acquire) || std::env::var_os(HELPER_ENV_GUARD).is_some() {
            let _ = reply.send(Outcome::Failed);
            return;
        }
        if MENU_OPEN.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            let _ = reply.send(Outcome::Dismissed);
            return;
        }
        let app_window = unsafe { app_window() }.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("folderfox-shell-menu-parent".into())
            .spawn(move || {
                let guard = MenuOpenGuard;
                run_parent(request, app_window, reply, guard);
            });
        if spawned.is_err() {
            MENU_OPEN.store(false, Ordering::Release);
        }
    }

    fn run_parent(
        request: Request,
        app_window: isize,
        reply: Sender<Outcome>,
        guard: MenuOpenGuard,
    ) {
        let Ok(payload) = encode_request(&request) else {
            drop(guard);
            let _ = reply.send(Outcome::Failed);
            return;
        };
        let Ok(exe) = std::env::current_exe() else {
            drop(guard);
            let _ = reply.send(Outcome::Failed);
            return;
        };

        let mut cmd = Command::new(exe);
        cmd.arg("--shell-menu");
        if app_window != 0 {
            cmd.arg("--hwnd").arg(app_window.to_string());
        }
        cmd.env(HELPER_ENV_GUARD, "1")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let Ok(mut child) = cmd.spawn() else {
            drop(guard);
            let _ = reply.send(Outcome::Failed);
            return;
        };

        // Allow the child's popup menu to take foreground focus cleanly.
        unsafe {
            let _ = AllowSetForegroundWindow(child.id());
        }

        // Write the JSON request and close stdin so the child sees EOF.
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(payload.as_bytes()).is_err()
                || stdin.write_all(b"\n").is_err()
                || stdin.flush().is_err()
            {
                let _ = child.wait();
                drop(guard);
                let _ = reply.send(Outcome::Failed);
                return;
            }
        } else {
            let _ = child.wait();
            drop(guard);
            let _ = reply.send(Outcome::Failed);
            return;
        }

        // Read the single JSON outcome line from child stdout.
        let mut line = String::new();
        let read_ok = child
            .stdout
            .take()
            .is_some_and(|stdout| BufReader::new(stdout.take(MAX_OUTCOME_BYTES)).read_line(&mut line).is_ok());

        let outcome = if read_ok { decode_outcome(&line) } else { Outcome::Failed };

        // Release the menu-open guard as soon as the menu itself has closed so
        // the user can interact with FolderFox even if an in-process dialog
        // (e.g. Properties) keeps the helper child alive briefly.
        drop(guard);

        if outcome == Outcome::Invoked {
            let _ = reply.send(Outcome::Invoked);
            let _ = child.wait();
            return;
        }

        let exited_ok = child.wait().is_ok_and(|status| status.success());
        let final_outcome = if exited_ok { outcome } else { Outcome::Failed };
        let _ = reply.send(final_outcome);
    }

    pub fn run_helper() -> i32 {
        IN_HELPER.store(true, Ordering::Release);

        let app_window = parse_hwnd_arg();
        let request = match read_bounded(std::io::stdin().lock(), MAX_REQUEST_BYTES)
            .ok()
            .and_then(|raw| decode_request(&raw).ok())
        {
            Some(req) => req,
            None => {
                write_outcome(Outcome::Failed);
                return 1;
            }
        };

        // OLE, not just COM: Copy/Cut/Paste verbs use the OLE clipboard.
        let _ole = crate::winutil::OleGuard::new();
        let host = unsafe { create_host_window() };
        let Some(host) = host else {
            write_outcome(Outcome::Failed);
            return 1;
        };

        let outcome = run_menu(host, &request, app_window);
        write_outcome(outcome);

        if outcome == Outcome::Invoked {
            // Give async shell handlers a brief message pump, flush the OLE
            // clipboard so Copy/Cut survive process exit, and keep alive while
            // any in-process dialog (such as Properties) remains visible.
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(200) {
                pump_pending_messages();
                std::thread::sleep(Duration::from_millis(15));
            }
            unsafe {
                let _ = OleFlushClipboard();
            }
            while has_visible_process_window(host) {
                pump_pending_messages();
                std::thread::sleep(Duration::from_millis(50));
            }
            unsafe {
                let _ = OleFlushClipboard();
            }
        }

        LAST.with(|l| *l.borrow_mut() = None);
        ACTIVE.with(|a| *a.borrow_mut() = None);
        unsafe {
            let _ = DestroyWindow(host);
        }
        0
    }

    fn parse_hwnd_arg() -> isize {
        let mut args = std::env::args_os().skip(2);
        while let Some(arg) = args.next() {
            if arg == "--hwnd"
                && let Some(val) = args.next()
                && let Ok(parsed) = val.to_string_lossy().parse::<isize>()
            {
                return parsed;
            }
        }
        0
    }

    fn write_outcome(outcome: Outcome) {
        if let Ok(json) = encode_outcome(outcome) {
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(json.as_bytes());
            let _ = stdout.write_all(b"\n");
            let _ = stdout.flush();
        }
    }

    fn pump_pending_messages() {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn has_visible_process_window(host: HWND) -> bool {
        struct EnumState {
            pid: u32,
            host: isize,
            found: bool,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
            unsafe {
                let state = &mut *(lp.0 as *mut EnumState);
                if hwnd.0 as isize == state.host {
                    return BOOL(1);
                }
                if !IsWindowVisible(hwnd).as_bool() {
                    return BOOL(1);
                }
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == state.pid {
                    state.found = true;
                    return BOOL(0);
                }
                BOOL(1)
            }
        }

        let mut state = EnumState {
            pid: unsafe { GetCurrentProcessId() },
            host: host.0 as isize,
            found: false,
        };
        unsafe {
            let _ = EnumWindows(Some(enum_proc), LPARAM(&mut state as *mut EnumState as isize));
        }
        state.found
    }

    unsafe fn create_host_window() -> Option<HWND> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let class = WNDCLASSW {
                lpfnWndProc: Some(host_proc),
                hInstance: instance.into(),
                lpszClassName: w!("FolderFoxShellMenuHost"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("FolderFoxShellMenuHost"),
                w!(""),
                WS_POPUP,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()
        }
    }

    /// Our top-level window: the active one, else the foreground window if it
    /// belongs to this process.
    unsafe fn app_window() -> HWND {
        unsafe {
            let active = GetActiveWindow();
            if !active.is_invalid() {
                return active;
            }
            let fg = GetForegroundWindow();
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == GetCurrentProcessId() { fg } else { HWND::default() }
        }
    }

    unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
                // Clone out of the cell: the handler may pump messages.
                let menu = ACTIVE.with(|active| active.borrow().clone());
                let handled = menu.and_then(|menu| {
                    if let Ok(m3) = menu.cast::<IContextMenu3>() {
                        let mut result = LRESULT(0);
                        m3.HandleMenuMsg2(msg, wp, lp, Some(&mut result)).ok()?;
                        // Owner-draw messages must report TRUE when handled.
                        if msg == WM_DRAWITEM || msg == WM_MEASUREITEM {
                            result = LRESULT(1);
                        }
                        return Some(result);
                    }
                    if let Ok(m2) = menu.cast::<IContextMenu2>() {
                        m2.HandleMenuMsg(msg, wp, lp).ok()?;
                        let handled = msg == WM_DRAWITEM || msg == WM_MEASUREITEM;
                        return Some(LRESULT(handled as isize));
                    }
                    None
                });
                if let Some(result) = handled {
                    return result;
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }

    fn parse(path: &std::path::Path) -> windows::core::Result<crate::winutil::OwnedPidl> {
        let raw = crate::fs::shell_pidl(path)
            .map_err(|e| windows::core::Error::new(windows::core::HRESULT(-2147024809), e.to_string()))?;
        unsafe { crate::winutil::OwnedPidl::from_raw(raw) }
            .ok_or_else(|| windows::core::Error::new(windows::core::HRESULT(-2147024882), "null pidl"))
    }

    fn context_menu(
        host: HWND,
        request: &Request,
    ) -> windows::core::Result<(IContextMenu, Vec<crate::winutil::OwnedPidl>)> {
        unsafe {
            if request.items.is_empty() {
                // Folder background: the folder's own view object.
                let pidl = parse(&request.dir)?;
                let desktop = SHGetDesktopFolder()?;
                let folder: IShellFolder = if (*pidl.as_ptr()).mkid.cb == 0 {
                    desktop
                } else {
                    desktop.BindToObject(pidl.as_ptr(), None)?
                };
                let menu: IContextMenu = folder.CreateViewObject(host)?;
                return Ok((menu, vec![pidl]));
            }
            let mut pidls = Vec::with_capacity(request.items.len());
            for item in &request.items {
                pidls.push(parse(item)?);
            }
            let folder: IShellFolder = SHBindToParent(pidls[0].as_ptr(), None)?;
            let children: Vec<*const ITEMIDLIST> =
                pidls.iter().map(|p| ILFindLastID(p.as_ptr()) as *const ITEMIDLIST).collect();
            let menu: IContextMenu = folder.GetUIObjectOf(host, &children, None)?;
            Ok((menu, pidls))
        }
    }

    fn verb(menu: &IContextMenu, offset: u32) -> Option<String> {
        let mut buf = [0u16; 128];
        unsafe {
            menu.GetCommandString(
                offset as usize,
                GCS_VERBW,
                None,
                PSTR(buf.as_mut_ptr() as *mut u8),
                buf.len() as u32,
            )
            .ok()?;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    fn run_menu(host: HWND, request: &Request, app_window: isize) -> Outcome {
        let Ok((menu, _pidls)) = context_menu(host, request) else {
            return Outcome::Failed;
        };
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else { return Outcome::Failed };
            let mut flags = CMF_NORMAL | CMF_EXPLORE;
            if request.extended {
                flags |= CMF_EXTENDEDVERBS;
            }
            if !request.items.is_empty() {
                // Without it handlers leave "Rename" out of item menus.
                flags |= CMF_CANRENAME;
            }
            if menu.QueryContextMenu(hmenu, 0, FIRST_ID, LAST_ID, flags).is_err() {
                let _ = DestroyMenu(hmenu);
                return Outcome::Failed;
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            ACTIVE.with(|a| *a.borrow_mut() = Some(menu.clone()));
            // The owner must be foreground, or the menu won't close when the
            // user clicks elsewhere.
            let _ = SetForegroundWindow(host);
            let cmd = TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, host, None);
            let _ = PostMessageW(Some(host), WM_NULL, WPARAM(0), LPARAM(0));
            ACTIVE.with(|a| *a.borrow_mut() = None);
            let _ = DestroyMenu(hmenu);
            // Give the foreground back unless the user clicked another app.
            if app_window != 0 && GetForegroundWindow() == host {
                let _ = SetForegroundWindow(HWND(app_window as _));
            }

            let cmd = cmd.0 as u32;
            if cmd < FIRST_ID {
                return Outcome::Dismissed;
            }
            let offset = cmd - FIRST_ID;
            if verb(&menu, offset).is_some_and(|v| v.eq_ignore_ascii_case("rename")) {
                return Outcome::Rename;
            }

            let dir = crate::winutil::to_wide(request.dir.as_os_str());
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE
                    | CMIC_MASK_NOASYNC
                    | CMIC_MASK_PTINVOKE
                    | if request.extended { CMIC_MASK_SHIFT_DOWN } else { 0 },
                hwnd: if app_window != 0 { HWND(app_window as _) } else { host },
                // MAKEINTRESOURCE: the command offset passed as a pointer.
                lpVerb: PCSTR(offset as usize as *const u8),
                lpVerbW: PCWSTR(offset as usize as *const u16),
                lpDirectoryW: PCWSTR(dir.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: pt,
                ..Default::default()
            };
            let _ = menu.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO);
            LAST.with(|l| *l.borrow_mut() = Some(menu));
            Outcome::Invoked
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Outcome, Request};
    use futures::channel::oneshot::Sender;

    pub fn show(_: Request, reply: Sender<Outcome>) {
        let _ = reply.send(Outcome::Dismissed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_unicode_and_multiple_items() {
        let req = Request {
            dir: PathBuf::from(r"C:\Users\日本語\Проекты\folder"),
            items: vec![
                PathBuf::from(r"C:\Users\日本語\Проекты\folder\файл 🦊.txt"),
                PathBuf::from(r"C:\Users\日本語\Проекты\folder\café résumé.pdf"),
            ],
            extended: true,
        };
        let encoded = encode_request(&req).expect("encode request");
        assert!(!encoded.contains('\n'), "wire request should be single-line JSON");
        let decoded = decode_request(&format!("{encoded}\n")).expect("decode request");
        assert_eq!(decoded, req);
    }

    #[test]
    fn request_roundtrip_empty_items_background_menu() {
        let req = Request {
            dir: PathBuf::from(r"D:\Work\Empty Folder"),
            items: Vec::new(),
            extended: false,
        };
        let encoded = encode_request(&req).expect("encode request");
        let decoded = decode_request(&encoded).expect("decode request");
        assert_eq!(decoded, req);
    }

    #[test]
    fn outcome_roundtrip_all_variants() {
        for outcome in [Outcome::Dismissed, Outcome::Failed, Outcome::Invoked, Outcome::Rename] {
            let encoded = encode_outcome(outcome).expect("encode outcome");
            assert!(!encoded.contains('\n'), "wire outcome should be single-line JSON");
            assert_eq!(decode_outcome(&format!("{encoded}\n")), outcome);
            assert_eq!(decode_outcome(&encoded), outcome);
        }
    }

    #[test]
    fn decode_outcome_handles_crashed_child_outputs() {
        assert_eq!(decode_outcome(""), Outcome::Failed);
        assert_eq!(decode_outcome("   \r\n  "), Outcome::Failed);
        assert_eq!(decode_outcome("\"Invo"), Outcome::Failed);
        assert_eq!(decode_outcome("{not valid json"), Outcome::Failed);
        assert_eq!(decode_outcome("\"UnknownVariant\""), Outcome::Failed);
        assert_eq!(decode_outcome("null"), Outcome::Failed);
    }

    #[test]
    fn read_bounded_enforces_limit() {
        let ok = read_bounded("hello".as_bytes(), 5).expect("within limit");
        assert_eq!(ok, "hello");
        let err = read_bounded("hello!".as_bytes(), 5).expect_err("over limit");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}
