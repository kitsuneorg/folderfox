//! `folderfox-win`: Windows platform layer for FolderFox.
//!
//! Every function here may block (disk, network, Shell COM). Never invoke these
//! on the GPUI UI thread.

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
#[cfg(windows)]
pub mod wide;
#[cfg(windows)]
pub mod win_extras;
