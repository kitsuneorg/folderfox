//! One persistent Single-Threaded Apartment ("shell thread") with a real Win32
//! message pump and a hidden owner window.
//!
//! Shell COM objects (context menus, `IPropertyStore`, `IExplorerCommand`,
//! property sheets, Recycle Bin, Jump Lists) require an STA that pumps messages.
//! Running them here keeps modal loops and slow shell extensions completely off
//! GPUI's UI thread.
//!
//! Supports split wait vs execution timeouts (`call_timed`) so a job waiting
//! behind a context menu isn't charged for queue wait time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG,
    PostMessageW, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WNDCLASSW, WS_POPUP,
};
use windows::core::w;

const WM_RUN_JOB: u32 = WM_APP + 17;

type JobFn = Box<dyn FnOnce(HWND) + Send + 'static>;

struct ThreadHandle {
    hwnd: isize,
}

static STA: OnceLock<ThreadHandle> = OnceLock::new();

fn ensure_thread() -> Option<HWND> {
    let h = STA.get_or_init(start_thread);
    (h.hwnd != 0).then_some(HWND(h.hwnd as *mut _))
}

fn start_thread() -> ThreadHandle {
    let (tx, rx) = mpsc::channel::<isize>();
    let spawned = std::thread::Builder::new()
        .name("folderfox-shell-sta".into())
        .spawn(move || unsafe {
            let ole_ok = OleInitialize(None).is_ok();
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class = w!("FolderFoxSharedStaHost");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WS_POPUP,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            );
            let Ok(hwnd) = hwnd else {
                let _ = tx.send(0);
                if ole_ok {
                    OleUninitialize();
                }
                return;
            };
            let _ = tx.send(hwnd.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if ole_ok {
                OleUninitialize();
            }
        });
    if spawned.is_err() {
        return ThreadHandle { hwnd: 0 };
    }
    ThreadHandle { hwnd: rx.recv().unwrap_or(0) }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_RUN_JOB && lp.0 != 0 {
        let job = unsafe { Box::from_raw(lp.0 as *mut JobFn) };
        job(hwnd);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StaError {
    Unavailable,
    WaitTimeout,
    ExecTimeout,
}

/// Runs `f` on the shared STA thread and waits for its result.
pub fn call<R: Send + 'static>(
    wait_limit: Duration,
    exec_limit: Duration,
    f: impl FnOnce(HWND) -> R + Send + 'static,
) -> Result<R, StaError> {
    let hwnd = ensure_thread().ok_or(StaError::Unavailable)?;
    let (start_tx, start_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<R>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancelled.clone();

    let job: JobFn = Box::new(move |owner| {
        if cancel_flag.load(Ordering::Relaxed) {
            return;
        }
        let _ = start_tx.send(());
        let res = f(owner);
        let _ = done_tx.send(res);
    });
    let ptr = Box::into_raw(Box::new(job));
    let posted = unsafe { PostMessageW(Some(hwnd), WM_RUN_JOB, WPARAM(0), LPARAM(ptr as isize)) };
    if posted.is_err() {
        let _ = unsafe { Box::from_raw(ptr) };
        return Err(StaError::Unavailable);
    }

    if start_rx.recv_timeout(wait_limit).is_err() {
        cancelled.store(true, Ordering::Relaxed);
        return Err(StaError::WaitTimeout);
    }
    done_rx.recv_timeout(exec_limit).map_err(|_| StaError::ExecTimeout)
}

/// Fire-and-forget job posted to the shared STA thread.
pub fn post(f: impl FnOnce(HWND) + Send + 'static) -> bool {
    let Some(hwnd) = ensure_thread() else {
        return false;
    };
    let job: JobFn = Box::new(f);
    let ptr = Box::into_raw(Box::new(job));
    let posted = unsafe { PostMessageW(Some(hwnd), WM_RUN_JOB, WPARAM(0), LPARAM(ptr as isize)) };
    if posted.is_err() {
        let _ = unsafe { Box::from_raw(ptr) };
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sta_executes_closure_and_returns_value() {
        let v = call(Duration::from_secs(2), Duration::from_secs(2), |_hwnd| 42u32).unwrap();
        assert_eq!(v, 42);
    }
}
