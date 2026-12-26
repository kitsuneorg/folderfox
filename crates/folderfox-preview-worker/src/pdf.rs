//! Hayro PDF rendering (cached open, info, page, and zoomed region) inside `folderfox-preview-worker`.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use hayro::hayro_interpret::font::GlyphRun;
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, RectExt, RenderContent, SoftMask, TransformExt,
    interpret_page,
};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::BezPath;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use folderfox_preview_protocol::MAX_PDF_TEXT_V2_BYTES;

const MAX_PDF_BYTES: u64 = 256 << 20;
const DETAIL_SIDE: u32 = 4096;
const MAX_TEXT_PAGES: usize = 500;

pub type Bgra = (u32, u32, Vec<u8>);
pub type Info = Vec<(String, String)>;

struct CachedPdf {
    path: PathBuf,
    stamp: (u64, Option<SystemTime>),
    pdf: Arc<Pdf>,
}

static CACHE: Mutex<Option<CachedPdf>> = Mutex::new(None);

pub fn clear_cache() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if meta.len() > limit {
        return Err("Файл слишком большой для просмотра".into());
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    f.take(limit + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > limit {
        return Err("Файл слишком большой для просмотра".into());
    }
    Ok(buf)
}

fn open(path: &Path) -> Result<Arc<Pdf>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let stamp = (meta.len(), meta.modified().ok());
    if let Some(c) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && c.path == path
        && c.stamp == stamp
    {
        return Ok(c.pdf.clone());
    }
    let data = read_limited(path, MAX_PDF_BYTES)?;
    let pdf = Arc::new(Pdf::new(data).map_err(|e| match format!("{e:?}") {
        s if s.contains("Encrypt") || s.contains("Password") => "PDF защищён паролем".to_string(),
        _ => "Не PDF или файл повреждён".to_string(),
    })?);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(CachedPdf { path: path.to_path_buf(), stamp, pdf: pdf.clone() });
    Ok(pdf)
}

fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> =
            rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    bytes.iter().map(|&b| b as char).collect()
}

pub fn info(path: &Path) -> Result<(usize, Info), String> {
    let pdf = open(path)?;
    let pages = pdf.pages().len();
    let meta = pdf.metadata();
    let mut info: Info = vec![("Страниц".into(), pages.to_string())];
    if let Some(page) = pdf.pages().first() {
        let (w, h) = page.render_dimensions();
        let mm = |pt: f32| (pt * 25.4 / 72.).round();
        info.push(("Формат страницы".into(), format!("{} × {} мм", mm(w), mm(h))));
    }
    let text = |field: &Option<Box<[u8]>>| {
        field.as_deref().map(decode_text).filter(|s| !s.trim().is_empty())
    };
    for (label, value) in [
        ("Название", text(&meta.title)),
        ("Автор", text(&meta.author)),
        ("Тема", text(&meta.subject)),
        ("Создан в", text(&meta.creator)),
        ("PDF из", text(&meta.producer)),
    ] {
        if let Some(value) = value {
            info.push((label.into(), value));
        }
    }
    if let Some(d) = meta.creation_date.as_ref().or(meta.modification_date.as_ref()) {
        info.push((
            "Дата".into(),
            format!("{:02}.{:02}.{} {:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute),
        ));
    }
    Ok((pages, info))
}

/// Renders page `index` as RGBA8 (for `RenderPdfPage` IPC compatibility).
pub fn render_page_rgba(path: &Path, index: usize, side: u32) -> Result<(u32, u32, u32, Vec<u8>), String> {
    let pdf = open(path)?;
    let pages = pdf.pages();
    let page_count = pages.len() as u32;
    let page = pages.get(index).ok_or("Нет такой страницы")?;
    let (w, h) = page.render_dimensions();
    if !(w > 0. && h > 0. && w.is_finite() && h.is_finite()) {
        return Err("Пустая страница".into());
    }
    let side = side.clamp(16, DETAIL_SIDE);
    let scale = (side as f32 / w.max(h)).min(8.);
    let cache = RenderCache::new();
    let pixmap = hayro::render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE },
    );
    Ok((
        page_count,
        pixmap.width() as u32,
        pixmap.height() as u32,
        pixmap.data_as_u8_slice().to_vec(),
    ))
}

