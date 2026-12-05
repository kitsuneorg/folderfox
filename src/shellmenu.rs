//! The Explorer context menu (IContextMenu) for files or a folder background.
//!
//! Menus run on one persistent STA thread that owns a hidden host window and
//! pumps messages. That keeps the shell's modal menu loop and any handler UI
//! away from GPUI's own message handling, and lets submenus such as "Send to"
//! and "Open with" fill in through `IContextMenu3::HandleMenuMsg2`.

use std::path::PathBuf;

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Outcome {
    /// Closed without choosing anything.
    Dismissed,
    /// Could not build or show the shell menu (e.g. archive/virtual path).
    Failed,
    /// The shell ran the command.
    Invoked,
    /// "Rename" was chosen; the app shows its own rename UI.
    Rename,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub struct Request {
    /// The folder the items live in (or the folder whose background menu to show).
    pub dir: PathBuf,
    /// Full paths of the items (all inside `dir`); empty for the background menu.
    pub items: Vec<PathBuf>,
    /// Show extended verbs (Shift held).
    pub extended: bool,
}

/// Shows the menu at the mouse position. The future resolves when the menu
/// closes (the chosen command may still be running).
pub fn show(request: Request) -> futures::channel::oneshot::Receiver<Outcome> {
    let (tx, rx) = futures::channel::oneshot::channel();
    imp::show(request, tx);
    rx
}

#[cfg(windows)]
mod imp {
    use super::{Outcome, Request};
    use futures::channel::oneshot::Sender;
    use std::cell::{Cell, RefCell};
    use std::sync::OnceLock;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        CMF_CANRENAME, CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL,
        CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2,
        IContextMenu3, ILFindLastID, IShellFolder, SHBindToParent, SHGetDesktopFolder,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, MSG, PostMessageW, RegisterClassW,
        SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
        TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM,
        WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_POPUP,
    };
    use windows::core::{Interface, PCSTR, PCWSTR, PSTR, w};

    const WM_SHOW_MENU: u32 = WM_APP + 1;
    // Not exported by the windows crate (they alias SEE_MASK_* values).
    const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
    const CMIC_MASK_PTINVOKE: u32 = 0x2000_0000;
    const CMIC_MASK_SHIFT_DOWN: u32 = 0x1000_0000;
    const FIRST_ID: u32 = 1;
    const LAST_ID: u32 = 0x7FFF;

    struct Job {
        request: Request,
        reply: Sender<Outcome>,
        /// The app window to give the foreground back to.
        app_window: isize,
    }

    thread_local! {
        /// The menu being shown, for forwarding owner-draw/submenu messages.
        static ACTIVE: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
        /// The last invoked menu is kept alive: some handlers run UI after
        /// InvokeCommand returns and expect their object to stay around.
        static LAST: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
        /// A menu or its command is running; the nested message loop must not
        /// start a second one.
        static BUSY: Cell<bool> = const { Cell::new(false) };
    }

    /// Host window of the menu thread as isize (HWND is not Send); 0 = failed.
    static HOST: OnceLock<isize> = OnceLock::new();

    pub fn show(request: Request, reply: Sender<Outcome>) {
        let app_window = unsafe { app_window() }.0 as isize;
        let host = *HOST.get_or_init(start_thread);
        if host == 0 {
            let _ = reply.send(Outcome::Dismissed);
            return;
        }
        let job = Box::into_raw(Box::new(Job { request, reply, app_window }));
        let posted = unsafe {
            PostMessageW(Some(HWND(host as _)), WM_SHOW_MENU, WPARAM(0), LPARAM(job as isize))
        };
        if posted.is_err() {
            // Take the job back so the reply is sent and nothing leaks.
            let job = unsafe { Box::from_raw(job) };
            let _ = job.reply.send(Outcome::Dismissed);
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

    /// Starts the menu thread and returns its host window (0 on failure).
    fn start_thread() -> isize {
        let (tx, rx) = mpsc::channel::<isize>();
        let spawned = std::thread::Builder::new().name("folderfox-shell-menu".into()).spawn(move || {
            // OLE, not just COM: Copy/Cut/Paste verbs use the OLE clipboard.
            let _ole = crate::winutil::OleGuard::new();
            unsafe {
                let instance = GetModuleHandleW(None).unwrap_or_default();
                let class = WNDCLASSW {
                    lpfnWndProc: Some(host_proc),
                    hInstance: instance.into(),
                    lpszClassName: w!("FolderFoxShellMenuHost"),
                    ..Default::default()
                };
                RegisterClassW(&class);
                let host = CreateWindowExW(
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
                );
                let Ok(host) = host else {
                    let _ = tx.send(0);
                    return;
                };
                let _ = tx.send(host.0 as isize);
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        if spawned.is_err() {
            return 0;
        }
        rx.recv().unwrap_or(0)
    }

    unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if msg == WM_SHOW_MENU {
                let job = Box::from_raw(lp.0 as *mut Job);
                if BUSY.get() {
                    let _ = job.reply.send(Outcome::Dismissed);
                    return LRESULT(0);
                }
                BUSY.set(true);
                let outcome = run_menu(hwnd, &job.request, job.app_window);
                BUSY.set(false);
                let _ = job.reply.send(outcome);
                return LRESULT(0);
            }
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

    fn context_menu(host: HWND, request: &Request) -> windows::core::Result<(IContextMenu, Vec<crate::winutil::OwnedPidl>)> {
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
