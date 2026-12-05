//! WordCraft + DeckCraft document/presentation rendering inside `folderfox-preview-worker`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

const MAX_BYTES: u64 = 200 * 1024 * 1024;
const MAX_PAGES: usize = 5000;
const DETAIL_SIDE: u32 = 4096;

pub type Bgra = (u32, u32, Vec<u8>);
pub type Info = Vec<(String, String)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Deck,
}

fn kind_of(ext: &str) -> Option<Kind> {
    match ext {
        "docx" | "docm" | "dotx" | "dotm" | "doc" | "odt" | "ott" | "rtf" => Some(Kind::Word),
        "pptx" | "pptm" | "ppsx" | "potx" | "ppt" | "pps" => Some(Kind::Deck),
        _ => None,
    }
}

enum Loaded {
    Word { doc: Box<wordcraft_doc::Document>, layout: wordcraft_layout::DocLayout },
    Deck(Box<deckcraft_model::Presentation>),
}

struct Cached {
    path: std::path::PathBuf,
    stamp: (Option<SystemTime>, u64),
    loaded: Loaded,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

pub fn clear_cache() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn stamp(path: &Path) -> Result<(Option<SystemTime>, u64), String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_BYTES {
        return Err("Файл слишком большой для просмотра".into());
    }
    Ok((meta.modified().ok(), meta.len()))
}

fn load(path: &Path) -> Result<Loaded, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let kind = kind_of(&ext).ok_or("Неподдерживаемый формат")?;
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let r = catch_unwind(AssertUnwindSafe(|| -> Result<Loaded, String> {
        match kind {
            Kind::Word => {
                let doc = match ext.as_str() {
                    "docx" | "docm" | "dotx" | "dotm" => {
                        wordcraft_docx::read(&bytes).map_err(|e| format!("Не удалось открыть документ: {e}"))?
                    }
                    "doc" => wordcraft_docbin::read(&bytes).map_err(|e| format!("Не удалось открыть документ: {e}"))?,
                    _ => wordcraft_formats::import(&ext, &bytes)
                        .ok_or("Неподдерживаемый формат")?
                        .map_err(|e| format!("Не удалось открыть документ: {e}"))?,
                };
                let layout = wordcraft_layout::layout(&doc, &mut wordcraft_layout::LayoutCache::new(), &Default::default());
                if layout.pages.is_empty() {
                    return Err("В документе нет страниц".into());
                }
                Ok(Loaded::Word { doc: Box::new(doc), layout })
            }
            Kind::Deck => {
                let pres = if matches!(ext.as_str(), "ppt" | "pps") {
                    deckcraft_ppt::import(&bytes).map_err(|e| format!("Не удалось открыть презентацию: {e}"))?
                } else {
                    deckcraft_pptx::import(&bytes).map_err(|e| format!("Не удалось открыть презентацию: {e}"))?
                };
                if pres.slides.is_empty() {
                    return Err("В презентации нет слайдов".into());
                }
                Ok(Loaded::Deck(Box::new(pres)))
            }
        }
    }));
    r.unwrap_or_else(|_| Err("Не удалось разобрать документ".into()))
}

fn with_loaded<T>(path: &Path, f: impl FnOnce(&Loaded) -> Result<T, String>) -> Result<T, String> {
    let st = stamp(path)?;
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.as_ref().is_some_and(|c| c.path == path && c.stamp == st) {
        *guard = None;
        let loaded = load(path)?;
        *guard = Some(Cached { path: path.to_path_buf(), stamp: st, loaded });
    }
    let Some(cached) = guard.as_ref() else {
        return Err("Не удалось разобрать документ".into());
    };
    catch_unwind(AssertUnwindSafe(|| f(&cached.loaded)))
        .unwrap_or_else(|_| Err("Ошибка при отрисовке документа".into()))
}

fn mm(pt: f64) -> f64 {
    (pt * 25.4 / 72.).round()
}

pub fn open(path: &Path) -> Result<(usize, Info), String> {
    with_loaded(path, |l| match l {
        Loaded::Word { doc, layout } => {
            let pages = layout.pages.len().min(MAX_PAGES);
            let mut info: Info = vec![("Страниц".into(), pages.to_string())];
            if let Some(p) = layout.pages.first() {
                let w = f64::from((p.w - p.markup).max(0.));
                info.push(("Формат страницы".into(), format!("{} × {} мм", mm(w), mm(f64::from(p.h)))));
            }
            for (label, value) in [
                ("Название", &doc.core.title),
                ("Автор", &doc.core.creator),
                ("Тема", &doc.core.subject),
            ] {
                if !value.trim().is_empty() {
                    info.push((label.into(), value.trim().to_string()));
                }
            }
            Ok((pages, info))
        }
        Loaded::Deck(pres) => {
            let slides = pres.slides.len().min(MAX_PAGES);
            let mut info: Info = vec![("Слайдов".into(), slides.to_string())];
            let (w, h) = (pres.slide_size.width, pres.slide_size.height);
            if w.is_finite() && h.is_finite() && w > 0. && h > 0. {
                info.push(("Формат страницы".into(), format!("{} × {} мм", mm(w), mm(h))));
            }
            for (label, value) in [
                ("Название", &pres.props.title),
                ("Автор", &pres.props.author),
                ("Тема", &pres.props.subject),
            ] {
                if !value.trim().is_empty() {
                    info.push((label.into(), value.trim().to_string()));
                }
            }
            Ok((slides, info))
        }
    })
}

