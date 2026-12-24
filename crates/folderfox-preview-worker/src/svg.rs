//! Isolated SVG / SVGZ rendering inside `folderfox-preview-worker`.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

const MAX_BYTES: u64 = 64 << 20;

pub type Bgra = (u32, u32, Vec<u8>);
pub type Info = Vec<(String, String)>;

struct CachedSvg {
    path: PathBuf,
    stamp: (u64, Option<SystemTime>),
    tree: Arc<resvg::usvg::Tree>,
}

static CACHE: Mutex<Option<CachedSvg>> = Mutex::new(None);

pub fn clear_cache() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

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

fn parse(data: &[u8]) -> Result<resvg::usvg::Tree, String> {
    static FONTS: LazyLock<resvg::usvg::FontdbResolver> = LazyLock::new(|| resvg::usvg::FontdbResolver::new(fonts));
    let mut resolvers = resvg::usvg::Resolvers { font: &*FONTS, ..Default::default() };
    // Never resolve external hrefs (local files or UNC paths).
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default(), &resolvers).map_err(|e| e.to_string())
}

fn read_limited(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Never block on a FIFO or device node if pointed to by a path or symlink.
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let f = opts.open(path).map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Пустой рисунок".into());
    }
    if meta.len() > cap {
        return Err("LIMIT_EXCEEDED".into());
    }
    let mut out = Vec::new();
    f.take(cap + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > cap {
        return Err("LIMIT_EXCEEDED".into());
    }
    Ok(out)
}

fn gunzip_limited(data: &[u8], cap: u64) -> Result<Vec<u8>, String> {
    let mut gz = flate2::read::GzDecoder::new(data);
    let mut out = Vec::new();
    gz.by_ref().take(cap + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > cap {
        return Err("LIMIT_EXCEEDED".into());
    }
    Ok(out)
}

fn load(path: &Path) -> Result<Arc<resvg::usvg::Tree>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Пустой рисунок".into());
    }
    if meta.len() > MAX_BYTES {
        return Err("LIMIT_EXCEEDED".into());
    }
    let stamp = (meta.len(), meta.modified().ok());
    if let Some(c) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && c.path == path
        && c.stamp == stamp
    {
        return Ok(c.tree.clone());
    }
    let mut data = read_limited(path, MAX_BYTES)?;
    if data.starts_with(&[0x1f, 0x8b]) {
        data = gunzip_limited(&data, MAX_BYTES)?;
    }
    let tree = parse(&data)?;
    let size = tree.size();
    if size.width() <= 0. || size.height() <= 0. {
        return Err("Пустой рисунок".into());
    }
    let tree = Arc::new(tree);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(CachedSvg { path: path.to_path_buf(), stamp, tree: tree.clone() });
    Ok(tree)
}

/// Premultiplied RGBA -> straight-alpha BGRA.
fn premul_rgba_to_bgra(mut bytes: Vec<u8>) -> Vec<u8> {
    for px in bytes.chunks_exact_mut(4) {
        let a = px[3];
        let (r, g, b) = if a == 0 || a == 255 {
            (px[0], px[1], px[2])
        } else {
            let a = u16::from(a);
            (
                ((u16::from(px[0]) * 255 + a / 2) / a).min(255) as u8,
                ((u16::from(px[1]) * 255 + a / 2) / a).min(255) as u8,
                ((u16::from(px[2]) * 255 + a / 2) / a).min(255) as u8,
            )
        };
        px[0] = b;
        px[1] = g;
        px[2] = r;
    }
    bytes
}

fn draw(tree: &resvg::usvg::Tree, transform: resvg::tiny_skia::Transform, pw: u32, ph: u32) -> Result<Vec<u8>, String> {
    folderfox_preview_protocol::checked_rgba_len(pw, ph)?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pw, ph).ok_or_else(|| "Пустой рисунок".to_string())?;
    resvg::render(tree, transform, &mut pixmap.as_mut());
    Ok(premul_rgba_to_bgra(pixmap.take()))
}

pub fn render(path: &Path, side: u32) -> Result<(Bgra, Info), String> {
    let tree = load(path)?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    let target = if side == 0 {
        (w.max(h).ceil() as u32).clamp(1, folderfox_preview_protocol::MAX_RASTER_DIM)
    } else {
        side.clamp(1, folderfox_preview_protocol::MAX_RASTER_DIM)
    };
    let mut scale = target as f32 / w.max(h);
    let (mut pw, mut ph) = (((w * scale).ceil() as u32).max(1), ((h * scale).ceil() as u32).max(1));
    let pixels = u64::from(pw) * u64::from(ph);
    if pixels > folderfox_preview_protocol::MAX_RASTER_PIXELS {
        let shrink = (folderfox_preview_protocol::MAX_RASTER_PIXELS as f64 / pixels as f64).sqrt() as f32;
        scale *= shrink;
        pw = ((w * scale).floor() as u32).clamp(1, folderfox_preview_protocol::MAX_RASTER_DIM);
        ph = ((h * scale).floor() as u32).clamp(1, folderfox_preview_protocol::MAX_RASTER_DIM);
    }
    let px = draw(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), pw, ph)?;
    let info = vec![("Размер".to_string(), format!("{} × {}", w.round(), h.round()))];
    Ok(((pw, ph, px), info))
}

pub fn render_region(path: &Path, r: [f32; 4], out_w: u32, out_h: u32) -> Result<Bgra, String> {
    let tree = load(path)?;
    let size = tree.size();
    let (rw, rh) = ((r[2] - r[0]) * size.width(), (r[3] - r[1]) * size.height());
    if !(rw > 0. && rh > 0.) || out_w == 0 || out_h == 0 {
        return Err("Пустой рисунок".into());
    }
    let (sx, sy) = (out_w as f32 / rw, out_h as f32 / rh);
    let transform = resvg::tiny_skia::Transform::from_row(
        sx,
        0.,
        0.,
        sy,
        -r[0] * size.width() * sx,
        -r[1] * size.height() * sy,
    );
    Ok((out_w, out_h, draw(&tree, transform, out_w, out_h)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_at_requested_size_and_rejects_corrupt() {
        let dir = std::env::temp_dir().join(format!("folderfox-worker-svg-{}", std::process::id()));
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
        let right = ((50 * w + 150) * 4) as usize;
        assert_eq!(px[right + 3], 0);
        assert_eq!(info[0].1, "20 × 10");
        std::fs::write(&path, "not svg").unwrap();
        clear_cache();
        assert!(render(&path, 200).is_err());
        // Non-regular paths (directories) are rejected cleanly.
        assert!(render(&dir, 200).is_err());
        // Huge natural-size SVGs scale down within MAX_RASTER_PIXELS instead of failing.
        let huge = dir.join("huge.svg");
        std::fs::write(
            &huge,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8000" height="4000"><rect width="8000" height="4000" fill="#00ff00"/></svg>"##,
        )
        .unwrap();
        let ((hw, hh, hpx), _) = render(&huge, 0).unwrap();
        assert!(u64::from(hw) * u64::from(hh) <= folderfox_preview_protocol::MAX_RASTER_PIXELS);
        assert_eq!(hpx.len(), (hw * hh * 4) as usize);
        let _ = std::fs::remove_dir_all(dir);
    }
}
