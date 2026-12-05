//! Opens media files in packaged Windows apps (Photos, Media Player) together
//! with their folder's neighboring files via WinRT
//! `LauncherOptions.NeighboringFilesQuery` so Previous / Next buttons work
//! identically to Explorer!
//!
//! Runs inside a short-lived helper (`folderfox.exe --open-with-folder <file> <prop> <1|0>`)
//! that exits right after launch so Photos enumerates the sibling files cleanly.

use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Storage::Search::{CommonFileQuery, FolderDepth, QueryOptions, SortEntry};
use windows::Storage::{StorageFile, StorageFolder};
use windows::System::{Launcher, LauncherOptions};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_PROGID, AssocQueryStringW};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};
use windows_collections::IIterable;

use crate::wide::{from_wide, wide};

pub const HELPER_ARG: &str = "--open-with-folder";

/// True when `path`'s default handler is Windows Photos, Media Player, or Movies & TV.
pub fn opens_in_windows_media_app(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let dot_ext = wide(format!(".{ext}"));
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN,
            ASSOCSTR_PROGID,
            PCWSTR(dot_ext.as_ptr()),
            w!("open"),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if ok.is_err() {
        return false;
    }
    let progid = from_wide(&buf);
    if !progid.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("appx")) {
        return false;
    }
    let Some(aumid) = reg_str_hkcr(&format!(r"{progid}\Application"), "AppUserModelID") else {
        return false;
    };
    let fam = aumid.split('!').next().unwrap_or("").to_ascii_lowercase();
    [
        "microsoft.windows.photos_",
        "microsoft.photoslegacy_",
        "microsoft.zunemusic_",
        "microsoft.zunevideo_",
    ]
    .iter()
    .any(|prefix| fam.starts_with(prefix))
}

fn reg_str_hkcr(sub: &str, val: &str) -> Option<String> {
    let sw = wide(sub);
    let mut h = windows::Win32::System::Registry::HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, PCWSTR(sw.as_ptr()), Some(0), KEY_READ, &mut h) }
        .ok()
        .ok()?;
    let vw = wide(val);
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    let r = unsafe { RegQueryValueExW(h, PCWSTR(vw.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) };
    if r.is_err() || len < 2 {
        unsafe { let _ = RegCloseKey(h); }
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let r = unsafe {
        RegQueryValueExW(
            h,
            PCWSTR(vw.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    unsafe { let _ = RegCloseKey(h); }
    if r.is_err() {
        return None;
    }
    let words: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(from_wide(&words))
}

/// Spawns `folderfox.exe --open-with-folder <path> <sort_prop> <1|0>` and waits briefly.
pub fn launch_with_neighbours(path: &Path, sort_property: &str, ascending: bool) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = std::process::Command::new(exe)
        .arg(HELPER_ARG)
        .arg(path)
        .arg(sort_property)
        .arg(if ascending { "1" } else { "0" })
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            return if st.success() { Ok(()) } else { Err("helper exited with error".into()) };
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            return Err("helper timed out".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Entrypoint for `--open-with-folder <file> <property> <1|0>`.
pub fn helper_main() -> i32 {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let (Some(path), Some(prop), Some(asc)) = (args.get(2), args.get(3), args.get(4)) else {
        return 2;
    };
    let prop_s = prop.to_string_lossy();
    match launch_here(Path::new(path), &prop_s, asc.to_string_lossy() == "1") {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn launch_here(path: &Path, property: &str, ascending: bool) -> Result<(), String> {
    let dir = path.parent().ok_or("no parent dir")?;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let res = (|| -> windows::core::Result<()> {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
        let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(dir.as_os_str()))?.join()?;
        let empty_filter: IIterable<HSTRING> = Vec::<HSTRING>::new().into();
        let opts = QueryOptions::CreateCommonFileQuery(CommonFileQuery::DefaultQuery, &empty_filter)?;
        opts.SetFolderDepth(FolderDepth::Shallow)?;
        let order = opts.SortOrder()?;
        order.Clear()?;
        order.Append(&SortEntry {
            PropertyName: HSTRING::from(property),
            AscendingOrder: ascending,
        })?;
        let query = folder.CreateFileQueryWithOptions(&opts)?;
        let launch = LauncherOptions::new()?;
        launch.SetNeighboringFilesQuery(&query)?;
        let _ = Launcher::LaunchFileWithOptionsAsync(&file, &launch)?.join()?;
        Ok(())
    })();
    unsafe { CoUninitialize() };
    res.map_err(|e| e.to_string())
}
