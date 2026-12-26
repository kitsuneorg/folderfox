//! Desktop wallpaper discovery for Windows.
//!
//! Queries the active wallpaper through `IDesktopWallpaper` on a short-lived
//! COM STA thread, falling back to the system `TranscodedWallpaper` cache file.
//! Never blocks GPUI's UI thread (call from a background worker).

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};
use windows::core::PCWSTR;

/// Releases COM on thread exit if `CoInitializeEx` succeeded.
struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// True when `path` is a local regular file that is safe to read (not a cloud placeholder).
fn usable_wallpaper(path: &Path) -> bool {
    if path.as_os_str().is_empty() || !path.is_absolute() || !path.is_file() {
        return false;
    }
    !crate::syncroots::is_placeholder_path(path)
}

/// Asks `IDesktopWallpaper` on a dedicated STA thread for the current wallpaper.
fn query_desktop_wallpaper() -> Option<PathBuf> {
    let handle = std::thread::Builder::new()
        .name("folderfox-wallpaper".into())
        .spawn(move || -> Option<PathBuf> {
            let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
            if !initialized {
                return None;
            }
            let _guard = ComGuard(true);
            let wallpaper: IDesktopWallpaper =
                unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }.ok()?;
            let raw = unsafe { wallpaper.GetWallpaper(PCWSTR::null()) }.ok()?;
            if raw.is_null() {
                return None;
            }
            let text = unsafe { raw.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(raw.0 as *const _)) };
            let text = text?;
            let path = PathBuf::from(text);
            usable_wallpaper(&path).then_some(path)
        })
        .ok()?;
    handle.join().ok().flatten()
}

/// Fallback: the Windows theme's transcoded wallpaper copy.
fn transcoded_wallpaper() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let path = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Themes")
        .join("TranscodedWallpaper");
    usable_wallpaper(&path).then_some(path)
}

/// Resolves the current desktop wallpaper to an existing local image file.
///
/// Returns `None` when the shell gives no path, the path points to a cloud-only
/// placeholder, or any COM call fails.
pub fn current_wallpaper_path() -> Option<PathBuf> {
    query_desktop_wallpaper().or_else(transcoded_wallpaper)
}
