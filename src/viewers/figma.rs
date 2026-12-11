//! Figma `.fig` / `.figcraft` rendering delegated out-of-process to
//! `folderfox-preview-worker` (`FEN-011`).

use std::path::Path;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["figcraft", "fig"];

/// Renders the first canvas fitted to `side` px.
pub fn render(path: &Path, side: u32) -> Result<(Bgra, Info), String> {
    let side = side.clamp(16, super::DETAIL_SIDE);
    crate::preview_client::figma_render(path, side)
}
