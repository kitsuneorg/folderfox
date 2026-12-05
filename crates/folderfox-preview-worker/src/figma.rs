//! FigCraft `.fig` / `.figcraft` rendering inside `folderfox-preview-worker`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use figcraft_doc::{Document, NodeId, NodeKind};
use figcraft_geom::Rect;
use figcraft_render::{Options, View};

const MAX_BYTES: u64 = 200 * 1024 * 1024;
const DETAIL_SIDE: u32 = 4096;

pub type Bgra = (u32, u32, Vec<u8>);
pub type Info = Vec<(String, String)>;

fn load(path: &Path) -> Result<Document, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_BYTES {
        return Err("Файл слишком большой для просмотра".into());
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    catch_unwind(AssertUnwindSafe(|| -> Result<Document, String> {
        if ext == "fig" {
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            figcraft_format::fig::import(&bytes, &name)
                .map(|(d, _)| d)
                .map_err(|e| format!("Не удалось открыть .fig: {e}"))
        } else {
            figcraft_format::load_file(path)
                .map(|(d, _)| d)
                .map_err(|e| format!("Не удалось открыть файл: {e}"))
        }
    }))
    .unwrap_or_else(|_| Err("Не удалось разобрать файл".into()))
}

fn first_page(doc: &Document) -> Option<NodeId> {
    let real = |id: &NodeId| !doc.is_divider(*id);
    doc.pages
        .iter()
        .copied()
        .filter(real)
        .find(|id| doc.node(*id).is_some_and(|n| !n.children.is_empty()))
        .or_else(|| doc.pages.iter().copied().find(real))
        .or_else(|| doc.first_page())
}

pub fn render(path: &Path, side: u32) -> Result<(Bgra, Info), String> {
    let doc = load(path)?;
    let page = first_page(&doc).ok_or("В файле нет страниц")?;
    let node = doc.node(page).ok_or("В файле нет страниц")?;
    let pages = doc.pages.iter().filter(|id| !doc.is_divider(**id)).count().max(1);
    let frames: Vec<NodeId> = node
        .children
        .iter()
        .copied()
        .filter(|c| doc.node(*c).is_some_and(|n| n.kind.is_frame_like()))
        .collect();
    let bounds: Option<Rect> = if frames.is_empty() {
        doc.page_content_bounds(page)
    } else {
        doc.bounds_of(&frames)
    };
    let b = bounds.filter(|b| {
        b.width() > 0. && b.height() > 0. && b.width().is_finite() && b.height().is_finite()
    });
    let b = b.ok_or("Холст пуст")?;
    let side = side.clamp(16, DETAIL_SIDE);
    let scale = f64::from(side) / b.width().max(b.height());
    let view = View {
        origin: (b.x0, b.y0),
        scale,
        width: (b.width() * scale).round().max(1.) as u32,
        height: (b.height() * scale).round().max(1.) as u32,
    };
    let background = match &node.kind {
        NodeKind::Page { background, .. } => Some(*background),
        _ => None,
    };
    let opts = Options { background, ..Default::default() };
    let pix = catch_unwind(AssertUnwindSafe(|| figcraft_render::render_view(&doc, page, &view, &opts)))
        .map_err(|_| "Ошибка при отрисовке файла".to_string())?
        .ok_or("Не удалось отрисовать холст")?;
    let (w, h) = (pix.width(), pix.height());
    let mut px = figcraft_render::to_rgba8(&pix);
    for p in px.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        let over = |c: u8| ((u32::from(c) * a + 255 * (255 - a) + 127) / 255) as u8;
        let (r, g, bl) = (over(p[0]), over(p[1]), over(p[2]));
        p[0] = bl;
        p[1] = g;
        p[2] = r;
        p[3] = 255;
    }
    let info: Info = vec![
        ("Страниц".into(), pages.to_string()),
        ("Фреймов".into(), frames.len().to_string()),
        ("Размер холста".into(), format!("{} × {}", b.width().round(), b.height().round())),
    ];
    Ok(((w, h, px), info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn figcraft_roundtrip_renders_frames() {
        let mut doc = Document::new("t");
        let page = doc.first_page().expect("a new document has a page");
        doc.create(page, NodeKind::Frame, "A", 0., 0., 200., 100.).unwrap();
        doc.create(page, NodeKind::Frame, "B", 300., 0., 100., 100.).unwrap();
        let dir = std::env::temp_dir().join(format!("folderfox-w-figma-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.figcraft");
        figcraft_format::save_file(&doc, &path, None).unwrap();
        let ((w, h, px), info) = render(&path, 400).unwrap();
        assert_eq!(w, 400);
        assert_eq!(h, 100);
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(info.iter().any(|(k, v)| k == "Фреймов" && v == "2"), "{info:?}");
        assert!(info.iter().any(|(k, v)| k == "Размер холста" && v == "400 × 100"), "{info:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn garbage_is_an_error() {
        let dir = std::env::temp_dir().join(format!("folderfox-w-figma-bad-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        for name in ["x.fig", "x.figcraft"] {
            let p = dir.join(name);
            std::fs::write(&p, b"nope").unwrap();
            assert!(render(&p, 200).is_err());
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
