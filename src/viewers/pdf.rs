//! PDF pages delegated out-of-process to `folderfox-preview-worker` (`hayro`, `FEN-011`).
//! Adobe Illustrator files saved with PDF compatibility open too.

use crate::i18n::tr;
use std::path::Path;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["pdf", "ai"];

fn translate_info(raw: Vec<(String, String)>) -> Info {
    raw.into_iter()
        .map(|(k, v)| {
            let k = match k.as_str() {
                "Страниц" => tr("Страниц").into(),
                "Формат страницы" => tr("Формат страницы").into(),
                "Название" => tr("Название").into(),
                "Автор" => tr("Автор").into(),
                "Тема" => tr("Тема").into(),
                "Создан в" => tr("Создан в").into(),
                "PDF из" => tr("PDF из").into(),
                "Дата" => tr("Дата").into(),
                _ => k,
            };
            (k, v)
        })
        .collect()
}

pub fn clear_cache() {
    crate::preview_client::pdf_clear_cache();
}

/// Page count and document properties.
pub fn info(path: &Path) -> Result<(usize, Info), String> {
    let (pages, info) = crate::preview_client::pdf_info(path)?;
    Ok((pages, translate_info(info)))
}

/// Page count only, on the lightweight metadata worker slot.
pub fn info_light(path: &Path) -> Result<usize, String> {
    crate::preview_client::pdf_page_count_light(path)
}

/// Renders page `index` (0-based) so that its longer side is about `side` px.
pub fn render_page(path: &Path, index: usize, side: u32) -> Result<Bgra, String> {
    let side = side.clamp(16, super::DETAIL_SIDE);
    let (pw, ph, mut px) = crate::preview_client::pdf_render_page_rgba(path, index, side)?;
    super::util::swap_rb_in_place(&mut px);
    Ok((pw, ph, px))
}

/// Renders the part `r` of page `index` (left, top, right, bottom as
/// fractions of the page) into `out_w` × `out_h` pixels: the loupe's
/// sharp view of a zoomed page.
pub fn render_region(path: &Path, index: usize, r: [f32; 4], out_w: u32, out_h: u32) -> Result<Bgra, String> {
    let (out_w, out_h) = (out_w.min(super::DETAIL_SIDE), out_h.min(super::DETAIL_SIDE));
    crate::preview_client::pdf_render_region(path, index, r, out_w, out_h)
}
