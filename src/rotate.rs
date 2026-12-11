//! Rotates image files 90° clockwise or counter-clockwise (atomic replace).

use std::path::Path;

/// Rotates an image file by 90° clockwise (`cw == true`) or counter-clockwise.
pub fn rotate_90(path: &Path, cw: bool) -> Result<(), String> {
    let fmt = image::ImageFormat::from_path(path).map_err(|e| crate::i18n::trf("Неизвестный формат: {}", &[&e]))?;
    let img = image::open(path).map_err(|e| crate::i18n::trf("Не удалось открыть изображение: {}", &[&crate::i18n::say(&e)]))?;
    let rotated = if cw { img.rotate90() } else { img.rotate270() };

    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("img");
    let tmp = path.with_file_name(format!(".{stem}.{}.rot.tmp", std::process::id()));
    let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    if let Err(e) = rotated.write_to(&mut out, fmt) {
        drop(out);
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::i18n::trf("Не удалось сохранить изображение: {}", &[&crate::i18n::say(&e)]));
    }
    drop(out);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}
