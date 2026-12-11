//! "Open the folder and select this file" (`SHOpenFolderAndSelectItems`) while
//! FolderFox is the default file manager (browsers, Telegram, Discord, VS Code).
//!
//! Registers an invisible `SWC_BROWSER` COM object implementing
//! `IWebBrowserApp + IServiceProvider + IShellView` in `IShellWindows` for the
//! newly opened folder so Windows calls `IShellView::SelectItem` with the exact
//! file PIDL to highlight.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{
    E_NOINTERFACE, E_NOTIMPL, HWND, LPARAM, RECT, S_FALSE, SHANDLE_PTR, VARIANT_BOOL,
    VARIANT_FALSE, VARIANT_TRUE, WPARAM,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl,
    IServiceProvider, IServiceProvider_Impl, ITypeInfo,
};
use windows::Win32::System::Ole::IOleWindow_Impl;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT, VariantClear};
use windows::Win32::UI::Controls::LPFNSVADDPROPSHEETPAGE;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOLDERSETTINGS, ILCombine, ILFree, ILGetSize, IShellBrowser, IShellView, IShellView_Impl,
    IShellWindows, IWebBrowser_Impl, IWebBrowserApp, IWebBrowserApp_Impl, SHGetNameFromIDList,
    SHParseDisplayName, SIGDN_FILESYSPATH, SWC_BROWSER, ShellWindows, _SVGIO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW,
    SetTimer, TranslateMessage, WINDOW_STYLE, WM_APP, WM_TIMER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{
    BOOL, BSTR, GUID, HRESULT, IUnknownImpl as _, Interface as _, PCWSTR, Ref, Result, implement,
    w,
};

use crate::wide::wide;

const WM_GOT_ITEM: u32 = WM_APP + 55;

#[implement(IWebBrowserApp, IServiceProvider, IShellView)]
struct ShellWindow {
    /// The handle as a number: the object has to be sendable.
    hwnd: isize,
    folder_pidl: Vec<u8>,
    name: String,
    picked: Arc<Mutex<Option<PathBuf>>>,
}

impl ShellWindow {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }
}

fn not_impl<T>() -> Result<T> {
    Err(E_NOTIMPL.into())
}

impl IDispatch_Impl for ShellWindow_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> { Ok(0) }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> { not_impl() }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> { not_impl() }
    fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: DISPATCH_FLAGS, _: *const DISPPARAMS, _: *mut VARIANT, _: *mut EXCEPINFO, _: *mut u32) -> Result<()> { not_impl() }
}

impl IWebBrowser_Impl for ShellWindow_Impl {
    fn GoBack(&self) -> Result<()> { not_impl() }
    fn GoForward(&self) -> Result<()> { not_impl() }
    fn GoHome(&self) -> Result<()> { not_impl() }
    fn GoSearch(&self) -> Result<()> { not_impl() }
    fn Navigate(&self, _: &BSTR, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()> { not_impl() }
    fn Refresh(&self) -> Result<()> { Ok(()) }
    fn Refresh2(&self, _: *const VARIANT) -> Result<()> { Ok(()) }
    fn Stop(&self) -> Result<()> { Ok(()) }
    fn Application(&self) -> Result<IDispatch> { self.to_interface::<IWebBrowserApp>().cast() }
    fn Parent(&self) -> Result<IDispatch> { self.to_interface::<IWebBrowserApp>().cast() }
    fn Container(&self) -> Result<IDispatch> { not_impl() }
    fn Document(&self) -> Result<IDispatch> { self.to_interface::<IWebBrowserApp>().cast() }
    fn TopLevelContainer(&self) -> Result<VARIANT_BOOL> { Ok(VARIANT_TRUE) }
    fn Type(&self) -> Result<BSTR> { Ok(BSTR::from("File Folder")) }
    fn Left(&self) -> Result<i32> { Ok(0) }
    fn SetLeft(&self, _: i32) -> Result<()> { Ok(()) }
    fn Top(&self) -> Result<i32> { Ok(0) }
    fn SetTop(&self, _: i32) -> Result<()> { Ok(()) }
    fn Width(&self) -> Result<i32> { Ok(0) }
    fn SetWidth(&self, _: i32) -> Result<()> { Ok(()) }
    fn Height(&self) -> Result<i32> { Ok(0) }
    fn SetHeight(&self, _: i32) -> Result<()> { Ok(()) }
    fn LocationName(&self) -> Result<BSTR> { Ok(BSTR::from(self.name.as_str())) }
    fn LocationURL(&self) -> Result<BSTR> { not_impl() }
    fn Busy(&self) -> Result<VARIANT_BOOL> { Ok(VARIANT_FALSE) }
}

impl IWebBrowserApp_Impl for ShellWindow_Impl {
    fn Quit(&self) -> Result<()> { Ok(()) }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()> { not_impl() }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()> { not_impl() }
    fn GetProperty(&self, _: &BSTR) -> Result<VARIANT> { not_impl() }
    fn Name(&self) -> Result<BSTR> { Ok(BSTR::from("FolderFox")) }
    fn HWND(&self) -> Result<SHANDLE_PTR> { Ok(SHANDLE_PTR(self.hwnd().0 as isize)) }
    fn FullName(&self) -> Result<BSTR> { not_impl() }
    fn Path(&self) -> Result<BSTR> { not_impl() }
    fn Visible(&self) -> Result<VARIANT_BOOL> { Ok(VARIANT_TRUE) }
    fn SetVisible(&self, _: VARIANT_BOOL) -> Result<()> { Ok(()) }
    fn StatusBar(&self) -> Result<VARIANT_BOOL> { Ok(VARIANT_FALSE) }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()> { Ok(()) }
    fn StatusText(&self) -> Result<BSTR> { Ok(BSTR::new()) }
    fn SetStatusText(&self, _: &BSTR) -> Result<()> { Ok(()) }
    fn ToolBar(&self) -> Result<i32> { Ok(0) }
    fn SetToolBar(&self, _: i32) -> Result<()> { Ok(()) }
    fn MenuBar(&self) -> Result<VARIANT_BOOL> { Ok(VARIANT_FALSE) }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()> { Ok(()) }
    fn FullScreen(&self) -> Result<VARIANT_BOOL> { Ok(VARIANT_FALSE) }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()> { Ok(()) }
}

impl IServiceProvider_Impl for ShellWindow_Impl {
    fn QueryService(&self, _: *const GUID, riid: *const GUID, ppv: *mut *mut std::ffi::c_void) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_NOINTERFACE.into());
        }
        let view: IShellView = self.to_interface();
        unsafe { view.query(riid, ppv).ok() }
    }
}

