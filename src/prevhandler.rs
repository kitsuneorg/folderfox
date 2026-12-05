//! Explorer preview handlers (Word, Excel, PowerPoint, Outlook, Visio, PDF
//! readers...) hosted in a child window over the preview pane, on Windows.
//!
//! Handlers live on one dedicated STA thread with its own message loop: COM
//! calls into an out-of-process handler pump messages while they wait, and
//! GPUI's window procedure must not be re-entered from inside an update. The
//! child window belongs to that thread; the UI thread only sends commands.

use std::path::PathBuf;

/// Whether a preview handler is registered for this extension.
pub fn available(ext: &str) -> bool {
    imp::clsid_for(ext).is_some()
}

/// A preview handler shown in a child window; closed when dropped.
pub struct Host {
    id: u64,
    last: std::cell::Cell<Option<Rect>>,
}

/// x, y, width, height in physical pixels of the window's client area.
pub type Rect = (i32, i32, i32, i32);

impl Host {
    /// Starts the handler for `path` with the given colours (0xRRGGBB);
    /// `done` gets an error if the handler could not be started.
    pub fn open(
        window: &gpui_kit::Window,
        path: PathBuf,
        ext: &str,
        colors: (u32, u32),
        done: futures::channel::oneshot::Sender<Result<(), String>>,
    ) -> Option<Host> {
        let id = imp::open(window, path, ext, colors, done)?;
        Some(Host { id, last: Default::default() })
    }

    /// Moves the child window; None hides it.
    pub fn place(&self, rect: Option<Rect>) {
        if self.last.get() != rect {
            self.last.set(rect);
            imp::place(self.id, rect);
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        imp::close(self.id);
    }
}

#[cfg(windows)]
mod imp {
    use super::Rect;
    use crate::i18n::{tr, trf};
use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock, mpsc};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CLSIDFromString, STGM_READ, STGM_SHARE_DENY_NONE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    use windows::Win32::UI::Shell::{
        ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW, IInitializeWithItem, IPreviewHandler,
        IPreviewHandlerVisuals, IShellItem, SHCreateItemFromIDList, SHCreateStreamOnFileEx,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, HWND_TOP,
        IsWindow, MSG, PostMessageW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
        ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
        WS_CLIPSIBLINGS,
    };
    use windows::core::{GUID, Interface, PCWSTR, w};

    /// IID of IPreviewHandler, the shell extension key for preview handlers.
    const PREVIEW_KEY: PCWSTR = w!("{8895b1c6-b41f-4c1c-a562-0d564250836f}");

    enum Cmd {
        Open {
            id: u64,
            parent: isize,
            path: PathBuf,
            clsid: GUID,
            colors: (u32, u32),
            done: futures::channel::oneshot::Sender<Result<(), String>>,
        },
        Place(u64, Option<Rect>),
        Close(u64),
    }

    struct Thread {
        tx: mpsc::Sender<Cmd>,
        msg_hwnd: isize,
    }

    static THREAD: OnceLock<Mutex<Option<Thread>>> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(1);

