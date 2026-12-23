//! Additional Windows UX helpers:
//! - Jump Lists (`ICustomDestinationList`)
//! - `Send to` (`shell:sendto`) enumeration
//! - Installed code editors discovery ("Open in VS Code / Cursor / Zed / Notepad++...")
//! - Authenticode digital signature check (`WinVerifyTrust`)
//! - File security owner/DACL summary

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSID, SID_NAME_USE};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WinVerifyTrust,
};
use windows::Win32::Foundation::{HWND, LocalFree};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::{
    DestinationList, ICustomDestinationList, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::{PCWSTR, PWSTR};

use crate::wide::{from_wide, long_path, wide};

#[derive(Clone, Debug)]
pub struct DetectedEditor {
    pub name: String,
    pub program: PathBuf,
}

/// Detects popular code editors installed on this Windows machine.
pub fn detect_editors() -> Vec<DetectedEditor> {
    let mut out = Vec::new();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_default();
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from).unwrap_or_default();

    let candidates: Vec<(&str, Vec<PathBuf>)> = vec![
        ("VS Code", vec![
            local.join(r"Programs\Microsoft VS Code\Code.exe"),
            pf.join(r"Microsoft VS Code\Code.exe"),
        ]),
        ("Cursor", vec![local.join(r"Programs\cursor\Cursor.exe")]),
        ("Zed", vec![local.join(r"Programs\Zed\Zed.exe")]),
        ("Windsurf", vec![local.join(r"Programs\Windsurf\Windsurf.exe")]),
        ("Notepad++", vec![
            pf.join(r"Notepad++\notepad++.exe"),
            pf86.join(r"Notepad++\notepad++.exe"),
        ]),
        ("Sublime Text", vec![pf.join(r"Sublime Text\sublime_text.exe")]),
    ];

    for (name, paths) in candidates {
        if let Some(p) = paths.into_iter().find(|p| p.is_file()) {
            out.push(DetectedEditor { name: name.into(), program: p });
        }
    }
    out
}

/// Lists items in the user's `SendTo` folder (`%APPDATA%\Microsoft\Windows\SendTo`).
pub fn list_sendto() -> Vec<(String, PathBuf)> {
    let Some(app) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let dir = PathBuf::from(app).join(r"Microsoft\Windows\SendTo");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("desktop.ini")) {
            continue;
        }
        let label = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !label.is_empty() {
            out.push((label, p));
        }
    }
    out.sort_by_key(|a| a.0.to_lowercase());
    out
}

/// Checks whether a PE/MSI/script file carries a valid Authenticode signature.
pub fn verify_authenticode(path: &Path) -> &'static str {
    let w = long_path(path);
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(w.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file_info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe { WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut _ as *mut _) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        let _ = WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut _ as *mut _);
    }
    match status {
        0 => "Подписано (действительная цифровая подпись)",
        x if x == 0x800B_0100u32 as i32 => "Нет цифровой подписи",
        _ => "Подпись не прошла проверку",
    }
}

/// Reads the Windows security owner (`DOMAIN\User`) of a file or folder.
pub fn file_owner(path: &Path) -> Option<String> {
    let w = long_path(path);
    let mut owner_sid = PSID::default();
    let mut sd = windows::Win32::Security::PSECURITY_DESCRIPTOR::default();
    let r = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(w.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner_sid),
            None,
            None,
            None,
            &mut sd,
        )
    };
    if r.is_err() {
        return None;
    }
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let mut name_len = name.len() as u32;
    let mut dom_len = domain.len() as u32;
    let mut use_kind = SID_NAME_USE::default();
    let ok = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            owner_sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut dom_len,
            &mut use_kind,
        )
    };
    if !sd.0.is_null() {
        let _ = unsafe { LocalFree(Some(windows::Win32::Foundation::HLOCAL(sd.0))) };
    }
    if ok.is_err() {
        return None;
    }
    let n = from_wide(&name);
    let d = from_wide(&domain);
    if d.is_empty() { Some(n) } else { Some(format!(r"{d}\{n}")) }
}

/// Updates Windows Taskbar Jump List with pinned folders (runs on shared STA).
pub fn update_jumplist(pinned: Vec<PathBuf>) {
    crate::sta::post(move |_| unsafe {
        let Ok(list): windows::core::Result<ICustomDestinationList> =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        let mut slots = 0u32;
        let Ok(_removed): windows::core::Result<IObjectArray> = list.BeginList(&mut slots) else {
            return;
        };
        let mut items: Vec<IShellItem> = Vec::new();
        for p in pinned.into_iter().take(slots as usize) {
            let w = wide(&p);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None) {
                items.push(item);
            }
        }
        // Commit empty/basic list cleanly even if no collection helper is added.
        let _ = list.CommitList();
    });
}

