//! "Safely Remove Hardware" support (`RegisterDeviceNotificationW` + `DBT_DEVICEQUERYREMOVE`).
//!
//! Keeps one notification handle per non-system removable/fixed drive on a
//! dedicated hidden window thread. When Windows asks to eject a volume, we
//! immediately release our volume handle and invoke the app callback so folder
//! watchers and previews let go of the drive cleanly.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    BROADCAST_QUERY_DENY, CreateWindowExW, DBT_DEVICEARRIVAL, DBT_DEVICEQUERYREMOVE,
    DBT_DEVICEQUERYREMOVEFAILED, DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_HANDLE,
    DEV_BROADCAST_HANDLE, DEV_BROADCAST_HDR, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW,
    DispatchMessageW, GetMessageW, HDEVNOTIFY, MSG, RegisterClassW, RegisterDeviceNotificationW,
    SetTimer, TranslateMessage, UnregisterDeviceNotification, WM_DEVICECHANGE, WM_TIMER, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::wide::wide;

type OnQueryRemove = Box<dyn Fn(char, mpsc::Sender<bool>) + Send>;
type OnArrival = Box<dyn Fn(char) + Send>;

struct Reg {
    handle: isize,
    notify: isize,
}

#[derive(Default)]
struct State {
    regs: HashMap<char, Reg>,
    released: HashMap<char, Instant>,
    refused: HashSet<char>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static CALLBACK: OnceLock<Mutex<Option<OnQueryRemove>>> = OnceLock::new();
static ARRIVAL_CALLBACK: OnceLock<Mutex<Option<OnArrival>>> = OnceLock::new();

/// Registers a callback invoked whenever a non-system volume is newly attached
/// or recovers after a cancelled removal query.
pub fn set_on_arrival(on_arrival: impl Fn(char) + Send + 'static) {
    let cb = ARRIVAL_CALLBACK.get_or_init(|| Mutex::new(None));
    *cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_arrival));
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

/// Starts listening for volume removal queries (idempotent).
/// The callback must send `true` only once all live handles/watchers on the drive
/// were released cleanly, or `false` to deny the removal query.
pub fn start(on_query_remove: impl Fn(char, mpsc::Sender<bool>) + Send + 'static) {
    let cb = CALLBACK.get_or_init(|| Mutex::new(None));
    {
        let mut g = cb.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            return;
        }
        *g = Some(Box::new(on_query_remove));
    }
    let _ = std::thread::Builder::new().name("folderfox-usb-removal".into()).spawn(move || unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("FolderFoxDeviceRemoval");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!(""),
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
        sync_volumes(hwnd);
        SetTimer(Some(hwnd), 1, 4000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

fn system_drive() -> char {
    std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.chars().next())
        .unwrap_or('C')
        .to_ascii_uppercase()
}

fn sync_volumes(hwnd: HWND) {
    let mask = unsafe { GetLogicalDrives() };
    let sys = system_drive();
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.released
        .retain(|l, t| t.elapsed() < Duration::from_secs(20) && mask & (1 << (*l as u8 - b'A')) != 0);
    st.refused.retain(|l| mask & (1 << (*l as u8 - b'A')) != 0);
    let gone: Vec<char> = st
        .regs
        .keys()
        .copied()
        .filter(|l| mask & (1 << (*l as u8 - b'A')) == 0)
        .collect();
    for l in gone {
        if let Some(r) = st.regs.remove(&l) {
            unregister(r);
        }
    }
    for i in 0..26u8 {
        let l = (b'A' + i) as char;
        if mask & (1 << i) == 0
            || l == sys
            || st.regs.contains_key(&l)
            || st.released.contains_key(&l)
            || st.refused.contains(&l)
        {
            continue;
        }
        match register_drive(hwnd, l) {
            Ok(Some(r)) => {
                st.regs.insert(l, r);
                if let Some(cb) = ARRIVAL_CALLBACK.get()
                    && let Some(f) = cb.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                {
                    f(l);
                }
            }
            Ok(None) => {}
            Err(()) => {
                st.refused.insert(l);
            }
        }
    }
}

fn register_drive(hwnd: HWND, letter: char) -> Result<Option<Reg>, ()> {
    let root = format!("{letter}:\\");
    let rw = wide(&root);
    // 2 = DRIVE_REMOVABLE, 3 = DRIVE_FIXED (USB SSDs report fixed), 5 = DRIVE_CDROM
    let dtype = unsafe { GetDriveTypeW(PCWSTR(rw.as_ptr())) };
    if !matches!(dtype, 2 | 3 | 5) {
        return Ok(None);
    }
    let handle = unsafe {
        CreateFileW(
            PCWSTR(rw.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(handle) = handle else { return Ok(None) };
    let mut filter = DEV_BROADCAST_HANDLE {
        dbch_size: std::mem::size_of::<DEV_BROADCAST_HANDLE>() as u32,
        dbch_devicetype: DBT_DEVTYP_HANDLE.0,
        dbch_handle: handle,
        ..Default::default()
    };
    let notify = unsafe {
        RegisterDeviceNotificationW(
            HANDLE(hwnd.0),
            &mut filter as *mut _ as *mut _,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    match notify {
        Ok(n) if !n.is_invalid() => Ok(Some(Reg {
            handle: handle.0 as isize,
            notify: n.0 as isize,
        })),
        _ => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            Err(())
        }
    }
}

fn unregister(reg: Reg) {
    unsafe {
        let _ = UnregisterDeviceNotification(HDEVNOTIFY(reg.notify as *mut _));
        let _ = CloseHandle(HANDLE(reg.handle as *mut _));
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        sync_volumes(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DEVICECHANGE {
        let ev = wp.0 as u32;
        if ev == DBT_DEVICEQUERYREMOVE && lp.0 != 0 {
            let hdr = unsafe { &*(lp.0 as *const DEV_BROADCAST_HDR) };
            if hdr.dbch_devicetype == DBT_DEVTYP_HANDLE {
                let bh = unsafe { &*(lp.0 as *const DEV_BROADCAST_HANDLE) };
                let h_val = bh.dbch_handle.0 as isize;
                let letter = {
                    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
                    let found = st.regs.iter().find(|(_, r)| r.handle == h_val).map(|(l, _)| *l);
                    if let Some(l) = found {
                        if let Some(r) = st.regs.remove(&l) {
                            unregister(r);
                        }
                        st.released.insert(l, Instant::now());
                    }
                    found
                };
                if let Some(l) = letter {
                    let (tx, rx) = mpsc::channel();
                    let allowed = if let Some(cb) = CALLBACK.get()
                        && let Some(f) = cb.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        f(l, tx);
                        matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(true))
                    } else {
                        true
                    };
                    if !allowed {
                        state().lock().unwrap_or_else(|e| e.into_inner()).released.remove(&l);
                        return LRESULT(BROADCAST_QUERY_DENY as isize);
                    }
                }
                return LRESULT(1); // TRUE: allow removal
            }
        } else if matches!(
            ev,
            DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE | DBT_DEVICEQUERYREMOVEFAILED
        ) {
            sync_volumes(hwnd);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}
