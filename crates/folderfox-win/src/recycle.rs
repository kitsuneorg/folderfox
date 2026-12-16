//! Windows Recycle Bin browsing, restore, empty, and per-drive settings.

use std::path::PathBuf;
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    IEnumIDList, IShellFolder, IShellFolder2, SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN,
    SHCONTF_NONFOLDERS, SHEmptyRecycleBinW, SHGDN_FORPARSING, SHGDN_INFOLDER, SHGetDesktopFolder,
    SHGetKnownFolderIDList, SHQueryRecycleBinW, SHQUERYRBINFO, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHERB_NOSOUND, StrRetToStrW, FOLDERID_RecycleBinFolder,
};
use windows::core::{Interface as _, PCWSTR, PWSTR};

#[derive(Clone, Debug)]
pub struct BinItem {
    pub name: String,
    /// Full parsing path inside `$Recycle.Bin` (used to restore or delete permanently).
    pub bin_path: PathBuf,
    pub original_dir: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BinSummary {
    pub items: u64,
    pub bytes: u64,
}

/// Queries total items and bytes in the Recycle Bin across all drives.
pub fn summary() -> BinSummary {
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    if unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.is_ok() {
        BinSummary {
            items: info.i64NumItems.max(0) as u64,
            bytes: info.i64Size.max(0) as u64,
        }
    } else {
        BinSummary::default()
    }
}

/// Lists all items currently in the Windows Recycle Bin (runs on STA thread).
pub fn list_items() -> Result<Vec<BinItem>, String> {
    crate::sta::call(Duration::from_secs(5), Duration::from_secs(10), |_| unsafe {
        let pidl = SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None)
            .map_err(|e| e.to_string())?;
        let desktop = SHGetDesktopFolder().map_err(|e| e.to_string())?;
        let folder: IShellFolder = desktop.BindToObject(pidl, None).map_err(|e| e.to_string())?;
        CoTaskMemFree(Some(pidl as *const _));

        let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
        let mut en: Option<IEnumIDList> = None;
        folder
            .EnumObjects(HWND::default(), flags, &mut en)
            .ok()
            .map_err(|e| e.to_string())?;
        let Some(en) = en else {
            return Ok(Vec::new());
        };
        let details: Option<IShellFolder2> = folder.cast().ok();
        let mut out = Vec::new();
        loop {
            let mut item = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut got = 0u32;
            if en.Next(&mut item, Some(&mut got)).is_err() || got == 0 || item[0].is_null() {
                break;
            }
            let child = item[0] as *const ITEMIDLIST;
            let name = display_name(&folder, child, SHGDN_INFOLDER.0).unwrap_or_default();
            let bin_path = display_name(&folder, child, SHGDN_FORPARSING.0)
                .map(PathBuf::from)
                .unwrap_or_default();
            let meta = std::fs::symlink_metadata(&bin_path).ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            let size = meta.as_ref().map_or(0, |m| if m.is_dir() { 0 } else { m.len() });
            // Column 1 in Recycle Bin shell folder is "Original Location".
            let original_dir = details
                .as_ref()
                .and_then(|d| {
                    let mut sd = windows::Win32::UI::Shell::Common::SHELLDETAILS::default();
                    d.GetDetailsOf(child, 1, &mut sd).ok()?;
                    let mut p = PWSTR::null();
                    let mut sr = sd.str;
                    StrRetToStrW(&mut sr, Some(child), &mut p).ok()?;
                    let s = p.to_string().ok();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
                .unwrap_or_default();
            CoTaskMemFree(Some(item[0] as *const _));
            out.push(BinItem { name, bin_path, original_dir, size, is_dir });
        }
        Ok(out)
    })
    .map_err(|e| format!("STA error: {e:?}"))?
}

fn valid_restore_component(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        && !seg.ends_with([' ', '.'])
}

fn valid_restore_dir(dir: &str) -> bool {
    let b = dir.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return false;
    }
    let rest = &dir[3..];
    if rest.is_empty() {
        return true;
    }
    let rest = rest.strip_suffix('\\').unwrap_or(rest);
    !rest.is_empty() && !rest.ends_with('\\') && rest.split('\\').all(valid_restore_component)
}

/// Restores a single Recycle Bin item back to its original location by moving
/// it out of `$Recycle.Bin` and cleaning its `$I` metadata file.
pub fn restore_item(item: &BinItem) -> Result<(), String> {
    if !valid_restore_dir(&item.original_dir) || !valid_restore_component(&item.name) {
        return Err("Неизвестный исходный путь элемента".into());
    }
    let dest_dir = PathBuf::from(&item.original_dir);
    std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let mut target = dest_dir.join(&item.name);
    if target.exists() {
        for n in 2..1000u32 {
            let cand = dest_dir.join(folderfox_core::transfer::numbered_name(
                &item.name,
                item.is_dir,
                n,
            ));
            if !cand.exists() {
                target = cand;
                break;
            }
        }
    }
    std::fs::rename(&item.bin_path, &target).map_err(|e| e.to_string())?;
    // Best-effort removal of corresponding `$Ixxxxxx` metadata file.
    if let Some(fname) = item.bin_path.file_name().and_then(|n| n.to_str())
        && let Some(rest) = fname.strip_prefix("$R")
    {
        let _ = std::fs::remove_file(item.bin_path.with_file_name(format!("$I{rest}")));
    }
    Ok(())
}

/// Empties the Recycle Bin quietly.
pub fn empty_all() -> Result<(), String> {
    crate::sta::call(Duration::from_secs(5), Duration::from_secs(30), |owner| unsafe {
        SHEmptyRecycleBinW(
            Some(owner),
            PCWSTR::null(),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
        .map_err(|e| e.to_string())
    })
    .map_err(|e| format!("STA error: {e:?}"))?
}

unsafe fn display_name(folder: &IShellFolder, child: *const ITEMIDLIST, flags: u32) -> Option<String> {
    let mut sr = STRRET::default();
    unsafe {
        folder
            .GetDisplayNameOf(child, windows::Win32::UI::Shell::SHGDNF(flags as _), &mut sr)
            .ok()?;
        let mut p = PWSTR::null();
        StrRetToStrW(&mut sr, Some(child), &mut p).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_paths_are_validated() {
        assert!(valid_restore_dir("C:\\"));
        assert!(valid_restore_dir("C:\\docs"));
        assert!(valid_restore_dir("C:\\docs\\sub"));
        assert!(valid_restore_dir("C:"));
        for bad in ["", "C", "C:docs", "C:/docs", "\\server\\share", "C:\\docs\\..\\x", "C:\\docs\\a:b", "C:\\docs\\a "]
        {
            assert!(!valid_restore_dir(bad), "{bad:?}");
        }
        assert!(valid_restore_component("a.txt"));
        for bad in ["", ".", "..", "a/b", "a\\b", "a:b", "a\0b", "a "]
        {
            assert!(!valid_restore_component(bad), "{bad:?}");
        }
    }
}
