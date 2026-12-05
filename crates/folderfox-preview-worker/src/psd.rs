//! Craft-PSD `.psd` / `.psb` decoding inside `folderfox-preview-worker`.

use std::path::Path;

use craft_psd::resources::{Thumbnail, ids};
use craft_psd::{ColorMode, FileSource, Head, PsdFile, Source};

const BUDGET: u64 = 512_000_000;
const FULL_SIDE: u32 = 6144;

pub type Bgra = (u32, u32, Vec<u8>);
pub type Info = Vec<(String, String)>;

fn rgba_to_bgra(img: image::RgbaImage) -> Bgra {
    let img = if img.width() > FULL_SIDE || img.height() > FULL_SIDE {
        image::DynamicImage::ImageRgba8(img).thumbnail(FULL_SIDE, FULL_SIDE).to_rgba8()
    } else {
        img
    };
    let (w, h) = img.dimensions();
    let mut px = img.into_raw();
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    (w, h, px)
}

fn mode_name(m: ColorMode) -> String {
    match m {
        ColorMode::Bitmap => "Битовая карта".into(),
        ColorMode::Grayscale => "Градации серого".into(),
        ColorMode::Indexed => "Индексированные цвета".into(),
        ColorMode::Rgb => "RGB".into(),
        ColorMode::Cmyk => "CMYK".into(),
        ColorMode::Multichannel => "Многоканальный".into(),
        ColorMode::Duotone => "Дуплекс".into(),
        ColorMode::Lab => "Lab".into(),
        ColorMode::Unknown(v) => format!("Режим {v}"),
    }
}

fn thumbnail(resources: impl Iterator<Item = (u16, Vec<u8>)>) -> Option<Bgra> {
    for (id, data) in resources {
        if id != ids::THUMBNAIL && id != ids::THUMBNAIL_PS4 {
            continue;
        }
        let Ok(t) = Thumbnail::from_bytes(&data) else { continue };
        if t.format != 1 {
            continue;
        }
        if let Ok(img) = image::load_from_memory_with_format(t.data, image::ImageFormat::Jpeg) {
            return Some(rgba_to_bgra(img.to_rgba8()));
        }
    }
    None
}

fn composite(file: &PsdFile) -> Result<Bgra, String> {
    let h = &file.header;
    let px = u64::from(h.width) * u64::from(h.height);
    if px.saturating_mul(16) > BUDGET {
        return Err("Файл слишком большой для предпросмотра".into());
    }
    let img = file
        .composite_f32_within(BUDGET)
        .map_err(|e| format!("Не удалось декодировать PSD: {e}"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(img.data.len() * 4)
        .map_err(|_| "Файл слишком большой для предпросмотра".to_string())?;
    for p in &img.data {
        for c in p {
            out.push((c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        }
    }
    let rgba = image::RgbaImage::from_raw(img.width, img.height, out)
        .ok_or("Повреждённые данные PSD")?;
    Ok(rgba_to_bgra(rgba))
}

pub fn load(path: &Path) -> Result<(Bgra, Info), String> {
    let src = FileSource::open(path).map_err(|e| format!("Не удалось открыть файл: {e}"))?;
    let source = Source::new(src);
    let head = Head::from_source(&source)
        .map_err(|e| format!("Это не PSD-файл или он повреждён: {e}"))?;
    let hd = &head.header;
    let mut info: Info = vec![
        ("Размер".into(), format!("{} × {}", hd.width, hd.height)),
        ("Цветовой режим".into(), mode_name(hd.color_mode)),
        ("Глубина (бит на канал)".into(), hd.depth.to_string()),
    ];
    if hd.version.is_psb() {
        info.push(("Формат".into(), "PSB".into()));
    }
    let thumb = || {
        thumbnail(
            head.resources
                .iter()
                .filter(|r| r.id == ids::THUMBNAIL || r.id == ids::THUMBNAIL_PS4)
                .map(|r| (r.id, r.data.clone())),
        )
    };

    let px_count = u64::from(hd.width).saturating_mul(u64::from(hd.height));
    if px_count.saturating_mul(16) > BUDGET {
        return match thumb() {
            Some(t) => {
                info.push(("Превью".into(), "встроенная миниатюра".into()));
                Ok((t, info))
            }
            None => Err("Файл слишком большой для предпросмотра".into()),
        };
    }

    let file = PsdFile::from_source(source).ok();
    if let Some(f) = &file {
        let n = f.layers().len();
        if n > 0 {
            info.push(("Слоёв".into(), n.to_string()));
        }
    }
    let merged = match &file {
        Some(f) if f.has_real_merged_data() != Some(false) => composite(f),
        Some(_) => Err("В файле нет итогового изображения".into()),
        None => Err("Не удалось прочитать слои".into()),
    };
    match merged {
        Ok(img) => Ok((img, info)),
        Err(e) => match thumb() {
            Some(t) => {
                info.push(("Превью".into(), "встроенная миниатюра".into()));
                Ok((t, info))
            }
            None => Err(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_psd::{LayerSpec, PixelData, PsdBuilder};

    #[test]
    fn loads_composite() {
        let mut b = PsdBuilder::new(2, 1);
        b.push_layer(LayerSpec::new(
            "Red",
            0,
            0,
            2,
            1,
            PixelData::Rgba8(vec![255, 0, 0, 255, 255, 0, 0, 255]),
        ));
        b.composite(PixelData::Rgba8(vec![255, 0, 0, 255, 0, 0, 255, 255]));
        let bytes = b.to_bytes().unwrap();
        let dir = std::env::temp_dir().join(format!("folderfox-w-psd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.psd");
        std::fs::write(&p, bytes).unwrap();
        let ((w, h, px), info) = load(&p).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(&px[0..4], &[0, 0, 255, 255]);
        assert_eq!(&px[4..8], &[255, 0, 0, 255]);
        assert!(info.iter().any(|(k, v)| k == "Размер" && v == "2 × 1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_garbage() {
        let dir = std::env::temp_dir().join(format!("folderfox-w-psd-g-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("g.psd");
        std::fs::write(&p, b"nonsense").unwrap();
        assert!(load(&p).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
