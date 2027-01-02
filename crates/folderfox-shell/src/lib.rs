//! `folderfox-shell`: the ties of the windows to the desktop: the system's
//! context menu and preview handlers, dragging files out, the wallpaper and
//! accent colour, taking ownership of a file.

pub mod change_owner;
pub mod dragout;
pub mod prevhandler;
pub mod shellmenu;
pub mod sysaccent;
pub mod wallpaper;
pub mod win11_menu;

#[cfg(windows)]
pub(crate) use folderfox_core::{debug_log, i18n};
pub(crate) use folderfox_core::util;
pub(crate) use folderfox_engine::fs;
#[cfg(windows)]
pub(crate) use folderfox_win::winutil;
