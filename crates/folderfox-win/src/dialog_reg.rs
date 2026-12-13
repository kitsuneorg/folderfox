//! Per-user HKCU registration of `folderfox_dialog.dll` as Windows' Open/Save
//! File Dialog COM server (`FileOpenDialog` and `FileSaveDialog`), with safe
//! copy-aside to `%LOCALAPPDATA%\FolderFox\dialog\<ver>\`, `icacls` grants for UWP
//! / AppContainer apps (`ALL APPLICATION PACKAGES`), and dangling-DLL self-healing.

use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::core::PCWSTR;

use crate::wide::{from_wide, wide};

pub const DLL_NAME: &str = "folderfox_dialog.dll";
const CLSID_OPEN: &str = "{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}";
const CLSID_SAVE: &str = "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}";

fn inproc_key(clsid: &str) -> String {
    format!(r"Software\Classes\CLSID\{clsid}\InprocServer32")
}

fn clsid_key(clsid: &str) -> String {
    format!(r"Software\Classes\CLSID\{clsid}")
}

/// True if FolderFox is currently registered for Windows Open/Save dialogs.
pub fn is_enabled() -> bool {
    [CLSID_OPEN, CLSID_SAVE].iter().all(|c| {
        registered_path(c)
            .is_some_and(|p| p.to_ascii_lowercase().contains("folderfox_dialog.dll") && Path::new(&p).is_file())
    })
}

/// Copies `folderfox_dialog.dll` next to `folderfox.exe` into `%LOCALAPPDATA%\FolderFox\dialog\<ver>\`,
/// grants RX to `ALL APPLICATION PACKAGES` (so UWP/Store pickers like Snipping Tool work),
/// writes `folderfox-exe.txt`, and registers HKCU COM entries.
pub fn enable(folderfox_exe: &Path) -> Result<(), String> {
    let src_dll = folderfox_exe.with_file_name(DLL_NAME);
    if !src_dll.is_file() {
        return Err(format!("Не найден {DLL_NAME} рядом с folderfox.exe"));
    }
    let local = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA не задан")?;
    let meta = std::fs::metadata(&src_dll).map_err(|e| e.to_string())?;
    let stamp = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let dir = PathBuf::from(local)
        .join("FolderFox")
        .join("dialog")
        .join(format!("{}-{:x}-{:x}", env!("CARGO_PKG_VERSION"), meta.len(), stamp));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    grant_app_packages(&dir);

    let dst_dll = dir.join(DLL_NAME);
    if !dst_dll.exists() {
        let part = dir.join("folderfox_dialog.dll.part");
        std::fs::copy(&src_dll, &part).map_err(|e| e.to_string())?;
        std::fs::rename(&part, &dst_dll).map_err(|e| e.to_string())?;
    }
    std::fs::write(dir.join("folderfox-exe.txt"), folderfox_exe.display().to_string())
        .map_err(|e| e.to_string())?;

    let dll_str = dst_dll.display().to_string();
    for clsid in [CLSID_OPEN, CLSID_SAVE] {
        write_inproc(clsid, &dll_str)?;
    }
    Ok(())
}

/// Removes HKCU COM registrations, restoring Windows' built-in Open/Save dialogs.
pub fn disable() -> Result<(), String> {
    for clsid in [CLSID_OPEN, CLSID_SAVE] {
        if registered_path(clsid)
            .is_some_and(|p| p.to_ascii_lowercase().contains("folderfox_dialog.dll"))
        {
            let k = wide(clsid_key(clsid));
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
        }
    }
    Ok(())
}

/// Decides whether `heal_on_startup` should touch an existing registration.
/// If another working installation owns a live DLL, a second/portable copy must leave it alone.
fn should_refresh_owner(reg_dll: &Path, current_exe: &Path) -> bool {
    if !reg_dll.is_file() {
        return true; // broken/dangling registration
    }
    let owner_txt = reg_dll.with_file_name("folderfox-exe.txt");
    let Ok(owner) = std::fs::read_to_string(&owner_txt) else {
        return false; // live DLL with unknown owner: keep working registration intact
    };
    let owner_path = PathBuf::from(owner.trim());
    if owner_path.as_os_str().is_empty() || !owner_path.is_file() {
        return true; // previous owner installation is gone
    }
    owner_path.to_string_lossy().eq_ignore_ascii_case(&current_exe.to_string_lossy())
}

/// Self-heal on startup: if registered to a missing DLL, either re-register to
/// this build's DLL or cleanly remove the dangling registration so other apps
/// never crash on Open/Save. Never disrupts another working installation.
pub fn heal_on_startup(folderfox_exe: &Path) {
    let paths: Vec<String> = [CLSID_OPEN, CLSID_SAVE]
        .iter()
        .filter_map(|c| registered_path(c))
        .filter(|p| p.to_ascii_lowercase().contains("folderfox_dialog.dll"))
        .collect();
    if paths.is_empty() {
        return; // feature disabled: never register from here
    }
    if paths.len() == 2 {
        let all_live = paths.iter().all(|p| Path::new(p).is_file());
        let same_owner = paths.iter().all(|p| should_refresh_owner(Path::new(p), folderfox_exe));
        if all_live && !same_owner {
            return; // another working installation owns the registration: leave it intact
        }
        if enable(folderfox_exe).is_err() && !all_live {
            // Only drop the registration if the existing DLL is genuinely missing/dangling.
            let _ = disable();
        }
    } else {
        // Half-registered leftover: do not complete it, remove it.
        let _ = disable();
    }
}

fn grant_app_packages(dir: &Path) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let icacls = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("icacls.exe");
    let _ = std::process::Command::new(icacls)
        .arg(dir)
        .args(["/grant", "*S-1-15-2-1:(OI)(CI)(RX)", "*S-1-15-2-2:(OI)(CI)(RX)"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

fn registered_path(clsid: &str) -> Option<String> {
    let k = wide(inproc_key(clsid));
    let mut h = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), Some(0), KEY_READ, &mut h) }
        .ok()
        .ok()?;
    let empty = wide("");
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    let ok = unsafe { RegQueryValueExW(h, PCWSTR(empty.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) };
    if ok.is_err() || len < 2 {
        unsafe { let _ = RegCloseKey(h); }
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let ok = unsafe {
        RegQueryValueExW(
            h,
            PCWSTR(empty.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    unsafe { let _ = RegCloseKey(h); }
    if ok.is_err() {
        return None;
    }
    let words: Vec<u16> = buf
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(from_wide(&words))
}

fn write_inproc(clsid: &str, dll_path: &str) -> Result<(), String> {
    let k = wide(inproc_key(clsid));
    let mut h = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h,
            None,
        )
    }
    .ok()
    .map_err(|e| e.to_string())?;
    let set_sz = |name: &str, val: &str| -> Result<(), String> {
        let nw = wide(name);
        let vw = wide(val);
        let bytes = unsafe { std::slice::from_raw_parts(vw.as_ptr() as *const u8, vw.len() * 2) };
        unsafe { RegSetValueExW(h, PCWSTR(nw.as_ptr()), None, REG_SZ, Some(bytes)) }
            .ok()
            .map_err(|e| e.to_string())
    };
    let r1 = set_sz("", dll_path);
    let r2 = set_sz("ThreadingModel", "Apartment");
    unsafe { let _ = RegCloseKey(h); }
    r1?;
    r2
}
