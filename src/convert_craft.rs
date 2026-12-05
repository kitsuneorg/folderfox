//! File format conversion on top of the craft-libs crates (documents, spreadsheets, images).
//!
//! Pure backend: no UI, no global state. `targets` says what a source extension can be turned
//! into, `convert` does the work into a temp file next to the destination and renames it at the
//! very end, so a failed or cancelled conversion never leaves a half-written file behind.
//!
//! Third-party decoders run under `catch_unwind`: a panic on a malformed file becomes an error.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use craft_xlsx::Value;

use crate::i18n::{tr, trf};

/// Largest document or spreadsheet read into memory.
const MAX_DOC_BYTES: u64 = 512 << 20;
/// Largest image (width x height) that is decoded.
/// Decoding keeps a few copies (RGBA + RGB, HEIC 16-bit), so 100 MP peaks
/// near 1.5 GB; an allocation failure aborts rather than unwinds.
const MAX_PIXELS: u64 = 100_000_000;
/// Grid limits shared by xlsx / ods / csv.
const MAX_ROWS: usize = 1_048_576;
const MAX_COLS: usize = 16_384;
/// Longest edge of an ICO entry.
const ICO_MAX: u32 = 256;

/// One conversion offered for a source file.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub ext: &'static str,
    pub label: &'static str,
    pub lossy: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Sheet,
    Image,
}

/// Canonical extension: lowercase, aliases folded (`jpeg` -> `jpg`, `htm` -> `html`, ...).
fn canon(ext: &str) -> String {
    let e = ext.trim_start_matches('.').to_ascii_lowercase();
    match e.as_str() {
        "jpeg" | "jpe" => "jpg".into(),
        "tif" => "tiff".into(),
        "htm" => "html".into(),
        "markdown" => "md".into(),
        "heif" => "heic".into(),
        "tsv" => "csv".into(),
        _ => e,
    }
}

fn kind_of(canon_ext: &str) -> Option<Kind> {
    match canon_ext {
        "docx" | "odt" | "rtf" | "md" | "html" | "doc" | "epub" => Some(Kind::Text),
        "xlsx" | "ods" | "xls" | "csv" => Some(Kind::Sheet),
        "png" | "jpg" | "webp" | "gif" | "bmp" | "tiff" | "ico" | "heic" | "psd" | "tga" | "qoi" => Some(Kind::Image),
        _ => None,
    }
}

/// How much of a document a format keeps, for the `lossy` flag of text conversions.
fn text_rank(ext: &str) -> u8 {
    match ext {
        "md" => 1,
        "html" | "rtf" | "epub" => 2,
        _ => 3, // docx, odt, doc
    }
}

fn label_of(ext: &str) -> &'static str {
    match ext {
        "docx" => "DOCX",
        "odt" => "OpenDocument (ODT)",
        "rtf" => "RTF",
        "md" => "Markdown",
        "html" => "HTML",
        "xlsx" => "XLSX",
        "ods" => "OpenDocument (ODS)",
        "csv" => "CSV",
        "png" => "PNG",
        "jpg" => "JPEG",
        "webp" => "WebP",
        "bmp" => "BMP",
        "tiff" => "TIFF",
        "ico" => "ICO",
        _ => "",
    }
}

fn static_ext(ext: &str) -> &'static str {
    match ext {
        "docx" => "docx",
        "odt" => "odt",
        "rtf" => "rtf",
        "md" => "md",
        "html" => "html",
        "xlsx" => "xlsx",
        "ods" => "ods",
        "csv" => "csv",
        "png" => "png",
        "jpg" => "jpg",
        "webp" => "webp",
        "bmp" => "bmp",
        "tiff" => "tiff",
        "ico" => "ico",
        _ => "",
    }
}

/// Targets for a source extension (lowercase, no dot). Empty = not convertible here.
pub fn targets(src_ext: &str) -> Vec<Target> {
    let src = canon(src_ext);
    let Some(kind) = kind_of(&src) else { return Vec::new() };
    let list: &[&str] = match kind {
        Kind::Text => &["docx", "odt", "rtf", "md", "html"],
        Kind::Sheet => &["xlsx", "ods", "csv"],
        Kind::Image => &["png", "jpg", "webp", "bmp", "tiff", "ico"],
    };
    list.iter()
        .filter(|t| **t != src)
        .map(|t| {
            let lossy = match kind {
                Kind::Text => text_rank(t) < text_rank(&src),
                // Values only: formulas, styles, number formats and all but the first sheet (csv) are dropped.
                Kind::Sheet => src != "csv",
                Kind::Image => {
                    matches!(*t, "jpg" | "ico")
                        // Animation / layers are flattened into one picture.
                        || matches!(src.as_str(), "gif" | "psd")
                }
            };
            Target { ext: static_ext(t), label: label_of(t), lossy }
        })
        .collect()
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removes the temp file unless disarmed.
struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn tmp_path(dst: &Path) -> PathBuf {
    // Short on purpose: a long source name plus a suffix would overflow the
    // 255-byte file name limit.
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dst.with_file_name(format!(".folderfox-conv-{}-t{n}.tmp", std::process::id()))
}

fn cancelled() -> String {
    tr("Отменено").to_string()
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err(cancelled()) } else { Ok(()) }
}