fn over_white_premul(w: u32, h: u32, mut px: Vec<u8>) -> Result<Bgra, String> {
    if w == 0 || h == 0 || px.len() != w as usize * h as usize * 4 {
        return Err("Пустая страница".into());
    }
    for p in px.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        let inv = 255 - a;
        let r = (u32::from(p[0]) + inv).min(255) as u8;
        let g = (u32::from(p[1]) + inv).min(255) as u8;
        let b = (u32::from(p[2]) + inv).min(255) as u8;
        p[0] = b;
        p[1] = g;
        p[2] = r;
        p[3] = 255;
    }
    Ok((w, h, px))
}

pub fn render_page(path: &Path, index: usize, side: u32) -> Result<Bgra, String> {
    let side = side.clamp(16, DETAIL_SIDE);
    with_loaded(path, |l| match l {
        Loaded::Word { doc, layout } => {
            let page = layout.pages.get(index).ok_or("Нет такой страницы")?;
            let longest = page.w.max(page.h);
            if !(longest > 0. && longest.is_finite()) {
                return Err("Пустая страница".into());
            }
            let scale = (side as f32 / longest).clamp(f32::EPSILON, 8.);
            let img = wordcraft_render::render_page(
                doc,
                page,
                scale,
                &wordcraft_render::RenderOptions::default(),
            );
            over_white_premul(img.width, img.height, img.pixels)
        }
        Loaded::Deck(pres) => {
            let slide = pres.slides.get(index).ok_or("Нет такого слайда")?;
            let (w, h) = (pres.slide_size.width, pres.slide_size.height);
            let longest = w.max(h);
            if !(longest > 0. && longest.is_finite()) {
                return Err("Пустой слайд".into());
            }
            let scale = (f64::from(side) / longest).clamp(1e-6, 8.);
            let threads = if deckcraft_render::needs_filters(pres, slide) { 2 } else { 0 };
            let opts = deckcraft_render::RenderOpts { scale, threads, ..Default::default() };
            let img = deckcraft_render::render_slide(pres, index, &opts);
            over_white_premul(img.width, img.height, img.pixels)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-w-docrender-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn minimal_docx() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default();
            let files: [(&str, &str); 3] = [
                (
                    "[Content_Types].xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
                ),
                (
                    "_rels/.rels",
                    r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
                ),
                (
                    "word/document.xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello FolderFox</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr></w:body></w:document>"#,
                ),
            ];
            for (name, body) in files {
                w.start_file(name, o).unwrap();
                w.write_all(body.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn docx_opens_and_renders() {
        let dir = temp_dir("docx");
        let path = dir.join("t.docx");
        std::fs::write(&path, minimal_docx()).unwrap();
        let (pages, info) = open(&path).unwrap();
        assert_eq!(pages, 1);
        assert!(info.iter().any(|(k, v)| k == "Формат страницы" && v.contains("210")), "{info:?}");
        let (w, h, px) = render_page(&path, 0, 400).unwrap();
        assert_eq!(px.len(), w as usize * h as usize * 4);
        assert!((390..=410).contains(&h) && w < h);
        assert_eq!(px[3], 255);
        assert!(render_page(&path, 5, 400).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pptx_opens_and_renders() {
        let dir = temp_dir("pptx");
        let path = dir.join("t.pptx");
        let bytes = deckcraft_pptx::export(&deckcraft_model::Presentation::default()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let (slides, info) = open(&path).unwrap();
        assert!(slides >= 1);
        assert_eq!(info[0].0, "Слайдов");
        let (w, h, px) = render_page(&path, 0, 480).unwrap();
        assert_eq!(px.len(), w as usize * h as usize * 4);
        assert!((470..=490).contains(&w) && h < w);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        let dir = temp_dir("bad");
        for name in ["x.docx", "x.doc", "x.pptx", "x.ppt", "x.odt"] {
            let path = dir.join(name);
            std::fs::write(&path, b"definitely not a document").unwrap();
            assert!(open(&path).is_err(), "{name}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