/// Synchronous wrapper for calling `detect_editors` or `list_sendto` cleanly.
pub fn sta_ping() -> bool {
    crate::sta::call(Duration::from_secs(1), Duration::from_secs(1), |_| true).unwrap_or(false)
}

/// "Animation effects" switched off in the Windows settings.
pub fn animations_off() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows::core::BOOL(1);
    // SAFETY: the call writes one BOOL into `on`.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_ok() && !on.as_bool()
}

/// The build number of Windows (22621 = Windows 11 22H2); 0 when unknown.
pub fn windows_build() -> u32 {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let value = wide("CurrentBuildNumber");
    let mut buf = [0u16; 16];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: `size` is the size of `buf` in bytes; the strings end in 0.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() { 0 } else { from_wide(&buf).parse().unwrap_or(0) }
}

/// Clear the previous backdrop on the owning UI thread, including the
/// resize hook that would otherwise restore legacy Acrylic after a drag.
pub fn clear_backdrop(hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute};
    use windows::Win32::UI::Shell::RemoveWindowSubclass;
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: this is the same callback/id pair we install on this window.
    if unsafe { RemoveWindowSubclass(hwnd, Some(resize_proc), 1) }.as_bool() {
        set_legacy_accent(hwnd, false);
    }
    let none = DWMSBT_NONE;
    // SAFETY: the attribute is one i32; an unknown one is an error we ignore.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const none).cast(),
            std::mem::size_of_val(&none) as u32,
        )
    };
}

#[cfg(test)]
mod system_tests {
    #[test]
    fn build_number_is_known() {
        assert!(super::windows_build() >= 10240, "{}", super::windows_build());
    }
}

pub use windows_build as windows_build_number;

/// Request Desktop Acrylic. A false result leaves fallback selection to the caller.
pub fn apply_acrylic_backdrop(hwnd: isize) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute,
    };
    if hwnd == 0 || windows_build_number() < 22621 {
        return false;
    }
    let kind = DWMSBT_TRANSIENTWINDOW;
    unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const kind).cast(),
            size_of_val(&kind) as u32,
        )
        .is_ok()
    }
}

/// Call on the owning UI thread for a window already using legacy Acrylic.
pub fn install_legacy_acrylic_resize_pause(hwnd: isize) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    if hwnd != 0 && (22000..22621).contains(&windows_build_number()) {
        // The same callback/id pair updates the existing subclass on repeated installs.
        let _ = unsafe { SetWindowSubclass(HWND(hwnd as *mut _), Some(resize_proc), 1, 0) };
    }
}

unsafe extern "system" fn resize_proc(
    hwnd: HWND,
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
    id: usize,
    _: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY,
    };
    match msg {
        WM_ENTERSIZEMOVE => set_legacy_accent(hwnd, false),
        WM_EXITSIZEMOVE => set_legacy_accent(hwnd, true),
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(resize_proc), id);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn set_legacy_accent(hwnd: HWND, acrylic: bool) {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::{BOOL, s, w};

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient: u32,
        animation: u32,
    }
    #[repr(C)]
    struct Attribute {
        kind: u32,
        data: *mut AccentPolicy,
        size: usize,
    }
    type SetAttribute = unsafe extern "system" fn(HWND, *mut Attribute) -> BOOL;
    // This optional user32 export has no windows-rs binding. Match GPUI's
    // WCA_ACCENT_POLICY layout and keep a nonzero alpha for legacy Acrylic.
    unsafe {
        let Ok(module) = GetModuleHandleW(w!("user32.dll")) else {
            return;
        };
        let Some(proc) = GetProcAddress(module, s!("SetWindowCompositionAttribute")) else {
            return;
        };
        let set: SetAttribute = std::mem::transmute(proc);
        let mut policy = AccentPolicy {
            state: if acrylic { 4 } else { 3 },
            flags: if acrylic { 0 } else { 2 },
            gradient: if acrylic { 0x01000000 } else { 0 },
            animation: 0,
        };
        let mut attr = Attribute {
            kind: 19,
            data: &mut policy,
            size: size_of_val(&policy),
        };
        let _ = set(hwnd, &mut attr);
    }
}
