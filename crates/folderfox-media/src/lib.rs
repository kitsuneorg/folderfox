//! `folderfox-media`: reading files to show what is in them, without any UI:
//! the format readers (`viewers`), the client of the isolated preview worker,
//! photo codecs, 3D models, thumbnails, portable metadata and text search in
//! files.
//!
//! What only the program knows is handed in once at startup: `hooks::init`.
//! Almost everything here blocks: never call it on the GPUI UI thread.
//!
//! `folderfox-preview-worker` is a workspace of its own and includes
//! `viewers/{av1_pipe,numfmt,regular,spreadsheet}.rs` by path: those files use
//! nothing of this crate.

pub mod content_search;
pub mod hooks;
pub mod model3d;
pub mod photo_codecs;
pub mod portable_props;
pub mod preview_client;
pub mod preview_decode;
pub mod preview_kinds;
pub mod preview_thumbs;
pub mod util;
pub mod viewers;
pub mod waveform;

pub(crate) use folderfox_core::{i18n, perf};
pub(crate) use folderfox_engine::{fs, portable};
#[cfg(windows)]
pub(crate) use folderfox_win::winutil;