/// Converts `src` into `dst` (dst extension = target ext). Writes to a temp file next to dst and renames at the end;
/// on error or when `cancel` becomes true, removes the temp file and returns Err. Must not overwrite an existing dst
/// (caller picks a free name; return Err if it exists).
pub fn convert(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<(), String> {
    check_cancel(cancel)?;
    if dst.symlink_metadata().is_ok() {
        return Err(tr("Файл назначения уже существует").to_string());
    }
    let src_ext = canon(&src.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default());
    let dst_ext = canon(&dst.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default());
    let Some(kind) = kind_of(&src_ext) else {
        return Err(trf("Формат «{}» не поддерживается для конвертации", &[&src_ext]));
    };
    if !targets(&src_ext).iter().any(|t| t.ext == dst_ext) {
        return Err(trf("Конвертация «{}» → «{}» не поддерживается", &[&src_ext, &dst_ext]));
    }
    let tmp = tmp_path(dst);
    let mut guard = TempGuard { path: tmp.clone(), armed: true };
    let result = catch_unwind(AssertUnwindSafe(|| match kind {
        Kind::Text => convert_text(src, &src_ext, &tmp, &dst_ext, cancel),
        Kind::Sheet => convert_sheet(src, &src_ext, &tmp, &dst_ext, cancel),
        Kind::Image => convert_image(src, &src_ext, &tmp, &dst_ext, cancel),
    }));
    match result {
        Ok(r) => r?,
        Err(_) => return Err(tr("Внутренняя ошибка: файл повреждён или не поддерживается").to_string()),
    }
    check_cancel(cancel)?;
    // Never replaces a file that appeared meanwhile.
    folderfox_core::fsmove::rename_no_replace(&tmp, dst).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            tr("Файл назначения уже существует").to_string()
        } else {
            format!("{}: {e}", tr("Не удалось сохранить файл"))
        }
    })?;
    guard.armed = false;
    Ok(())
}

fn read_limited(src: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(src).map_err(|e| format!("{}: {e}", tr("Не удалось прочитать файл")))?;
    // A FIFO or device would block `read` forever.
    if !meta.is_file() {
        return Err(tr("Не удалось прочитать файл: это не обычный файл").to_string());
    }
    let len = meta.len();
    if len > MAX_DOC_BYTES {
        return Err(tr("Файл слишком большой (больше 512 МБ)").to_string());
    }
    std::fs::read(src).map_err(|e| format!("{}: {e}", tr("Не удалось прочитать файл")))
}

fn write_all(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = File::create(path).map_err(|e| format!("{}: {e}", tr("Не удалось записать файл")))?;
    f.write_all(bytes).and_then(|_| f.flush()).map_err(|e| format!("{}: {e}", tr("Не удалось записать файл")))
}

// ---------------------------------------------------------------------------------------------
// Text documents
// ---------------------------------------------------------------------------------------------

fn convert_text(src: &Path, src_ext: &str, tmp: &Path, dst_ext: &str, cancel: &AtomicBool) -> Result<(), String> {
    let bytes = read_limited(src)?;
    check_cancel(cancel)?;
    let doc = read_text_doc(&bytes, src_ext)?;
    check_cancel(cancel)?;
    let out: Vec<u8> = match dst_ext {
        "docx" => craft_docx::write(&doc).map_err(|e| format!("{}: {e}", tr("Не удалось создать DOCX")))?,
        "odt" => craft_odf::text::export(&doc).map_err(|e| format!("{}: {e}", tr("Не удалось создать ODT")))?,
        "rtf" => craft_rtf::doc::export(&doc).into_bytes(),
        "md" => craft_markdown::export(&doc).into_bytes(),
        "html" => craft_html::doc::export(&doc).into_bytes(),
        _ => return Err(tr("Неподдерживаемый формат назначения").to_string()),
    };
    check_cancel(cancel)?;
    write_all(tmp, &out)
}