    pub fn clsid_for(ext: &str) -> Option<GUID> {
        let dotted: Vec<u16> = format!(".{ext}").encode_utf16().chain(Some(0)).collect();
        let mut buf = [0u16; 64];
        let mut len = buf.len() as u32;
        unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_DEFAULTTOSTAR,
                ASSOCSTR_SHELLEXTENSION,
                PCWSTR(dotted.as_ptr()),
                PREVIEW_KEY,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
            .ok()
            .ok()?;
            CLSIDFromString(PCWSTR(buf.as_ptr())).ok()
        }
    }

    fn send(cmd: Cmd) -> bool {
        let lock = THREAD.get_or_init(|| Mutex::new(spawn()));
        let Ok(guard) = lock.lock() else { return false };
        let Some(t) = guard.as_ref() else { return false };
        if t.tx.send(cmd).is_err() {
            return false;
        }
        unsafe { PostMessageW(Some(HWND(t.msg_hwnd as _)), WM_APP, WPARAM(0), LPARAM(0)).is_ok() }
    }

    pub fn open(
        window: &gpui_kit::Window,
        path: PathBuf,
        ext: &str,
        colors: (u32, u32),
        done: futures::channel::oneshot::Sender<Result<(), String>>,
    ) -> Option<u64> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let clsid = clsid_for(ext)?;
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        send(Cmd::Open { id, parent: handle.hwnd.get(), path, clsid, colors, done }).then_some(id)
    }

    pub fn place(id: u64, rect: Option<Rect>) {
        send(Cmd::Place(id, rect));
    }

    pub fn close(id: u64) {
        send(Cmd::Close(id));
    }

    fn spawn() -> Option<Thread> {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (hwnd_tx, hwnd_rx) = mpsc::channel::<isize>();
        std::thread::Builder::new()
            .name("folderfox-prevhost".into())
            .spawn(move || {
                let _com = crate::winutil::ComGuard::sta();
                let class = w!("FolderFoxPreviewHost");
                let msg_hwnd = unsafe {
                    let inst = GetModuleHandleW(None).unwrap_or_default();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(wndproc),
                        hInstance: inst.into(),
                        lpszClassName: class,
                        ..Default::default()
                    };
                    RegisterClassW(&wc);
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class,
                        w!(""),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        Some(inst.into()),
                        None,
                    )
                    .ok()
                };
                let Some(msg_hwnd) = msg_hwnd else {
                    let _ = hwnd_tx.send(0);
                    return;
                };
                let _ = hwnd_tx.send(msg_hwnd.0 as isize);
                run(rx, msg_hwnd, class);
                unsafe {
                    let _ = DestroyWindow(msg_hwnd);
                }
            })
            .ok()?;
        let msg_hwnd = hwnd_rx.recv().ok().filter(|&h| h != 0)?;
        Some(Thread { tx, msg_hwnd })
    }

    /// The handler being shown and its child window.
    struct Shown {
        id: u64,
        child: HWND,
        handler: Option<IPreviewHandler>,
    }

    impl Drop for Shown {
        fn drop(&mut self) {
            unsafe {
                if let Some(h) = self.handler.take() {
                    let _ = h.Unload();
                }
                let _ = DestroyWindow(self.child);
            }
        }
    }

    thread_local! {
        static WAKE_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> windows::Win32::Foundation::LRESULT {
        if msg == WM_APP {
            WAKE_SEEN.with(|w| w.set(true));
            return windows::Win32::Foundation::LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    fn drain(rx: &mpsc::Receiver<Cmd>, shown: &mut Option<Shown>, class: PCWSTR) {
        loop {
            WAKE_SEEN.with(|w| w.set(false));
            let batch: Vec<Cmd> = rx.try_iter().collect();
            if batch.is_empty() {
                break;
            }
            // Arrowing through files queues an open and a close per file;
            // only the last open still wanted is worth starting.
            let last_open = batch.iter().rposition(|c| matches!(c, Cmd::Open { .. }));
            let closed: Vec<u64> =
                batch.iter().filter_map(|c| if let Cmd::Close(id) = c { Some(*id) } else { None }).collect();
            for (i, cmd) in batch.into_iter().enumerate() {
                let skip = match &cmd {
                    Cmd::Open { id, .. } => Some(i) != last_open || closed.contains(id),
                    _ => false,
                };
                if !skip {
                    handle(cmd, shown, class);
                }
            }
            // If COM pumped messages during `handle()`, loop again so queued Place/Close run immediately.
            if !WAKE_SEEN.with(|w| w.get()) {
                break;
            }
        }
    }

    fn run(rx: mpsc::Receiver<Cmd>, msg_hwnd: HWND, class: PCWSTR) {
        let mut shown: Option<Shown> = None;
        let mut msg = MSG::default();
        loop {
            let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if got.0 <= 0 {
                break;
            }
            if msg.hwnd == msg_hwnd && msg.message == WM_APP {
                drain(&rx, &mut shown, class);
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if WAKE_SEEN.with(|w| w.get()) {
                drain(&rx, &mut shown, class);
            }
        }
    }

    fn handle(cmd: Cmd, shown: &mut Option<Shown>, class: PCWSTR) {
        match cmd {
            Cmd::Open { id, parent, path, clsid, colors, done } => {
                *shown = None;
                let parent_hwnd = HWND(parent as *mut _);
                if !unsafe { IsWindow(Some(parent_hwnd)).as_bool() } {
                    let _ = done.send(Err(tr("Не удалось создать окно предпросмотра").into()));
                    return;
                }
                let child = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class,
                        w!(""),
                        WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                        0,
                        0,
                        1,
                        1,
                        Some(parent_hwnd),
                        None,
                        None,
                        None,
                    )
                };
                let Ok(child) = child else {
                    let _ = done.send(Err(tr("Не удалось создать окно предпросмотра").into()));
                    return;
                };
                let mut s = Shown { id, child, handler: None };
                match start(&path, clsid, child, colors) {
                    Ok(handler) => {
                        s.handler = Some(handler);
                        *shown = Some(s);
                        let _ = done.send(Ok(()));
                    }
                    Err(e) => {
                        drop(s);
                        let _ = done.send(Err(e));
                    }
                }
            }
            Cmd::Place(id, rect) => {
                let Some(s) = shown.as_ref().filter(|s| s.id == id) else { return };
                unsafe {
                    match rect {
                        Some((x, y, w, h)) if w > 0 && h > 0 => {
                            let _ = SetWindowPos(s.child, Some(HWND_TOP), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                            if let Some(handler) = &s.handler {
                                let _ = handler.SetRect(&RECT { left: 0, top: 0, right: w, bottom: h });
                            }
                        }
                        _ => {
                            let _ = ShowWindow(s.child, SW_HIDE);
                        }
                    }
                }
            }
            Cmd::Close(id) => {
                if shown.as_ref().is_some_and(|s| s.id == id) {
                    *shown = None;
                }
            }
        }
    }

    /// Creates, initializes and starts the handler inside `child`.
    fn start(path: &std::path::Path, clsid: GUID, child: HWND, colors: (u32, u32)) -> Result<IPreviewHandler, String> {
        use windows::Win32::System::Com::CoCreateInstance;
        let failed = |e: windows::core::Error| trf("Обработчик предпросмотра не запустился: {}", &[&e.message()]);
        unsafe {
            // Most handlers run out of process (prevhost.exe); some only in-process.
            let handler: IPreviewHandler = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)
                .or_else(|_| CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER))
                .map_err(failed)?;
            let wide: Vec<u16> = crate::winutil::to_wide(path.as_os_str());
            let mode = STGM_READ.0 | STGM_SHARE_DENY_NONE.0;
            // Try stream first (recommended by Microsoft: avoids file locks), then file, then item.
            let mut init: Option<windows::core::Result<()>> = None;
            if let Ok(i) = handler.cast::<IInitializeWithStream>()
                && let Ok(stream) = SHCreateStreamOnFileEx(PCWSTR(wide.as_ptr()), mode, 0, false, None)
            {
                init = Some(i.Initialize(&stream, mode));
            }
            if !init.as_ref().is_some_and(|r| r.is_ok())
                && let Ok(i) = handler.cast::<IInitializeWithFile>()
            {
                let res = i.Initialize(PCWSTR(wide.as_ptr()), mode);
                if res.is_ok() || init.is_none() {
                    init = Some(res);
                }
            }
            if !init.as_ref().is_some_and(|r| r.is_ok())
                && let Ok(i) = handler.cast::<IInitializeWithItem>()
            {
                let raw_pidl = crate::fs::shell_pidl(path).map_err(|e| e.to_string())?;
                let pidl = crate::winutil::OwnedPidl::from_raw(raw_pidl).ok_or_else(|| "null pidl".to_string())?;
                let item: IShellItem = SHCreateItemFromIDList(pidl.as_const()).map_err(failed)?;
                let res = i.Initialize(&item, mode);
                if res.is_ok() || init.is_none() {
                    init = Some(res);
                }
            }
            match init {
                Some(r) => r.map_err(failed)?,
                None => return Err(tr("Обработчик предпросмотра не поддерживает файлы").into()),
            }
            if let Ok(v) = handler.cast::<IPreviewHandlerVisuals>() {
                let bgr = |rgb: u32| COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF));
                let _ = v.SetBackgroundColor(bgr(colors.0));
                let _ = v.SetTextColor(bgr(colors.1));
            }
            let shown = handler
                .SetWindow(child, &RECT { left: 0, top: 0, right: 1, bottom: 1 })
                .and_then(|_| handler.DoPreview());
            if let Err(e) = shown {
                // Initialized handlers hold the file (and prevhost.exe) until unloaded.
                let _ = handler.Unload();
                return Err(failed(e));
            }
            Ok(handler)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Rect;
use std::path::PathBuf;

    pub fn clsid_for(_: &str) -> Option<()> {
        None
    }

    pub fn open(
        _: &gpui_kit::Window,
        _: PathBuf,
        _: &str,
        _: (u32, u32),
        _: futures::channel::oneshot::Sender<Result<(), String>>,
    ) -> Option<u64> {
        None
    }

    pub fn place(_: u64, _: Option<Rect>) {}

    pub fn close(_: u64) {}
}
