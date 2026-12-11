//! SVG drawn with resvg (the same renderer GPUI uses) at the preview's size,
//! with system fonts for text.

use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["svg", "svgz"];

/// Largest SVG source read (svgz is unpacked by usvg itself).
const MAX_BYTES: u64 = 64 << 20;

struct CachedSvg {
    path: PathBuf,
    stamp: (u64, Option<SystemTime>),
    tree: Arc<resvg::usvg::Tree>,
}

static CACHE: Mutex<Option<CachedSvg>> = Mutex::new(None);

pub fn clear_cache() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The system fonts. Linux seldom has Times New Roman or Arial, the defaults
/// of the library, and text that names no font would not be drawn at all.
fn fonts() -> resvg::usvg::fontdb::Database {
    use resvg::usvg::fontdb::{Database, Family, Query};
    fn has(db: &Database, family: Family) -> bool {
        db.query(&Query { families: &[family], ..Default::default() }).is_some()
    }
    fn pick(db: &Database, names: &[&str]) -> Option<String> {
        let known = names.iter().find(|n| has(db, Family::Name(n))).map(|n| n.to_string());
        known.or_else(|| Some(db.faces().next()?.families.first()?.0.clone()))
    }
    let mut db = Database::new();
    db.load_system_fonts();
    const SERIF: &[&str] = &["Liberation Serif", "DejaVu Serif", "Noto Serif", "FreeSerif"];
    const SANS: &[&str] = &["Liberation Sans", "DejaVu Sans", "Noto Sans", "FreeSans"];
    const MONO: &[&str] = &["Liberation Mono", "DejaVu Sans Mono", "Noto Sans Mono", "FreeMono"];
    if !has(&db, Family::Serif)
        && let Some(name) = pick(&db, SERIF)
    {
        db.set_serif_family(name);
    }
    if !has(&db, Family::SansSerif)
        && let Some(name) = pick(&db, SANS)
    {
        db.set_sans_serif_family(name);
    }
    if !has(&db, Family::Monospace)
        && let Some(name) = pick(&db, MONO)
    {
        db.set_monospace_family(name);
    }
    db
}

/// Reads a drawing. Only images embedded as `data:` URLs are taken: linked
/// files would be read from disk or, for \\server paths, make Windows
/// authenticate to that server.
pub fn parse(data: &[u8]) -> Result<resvg::usvg::Tree, String> {
    static FONTS: LazyLock<resvg::usvg::FontdbResolver> = LazyLock::new(|| resvg::usvg::FontdbResolver::new(fonts));
    let mut resolvers = resvg::usvg::Resolvers { font: &*FONTS, ..Default::default() };
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default(), &resolvers).map_err(|e| e.to_string())
}

/// Renders the drawing so its longer side is `side` px.
pub fn render(path: &Path, side: u32) -> Result<(Bgra, Info), String> {
    let tree = load(path)?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    let scale = side as f32 / w.max(h);
    let (pw, ph) = (((w * scale).ceil() as u32).max(1), ((h * scale).ceil() as u32).max(1));
    let px = draw(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), pw, ph)?;
    let info = vec![(tr("Размер").to_string(), format!("{} × {}", w.round(), h.round()))];
    Ok(((pw, ph, px), info))
}

/// The drawing as a picture: in its own size, or `side` px long.
pub fn picture(path: &Path, side: u32) -> Result<image::RgbaImage, String> {
    let size = load(path)?.size();
    let own = size.width().max(size.height()).ceil() as u32;
    let ((w, h, mut px), _) = render(path, if side == 0 { own } else { side }.clamp(1, 16_384))?;
    super::util::swap_rb_in_place(&mut px);
    image::RgbaImage::from_raw(w, h, px).ok_or_else(|| tr("Пустой рисунок").to_string())
}

/// Renders the part `r` of the drawing (left, top, right, bottom as
/// fractions) into `out_w` × `out_h` pixels, for the loupe.
pub fn render_region(path: &Path, r: [f32; 4], out_w: u32, out_h: u32) -> Result<Bgra, String> {
    let tree = load(path)?;
    let size = tree.size();
    let (rw, rh) = ((r[2] - r[0]) * size.width(), (r[3] - r[1]) * size.height());
    if !(rw > 0. && rh > 0.) || out_w == 0 || out_h == 0 {
        return Err(tr("Пустой рисунок").into());
    }
    let (sx, sy) = (out_w as f32 / rw, out_h as f32 / rh);
    let transform =
        resvg::tiny_skia::Transform::from_row(sx, 0., 0., sy, -r[0] * size.width() * sx, -r[1] * size.height() * sy);
    Ok((out_w, out_h, draw(&tree, transform, out_w, out_h)?))
}

fn load(path: &Path) -> Result<Arc<resvg::usvg::Tree>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let stamp = (meta.len(), meta.modified().ok());
    if let Some(c) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && c.path == path
        && c.stamp == stamp
    {
        return Ok(c.tree.clone());
    }
    let mut data = crate::util::read_limited(path, MAX_BYTES)?;
    if data.starts_with(&[0x1f, 0x8b]) {
        // svgz: unpack here, bounded (usvg would unpack without a limit).
        data = folderfox_archive::streams::gunzip_limited(&data, MAX_BYTES).map_err(|e| {
            if e == "LIMIT_EXCEEDED" {
                tr("Файл слишком большой для предпросмотра").into()
            } else {
                trf("SVGZ не распаковался: {}", &[&crate::i18n::say(&e)])
            }
        })?;
    }
    let tree = parse(&data).map_err(|e| trf("SVG не прочитан: {}", &[&crate::i18n::say(&e)]))?;
    let size = tree.size();
    if size.width() <= 0. || size.height() <= 0. {
        return Err(tr("Пустой рисунок").into());
    }
    let tree = Arc::new(tree);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedSvg { path: path.to_path_buf(), stamp, tree: tree.clone() });
    Ok(tree)
}

/// Straight-alpha BGRA of the tree drawn with `transform` on `pw` × `ph`.
fn draw(tree: &resvg::usvg::Tree, transform: resvg::tiny_skia::Transform, pw: u32, ph: u32) -> Result<Vec<u8>, String> {
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pw, ph).ok_or(tr("Пустой рисунок"))?;
    resvg::render(tree, transform, &mut pixmap.as_mut());
    // tiny-skia is premultiplied RGBA; GPUI wants straight BGRA.
    Ok(super::util::premul_rgba_to_bgra(pw, ph, pixmap.take()).2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_at_requested_size() {
        let dir = std::env::temp_dir().join(format!("folderfox-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.svg");
        std::fs::write(
            &path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##,
        )
        .unwrap();
        let ((w, h, px), info) = render(&path, 200).unwrap();
        assert_eq!((w, h), (200, 100));
        assert_eq!(&px[..4], &[0, 0, 255, 255]);
        // The right half is transparent.
        let right = ((50 * w + 150) * 4) as usize;
        assert_eq!(px[right + 3], 0);
        assert_eq!(info[0].1, "20 × 10");
        std::fs::write(&path, "not svg").unwrap();
        assert!(render(&path, 200).is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