/// Renders zoomed region `r` into BGRA8.
pub fn render_region_bgra(
    path: &Path,
    index: usize,
    r: [f32; 4],
    out_w: u32,
    out_h: u32,
) -> Result<Bgra, String> {
    use hayro::hayro_interpret::util::TransformExt as _;
    use hayro::kurbo::Affine;
    use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
    let pdf = open(path)?;
    let pages = pdf.pages();
    let page = pages.get(index).ok_or("Нет такой страницы")?;
    let (w, h) = page.render_dimensions();
    let (rw, rh) = ((r[2] - r[0]) * w, (r[3] - r[1]) * h);
    if !(rw > 0. && rh > 0. && rw.is_finite() && rh.is_finite()) || out_w == 0 || out_h == 0 {
        return Err("Пустая страница".into());
    }
    let (out_w, out_h) = (out_w.min(DETAIL_SIDE), out_h.min(DETAIL_SIDE));
    let (sx, sy) = (out_w as f64 / rw as f64, out_h as f64 / rh as f64);
    let transform = Affine::translate((-(r[0] * w) as f64 * sx, -(r[1] * h) as f64 * sy))
        * Affine::scale_non_uniform(sx, sy)
        * page.initial_transform(true).to_kurbo();
    let cache = RenderCache::new();
    let mut ctx = RenderContext::new(out_w as u16, out_h as u16);
    hayro::render_into(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &mut ctx,
        transform,
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings { target_init: TargetInit::Clear(WHITE), ..Default::default() },
    );
    let mut px = pixmap.data_as_u8_slice().to_vec();
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Ok((pixmap.width() as u32, pixmap.height() as u32, px))
}

struct TextCollector {
    out: String,
    max_bytes: usize,
    truncated: bool,
    last: Option<(f64, f64, f64)>,
}

impl TextCollector {
    fn new(max_bytes: usize) -> Self {
        Self {
            out: String::new(),
            max_bytes: max_bytes.min(MAX_PDF_TEXT_V2_BYTES),
            truncated: false,
            last: None,
        }
    }

    fn push_char(&mut self, c: char) {
        if self.truncated {
            return;
        }
        let c = match c {
            '\r' => '\n',
            '\t' => ' ',
            c if c.is_control() && c != '\n' => return,
            c => c,
        };
        if self.out.len() + c.len_utf8() > self.max_bytes {
            self.truncated = true;
            return;
        }
        self.out.push(c);
    }

    fn push_str(&mut self, s: &str) {
        if self.truncated {
            return;
        }
        let remaining = self.max_bytes.saturating_sub(self.out.len());
        if s.len() <= remaining {
            self.out.push_str(s);
            return;
        }
        let mut end = remaining.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        self.out.push_str(&s[..end]);
        self.truncated = true;
    }

    fn end_page(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.push_char('\n');
        }
        self.last = None;
    }
}

impl<'a> Device<'a> for TextCollector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}

    fn push_clip_path(&mut self, _: &ClipPath) {}

    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        _: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        // Fill-stroke text draws the same run twice; keep one copy.
        if matches!(draw_mode, DrawMode::Stroke(_)) || self.truncated {
            return;
        }
        for glyph in glyph_run.glyphs() {
            let [a, b, c, d, e, f] = glyph.transform().as_coeffs();
            // Glyph transforms include the 1/1000 em scale, so multiply the
            // linear norm back to get the approximate font size in user units.
            let norm = (a * a + b * b).sqrt().max((c * c + d * d).sqrt());
            let font_size = if norm.is_finite() && norm > 0.0 {
                norm * 1000.0
            } else {
                12.0
            };
            let (x, y) = (e, f);
            if let Some((px, py, psize)) = self.last {
                let size = font_size.max(psize);
                if (y - py).abs() > 0.5 * size {
                    if !self.out.ends_with('\n') {
                        self.push_char('\n');
                    }
                } else if x - px > 1.1 * size {
                    let need_space = !self
                        .out
                        .chars()
                        .next_back()
                        .is_some_and(|ch| ch.is_whitespace());
                    if need_space {
                        self.push_char(' ');
                    }
                } else if px - x > 2.0 * size {
                    if !self.out.ends_with('\n') {
                        self.push_char('\n');
                    }
                }
            }
            self.last = Some((x, y, font_size));
            if let Some(unicode) = glyph.as_unicode() {
                match unicode {
                    BfString::Char(ch) => self.push_char(ch),
                    BfString::String(s) => self.push_str(&s),
                }
            }
            if self.truncated {
                return;
            }
        }
    }

    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}

