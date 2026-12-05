//! Photoshop PSD / PSB decoding delegated out-of-process to
//! `folderfox-preview-worker` (`FEN-011`).

use crate::i18n::tr;
use std::path::Path;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["psd", "psb"];

fn translate_info(raw: Vec<(String, String)>) -> Info {
    raw.into_iter()
        .map(|(k, v)| {
            let k = match k.as_str() {
                "Размер" => tr("Размер").into(),
                "Цветовой режим" => tr("Цветовой режим").into(),
                "Глубина (бит на канал)" => tr("Глубина (бит на канал)").into(),
                "Формат" => tr("Формат").into(),
                "Слоёв" => tr("Слоёв").into(),
                "Превью" => tr("Превью").into(),
                _ => k,
            };
            let v = match v.as_str() {
                "Битовая карта" => tr("Битовая карта").into(),
                "Градации серого" => tr("Градации серого").into(),
                "Индексированные цвета" => tr("Индексированные цвета").into(),
                "Многоканальный" => tr("Многоканальный").into(),
                "Дуплекс" => tr("Дуплекс").into(),
                "встроенная миниатюра" => tr("встроенная миниатюра").into(),
                _ => v,
            };
            (k, v)
        })
        .collect()
}

pub fn load(path: &Path) -> Result<(Bgra, Info), String> {
    let (bgra, info) = crate::preview_client::psd_load(path)?;
    Ok((bgra, translate_info(info)))
}
