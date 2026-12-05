//! Font specimen: a transparent picture of sample text rendered with
//! `ab_glyph`, plus name-table info from `ttf-parser`.

use crate::i18n::{tr, trf};
use std::path::Path;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["ttf", "otf", "ttc", "otc"];

/// Drawn three times larger than shown, so the loupe has pixels to show.
const K: f32 = 3.0;
const WIDTH: u32 = 2700;
const MARGIN: f32 = 24.0 * K;
const MAX_FILE: u64 = 256 << 20;
const MAX_HEIGHT: u32 = 9000;

const RU: &str = "Съешь же ещё этих мягких французских булок, да выпей чаю.";
const EN: &str = "The quick brown fox jumps over the lazy dog";
const ALPHABET: &str = "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ abcdefghijklmnopqrstuvwxyz 0123456789 !?.,:;()";

struct Line {
    text: String,
    px: f32,
    /// Extra gap above the line.
    gap: f32,
}

fn name_of(face: &ttf_parser::Face, id: u16) -> Option<String> {
    face.names()
        .into_iter()
        .filter(|n| n.name_id == id)
        // Prefer Windows Unicode names (they decode reliably).
        .filter_map(|n| n.to_string().map(|s| (n.is_unicode(), s)))
        .filter(|(_, s)| !s.trim().is_empty())
        .min_by_key(|(uni, _)| !*uni)
        .map(|(_, s)| s.trim().to_string())
}

fn collection_count(data: &[u8]) -> Option<u32> {
    (data.get(..4)? == b"ttcf").then(|| data.get(8..12).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])))?
}

/// Advance width of `s` at `scale`, with kerning.
fn text_width<F: Font>(font: &impl ScaleFont<F>, s: &str) -> f32 {
    let mut w = 0.0;
    let mut prev = None;
    for c in s.chars() {
        let id = font.glyph_id(c);
        if let Some(p) = prev {
            w += font.kern(p, id);
        }
        w += font.h_advance(id);
        prev = Some(id);
    }
    w
}