fn extract_text_inner(path: &Path, max_bytes: usize) -> Result<(String, bool), String> {
    let pdf = open(path)?;
    let pages = pdf.pages();
    let total = pages.len().min(MAX_TEXT_PAGES);
    let mut collector = TextCollector::new(max_bytes);
    let cache = InterpreterCache::new();
    let settings = InterpreterSettings {
        render_content: RenderContent::PAGE,
        ..Default::default()
    };
    for index in 0..total {
        if collector.truncated {
            break;
        }
        let Some(page) = pages.get(index) else {
            break;
        };
        let mut ctx = Context::new(
            page.initial_transform(true).to_kurbo(),
            page.intersected_crop_box().to_kurbo(),
            &cache,
            page.xref(),
            settings.clone(),
        );
        interpret_page(&page, &mut ctx, &mut collector);
        collector.end_page();
    }
    let truncated = collector.truncated || pages.len() > total;
    Ok((collector.out, truncated))
}

/// Extracts bounded plain text from a PDF for content search. Runs inside the
/// worker so malformed PDFs cannot crash the main process. Returns the text
/// and whether extraction stopped at the byte cap (or page cap).
pub fn extract_text(path: &Path, max_bytes: usize) -> Result<(String, bool), String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_text_inner(path, max_bytes))) {
        Ok(res) => res,
        Err(_) => Err("Не PDF или файл повреждён".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_pdf() -> Vec<u8> {
        let content = "0 0 1 rg 10 10 80 80 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Title (Test doc) /Author <FEFF0410> >>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1)
                .as_bytes(),
        );
        out
    }

    #[test]
    fn reads_and_renders_a_page() {
        let dir = std::env::temp_dir().join(format!("folderfox-w-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.pdf");
        std::fs::write(&path, tiny_pdf()).unwrap();
        let (pages, meta) = info(&path).unwrap();
        assert_eq!(pages, 1);
        assert!(meta.iter().any(|(k, v)| k == "Название" && v == "Test doc"), "{meta:?}");
        assert!(meta.iter().any(|(k, v)| k == "Автор" && v == "А"), "{meta:?}");
        let (_, w, h, mut px) = render_page_rgba(&path, 0, 400).unwrap();
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        assert_eq!((w, h), (200, 400));
        let at = |x: u32, y: u32| px[((y * w + x) * 4) as usize..][..4].to_vec();
        assert_eq!(at(50, 300), vec![255, 0, 0, 255]);
        assert_eq!(at(190, 10), vec![255, 255, 255, 255]);
        assert!(render_page_rgba(&path, 3, 400).is_err());
        let (w, h, px) = render_region_bgra(&path, 0, [0., 0.5, 0.5, 1.], 100, 200).unwrap();
        assert_eq!((w, h), (100, 200));
        let at = |x: u32, y: u32| px[((y * w + x) * 4) as usize..][..4].to_vec();
        assert_eq!(at(50, 100), vec![255, 0, 0, 255]);
        assert_eq!(at(5, 195), vec![255, 255, 255, 255]);
        std::fs::remove_dir_all(dir).ok();
    }

    fn tiny_text_pdf(content: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
        );
        out
    }

    #[test]
    fn extracts_text_from_pdf() {
        let dir = std::env::temp_dir().join(format!("folderfox-w-pdftext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("text.pdf");
        let content = "BT /F1 12 Tf 20 100 Td (Hello FolderFox) Tj ET";
        std::fs::write(&path, tiny_text_pdf(content)).unwrap();
        let (text, truncated) = extract_text(&path, 1024 * 1024).unwrap();
        assert!(text.contains("Hello FolderFox"), "extracted text: {text:?}");
        assert!(!truncated);
        // Respects the byte cap and reports truncation.
        let (short, truncated) = extract_text(&path, 5).unwrap();
        assert!(short.len() <= 5, "short text: {short:?}");
        assert!(truncated, "short text should be marked truncated");
        // Corrupt input returns an error rather than panicking.
        let bad = dir.join("bad.pdf");
        std::fs::write(&bad, b"not a pdf").unwrap();
        assert!(extract_text(&bad, 1024).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn text_collector_supports_two_mib_and_utf8_boundaries() {
        let mut collector = TextCollector::new(MAX_PDF_TEXT_V2_BYTES);
        let chunk = "0123456789abcdef".repeat(1024);
        for _ in 0..20 {
            collector.push_str(&chunk);
        }
        assert!(!collector.truncated);
        assert!(collector.out.len() > folderfox_preview_protocol::MAX_PDF_TEXT_BYTES);
        assert!(collector.out.len() <= MAX_PDF_TEXT_V2_BYTES);

        let mut boundary = TextCollector::new(3);
        boundary.push_str("aЖb");
        assert_eq!(boundary.out, "aЖ");
        assert!(boundary.truncated);
    }
}
