//! Optional interceptor for File Explorer (`CabinetWClass`) windows launched
//! directly via `explorer.exe /select,<file>` by download managers (IDM, etc.).
//!
//! Uses an out-of-context `SetWinEventHook(EVENT_OBJECT_SHOW)` (no DLL
//! injection), queries `IShellWindows` for the window's folder and selection,
//! closes the Explorer window, and notifies FolderFox to open the same location.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Shell::{
    IFolderView2, IPersistFolder2, IShellBrowser, IShellItem, IShellWindows, IWebBrowserApp,
    SHGetNameFromIDList, SIGDN_FILESYSPATH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_SHOW, GA_ROOT, GetAncestor, GetClassNameW, GetMessageW,
    KillTimer, MSG, OBJID_WINDOW, PostMessageW, SetTimer, TranslateMessage, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WM_TIMER,
};
use windows::core::{GUID, Interface as _};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaughtExplorer {
    pub folder: PathBuf,
    pub selected: Option<PathBuf>,
}

type CatchHandler = Box<dyn Fn(CaughtExplorer) + Send>;

static ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static QUIET_UNTIL: AtomicU64 = AtomicU64::new(0);
static HANDLER: Mutex<Option<CatchHandler>> = Mutex::new(None);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Ignores newly opened Explorer windows for `d` (used when FolderFox intentionally
/// opens Explorer via "Open in Explorer").
pub fn quiet_for(d: Duration) {
    QUIET_UNTIL.store(now_ms() + d.as_millis() as u64, Ordering::Relaxed);
}

pub fn set_enabled(on: bool, on_caught: impl Fn(CaughtExplorer) + Send + 'static) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        return;
    }
    if let Ok(mut h) = HANDLER.lock() {
        *h = Some(Box::new(on_caught));
    }
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("folderfox-explorer-catch".into())
        .spawn(run_loop);
}

thread_local! {
    static SEEN: std::cell::RefCell<HashSet<isize>> = std::cell::RefCell::new(HashSet::new());
    static WAITING: std::cell::RefCell<Vec<(isize, Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
}

unsafe extern "system" fn on_show(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() || !ON.load(Ordering::Relaxed) {
        return;
    }
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd || class_name(hwnd) != "CabinetWClass" {
        return;
    }
    let key = hwnd.0 as isize;
    if !SEEN.with(|s| s.borrow_mut().insert(key)) || now_ms() < QUIET_UNTIL.load(Ordering::Relaxed) {
        return;
    }
    WAITING.with(|w| w.borrow_mut().push((key, Instant::now())));
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn run_loop() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_show),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if hook.is_invalid() {
            return;
        }
        let timer = SetTimer(None, 0, 200, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                poll_waiting();
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(None, timer);
    }
}

fn poll_waiting() {
    let due: Vec<(isize, Instant)> = WAITING.with(|w| {
        w.borrow()
            .iter()
            .copied()
            .filter(|(_, t)| t.elapsed() >= Duration::from_millis(550))
            .collect()
    });
    for (key, first) in due {
        if !ON.load(Ordering::Relaxed) {
            WAITING.with(|w| w.borrow_mut().clear());
            return;
        }
        let done = match read_explorer_place(key) {
            Some(caught) => {
                let _ = unsafe { PostMessageW(Some(HWND(key as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                if let Ok(h) = HANDLER.lock()
                    && let Some(f) = h.as_ref()
                {
                    f(caught);
                }
                true
            }
            None => first.elapsed() >= Duration::from_secs(4),
        };
        if done {
            WAITING.with(|w| w.borrow_mut().retain(|(k, _)| *k != key));
        }
    }
}

fn read_explorer_place(target_hwnd: isize) -> Option<CaughtExplorer> {
    const SID_STOPLEVELBROWSER: GUID = GUID::from_u128(0x4c96be40_915c_11cf_99d3_00aa004ae837);
    unsafe {
        let list: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let count = list.Count().ok()?;
        for i in 0..count {
            let v = VARIANT::from(i);
            let Ok(disp) = list.Item(&v) else { continue };
            let Ok(wb) = disp.cast::<IWebBrowserApp>() else { continue };
            let Ok(hwnd) = wb.HWND() else { continue };
            if hwnd.0 != target_hwnd {
                continue;
            }
            let Ok(sp) = wb.cast::<IServiceProvider>() else { continue };
            let Ok(browser) = sp.QueryService::<IShellBrowser>(&SID_STOPLEVELBROWSER) else { continue };
            let Ok(view) = browser.QueryActiveShellView() else { continue };
            let Ok(fv) = view.cast::<IFolderView2>() else { continue };
            let Ok(pf) = fv.GetFolder::<IPersistFolder2>() else { continue };
            let Ok(pidl) = pf.GetCurFolder() else { continue };
            let folder = SHGetNameFromIDList(pidl, SIGDN_FILESYSPATH).ok().and_then(|pw| {
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const _));
                s.map(PathBuf::from)
            });
            CoTaskMemFree(Some(pidl as *const _));
            let folder = folder.filter(|p| p.is_dir())?;
            let selected = fv
                .GetFocusedItem()
                .ok()
                .and_then(|idx| fv.GetItem::<IShellItem>(idx).ok())
                .and_then(|item| {
                    let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                    let s = pw.to_string().ok();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s.map(PathBuf::from)
                });
            return Some(CaughtExplorer { folder, selected });
        }
    }
    None
}