fn read_text_doc(bytes: &[u8], ext: &str) -> Result<craft_wordmodel::Document, String> {
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось прочитать файл"));
    match ext {
        "docx" => craft_docx::read(bytes).map_err(|e| bad(&e)),
        "odt" => craft_odf::text::import(bytes).map_err(|e| bad(&e)),
        "rtf" => craft_rtf::doc::import(bytes).map_err(|e| bad(&e)),
        "md" => Ok(craft_markdown::import(&String::from_utf8_lossy(strip_bom(bytes)))),
        "html" => Ok(craft_html::doc::import(&String::from_utf8_lossy(strip_bom(bytes)))),
        "doc" => {
            if craft_doc_binary::is_encrypted(bytes) {
                return Err(tr("Документ защищён паролем").to_string());
            }
            craft_doc_binary::read(bytes).map_err(|e| bad(&e))
        }
        "epub" => epub_to_doc(bytes),
        _ => Err(tr("Неподдерживаемый формат источника").to_string()),
    }
}

fn strip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b)
}

/// The inside of `<body>`, or the whole text when there is none.
fn body_inner(html: &str) -> &str {
    let lower = html.to_ascii_lowercase();
    let Some(start) = lower.find("<body") else { return html };
    let Some(gt) = lower[start..].find('>') else { return html };
    let from = start + gt + 1;
    let to = lower[from..].rfind("</body").map_or(html.len(), |i| from + i);
    &html[from..to]
}

/// An EPUB's chapters, in reading order, read as one HTML document.
fn epub_to_doc(bytes: &[u8]) -> Result<craft_wordmodel::Document, String> {
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось прочитать файл"));
    let mut epub = craft_epub::Epub::open(bytes).map_err(|e| bad(&e))?;
    let spine: Vec<String> = epub.package.spine_paths().map(str::to_string).collect();
    let mut html = String::new();
    for path in &spine {
        let Some(chunk) = epub.read(path).map_err(|e| bad(&e))? else { continue };
        html.push_str(body_inner(&String::from_utf8_lossy(&chunk)));
        html.push('\n');
        if html.len() as u64 > MAX_DOC_BYTES {
            return Err(tr("Книга слишком большая для конвертации").to_string());
        }
    }
    if html.trim().is_empty() {
        return Err(tr("В книге нет текста").to_string());
    }
    // Pictures are resolved against the first chapter's folder: nearly every book keeps its
    // chapters side by side.
    let base = spine.first().cloned().unwrap_or_default();
    let epub = std::cell::RefCell::new(epub);
    let loader = |href: &str| epub.borrow_mut().read_href(&base, href).ok().flatten().map(std::sync::Arc::new);
    Ok(craft_html::doc::import_with(&html, &loader))
}

// ---------------------------------------------------------------------------------------------
// Spreadsheets
// ---------------------------------------------------------------------------------------------

struct Sheet {
    name: String,
    cells: BTreeMap<(u32, u32), Value>,
}

fn convert_sheet(src: &Path, src_ext: &str, tmp: &Path, dst_ext: &str, cancel: &AtomicBool) -> Result<(), String> {
    let bytes = read_limited(src)?;
    check_cancel(cancel)?;
    let sheets = read_sheets(&bytes, src_ext)?;
    check_cancel(cancel)?;
    let out = match dst_ext {
        "xlsx" => write_xlsx(&sheets)?,
        "ods" => write_ods(&sheets)?,
        "csv" => write_csv(&sheets),
        _ => return Err(tr("Неподдерживаемый формат назначения").to_string()),
    };
    check_cancel(cancel)?;
    write_all(tmp, &out)
}