/// Greedy word wrap into lines no wider than `max`.
fn wrap<F: Font>(font: &impl ScaleFont<F>, s: &str, max: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split(' ') {
        let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if cur.is_empty() || text_width(font, &cand) <= max {
            cur = cand;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

pub fn load(path: &Path, fg: [u8; 3]) -> Result<(Bgra, Info), String> {
    let data = crate::util::read_limited(path, MAX_FILE)?;
    let font = FontRef::try_from_slice_and_index(&data, 0).map_err(|_| tr("Это не шрифт или файл повреждён").to_string())?;
    let face = ttf_parser::Face::parse(&data, 0).map_err(|_| tr("Не удалось прочитать таблицы шрифта").to_string())?;

    let family = name_of(&face, 16).or_else(|| name_of(&face, 1)).unwrap_or_else(|| {
        path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    });
    let subfamily = name_of(&face, 17).or_else(|| name_of(&face, 2));
    let mut info = Info::new();
    info.push((tr("Семейство").into(), family.clone()));
    if let Some(s) = subfamily {
        info.push((tr("Начертание").into(), s));
    }
    if let Some(v) = name_of(&face, 5) {
        info.push((tr("Версия").into(), v));
    }
    info.push((tr("Глифов").into(), face.number_of_glyphs().to_string()));
    let kind = if face.tables().cff.is_some() || face.tables().cff2.is_some() { "OpenType CFF" } else { "TrueType" };
    let format = match collection_count(&data) {
        Some(n) => trf("коллекция, шрифтов: {}", &[&n]),
        None => kind.to_string(),
    };
    info.push((tr("Формат").into(), format));

    // Specimen text.
    let mut lines = vec![Line { text: family, px: 40.0, gap: 0.0 }];
    lines.push(Line { text: RU.into(), px: 28.0, gap: 22.0 });
    lines.push(Line { text: EN.into(), px: 28.0, gap: 8.0 });
    lines.push(Line { text: ALPHABET.into(), px: 20.0, gap: 18.0 });
    for (i, px) in [12.0f32, 16.0, 24.0, 36.0, 48.0, 72.0].into_iter().enumerate() {
        lines.push(Line { text: "FolderFox".into(), px, gap: if i == 0 { 22.0 } else { 6.0 } });
    }

    for l in &mut lines {
        l.px *= K;
        l.gap *= K;
    }
    // Layout: (text, px, baseline y).
    let max_w = WIDTH as f32 - 2.0 * MARGIN;
    let mut placed: Vec<(String, f32, f32)> = Vec::new();
    let mut y = MARGIN;
    let mut bottom = MARGIN;
    'layout: for l in &lines {
        let scaled = font.as_scaled(PxScale::from(l.px));
        let line_h = scaled.ascent() - scaled.descent() + scaled.line_gap().max(0.0);
        y += l.gap;
        for part in wrap(&scaled, &l.text, max_w) {
            if y > MAX_HEIGHT as f32 {
                break 'layout;
            }
            let baseline = y + scaled.ascent();
            placed.push((part, l.px, baseline));
            y += line_h;
            bottom = baseline - scaled.descent();
        }
    }
    let height = ((bottom + MARGIN).ceil() as u32).clamp(1, MAX_HEIGHT);
    let mut px = vec![0u8; (WIDTH * height * 4) as usize];

    for (text, size, baseline) in &placed {
        let scaled = font.as_scaled(PxScale::from(*size));
        let mut x = MARGIN;
        let mut prev = None;
        for c in text.chars() {
            if c.is_control() {
                continue;
            }
            let id = scaled.glyph_id(c);
            if let Some(p) = prev {
                x += scaled.kern(p, id);
            }
            let glyph = id.with_scale_and_position(PxScale::from(*size), ab_glyph::point(x, *baseline));
            if let Some(og) = font.outline_glyph(glyph) {
                let b = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let (ix, iy) = (b.min.x as i64 + i64::from(gx), b.min.y as i64 + i64::from(gy));
                    if ix < 0 || iy < 0 || ix >= i64::from(WIDTH) || iy >= i64::from(height) {
                        return;
                    }
                    let o = ((iy as u32 * WIDTH + ix as u32) * 4) as usize;
                    let old = f32::from(px[o + 3]) / 255.0;
                    let a = (old + cov.clamp(0.0, 1.0) * (1.0 - old)).clamp(0.0, 1.0);
                    px[o] = fg[2];
                    px[o + 1] = fg[1];
                    px[o + 2] = fg[0];
                    px[o + 3] = (a * 255.0 + 0.5) as u8;
                });
            }
            x += scaled.h_advance(id);
            prev = Some(id);
        }
    }
    Ok(((WIDTH, height, px), info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_is_error() {
        let dir = std::env::temp_dir().join(format!("folderfox-font-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.ttf");
        std::fs::write(&p, b"this is not a font file at all, really").unwrap();
        assert!(load(&p, [255, 255, 255]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn collection_header() {
        let mut d = b"ttcf".to_vec();
        d.extend([0, 1, 0, 0, 0, 0, 0, 3]);
        assert_eq!(collection_count(&d), Some(3));
        assert_eq!(collection_count(b"\0\x01\0\0abcdefgh"), None);
    }

    /// Renders with a system font when one is available (skipped otherwise).
    #[test]
    fn renders_system_font() {
        let candidates = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ];
        let Some(p) = candidates.iter().map(Path::new).find(|p| p.exists()) else { return };
        let ((w, h, px), info) = load(p, [10, 20, 30]).unwrap();
        assert_eq!(w, WIDTH);
        assert!(h > 100 && h <= MAX_HEIGHT);
        assert!(px.as_chunks::<4>().0.iter().any(|p| p[3] > 200 && p[2] == 10 && p[0] == 30));
        assert!(info.iter().any(|(k, _)| k == "Семейство"));
    }
}
