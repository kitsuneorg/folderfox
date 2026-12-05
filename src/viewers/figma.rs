//! Figma `.fig` / `.figcraft` rendering delegated out-of-process to
//! `folderfox-preview-worker` (`FEN-011`).

use crate::i18n::tr;
use std::path::Path;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["figcraft", "fig"];

fn translate_info(raw: Vec<(String, String)>) -> Info {
    raw.into_iter()
        .map(|(k, v)| {
            let k = match k.as_str() {
                "Страниц" => tr("Страниц").into(),
                "Фреймов" => tr("Фреймов").into(),
                "Размер холста" => tr("Размер холста").into(),
                _ => k,
            };
            (k, v)
        })
        .collect()
}

/// Renders the first canvas fitted to `side` px.
pub fn render(path: &Path, side: u32) -> Result<(Bgra, Info), String> {
    let side = side.clamp(16, super::DETAIL_SIDE);
    let (bgra, info) = crate::preview_client::figma_render(path, side)?;
    Ok((bgra, translate_info(info)))
}
