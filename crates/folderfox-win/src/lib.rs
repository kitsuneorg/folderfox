//! `folderfox-win`: Windows platform layer for FolderFox.
//!
//! Every function here may block (disk, network, Shell COM). Never invoke these
//! on the GPUI UI thread.

pub mod archiver_drop;
#[cfg(windows)]
pub mod assoc;
#[cfg(windows)]
pub mod dialog_reg;
#[cfg(windows)]
pub mod explorer_catch;
#[cfg(windows)]
pub mod fast_recycle;
#[cfg(windows)]
pub mod fastcopy;
#[cfg(any(windows, test))]
mod copy_workers;
#[cfg(windows)]
pub mod fastdelete;
#[cfg(windows)]
pub mod journal;
#[cfg(windows)]
pub mod localized;
#[cfg(windows)]
pub mod lockers;
#[cfg(windows)]
pub mod memory;
#[cfg(windows)]
pub mod mft;
#[cfg(windows)]
pub mod nameindex;
#[cfg(windows)]
pub mod neighbours;
#[cfg(windows)]
pub mod netprobe;
#[cfg(windows)]
pub mod ownfolder;
#[cfg(windows)]
pub mod pkgverbs;
#[cfg(windows)]
pub mod propcols;
#[cfg(windows)]
pub mod recycle;
#[cfg(windows)]
pub mod removal;
#[cfg(windows)]
pub mod shell_window;
#[cfg(windows)]
pub mod sta;
#[cfg(windows)]
pub mod syncroots;
#[cfg(windows)]
pub mod taskbar_progress;
#[cfg(windows)]
pub mod toast;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod usn;
#[cfg(windows)]
pub mod vault;
#[cfg(windows)]
pub mod vfiles;
pub mod vss;
#[cfg(windows)]
pub mod wallpaper;
#[cfg(windows)]
pub mod wide;
#[cfg(windows)]
pub mod win_extras;

#[cfg(not(windows))]
pub mod win_extras {
    pub fn windows_build_number() -> u32 {
        0
    }

    pub fn apply_acrylic_backdrop(_hwnd: isize) -> bool {
        false
    }

    pub fn install_legacy_acrylic_resize_pause(_hwnd: isize) {}
}

/// Returns `true` when either Alt key (`VK_MENU`) is currently held down at
/// the OS level. Used on Windows so external OLE drops cannot miss Alt even
/// when GPUI's cached `window.modifiers()` is stale.
#[cfg(windows)]
pub fn alt_key_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
    unsafe { (GetAsyncKeyState(i32::from(VK_MENU.0)) as u16) & 0x8000 != 0 }
}

#[cfg(not(windows))]
pub fn alt_key_down() -> bool {
    false
}
