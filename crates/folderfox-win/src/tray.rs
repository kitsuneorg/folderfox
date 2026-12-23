//! System tray icon (`Shell_NotifyIconW`) for background fast-start mode.
//!
//! Runs on its own dedicated message-loop thread. Left-click opens a new FolderFox
//! window instantly; right-click shows Open / Exit menu.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MF_STRING, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
};

static TASKBAR_CREATED_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
use windows::core::{HSTRING, PCWSTR, w};

const WM_TRAY: u32 = WM_APP + 42;
const WM_TRAY_STOP: u32 = WM_APP + 43;
const CMD_OPEN: u32 = 1;
const CMD_EXIT: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    OpenWindow,
    QuitApp,
}

type TrayHandler = Box<dyn Fn(TrayEvent) + Send>;
type ShownHandler = Box<dyn Fn(bool) + Send>;

static TRAY_HWND: OnceLock<Mutex<isize>> = OnceLock::new();
static HANDLER: OnceLock<Mutex<Option<TrayHandler>>> = OnceLock::new();
static SHOWN: Mutex<Option<ShownHandler>> = Mutex::new(None);

/// "Open", "Quit" in the language of the program.
static LABELS: OnceLock<Mutex<[String; 2]>> = OnceLock::new();

/// Names the items of the icon's menu: open a window, quit.
pub fn set_labels(open: &str, quit: &str) {
    let cell = LABELS.get_or_init(Default::default);
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = [open.to_string(), quit.to_string()];
}

/// Shows the FolderFox tray icon (idempotent). `on_shown` runs with `true`
/// when the taskbar accepts the icon (and `false` if adding or re-adding it
/// after an Explorer restart fails).
pub fn start(on_event: impl Fn(TrayEvent) + Send + 'static, on_shown: impl Fn(bool) + Send + 'static) {
    *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_shown));
    let h_cell = HANDLER.get_or_init(|| Mutex::new(None));
    *h_cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_event));

    let hwnd_cell = TRAY_HWND.get_or_init(|| Mutex::new(0));
    if *hwnd_cell.lock().unwrap_or_else(|e| e.into_inner()) != 0 {
        return;
    }

    let _ = std::thread::Builder::new().name("folderfox-tray".into()).spawn(move || unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("FolderFoxTrayWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("FolderFox"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return;
        };
        *hwnd_cell.lock().unwrap_or_else(|e| e.into_inner()) = hwnd.0 as isize;

        TASKBAR_CREATED_MSG.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            std::sync::atomic::Ordering::Relaxed,
        );
        let nid = build_tray_nid(hwnd, hinst);
        add_icon(&nid);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let _ = DestroyWindow(hwnd);
        *hwnd_cell.lock().unwrap_or_else(|e| e.into_inner()) = 0;
    });
}

/// Removes the tray icon and stops its message thread.
pub fn stop() {
    if let Some(cell) = TRAY_HWND.get() {
        let h = *cell.lock().unwrap_or_else(|e| e.into_inner());
        if h != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_TRAY_STOP, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn emit(ev: TrayEvent) {
    if let Some(cell) = HANDLER.get()
        && let Some(f) = cell.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
    {
        f(ev);
    }
}

/// Adds the icon and reports whether the taskbar accepted it.
unsafe fn add_icon(nid: &NOTIFYICONDATAW) {
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, nid) }.as_bool();
    if let Some(f) = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        f(ok);
    }
}

unsafe fn build_tray_nid(hwnd: HWND, hinst: windows::Win32::Foundation::HMODULE) -> NOTIFYICONDATAW {
    // build.rs embeds the app icon at resource ID 1 (`MAKEINTRESOURCEW(1)`).
    let icon = unsafe {
        LoadIconW(Some(hinst.into()), PCWSTR(1usize as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    };
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tip = "FolderFox";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
        *dst = src;
    }
    nid
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tb_msg = TASKBAR_CREATED_MSG.load(std::sync::atomic::Ordering::Relaxed);
    if tb_msg != 0 && msg == tb_msg {
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let nid = build_tray_nid(hwnd, hinst);
            add_icon(&nid);
        }
        return LRESULT(0);
    }
    if msg == WM_TRAY_STOP {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    if msg == WM_TRAY {
        let ev = lp.0 as u32;
        if ev == WM_LBUTTONUP {
            emit(TrayEvent::OpenWindow);
            return LRESULT(0);
        }
        if ev == WM_RBUTTONUP {
            unsafe {
                let Ok(menu) = CreatePopupMenu() else { return LRESULT(0) };
                let [open, quit] = LABELS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).clone();
                let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN as usize, &HSTRING::from(open));
                let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT as usize, &HSTRING::from(quit));
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                    pt.x,
                    pt.y,
                    Some(0),
                    hwnd,
                    None,
                );
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                let _ = DestroyMenu(menu);
                if cmd.0 as u32 == CMD_OPEN {
                    emit(TrayEvent::OpenWindow);
                } else if cmd.0 as u32 == CMD_EXIT {
                    emit(TrayEvent::QuitApp);
                }
            }
            return LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}
