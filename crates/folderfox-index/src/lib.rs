//! `folderfox-index`: FolderFox's own file index, without any UI.
//!
//! What only the program knows is handed in once at startup:
//! `index::set_external_build` and, on Windows, `index::set_fixed_drives`
//! (also in the elevated `--mft-build` process).

pub mod agent;
pub mod fold;
pub mod folder_sizes;
pub mod index;
pub mod index_changes;
pub mod mft_build;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod ntfs_scan;
pub mod removable;

pub use fold::{flip_en_ru_layout, fold_for_search};

pub(crate) use folderfox_core::{debug_log, i18n, util};