fn read_sheets(bytes: &[u8], ext: &str) -> Result<Vec<Sheet>, String> {
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось прочитать файл"));
    let mut out = Vec::new();
    match ext {
        "xlsx" => {
            use craft_xlsx::{Limits, Package, SheetKind};
            let mut package = Package::open(bytes, &Limits::default()).map_err(|e| bad(&e))?;
            let workbook = package.workbook().map_err(|e| bad(&e))?;
            let strings = package.shared_strings().unwrap_or_default();
            for entry in workbook.sheets.iter().filter(|e| e.kind == SheetKind::Worksheet && e.part.is_some()) {
                let mut cells = BTreeMap::new();
                package
                    .sheet(entry, |row| {
                        for cell in &row.cells {
                            let v = cell.value.resolve(&strings, workbook.date_1904);
                            if !v.is_empty() && (cell.at.row as usize) < MAX_ROWS && (cell.at.col as usize) < MAX_COLS {
                                cells.insert((cell.at.row, cell.at.col), v);
                            }
                        }
                        Ok(())
                    })
                    .map_err(|e| bad(&e))?;
                out.push(Sheet { name: entry.name.clone(), cells });
            }
        }
        "ods" => {
            let wb = craft_ods::read(bytes, &craft_ods::Options::default()).map_err(|e| bad(&e))?;
            for s in wb.sheets {
                let mut cells = BTreeMap::new();
                for (at, c) in &s.cells {
                    let v = match c.value() {
                        Some(v) if !v.is_empty() => v,
                        _ if !c.text.is_empty() => Value::text(c.text.as_str()),
                        _ => continue,
                    };
                    cells.insert((at.row, at.col), v);
                }
                out.push(Sheet { name: s.name, cells });
            }
        }
        "xls" => {
            let read = craft_xls::read(bytes).map_err(|e| bad(&e))?;
            for s in read.workbook.sheets {
                let cells = s.cells.iter().filter(|(_, c)| !c.value.is_empty()).map(|(at, c)| ((at.row, at.col), c.value.clone())).collect();
                out.push(Sheet { name: s.name, cells });
            }
        }
        "csv" => {
            let text = craft_csv::decode_text(bytes);
            let delim = craft_csv::sniff_delimiter(&text, '"') as char;
            let records = craft_csv::records(&text, delim, '"', MAX_ROWS, MAX_COLS);
            let mut cells = BTreeMap::new();
            for (r, rec) in records.iter().enumerate() {
                for (c, field) in rec.iter().enumerate() {
                    if !field.is_empty() {
                        cells.insert((r as u32, c as u32), infer_value(field));
                    }
                }
            }
            out.push(Sheet { name: "Sheet1".into(), cells });
        }
        _ => return Err(tr("Неподдерживаемый формат источника").to_string()),
    }
    if out.is_empty() {
        out.push(Sheet { name: "Sheet1".into(), cells: BTreeMap::new() });
    }
    Ok(out)
}

/// A CSV field as a number when it is a plain decimal that survives the round trip (no leading
/// zeros, at most 15 digits), otherwise as text.
fn infer_value(s: &str) -> Value {
    let t = s.trim();
    let digits = t.strip_prefix('-').unwrap_or(t);
    let (int, frac) = digits.split_once('.').map_or((digits, None), |(a, b)| (a, Some(b)));
    let plain = !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
        && (int == "0" || !int.starts_with('0'))
        && int.len() + frac.map_or(0, str::len) <= 15
        && t == s;
    if plain && let Ok(n) = t.parse::<f64>() {
        return Value::number(n);
    }
    Value::text(s)
}

fn fmt_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Empty => String::new(),
        Value::Number(n) => fmt_number(*n),
        Value::Text(t) => t.to_string(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        Value::Error(e) => e.to_string(),
    }
}

/// First sheet only, values only, UTF-8 with BOM (Excel needs it for Cyrillic).
fn write_csv(sheets: &[Sheet]) -> Vec<u8> {
    let mut out = String::from("\u{feff}");
    if let Some(sheet) = sheets.first() {
        let rows = sheet.cells.keys().map(|k| k.0).max().map_or(0, |m| m as usize + 1);
        let mut by_row: BTreeMap<u32, Vec<(u32, &Value)>> = BTreeMap::new();
        for ((r, c), v) in &sheet.cells {
            by_row.entry(*r).or_default().push((*c, v));
        }
        for r in 0..rows as u32 {
            let cols = by_row.get(&r).map(Vec::as_slice).unwrap_or(&[]);
            let width = cols.last().map_or(0, |(c, _)| *c as usize + 1);
            let mut line = String::new();
            let mut ci = cols.iter().peekable();
            for c in 0..width as u32 {
                if c > 0 {
                    line.push(',');
                }
                if let Some((col, v)) = ci.peek()
                    && *col == c
                {
                    craft_csv::push_field(&mut line, &value_text(v), ',');
                    ci.next();
                }
            }
            out.push_str(&line);
            out.push_str("\r\n");
        }
    }
    out.into_bytes()
}

/// XML text without characters XML 1.0 forbids.
fn xml_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\t' | '\n' | '\r' => o.push(c),
            c if (c as u32) < 0x20 || c == '\u{fffe}' || c == '\u{ffff}' => {}
            c => o.push(c),
        }
    }
    o
}

