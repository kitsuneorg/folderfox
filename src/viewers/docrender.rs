//! Word and PowerPoint document rendering delegated out-of-process to
//! `folderfox-preview-worker` (`FEN-011`).

use std::path::Path;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &[
    "docx", "docm", "dotx", "dotm", "doc", "odt", "ott", "rtf", "pptx", "pptm", "ppsx", "potx",
    "ppt", "pps",
];

pub fn clear_cache() {
    crate::preview_client::doc_clear_cache();
}

/// Page or slide count and document properties.
pub fn open(path: &Path) -> Result<(usize, Info), String> {
    crate::preview_client::doc_open(path)
}

/// Renders page or slide `index` (0-based) so that its longer side is about
/// `side` px, on a white background.
pub fn render_page(path: &Path, index: usize, side: u32) -> Result<Bgra, String> {
    let side = side.clamp(16, super::DETAIL_SIDE);
    crate::preview_client::doc_render_page(path, index, side)
}
