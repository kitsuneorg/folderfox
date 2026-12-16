//! `folderfox_dialog.dll`: per-user HKCU COM server replacing Windows'
//! `FileOpenDialog` (`{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`) and
//! `FileSaveDialog` (`{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}`).
//!
//! Each COM instance wraps Windows' real `comdlg32.dll` dialog directly
//! (bypassing our own HKCU registration) and mirrors every setup call onto it.
//! On `Show`:
//! - If the app did NOT add custom controls (`IFileDialogCustomize`) and
//!   `folderfox.exe` answers over the Named Pipe, FolderFox's picker handles it.
//! - Otherwise, Windows' own pre-configured dialog is shown seamlessly!

#![allow(non_snake_case)]

pub mod proto;

#[cfg(windows)]
mod elevation;
#[cfg(windows)]
mod ipc;

#[cfg(windows)]
pub use com::*;

#[cfg(windows)]
mod com {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, ERROR_CANCELLED,
        HWND, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        BIND_OPTS, CoTaskMemAlloc, CoTaskMemFree, CreateBindCtx, IClassFactory, IClassFactory_Impl,
        STGM_CREATE,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Ole::{IOleWindow, IOleWindow_Impl};
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyDescriptionList, IPropertyStore};
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    use windows::core::{
        BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement, s, w,
    };

    use crate::proto::{DialogFilter, DialogMode, DialogRequest};

    type DllGetClassObjectFn =
        unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

    fn real_dialog(clsid: &GUID) -> Result<IFileDialog> {
        unsafe {
            let lib = LoadLibraryW(w!("comdlg32.dll"))?;
            let f = GetProcAddress(lib, s!("DllGetClassObject"))
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let f: DllGetClassObjectFn = std::mem::transmute(f);
            let mut factory: *mut c_void = std::ptr::null_mut();
            f(clsid, &IClassFactory::IID, &mut factory).ok()?;
            let factory = IClassFactory::from_raw(factory);
            factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)
        }
    }

    fn wstr(p: &PCWSTR) -> String {
        if p.is_null() {
            String::new()
        } else {
            unsafe { p.to_string().unwrap_or_default() }
        }
    }

    fn co_string(s: &str) -> Result<PWSTR> {
        let w: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
            if p.is_null() {
                return Err(E_FAIL.into());
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            Ok(PWSTR(p))
        }
    }

    fn item_path(item: &IShellItem) -> Option<String> {
        unsafe {
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
    }

    fn item_for(path: &str) -> Result<IShellItem> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None) {
                return Ok(i);
            }
            if let Ok(bc) = CreateBindCtx(0) {
                let opts = BIND_OPTS {
                    cbStruct: std::mem::size_of::<BIND_OPTS>() as u32,
                    grfFlags: 0,
                    grfMode: STGM_CREATE.0,
                    dwTickCountDeadline: 0,
                };
                if bc.SetBindOptions(&opts).is_ok()
                    && let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), &bc)
                {
                    return Ok(i);
                }
            }
            let pidl = SHSimpleIDListFromPath(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                return Err(E_FAIL.into());
            }
            let r = SHCreateItemFromIDList::<IShellItem>(pidl);
            CoTaskMemFree(Some(pidl as *const c_void));
            r
        }
    }

    fn items_for(paths: &[String]) -> Result<IShellItemArray> {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            let wide: Vec<u16> = p.encode_utf16().chain(std::iter::once(0)).collect();
            let pidl = unsafe { SHSimpleIDListFromPath(PCWSTR(wide.as_ptr())) };
            if !pidl.is_null() {
                pidls.push(pidl);
            }
        }
        let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
        let r = unsafe { SHCreateShellItemArrayFromIDLists(&consts) };
        for p in pidls {
            unsafe { CoTaskMemFree(Some(p as *const c_void)) };
        }
        r
    }

    #[derive(Default)]
    struct State {
        options: FILEOPENDIALOGOPTIONS,
        title: String,
        ok_label: String,
        filters: Vec<DialogFilter>,
        type_index: u32,
        default_ext: String,
        folder: Option<String>,
        default_folder: Option<String>,
        file_name: String,
        customized: bool,
        properties: Option<IPropertyStore>,
        result: Option<Vec<String>>,
    }

    /// What only the thread that made the dialog touches. The class is
    /// registered with `ThreadingModel=Apartment`, so COM brings calls from
    /// other threads to that one.
    struct Sta<T>(T);

    // SAFETY: see above.
    unsafe impl<T> Send for Sta<T> {}
    // SAFETY: see above.
    unsafe impl<T> Sync for Sta<T> {}

    impl<T> std::ops::Deref for Sta<T> {
        type Target = T;

        fn deref(&self) -> &T {
            &self.0
        }
    }

    /// Live COM objects (dialogs + class factories) and outstanding
    /// `IClassFactory::LockServer` locks; `DllCanUnloadNow` stays `S_FALSE`
    /// while either is non-zero.
    static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
    static LOCK_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[implement(IFileOpenDialog, IFileSaveDialog, IFileDialog2, IFileDialogCustomize, IOleWindow)]
    pub struct Dialog {
        save: bool,
        real: Sta<IFileDialog>,
        st: Sta<RefCell<State>>,
    }

    impl Dialog {
        fn new(save: bool) -> Result<Self> {
            let real = real_dialog(if save { &FileSaveDialog } else { &FileOpenDialog })?;
            let options = unsafe { real.GetOptions() }.unwrap_or_default();
            LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
            Ok(Self {
                save,
                real: Sta(real),
                st: Sta(RefCell::new(State { type_index: 1, options, ..Default::default() })),
            })
        }

        fn build_request(&self, owner: HWND) -> DialogRequest {
            let st = self.st.borrow();
            let mode = if st.options.0 & FOS_PICKFOLDERS.0 != 0 {
                DialogMode::Folder
            } else if self.save {
                DialogMode::Save
            } else {
                DialogMode::Open
            };
            let app_exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default();
            DialogRequest {
                mode,
                multi: st.options.0 & FOS_ALLOWMULTISELECT.0 != 0,
                title: st.title.clone(),
                ok_label: st.ok_label.clone(),
                folder: st.folder.clone().or_else(|| st.default_folder.clone()),
                file_name: st.file_name.clone(),
                filters: st.filters.clone(),
                filter_index: st.type_index.max(1),
                default_ext: st.default_ext.trim_start_matches('.').to_string(),
                overwrite_prompt: self.save && st.options.0 & FOS_OVERWRITEPROMPT.0 != 0,
                owner_hwnd: owner.0 as isize,
                app_exe,
            }
        }
    }

    impl IModalWindow_Impl for Dialog_Impl {
        fn Show(&self, hwndowner: HWND) -> Result<()> {
            let customized = self.st.borrow().customized;
            if !customized {
                // A panic must never unwind through the COM boundary into the host app.
                let req = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.build_request(hwndowner))).ok();
                if !hwndowner.is_invalid() {
                    let _ = unsafe { EnableWindow(hwndowner, false) };
                }
                let answer = req.and_then(|req| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::ipc::ask_folderfox(req)))
                        .ok()
                        .flatten()
                });
                if !hwndowner.is_invalid() {
                    let _ = unsafe { EnableWindow(hwndowner, true) };
                    let _ = unsafe { SetForegroundWindow(hwndowner) };
                }
                if let Some(resp) = answer {
                    if resp.cancelled || resp.paths.is_empty() {
                        return Err(windows::core::Error::from(ERROR_CANCELLED));
                    }
                    let mut st = self.st.borrow_mut();
                    st.type_index = resp.filter_index.max(1);
                    st.result = Some(resp.paths);
                    return Ok(());
                }
            }
            // Fallback: show Windows' real pre-configured dialog.
            self.st.borrow_mut().result = None;
            unsafe { self.real.Show(Some(hwndowner)) }
        }
    }

    impl IOleWindow_Impl for Dialog_Impl {
        fn GetWindow(&self) -> Result<HWND> {
            unsafe { self.real.cast::<IOleWindow>()?.GetWindow() }
        }
        fn ContextSensitiveHelp(&self, fentermode: BOOL) -> Result<()> {
            unsafe { self.real.cast::<IOleWindow>()?.ContextSensitiveHelp(fentermode.as_bool()) }
        }
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    impl IFileDialog_Impl for Dialog_Impl {
        fn SetFileTypes(&self, cfiletypes: u32, rgfilterspec: *const COMDLG_FILTERSPEC) -> Result<()> {
            let mut list = Vec::new();
            if !rgfilterspec.is_null() {
                let slice = unsafe { std::slice::from_raw_parts(rgfilterspec, cfiletypes as usize) };
                for f in slice {
                    list.push(DialogFilter { name: wstr(&f.pszName), spec: wstr(&f.pszSpec) });
                }
            }
            self.st.borrow_mut().filters = list;
            let slice = if rgfilterspec.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(rgfilterspec, cfiletypes as usize) } };
            unsafe { self.real.SetFileTypes(slice) }
        }
        fn SetFileTypeIndex(&self, ifiletype: u32) -> Result<()> {
            self.st.borrow_mut().type_index = ifiletype;
            unsafe { self.real.SetFileTypeIndex(ifiletype) }
        }
        fn GetFileTypeIndex(&self) -> Result<u32> {
            if self.st.borrow().result.is_some() {
                return Ok(self.st.borrow().type_index);
            }
            unsafe { self.real.GetFileTypeIndex() }
        }
        fn Advise(&self, pfde: Ref<'_, IFileDialogEvents>) -> Result<u32> {
            unsafe { self.real.Advise(pfde.as_ref()) }
        }
        fn Unadvise(&self, dwcookie: u32) -> Result<()> {
            unsafe { self.real.Unadvise(dwcookie) }
        }
        fn SetOptions(&self, fos: FILEOPENDIALOGOPTIONS) -> Result<()> {
            self.st.borrow_mut().options = fos;
            unsafe { self.real.SetOptions(fos) }
        }
        fn GetOptions(&self) -> Result<FILEOPENDIALOGOPTIONS> {
            Ok(self.st.borrow().options)
        }
        fn SetDefaultFolder(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
            if let Some(i) = psi.as_ref() {
                self.st.borrow_mut().default_folder = item_path(i);
            }
            unsafe { self.real.SetDefaultFolder(psi.as_ref()) }
        }
        fn SetFolder(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
            if let Some(i) = psi.as_ref() {
                self.st.borrow_mut().folder = item_path(i);
            }
            unsafe { self.real.SetFolder(psi.as_ref()) }
        }
        fn GetFolder(&self) -> Result<IShellItem> {
            if let Some(first) = self.st.borrow().result.as_ref().and_then(|v| v.first())
                && let Some(parent) = std::path::Path::new(first).parent()
            {
                return item_for(&parent.to_string_lossy());
            }
            unsafe { self.real.GetFolder() }
        }
        fn GetCurrentSelection(&self) -> Result<IShellItem> {
            if let Some(first) = self.st.borrow().result.as_ref().and_then(|v| v.first()) {
                return item_for(first);
            }
            unsafe { self.real.GetCurrentSelection() }
        }
        fn SetFileName(&self, pszname: &PCWSTR) -> Result<()> {
            self.st.borrow_mut().file_name = wstr(pszname);
            unsafe { self.real.SetFileName(*pszname) }
        }
        fn GetFileName(&self) -> Result<PWSTR> {
            if let Some(first) = self.st.borrow().result.as_ref().and_then(|v| v.first()) {
                let name = std::path::Path::new(first)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| first.clone());
                return co_string(&name);
            }
            unsafe { self.real.GetFileName() }
        }
        fn SetTitle(&self, psztitle: &PCWSTR) -> Result<()> {
            self.st.borrow_mut().title = wstr(psztitle);
            unsafe { self.real.SetTitle(*psztitle) }
        }
        fn SetOkButtonLabel(&self, psztext: &PCWSTR) -> Result<()> {
            self.st.borrow_mut().ok_label = wstr(psztext);
            unsafe { self.real.SetOkButtonLabel(*psztext) }
        }
        fn SetFileNameLabel(&self, pszlabel: &PCWSTR) -> Result<()> {
            unsafe { self.real.SetFileNameLabel(*pszlabel) }
        }
        fn GetResult(&self) -> Result<IShellItem> {
            if let Some(first) = self.st.borrow().result.as_ref().and_then(|v| v.first()) {
                return item_for(first);
            }
            unsafe { self.real.GetResult() }
        }
        fn AddPlace(&self, psi: Ref<'_, IShellItem>, fdap: FDAP) -> Result<()> {
            unsafe { self.real.AddPlace(psi.as_ref(), fdap) }
        }
        fn SetDefaultExtension(&self, pszdefaultextension: &PCWSTR) -> Result<()> {
            self.st.borrow_mut().default_ext = wstr(pszdefaultextension);
            unsafe { self.real.SetDefaultExtension(*pszdefaultextension) }
        }
        fn Close(&self, hr: HRESULT) -> Result<()> {
            unsafe { self.real.Close(hr) }
        }
        fn SetClientGuid(&self, guid: *const GUID) -> Result<()> {
            unsafe { self.real.SetClientGuid(guid) }
        }
        fn ClearClientData(&self) -> Result<()> {
            unsafe { self.real.ClearClientData() }
        }
        fn SetFilter(&self, pfilter: Ref<'_, IShellItemFilter>) -> Result<()> {
            unsafe { self.real.SetFilter(pfilter.as_ref()) }
        }
    }

    impl IFileOpenDialog_Impl for Dialog_Impl {
        fn GetResults(&self) -> Result<IShellItemArray> {
            if let Some(paths) = self.st.borrow().result.as_ref() {
                return items_for(paths);
            }
            unsafe { self.real.cast::<IFileOpenDialog>()?.GetResults() }
        }
        fn GetSelectedItems(&self) -> Result<IShellItemArray> {
            if let Some(paths) = self.st.borrow().result.as_ref() {
                return items_for(paths);
            }
            unsafe { self.real.cast::<IFileOpenDialog>()?.GetSelectedItems() }
        }
    }

    impl IFileSaveDialog_Impl for Dialog_Impl {
        fn SetSaveAsItem(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
            if let Some(i) = psi.as_ref()
                && let Some(p) = item_path(i)
            {
                let path = std::path::Path::new(&p);
                let mut st = self.st.borrow_mut();
                st.folder = path.parent().map(|d| d.to_string_lossy().into_owned());
                if let Some(n) = path.file_name() {
                    st.file_name = n.to_string_lossy().into_owned();
                }
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetSaveAsItem(psi.as_ref()) }
        }
        fn SetProperties(&self, pstore: Ref<'_, IPropertyStore>) -> Result<()> {
            self.st.borrow_mut().properties = pstore.as_ref().cloned();
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetProperties(pstore.as_ref()) }
        }
        fn SetCollectedProperties(&self, plist: Ref<'_, IPropertyDescriptionList>, fappenddefault: BOOL) -> Result<()> {
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetCollectedProperties(plist.as_ref(), fappenddefault.as_bool()) }
        }
        fn GetProperties(&self) -> Result<IPropertyStore> {
            if let Some(p) = self.st.borrow().properties.clone() {
                return Ok(p);
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.GetProperties() }
        }
        fn ApplyProperties(
            &self,
            psi: Ref<'_, IShellItem>,
            pstore: Ref<'_, IPropertyStore>,
            hwnd: HWND,
            psink: Ref<'_, IFileOperationProgressSink>,
        ) -> Result<()> {
            unsafe {
                self.real
                    .cast::<IFileSaveDialog>()?
                    .ApplyProperties(psi.as_ref(), pstore.as_ref(), hwnd, psink.as_ref())
            }
        }
    }

    impl IFileDialog2_Impl for Dialog_Impl {
        fn SetCancelButtonLabel(&self, pszlabel: &PCWSTR) -> Result<()> {
            unsafe { self.real.cast::<IFileDialog2>()?.SetCancelButtonLabel(*pszlabel) }
        }
        fn SetNavigationRoot(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
            unsafe { self.real.cast::<IFileDialog2>()?.SetNavigationRoot(psi.as_ref()) }
        }
    }

    macro_rules! forward_customize {
        ($self:expr, $call:expr) => {{
            $self.st.borrow_mut().customized = true;
            let c: IFileDialogCustomize = $self.real.cast()?;
            unsafe { $call(&c) }
        }};
    }

    impl IFileDialogCustomize_Impl for Dialog_Impl {
        fn EnableOpenDropDown(&self, dwidc: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.EnableOpenDropDown(dwidc)) }
        fn AddMenu(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddMenu(dwidc, *pszlabel)) }
        fn AddPushButton(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddPushButton(dwidc, *pszlabel)) }
        fn AddComboBox(&self, dwidc: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddComboBox(dwidc)) }
        fn AddRadioButtonList(&self, dwidc: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddRadioButtonList(dwidc)) }
        fn AddCheckButton(&self, dwidc: u32, pszlabel: &PCWSTR, bchecked: BOOL) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddCheckButton(dwidc, *pszlabel, bchecked.as_bool())) }
        fn AddEditBox(&self, dwidc: u32, psztext: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddEditBox(dwidc, *psztext)) }
        fn AddSeparator(&self, dwidc: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddSeparator(dwidc)) }
        fn AddText(&self, dwidc: u32, psztext: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddText(dwidc, *psztext)) }
        fn SetControlLabel(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetControlLabel(dwidc, *pszlabel)) }
        fn GetControlState(&self, dwidc: u32) -> Result<CDCONTROLSTATEF> { forward_customize!(self, |c: &IFileDialogCustomize| c.GetControlState(dwidc)) }
        fn SetControlState(&self, dwidc: u32, dwstate: CDCONTROLSTATEF) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetControlState(dwidc, dwstate)) }
        fn GetEditBoxText(&self, dwidc: u32) -> Result<*mut u16> { forward_customize!(self, |c: &IFileDialogCustomize| c.GetEditBoxText(dwidc)) }
        fn SetEditBoxText(&self, dwidc: u32, psztext: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetEditBoxText(dwidc, *psztext)) }
        fn GetCheckButtonState(&self, dwidc: u32) -> Result<BOOL> { forward_customize!(self, |c: &IFileDialogCustomize| c.GetCheckButtonState(dwidc)) }
        fn SetCheckButtonState(&self, dwidc: u32, bchecked: BOOL) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetCheckButtonState(dwidc, bchecked.as_bool())) }
        fn AddControlItem(&self, dwidc: u32, dwiditem: u32, pszlabel: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.AddControlItem(dwidc, dwiditem, *pszlabel)) }
        fn RemoveControlItem(&self, dwidc: u32, dwiditem: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.RemoveControlItem(dwidc, dwiditem)) }
        fn RemoveAllControlItems(&self, dwidc: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.RemoveAllControlItems(dwidc)) }
        fn GetControlItemState(&self, dwidc: u32, dwiditem: u32) -> Result<CDCONTROLSTATEF> { forward_customize!(self, |c: &IFileDialogCustomize| c.GetControlItemState(dwidc, dwiditem)) }
        fn SetControlItemState(&self, dwidc: u32, dwiditem: u32, dwstate: CDCONTROLSTATEF) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetControlItemState(dwidc, dwiditem, dwstate)) }
        fn GetSelectedControlItem(&self, dwidc: u32) -> Result<u32> { forward_customize!(self, |c: &IFileDialogCustomize| c.GetSelectedControlItem(dwidc)) }
        fn SetSelectedControlItem(&self, dwidc: u32, dwiditem: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetSelectedControlItem(dwidc, dwiditem)) }
        fn StartVisualGroup(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.StartVisualGroup(dwidc, *pszlabel)) }
        fn EndVisualGroup(&self) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.EndVisualGroup()) }
        fn MakeProminent(&self, dwidc: u32) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.MakeProminent(dwidc)) }
        fn SetControlItemText(&self, dwidc: u32, dwiditem: u32, pszlabel: &PCWSTR) -> Result<()> { forward_customize!(self, |c: &IFileDialogCustomize| c.SetControlItemText(dwidc, dwiditem, *pszlabel)) }
    }

    #[implement(IClassFactory)]
    struct Factory {
        save: bool,
    }

    impl Factory {
        fn new(save: bool) -> Self {
            LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
            Self { save }
        }
    }

    impl Drop for Dialog {
        fn drop(&mut self) {
            LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Drop for Factory {
        fn drop(&mut self) {
            LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(
            &self,
            outer: Ref<'_, IUnknown>,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> Result<()> {
            if outer.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let dlg: IUnknown = Dialog::new(self.save)?.into();
            unsafe { dlg.query(iid, out).ok() }
        }
        fn LockServer(&self, f_lock: BOOL) -> Result<()> {
            if f_lock.as_bool() {
                LOCK_COUNT.fetch_add(1, Ordering::SeqCst);
            } else {
                loop {
                    let n = LOCK_COUNT.load(Ordering::SeqCst);
                    if n == 0 || LOCK_COUNT.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                        break;
                    }
                }
            }
            Ok(())
        }
    }

    /// COM DLL entry point returning the class factory for `FileOpenDialog` / `FileSaveDialog`.
    ///
    /// # Safety
    /// Caller (COM runtime) must provide valid non-null pointers for `rclsid`, `riid`, and `ppv`.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        // Never unwind into the host process.
        std::panic::catch_unwind(|| unsafe { get_class_object(rclsid, riid, ppv) }).unwrap_or(E_FAIL)
    }

    unsafe fn get_class_object(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_FAIL;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        // Elevated / High-integrity hosts must not load code from this per-user,
        // user-writable location: let COM fall back to the stock Windows dialog.
        if crate::elevation::host_is_elevated() {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let clsid = unsafe { *rclsid };
        let save = if clsid == FileSaveDialog {
            true
        } else if clsid == FileOpenDialog {
            false
        } else {
            return CLASS_E_CLASSNOTAVAILABLE;
        };
        let factory: IUnknown = Factory::new(save).into();
        let hr = unsafe { factory.query(riid, ppv) };
        if hr.is_err() { E_NOINTERFACE } else { S_OK }
    }

    /// COM DLL unload probe.
    ///
    /// # Safety
    /// Follows standard Windows COM `DllCanUnloadNow` ABI.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
        std::panic::catch_unwind(|| {
            if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 && LOCK_COUNT.load(Ordering::SeqCst) == 0 {
                S_OK
            } else {
                S_FALSE
            }
        })
        .unwrap_or(E_FAIL)
    }
}