/// Sheet names Excel and LibreOffice accept: no `[]:*?/\`, 1..=31 chars, unique ignoring case.
fn sheet_names(sheets: &[Sheet]) -> Vec<String> {
    let mut used: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (i, s) in sheets.iter().enumerate() {
        let mut name: String = s
            .name
            .chars()
            .map(|c| if "[]:*?/\\".contains(c) || (c as u32) < 0x20 { '_' } else { c })
            .collect::<String>()
            .trim_matches('\'')
            .chars()
            .take(31)
            .collect();
        if name.trim().is_empty() {
            name = format!("Sheet{}", i + 1);
        }
        let mut candidate = name.clone();
        let mut n = 2;
        while used.contains(&candidate.to_lowercase()) {
            let suffix = format!(" ({n})");
            candidate = format!("{}{suffix}", name.chars().take(31 - suffix.chars().count()).collect::<String>());
            n += 1;
        }
        used.push(candidate.to_lowercase());
        out.push(candidate);
    }
    out
}

fn a1(row: u32, col: u32) -> String {
    craft_xlsx::CellRef::new(row, col).a1()
}

fn write_xlsx(sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    let names: Vec<String> = sheet_names(sheets).iter().map(|n| xml_esc(n)).collect();
    let mut strings: Vec<String> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut bodies: Vec<String> = Vec::new();
    for sheet in sheets {
        let mut xml = String::new();
        let mut current: Option<u32> = None;
        for ((r, c), v) in &sheet.cells {
            if current != Some(*r) {
                if current.is_some() {
                    xml.push_str("</row>");
                }
                xml.push_str(&format!(r#"<row r="{}">"#, r + 1));
                current = Some(*r);
            }
            let at = a1(*r, *c);
            match v {
                Value::Empty => {}
                Value::Number(n) => xml.push_str(&format!(r#"<c r="{at}"><v>{n}</v></c>"#)),
                Value::Bool(b) => xml.push_str(&format!(r#"<c r="{at}" t="b"><v>{}</v></c>"#, u8::from(*b))),
                Value::Error(e) => xml.push_str(&format!(r#"<c r="{at}" t="e"><v>{}</v></c>"#, xml_esc(&e.to_string()))),
                Value::Text(t) => {
                    let esc = xml_esc(t);
                    let next = strings.len();
                    let id = *index.entry(esc.clone()).or_insert(next);
                    if id == next {
                        strings.push(esc);
                    }
                    xml.push_str(&format!(r#"<c r="{at}" t="s"><v>{id}</v></c>"#));
                }
            }
        }
        if current.is_some() {
            xml.push_str("</row>");
        }
        bodies.push(xml);
    }
    let sheet_args: Vec<(&str, &str)> = names.iter().map(String::as_str).zip(bodies.iter().map(String::as_str)).collect();
    let string_args: Vec<&str> = strings.iter().map(String::as_str).collect();
    let bytes = craft_xlsx::testing::workbook(&sheet_args, &string_args);
    if bytes.is_empty() { Err(tr("Не удалось создать XLSX").to_string()) } else { Ok(bytes) }
}

/// `<text:p>` paragraphs for a cell's text (line breaks split paragraphs, runs of spaces and tabs
/// use the ODF elements).
fn ods_paragraphs(s: &str) -> String {
    let mut out = String::new();
    for line in s.split('\n') {
        out.push_str("<text:p>");
        let mut spaces = 0usize;
        let mut first = true;
        let flush = |out: &mut String, spaces: &mut usize, first: bool| {
            if *spaces > 0 {
                if *spaces == 1 && !first {
                    out.push(' ');
                } else {
                    out.push_str(&format!(r#"<text:s text:c="{}"/>"#, spaces));
                }
                *spaces = 0;
            }
        };
        for c in line.trim_end_matches('\r').chars() {
            match c {
                ' ' => spaces += 1,
                '\t' => {
                    flush(&mut out, &mut spaces, first);
                    out.push_str("<text:tab/>");
                    first = false;
                }
                c => {
                    flush(&mut out, &mut spaces, first);
                    out.push_str(&xml_esc(&c.to_string()));
                    first = false;
                }
            }
        }
        flush(&mut out, &mut spaces, first);
        out.push_str("</text:p>");
    }
    out
}

fn write_ods(sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    let names = sheet_names(sheets);
    let mut x = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.3"><office:body><office:spreadsheet>"#,
    );
    for (sheet, name) in sheets.iter().zip(&names) {
        let max_col = sheet.cells.keys().map(|k| k.1).max().map_or(1, |m| m + 1);
        x.push_str(&format!(r#"<table:table table:name="{}"><table:table-column table:number-columns-repeated="{max_col}"/>"#, xml_esc(name)));
        let mut next_row = 0u32;
        let mut it = sheet.cells.iter().peekable();
        while let Some(((r, _), _)) = it.peek().map(|(k, v)| (**k, *v)) {
            if r > next_row {
                x.push_str(&format!(r#"<table:table-row table:number-rows-repeated="{}"><table:table-cell/></table:table-row>"#, r - next_row));
            }
            x.push_str("<table:table-row>");
            let mut next_col = 0u32;
            while let Some(((row, col), v)) = it.peek().map(|(k, v)| (**k, *v)) {
                if row != r {
                    break;
                }
                if col > next_col {
                    x.push_str(&format!(r#"<table:table-cell table:number-columns-repeated="{}"/>"#, col - next_col));
                }
                match v {
                    Value::Number(n) => {
                        let t = fmt_number(*n);
                        x.push_str(&format!(r#"<table:table-cell office:value-type="float" office:value="{n}"><text:p>{t}</text:p></table:table-cell>"#));
                    }
                    Value::Bool(b) => x.push_str(&format!(
                        r#"<table:table-cell office:value-type="boolean" office:boolean-value="{b}"><text:p>{}</text:p></table:table-cell>"#,
                        if *b { "TRUE" } else { "FALSE" }
                    )),
                    other => {
                        let t = value_text(other);
                        x.push_str(&format!(r#"<table:table-cell office:value-type="string">{}</table:table-cell>"#, ods_paragraphs(&t)));
                    }
                }
                next_col = col + 1;
                it.next();
            }
            x.push_str("</table:table-row>");
            next_row = r + 1;
        }
        if sheet.cells.is_empty() {
            x.push_str("<table:table-row><table:table-cell/></table:table-row>");
        }
        x.push_str("</table:table>");
    }
    x.push_str("</office:spreadsheet></office:body></office:document-content>");
    let mut w = craft_odf::PackageWriter::new(craft_odf::mime::SPREADSHEET);
    w.file("content.xml", "text/xml", x.as_bytes());
    w.finish().map_err(|e| format!("{}: {e}", tr("Не удалось создать ODS")))
}

// ---------------------------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------------------------

fn pixel_guard(w: u32, h: u32) -> Result<(), String> {
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        Err(tr("Изображение слишком большое (больше 100 мегапикселей)").to_string())
    } else {
        Ok(())
    }
}

fn convert_image(src: &Path, src_ext: &str, tmp: &Path, dst_ext: &str, cancel: &AtomicBool) -> Result<(), String> {
    let img = decode_image(src, src_ext)?;
    check_cancel(cancel)?;
    encode_image(img, tmp, dst_ext)?;
    check_cancel(cancel)
}

fn decode_image(src: &Path, ext: &str) -> Result<image::DynamicImage, String> {
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось прочитать файл"));
    match ext {
        "heic" => {
            let bytes = read_limited(src)?;
            let info = craft_heif::probe(&bytes).map_err(|e| bad(&format!("{e:?}")))?;
            pixel_guard(info.width, info.height)?;
            let opts = craft_heif::Options { max_pixels: MAX_PIXELS, ..Default::default() };
            let d = craft_heif::decode(&bytes, &opts).map_err(|e| bad(&format!("{e:?}")))?;
            let px: Vec<u8> = d.data.iter().map(|v| (v >> 8) as u8).collect();
            let img = if d.has_alpha {
                image::RgbaImage::from_raw(d.width, d.height, px).map(image::DynamicImage::ImageRgba8)
            } else {
                image::RgbImage::from_raw(d.width, d.height, px).map(image::DynamicImage::ImageRgb8)
            };
            img.ok_or_else(|| tr("Не удалось прочитать файл: неверные данные изображения").to_string())
        }
        "psd" => {
            let bytes = read_limited(src)?;
            let head = craft_psd::Header::from_bytes(&bytes).map_err(|e| bad(&e))?;
            pixel_guard(head.width, head.height)?;
            let file = craft_psd::PsdFile::from_bytes(&bytes).map_err(|e| bad(&e))?;
            let c = file.composite_rgba8().map_err(|e| bad(&e))?;
            image::RgbaImage::from_raw(c.width, c.height, c.data)
                .map(image::DynamicImage::ImageRgba8)
                .ok_or_else(|| tr("Не удалось прочитать файл: неверные данные изображения").to_string())
        }
        _ => {
            use image::ImageDecoder;
            let mut reader = image::ImageReader::open(src).map_err(|e| bad(&e))?.with_guessed_format().map_err(|e| bad(&e))?;
            if reader.format().is_none() {
                let fmt = image::ImageFormat::from_extension(ext).ok_or_else(|| tr("Формат изображения не распознан").to_string())?;
                reader.set_format(fmt);
            }
            let mut decoder = reader.into_decoder().map_err(|e| bad(&e))?;
            let (w, h) = decoder.dimensions();
            pixel_guard(w, h)?;
            let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
            let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| bad(&e))?;
            img.apply_orientation(orientation);
            Ok(img)
        }
    }
}

/// Alpha composited over white.
fn flatten_on_white(img: &image::DynamicImage) -> image::RgbImage {
    let rgba = img.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = u32::from(p[3]);
        let mix = |c: u8| ((u32::from(c) * a + 255 * (255 - a) + 127) / 255) as u8;
        *o = image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])]);
    }
    out
}

fn encode_image(img: image::DynamicImage, tmp: &Path, dst_ext: &str) -> Result<(), String> {
    use image::ImageEncoder;
    use image::codecs::{bmp::BmpEncoder, ico::IcoEncoder, jpeg::JpegEncoder, png::PngEncoder, tiff::TiffEncoder, webp::WebPEncoder};
    use image::{ColorType, DynamicImage, ExtendedColorType};

    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось сохранить изображение"));
    let file = File::create(tmp).map_err(|e| format!("{}: {e}", tr("Не удалось записать файл")))?;
    let mut w = BufWriter::new(file);
    // Pixel layouts every target encoder takes; anything exotic (float, 16-bit for 8-bit-only
    // formats) is brought down to 8 bits.
    let eight = |img: DynamicImage| if img.color().has_alpha() { DynamicImage::ImageRgba8(img.to_rgba8()) } else { DynamicImage::ImageRgb8(img.to_rgb8()) };
    match dst_ext {
        "png" | "tiff" => {
            let img = match img.color() {
                ColorType::L8 | ColorType::La8 | ColorType::Rgb8 | ColorType::Rgba8 | ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16 => img,
                _ => eight(img),
            };
            if dst_ext == "png" {
                PngEncoder::new(&mut w).write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
            } else {
                // The TIFF encoder needs a seekable sink.
                let mut cur = std::io::Cursor::new(Vec::new());
                TiffEncoder::new(&mut cur).write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
                w.write_all(cur.get_ref()).map_err(|e| bad(&e))?;
            }
        }
        "jpg" => {
            let rgb = flatten_on_white(&img);
            JpegEncoder::new_with_quality(&mut w, 92).write_image(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8).map_err(|e| bad(&e))?;
        }
        "webp" => {
            let img = eight(img);
            WebPEncoder::new_lossless(&mut w).write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
        }
        "bmp" => {
            let img = eight(img);
            BmpEncoder::new(&mut w).write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
        }
        "ico" => {
            let img = if img.width() > ICO_MAX || img.height() > ICO_MAX {
                img.resize(ICO_MAX, ICO_MAX, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            let rgba = img.to_rgba8();
            IcoEncoder::new(&mut w).write_image(rgba.as_raw(), rgba.width(), rgba.height(), ExtendedColorType::Rgba8).map_err(|e| bad(&e))?;
        }
        _ => return Err(tr("Неподдерживаемый формат назначения").to_string()),
    }
    w.flush().map_err(|e| bad(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-convert-{tag}-{}-{}", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run(src: &Path, dst: &Path) -> Result<(), String> {
        convert(src, dst, &AtomicBool::new(false))
    }

    fn exts(src: &str) -> Vec<&'static str> {
        targets(src).iter().map(|t| t.ext).collect()
    }

    #[test]
    fn targets_tables() {
        assert_eq!(exts("docx"), ["odt", "rtf", "md", "html"]);
        assert_eq!(exts("htm"), ["docx", "odt", "rtf", "md"]);
        assert_eq!(exts("doc"), ["docx", "odt", "rtf", "md", "html"]);
        assert_eq!(exts("xlsx"), ["ods", "csv"]);
        assert_eq!(exts("csv"), ["xlsx", "ods"]);
        assert_eq!(exts("jpeg"), ["png", "webp", "bmp", "tiff", "ico"]);
        assert_eq!(exts("tif"), ["png", "jpg", "webp", "bmp", "ico"]);
        assert!(targets("exe").is_empty());
        assert!(targets("").is_empty());
        let md = targets("docx").into_iter().find(|t| t.ext == "md").unwrap();
        assert!(md.lossy);
        let odt = targets("docx").into_iter().find(|t| t.ext == "odt").unwrap();
        assert!(!odt.lossy);
        assert!(targets("png").iter().find(|t| t.ext == "jpg").unwrap().lossy);
        assert!(targets("png").iter().find(|t| t.ext == "ico").unwrap().lossy);
        assert!(!targets("png").iter().find(|t| t.ext == "bmp").unwrap().lossy);
        assert!(targets("xlsx").iter().all(|t| t.lossy));
        assert!(targets("csv").iter().all(|t| !t.lossy));
    }

    #[test]
    fn markdown_docx_markdown_keeps_text() {
        let dir = scratch("md");
        let md = dir.join("a.md");
        std::fs::write(&md, "First paragraph here.\n\nSecond paragraph, with words.\n").unwrap();
        let docx = dir.join("a.docx");
        run(&md, &docx).unwrap();
        let back = dir.join("b.md");
        run(&docx, &back).unwrap();
        let text = std::fs::read_to_string(&back).unwrap();
        assert!(text.contains("First paragraph here."), "{text}");
        assert!(text.contains("Second paragraph, with words."), "{text}");
        // Other text targets also come out.
        for ext in ["odt", "rtf", "html"] {
            let out = dir.join(format!("c.{ext}"));
            run(&docx, &out).unwrap();
            assert!(std::fs::metadata(&out).unwrap().len() > 0);
        }
        // odt -> md reads the file our own writer made.
        let odt_back = dir.join("d.md");
        run(&dir.join("c.odt"), &odt_back).unwrap();
        assert!(std::fs::read_to_string(&odt_back).unwrap().contains("Second paragraph"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn csv_xlsx_csv_keeps_cells() {
        let dir = scratch("csv");
        let csv = dir.join("a.csv");
        std::fs::write(&csv, "name,qty,note\nтест,3,\"a, b\"\nx,2.5,007\n").unwrap();
        let xlsx = dir.join("a.xlsx");
        run(&csv, &xlsx).unwrap();
        let back = dir.join("b.csv");
        run(&xlsx, &back).unwrap();
        let text = std::fs::read_to_string(&back).unwrap();
        let text = text.trim_start_matches('\u{feff}');
        assert_eq!(text, "name,qty,note\r\nтест,3,\"a, b\"\r\nx,2.5,007\r\n");
        // csv -> ods -> csv, and ods -> xlsx.
        let ods = dir.join("a.ods");
        run(&csv, &ods).unwrap();
        let back2 = dir.join("c.csv");
        run(&ods, &back2).unwrap();
        assert_eq!(std::fs::read_to_string(&back2).unwrap().trim_start_matches('\u{feff}'), text);
        run(&ods, &dir.join("d.xlsx")).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn png_jpg_png_keeps_dimensions() {
        let dir = scratch("img");
        let png = dir.join("a.png");
        image::RgbaImage::from_fn(37, 21, |x, y| image::Rgba([x as u8 * 5, y as u8 * 9, 128, if x < 5 { 0 } else { 255 }])).save(&png).unwrap();
        let jpg = dir.join("a.jpg");
        run(&png, &jpg).unwrap();
        let back = dir.join("b.png");
        run(&jpg, &back).unwrap();
        assert_eq!(image::image_dimensions(&back).unwrap(), (37, 21));
        for ext in ["webp", "bmp", "tiff", "ico"] {
            let out = dir.join(format!("c.{ext}"));
            run(&png, &out).unwrap();
            assert_eq!(image::image_dimensions(&out).unwrap(), (37, 21), "{ext}");
        }
        // And back from the lossless ones.
        run(&dir.join("c.webp"), &dir.join("d.png")).unwrap();
        run(&dir.join("c.tiff"), &dir.join("e.png")).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ico_output_fits_256() {
        let dir = scratch("ico");
        let png = dir.join("big.png");
        image::RgbImage::from_pixel(600, 300, image::Rgb([10, 20, 30])).save(&png).unwrap();
        let ico = dir.join("big.ico");
        run(&png, &ico).unwrap();
        let (w, h) = image::image_dimensions(&ico).unwrap();
        assert!(w <= 256 && h <= 256, "{w}x{h}");
        assert_eq!((w, h), (256, 128));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancel_and_existing_dst() {
        let dir = scratch("cancel");
        let png = dir.join("a.png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3])).save(&png).unwrap();
        let dst = dir.join("a.jpg");
        let cancel = AtomicBool::new(true);
        assert!(convert(&png, &dst, &cancel).is_err());
        assert!(!dst.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");

        std::fs::write(&dst, b"keep me").unwrap();
        assert!(run(&png, &dst).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"keep me");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        // Garbage input is an error, not a panic, and leaves nothing behind.
        let bad = dir.join("bad.docx");
        std::fs::write(&bad, b"not a document").unwrap();
        assert!(run(&bad, &dir.join("bad.md")).is_err());
        assert!(run(&png, &dir.join("a.docx")).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(&dir).ok();
    }
}