impl IOleWindow_Impl for ShellWindow_Impl {
    fn GetWindow(&self) -> Result<HWND> { Ok(self.hwnd()) }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> { Ok(()) }
}

impl IShellView_Impl for ShellWindow_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT { S_FALSE }
    fn EnableModeless(&self, _: BOOL) -> Result<()> { Ok(()) }
    fn UIActivate(&self, _: u32) -> Result<()> { Ok(()) }
    fn Refresh(&self) -> Result<()> { Ok(()) }
    fn CreateViewWindow(&self, _: Ref<'_, IShellView>, _: *const FOLDERSETTINGS, _: Ref<'_, IShellBrowser>, _: *const RECT) -> Result<HWND> { Ok(self.hwnd()) }
    fn DestroyViewWindow(&self) -> Result<()> { Ok(()) }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> { Ok(FOLDERSETTINGS::default()) }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> { Ok(()) }
    fn SaveViewState(&self) -> Result<()> { Ok(()) }
    fn SelectItem(&self, pidlitem: *const ITEMIDLIST, _: u32) -> Result<()> {
        if pidlitem.is_null() {
            return Ok(());
        }
        unsafe {
            let full = ILCombine(
                Some(self.folder_pidl.as_ptr() as *const ITEMIDLIST),
                Some(pidlitem),
            );
            if !full.is_null() {
                if let Ok(pw) = SHGetNameFromIDList(full, SIGDN_FILESYSPATH) {
                    if let Ok(s) = pw.to_string() {
                        *self.picked.lock().unwrap_or_else(|e| e.into_inner()) = Some(PathBuf::from(s));
                    }
                    CoTaskMemFree(Some(pw.0 as *const _));
                }
                ILFree(Some(full));
            }
            let _ = PostMessageW(Some(self.hwnd()), WM_GOT_ITEM, WPARAM(0), LPARAM(0));
        }
        Ok(())
    }
    fn GetItemObject(&self, _: &_SVGIO, _: *const GUID, _: *mut *mut std::ffi::c_void) -> Result<()> { not_impl() }
}

/// Waits up to `timeout` for Windows' `SHOpenFolderAndSelectItems` to name a
/// file to select inside `dir`. Blocking: call on a dedicated background thread.
pub fn wait_for_select(dir: &Path, timeout: Duration) -> Option<PathBuf> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = wait_inner(dir, timeout);
        if com {
            CoUninitialize();
        }
        res
    }
}

unsafe fn wait_inner(dir: &Path, timeout: Duration) -> Option<PathBuf> {
    let wdir = wide(dir);
    let mut pidl = std::ptr::null_mut::<ITEMIDLIST>();
    unsafe { SHParseDisplayName(PCWSTR(wdir.as_ptr()), None, &mut pidl, 0, None) }.ok()?;
    if pidl.is_null() {
        return None;
    }
    let size = unsafe { ILGetSize(Some(pidl)) } as usize;
    let folder_pidl = unsafe { std::slice::from_raw_parts(pidl as *const u8, size) }.to_vec();
    unsafe { ILFree(Some(pidl)) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("FolderFoxShellSelect"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .ok()?;

    let picked = Arc::new(Mutex::new(None));
    let sw: IWebBrowserApp = ShellWindow {
        hwnd: hwnd.0 as isize,
        folder_pidl: folder_pidl.clone(),
        name: dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        picked: picked.clone(),
    }
    .into();
    let disp: IDispatch = sw.cast().ok()?;

    let windows_list: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.ok()?;
    let mut pidl_var = unsafe { InitVariantFromBuffer(folder_pidl.as_ptr() as *const _, folder_pidl.len() as u32) }.ok()?;
    let empty_var = VARIANT::default();

    let tid = unsafe { GetCurrentThreadId() };
    let pending_cookie = unsafe { windows_list.RegisterPending(tid as i32, &pidl_var, &empty_var, SWC_BROWSER) }.ok()?;
    let cookie = unsafe { windows_list.Register(&disp, hwnd.0 as i32, SWC_BROWSER) }.ok();
    let _ = unsafe { windows_list.OnNavigate(cookie.unwrap_or(pending_cookie), &pidl_var) };

    let timer = unsafe { SetTimer(Some(hwnd), 1, timeout.as_millis().min(u32::MAX as u128) as u32, None) };
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if msg.message == WM_GOT_ITEM || msg.message == WM_TIMER {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        let _ = KillTimer(Some(hwnd), timer);
        if let Some(c) = cookie {
            let _ = windows_list.Revoke(c);
        }
        let _ = windows_list.Revoke(pending_cookie);
        let _ = DestroyWindow(hwnd);
        let _ = VariantClear(&mut pidl_var);
    }
    picked.lock().unwrap_or_else(|e| e.into_inner()).take()
}
