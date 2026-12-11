//! Photoshop PSD / PSB decoding delegated out-of-process to
//! `folderfox-preview-worker` (`FEN-011`).

use std::path::Path;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["psd", "psb"];

pub fn load(path: &Path) -> Result<(Bgra, Info), String> {
    crate::preview_client::psd_load(path)
}
