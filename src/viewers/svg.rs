//! SVG preview rendering delegated out-of-process to `folderfox-preview-worker` (`FEN-011`).
//!
//! `parse()` stays in-process for trusted system/theme icon rasterization
//! (`icon_theme.rs`, `icon_fd.rs`).

use std::path::Path;
use std::sync::LazyLock;

use crate::i18n::tr;

use super::{Bgra, Info};

pub const EXTS: &[&str] = &["svg", "svgz"];

pub fn clear_cache() {
    crate::preview_client::svg_clear_cache();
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

/// Reads a trusted icon SVG. External `image` hrefs are disabled.
pub fn parse(data: &[u8]) -> Result<resvg::usvg::Tree, String> {
    static FONTS: LazyLock<resvg::usvg::FontdbResolver> = LazyLock::new(|| resvg::usvg::FontdbResolver::new(fonts));
    let mut resolvers = resvg::usvg::Resolvers { font: &*FONTS, ..Default::default() };
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default(), &resolvers).map_err(|e| e.to_string())
}

/// Renders an untrusted user SVG/SVGZ in `folderfox-preview-worker` so its longer side is `side` px
/// (or its own natural size when `side == 0`).
pub fn render(path: &Path, side: u32) -> Result<(Bgra, Info), String> {
    let side = side.min(folderfox_preview_protocol::MAX_RASTER_DIM);
    crate::preview_client::svg_render(path, side)
}

/// The drawing as a picture: in its own size when `side == 0`, or `side` px long.
pub fn picture(path: &Path, side: u32) -> Result<image::RgbaImage, String> {
    let ((w, h, mut px), _) = render(path, side)?;
    super::util::swap_rb_in_place(&mut px);
    image::RgbaImage::from_raw(w, h, px).ok_or_else(|| tr("Пустой рисунок").to_string())
}

/// Renders the part `r` of the drawing (left, top, right, bottom as
/// fractions) into `out_w` × `out_h` pixels, for the loupe.
pub fn render_region(path: &Path, r: [f32; 4], out_w: u32, out_h: u32) -> Result<Bgra, String> {
    crate::preview_client::svg_render_region(path, r, out_w, out_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_svg_and_rejects_corrupt() {
        let tree = parse(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##,
        )
        .unwrap();
        assert_eq!((tree.size().width(), tree.size().height()), (20.0, 10.0));
        assert!(parse(b"not svg").is_err());
    }
}
