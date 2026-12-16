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

use crate::convert::Photo;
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
        "jpeg" | "jpe" | "jfif" => "jpg".into(),
        "j2k" | "jpx" | "jpf" | "j2c" | "jpc" => "jp2".into(),
        "pbm" | "pgm" | "ppm" | "pam" => "pnm".into(),
        "svgz" => "svg".into(),
        _ if crate::viewers::raw::EXTS.contains(&e.as_str()) => CAMERA.into(),
        "tif" => "tiff".into(),
        "htm" => "html".into(),
        "markdown" => "md".into(),
        "heif" => "heic".into(),
        "tsv" => "csv".into(),
        _ => e,
    }
}

/// Every camera RAW format; the picture the camera embedded is taken.
const CAMERA: &str = "camera raw";

fn kind_of(canon_ext: &str) -> Option<Kind> {
    match canon_ext {
        "docx" | "odt" | "rtf" | "md" | "html" | "doc" | "epub" => Some(Kind::Text),
        "xlsx" | "ods" | "xls" | "csv" => Some(Kind::Sheet),
        "png" | "jpg" | "webp" | "gif" | "bmp" | "tiff" | "ico" | "heic" | "psd" | "tga" | "qoi"
        | "jxl" | "avif" | "jp2" | "svg" | "exr" | "hdr" | "dds" | "pnm" | CAMERA => Some(Kind::Image),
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
        "avif" => "AVIF",
        "jxl" => "JPEG XL",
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
        "avif" => "avif",
        "jxl" => "jxl",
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
        Kind::Image => &["png", "jpg", "webp", "avif", "jxl", "bmp", "tiff", "ico"],
    };
    list.iter()
        .filter(|t| **t != src)
        .map(|t| {
            let lossy = match kind {
                Kind::Text => text_rank(t) < text_rank(&src),
                // Values only: formulas, styles, number formats and all but the first sheet (csv) are dropped.
                Kind::Sheet => src != "csv",
                Kind::Image => {
                    matches!(*t, "jpg" | "ico" | "avif")
                        // Animation / layers are flattened into one picture.
                        || matches!(src.as_str(), "gif" | "psd" | "svg" | "exr" | "hdr" | CAMERA)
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

/// Removes a private temp directory and everything in it.
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_new_nofollow(path: &Path) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Creates the temp file next to `dst` exclusively without following symlinks.
fn create_temp_file(dst: &Path) -> std::io::Result<(File, PathBuf)> {
    let dir = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    for _ in 0..1000 {
        // Short on purpose: a long source name plus a suffix would overflow the
        // 255-byte file name limit.
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".folderfox-conv-{}-t{n}.tmp", std::process::id()));
        match open_new_nofollow(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free temp file"))
}

/// Creates a fresh private (0700 on Unix) temp directory under `parent`.
fn create_temp_dir(parent: &Path) -> std::io::Result<PathBuf> {
    for _ in 0..1000 {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".folderfox-tmp-{}-{n}", std::process::id()));
        match std::fs::create_dir(&path) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free temp directory"))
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
    run(src, dst, None, None, cancel)
}

/// A picture into a picture with the choices of the dialog; into its own
/// format as well, for a smaller copy. `ffmpeg` writes lossy JPEG XL.
pub fn convert_photo(src: &Path, dst: &Path, options: &Photo, ffmpeg: Option<&Path>, cancel: &AtomicBool) -> Result<(), String> {
    run(src, dst, Some(options), ffmpeg, cancel)
}

/// Can be opened as a picture here.
pub fn is_photo(ext: &str) -> bool {
    kind_of(&canon(ext)) == Some(Kind::Image)
}

fn run(src: &Path, dst: &Path, photo: Option<&Photo>, ffmpeg: Option<&Path>, cancel: &AtomicBool) -> Result<(), String> {
    check_cancel(cancel)?;
    if dst.symlink_metadata().is_ok() {
        return Err(tr("Файл назначения уже существует").to_string());
    }
    let src_ext = canon(&src.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default());
    let dst_ext = canon(&dst.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default());
    let Some(kind) = kind_of(&src_ext) else {
        return Err(trf("Формат «{}» не поддерживается для конвертации", &[&src_ext]));
    };
    let again = photo.is_some() && kind == Kind::Image && src_ext == dst_ext;
    if !again && !targets(&src_ext).iter().any(|t| t.ext == dst_ext) {
        return Err(trf("Конвертация «{}» → «{}» не поддерживается", &[&src_ext, &dst_ext]));
    }
    let (tmp_file, tmp) = create_temp_file(dst).map_err(|e| format!("{}: {e}", tr("Не удалось записать файл")))?;
    let mut guard = TempGuard { path: tmp.clone(), armed: true };
    let result = catch_unwind(AssertUnwindSafe(move || match kind {
        Kind::Text => convert_text(src, &src_ext, tmp_file, &dst_ext, cancel),
        Kind::Sheet => convert_sheet(src, &src_ext, tmp_file, &dst_ext, cancel),
        Kind::Image => convert_image(src, &src_ext, tmp_file, &dst_ext, photo, ffmpeg, cancel),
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

fn write_all(mut f: File, bytes: &[u8]) -> Result<(), String> {
    f.write_all(bytes).and_then(|_| f.flush()).map_err(|e| format!("{}: {e}", tr("Не удалось записать файл")))
}

// ---------------------------------------------------------------------------------------------
// Text documents
// ---------------------------------------------------------------------------------------------

fn convert_text(src: &Path, src_ext: &str, tmp: File, dst_ext: &str, cancel: &AtomicBool) -> Result<(), String> {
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

fn convert_sheet(src: &Path, src_ext: &str, tmp: File, dst_ext: &str, cancel: &AtomicBool) -> Result<(), String> {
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

/// A decoded picture with what its file said about it.
struct Picture {
    img: image::DynamicImage,
    icc: Option<Vec<u8>>,
    /// Without the orientation, which is applied already.
    exif: Option<Vec<u8>>,
}

impl From<image::DynamicImage> for Picture {
    fn from(img: image::DynamicImage) -> Self {
        Picture { img, icc: None, exif: None }
    }
}

fn convert_image(
    src: &Path,
    src_ext: &str,
    tmp: File,
    dst_ext: &str,
    photo: Option<&Photo>,
    ffmpeg: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut pic = decode_image(src, src_ext, photo.map_or(0, |o| o.side))?;
    check_cancel(cancel)?;
    if let Some(o) = photo {
        pic = change(pic, o);
        check_cancel(cancel)?;
    } else {
        pic.exif = None;
    }
    encode_image(pic, tmp, dst_ext, photo, ffmpeg, cancel)?;
    check_cancel(cancel)
}

/// Turn, size and colour as chosen in the dialog.
fn change(mut pic: Picture, o: &Photo) -> Picture {
    pic.img = match o.turn {
        90 => pic.img.rotate90(),
        180 => pic.img.rotate180(),
        270 => pic.img.rotate270(),
        _ => pic.img,
    };
    if o.side > 0 && pic.img.width().max(pic.img.height()) > o.side {
        pic.img = pic.img.resize(o.side, o.side, image::imageops::FilterType::Lanczos3);
    }
    if o.gray {
        pic.img = pic.img.grayscale();
        // The profile is one for colours.
        pic.icc = None;
    }
    if !o.exif {
        pic.exif = None;
    }
    pic
}

/// `side`: how long a drawing becomes, 0 = its own size.
fn decode_image(src: &Path, ext: &str, side: u32) -> Result<Picture, String> {
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось прочитать файл"));
    match ext {
        "svg" => crate::viewers::svg::picture(src, side).map(|i| image::DynamicImage::ImageRgba8(i).into()).map_err(|e| bad(&e)),
        CAMERA => crate::viewers::raw::picture(src).map(|(img, _)| img.into()).map_err(|e| bad(&e)),
        "psd" => {
            let bytes = read_limited(src)?;
            let head = craft_psd::Header::from_bytes(&bytes).map_err(|e| bad(&e))?;
            pixel_guard(head.width, head.height)?;
            let file = craft_psd::PsdFile::from_bytes(&bytes).map_err(|e| bad(&e))?;
            let c = file.composite_rgba8().map_err(|e| bad(&e))?;
            image::RgbaImage::from_raw(c.width, c.height, c.data)
                .map(|i| image::DynamicImage::ImageRgba8(i).into())
                .ok_or_else(|| tr("Не удалось прочитать файл: неверные данные изображения").to_string())
        }
        _ => {
            use image::ImageDecoder;
            crate::photo_codecs::register();
            let reader = image::ImageReader::open(src).map_err(|e| bad(&e))?.with_guessed_format().map_err(|e| bad(&e))?;
            let mut decoder = reader.into_decoder().map_err(|e| bad(&e))?;
            let (w, h) = decoder.dimensions();
            pixel_guard(w, h)?;
            let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
            // One for CMYK does not fit the RGB numbers that come out.
            let icc = decoder.icc_profile().ok().flatten().filter(|p| p.get(16..20) == Some(b"RGB "));
            let mut exif = decoder.exif_metadata().ok().flatten();
            if let Some(e) = &mut exif {
                let _ = image::metadata::Orientation::remove_from_exif_chunk(e);
            }
            let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| bad(&e))?;
            img.apply_orientation(orientation);
            if matches!(ext, "exr" | "hdr") {
                img = from_linear(&img);
            }
            Ok(Picture { img, icc, exif })
        }
    }
}

/// EXR and HDR hold amounts of light; screens want sRGB numbers.
fn from_linear(img: &image::DynamicImage) -> image::DynamicImage {
    let mut px = img.to_rgba32f();
    for p in px.pixels_mut() {
        for c in &mut p.0[..3] {
            let v = c.clamp(0., 1.);
            *c = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 };
        }
    }
    let out = image::DynamicImage::ImageRgba32F(px);
    if img.color().has_alpha() { out.to_rgba16().into() } else { out.to_rgb16().into() }
}

/// Alpha composited over a gray level: 255 white, 0 black.
fn flatten_on(img: &image::DynamicImage, back: u8) -> image::RgbImage {
    let rgba = img.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = u32::from(p[3]);
        let mix = |c: u8| ((u32::from(c) * a + u32::from(back) * (255 - a) + 127) / 255) as u8;
        *o = image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])]);
    }
    out
}

/// The colour profile always goes along: without it the numbers of a photo
/// with a wide gamut mean other colours.
fn describe(encoder: &mut impl image::ImageEncoder, icc: Option<Vec<u8>>, exif: Option<Vec<u8>>) {
    // A format that has no place for it is no reason to fail.
    if let Some(icc) = icc {
        let _ = encoder.set_icc_profile(icc);
    }
    if let Some(exif) = exif {
        let _ = encoder.set_exif_metadata(exif);
    }
}

/// Lossy JPEG XL through ffmpeg: there is no free encoder to build in.
fn jxl_by_ffmpeg(ffmpeg: &Path, img: &image::DynamicImage, quality: u8, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let dir = create_temp_dir(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let guard = TempDirGuard(dir.clone());
    let png = dir.join("in.png");
    let jxl = dir.join("out.jxl");
    let file = open_new_nofollow(&png).map_err(|e| e.to_string())?;
    let mut file = BufWriter::new(file);
    img.write_to(&mut file, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    file.into_inner().map_err(|e| e.to_string())?;
    // The scale of libjxl's own tools.
    let distance = if quality >= 30 { 0.1 + f32::from(100 - quality.min(100)) * 0.09 } else { 6.4 + f32::from(30 - quality) * 0.3 };
    let recipe = crate::convert::Recipe {
        ext: "jxl".into(),
        pre: Vec::new(),
        args: ["-c:v", "libjxl", "-distance", &format!("{distance:.2}"), "-frames:v", "1"].map(String::from).to_vec(),
        length_ms: None,
    };
    crate::convert::run_ffmpeg(ffmpeg, &png, &jxl, &recipe, cancel, |_| {})?;
    let bytes = std::fs::read(&jxl).map_err(|e| e.to_string())?;
    drop(guard);
    Ok(bytes)
}

fn encode_image(
    pic: Picture,
    file: File,
    dst_ext: &str,
    photo: Option<&Photo>,
    ffmpeg: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType as PngFilter};
    use image::codecs::{bmp::BmpEncoder, ico::IcoEncoder, jpeg::JpegEncoder, png::PngEncoder, tiff::TiffEncoder, webp::WebPEncoder};
    use image::{ColorType, DynamicImage, ExtendedColorType};

    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", tr("Не удалось сохранить изображение"));
    let mut w = BufWriter::new(file);
    let Picture { mut img, mut icc, exif } = pic;
    // These cannot carry a profile here.
    if matches!(dst_ext, "avif" | "jxl" | "bmp" | "ico")
        && let Some(icc) = icc.take()
        && img.color().has_color()
    {
        img = crate::photo_codecs::to_srgb(img, &icc);
    }
    let quality = photo.map_or(85, |o| o.quality.clamp(1, 100));
    // Pixel layouts every target encoder takes; anything exotic (float, 16-bit for 8-bit-only
    // formats) is brought down to 8 bits.
    let eight = |img: DynamicImage| if img.color().has_alpha() { DynamicImage::ImageRgba8(img.to_rgba8()) } else { DynamicImage::ImageRgb8(img.to_rgb8()) };
    match dst_ext {
        "png" | "tiff" => {
            let icc = icc.filter(|_| img.color().has_color());
            let img = match img.color() {
                ColorType::L8 | ColorType::La8 | ColorType::Rgb8 | ColorType::Rgba8 | ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16 => img,
                _ => eight(img),
            };
            if dst_ext == "png" {
                let mut enc = match photo.map(|o| o.packing.as_str()) {
                    Some("medium") => PngEncoder::new_with_quality(&mut w, CompressionType::Default, PngFilter::Adaptive),
                    Some("best") => PngEncoder::new_with_quality(&mut w, CompressionType::Best, PngFilter::Adaptive),
                    _ => PngEncoder::new(&mut w),
                };
                describe(&mut enc, icc, exif);
                enc.write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
            } else {
                // The TIFF encoder needs a seekable sink.
                let mut cur = std::io::Cursor::new(Vec::new());
                let mut enc = TiffEncoder::new(&mut cur);
                describe(&mut enc, icc, None);
                enc.write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
                w.write_all(cur.get_ref()).map_err(|e| bad(&e))?;
            }
        }
        "jpg" => {
            let rgb = flatten_on(&img, if photo.is_some_and(|o| o.black) { 0 } else { 255 });
            let mut enc = JpegEncoder::new_with_quality(&mut w, photo.map_or(92, |o| o.quality.clamp(1, 100)));
            describe(&mut enc, icc, exif);
            enc.write_image(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8).map_err(|e| bad(&e))?;
        }
        "avif" => {
            let bytes = crate::photo_codecs::write_avif(&img, quality, exif.as_deref()).map_err(|e| bad(&e))?;
            w.write_all(&bytes).map_err(|e| bad(&e))?;
        }
        "jxl" => {
            let bytes = match (photo, ffmpeg) {
                (Some(o), Some(ffmpeg)) if !o.lossless => {
                    let jxl = jxl_by_ffmpeg(ffmpeg, &img, quality, cancel).map_err(|e| bad(&e))?;
                    crate::photo_codecs::jxl_with_exif(jxl, exif.as_deref())
                }
                _ => crate::photo_codecs::write_jxl(&img, exif.as_deref()).map_err(|e| bad(&e))?,
            };
            w.write_all(&bytes).map_err(|e| bad(&e))?;
        }
        "webp" if photo.is_some_and(|o| !o.lossless) => {
            let icc = icc.filter(|_| img.color().has_color());
            let bytes = crate::photo_codecs::write_webp(&img, quality, icc.as_deref(), exif.as_deref()).map_err(|e| bad(&e))?;
            w.write_all(&bytes).map_err(|e| bad(&e))?;
        }
        "webp" => {
            let img = eight(img);
            let mut enc = WebPEncoder::new_lossless(&mut w);
            describe(&mut enc, icc, exif);
            enc.write_image(img.as_bytes(), img.width(), img.height(), img.color().into()).map_err(|e| bad(&e))?;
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
        assert_eq!(exts("jpeg"), ["png", "webp", "avif", "jxl", "bmp", "tiff", "ico"]);
        assert_eq!(exts("tif"), ["png", "jpg", "webp", "avif", "jxl", "bmp", "ico"]);
        assert_eq!(exts("CR2").len(), 8);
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

    /// A small EXIF block: turned by 90 degrees, made by "Cam".
    fn exif_turned() -> Vec<u8> {
        let mut e = b"II*\0\x08\0\0\0\x02\0".to_vec();
        e.extend(b"\x0f\x01\x02\0\x04\0\0\0Cam\0");
        e.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0");
        e.extend([0; 4]);
        e
    }

    #[test]
    fn photo_choices_are_applied() {
        use image::{ImageDecoder as _, ImageEncoder as _};
        let dir = std::env::temp_dir().join(format!("folderfox-photo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.jpg");
        // Not a real one: only its place in the file matters here.
        let profile = b"0123456789abcdefRGB profile".to_vec();
        let img = image::RgbImage::from_fn(400, 200, |x, y| image::Rgb([(x / 2) as u8, y as u8, (x * y) as u8]));
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(File::create(&src).unwrap(), 95);
        enc.set_exif_metadata(exif_turned()).unwrap();
        enc.set_icc_profile(profile.clone()).unwrap();
        enc.write_image(img.as_raw(), 400, 200, image::ExtendedColorType::Rgb8).unwrap();
        let no = AtomicBool::new(false);
        let go = |name: &str, o: Photo| {
            let dst = dir.join(name);
            convert_photo(&src, &dst, &o, None, &no).unwrap();
            let mut d = image::ImageReader::open(&dst).unwrap().into_decoder().unwrap();
            let (size, exif, icc) = (d.dimensions(), d.exif_metadata().unwrap(), d.icc_profile().unwrap());
            (size, exif, icc, std::fs::metadata(&dst).unwrap().len())
        };
        // Its own format, with the turn of the camera applied once.
        let plain = go("b.jpg", Photo { quality: 90, ..Default::default() });
        assert_eq!((plain.0, &plain.1), ((200, 400), &None));
        assert_eq!(plain.2.as_deref(), Some(&profile[..]), "the colours keep their meaning");
        let small = go("c.jpg", Photo { quality: 40, ..Default::default() });
        assert!(small.3 < plain.3);
        // Size, a turn by hand, EXIF kept but not its orientation.
        for ext in ["jpg", "png", "webp", "avif", "jxl"] {
            let o = Photo { format: ext.into(), side: 100, turn: 90, exif: true, ..Default::default() };
            let got = go(&format!("d.{ext}"), o);
            assert_eq!(got.0, (100, 50), "{ext}");
            let exif = got.1.expect(ext);
            // The photo stream learns the shape from the first bytes.
            assert_eq!(crate::viewers::raw::photo_facts(&dir.join(format!("d.{ext}"))).0, Some(2.), "{ext}");
            assert!(exif.windows(3).any(|w| w == b"Cam"), "{ext}");
            assert!(!matches!(image::metadata::Orientation::from_exif_chunk(&exif), Some(o) if o != image::metadata::Orientation::NoTransforms), "{ext}");
            if ext == "webp" {
                assert_eq!(got.2.as_deref(), Some(&profile[..]), "{ext}");
            }
        }
        // Never larger than it was; gray goes into every format.
        for ext in crate::convert::PHOTO_FORMATS {
            let o = Photo { format: ext.to_string(), side: 4000, gray: true, exif: true, ..Default::default() };
            let got = go(&format!("e.{ext}"), o);
            assert_eq!(got.0, if *ext == "ico" { (128, 256) } else { (200, 400) }, "{ext}");
            let px = decode_image(&dir.join(format!("e.{ext}")), ext, 0).unwrap().img.to_rgb8();
            assert!(px.pixels().all(|p| p[0].abs_diff(p[1]) < 6 && p[1].abs_diff(p[2]) < 6), "{ext}");
        }
        // Without the dialog the menu keeps to itself.
        assert!(convert(&src, &dir.join("f.jpg"), &no).is_err());
        assert!(is_photo("HEIC") && !is_photo("mp4") && !is_photo("docx"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transparent_parts_take_the_chosen_colour() {
        let clear = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, 0])));
        assert_eq!(flatten_on(&clear, 255).get_pixel(0, 0).0, [255; 3]);
        assert_eq!(flatten_on(&clear, 0).get_pixel(0, 0).0, [0; 3]);
    }

    /// How far two pictures are apart on average, in steps of 255.
    fn apart(a: &image::RgbaImage, b: &image::RgbaImage) -> f64 {
        assert_eq!(a.dimensions(), b.dimensions());
        a.as_raw().iter().zip(b.as_raw()).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / a.as_raw().len() as f64
    }

    #[test]
    fn new_formats_keep_the_picture() {
        let dir = scratch("codecs");
        let no = AtomicBool::new(false);
        let img = image::RgbaImage::from_fn(161, 97, |x, y| {
            image::Rgba([(x + 40) as u8, (y * 2) as u8, 200 - x as u8, if x < 80 { 255 } else { (y * 2 + 60) as u8 }])
        });
        let src = dir.join("a.png");
        img.save(&src).unwrap();
        for (ext, lossless, most) in [("jxl", true, 0.), ("webp", true, 0.), ("webp", false, 4.), ("avif", false, 3.)] {
            let dst = dir.join(format!("b{lossless}.{ext}"));
            let o = Photo { format: ext.into(), quality: 95, lossless, ..Default::default() };
            convert_photo(&src, &dst, &o, None, &no).unwrap();
            let back = decode_image(&dst, ext, 0).unwrap().img.to_rgba8();
            // The viewer reads them too, whatever the name says.
            let named = dir.join(format!("c{lossless}{ext}.jpg"));
            std::fs::copy(&dst, &named).unwrap();
            assert_eq!(crate::viewers::util::decode_image_path(&named).unwrap().0.to_rgba8(), back, "{ext}");
            assert!(apart(&img, &back) <= most, "{ext} {lossless}: {}", apart(&img, &back));
        }
        let svg = dir.join("d.svg");
        std::fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#f00"/></svg>"##).unwrap();
        for (side, size) in [(0, (20, 10)), (200, (200, 100))] {
            let got = decode_image(&svg, "svg", side).unwrap().img.to_rgba8();
            assert_eq!((got.dimensions(), got.get_pixel(1, 1).0), (size, [255, 0, 0, 255]));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Damaged files end as an error: nothing hangs, nothing gets out.
    #[test]
    fn damaged_photos_are_errors() {
        let dir = scratch("damaged");
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8 * 3, y as u8 * 5, 90])));
        let avif = crate::photo_codecs::write_avif(&img, 85, None).unwrap();
        let jxl = crate::photo_codecs::write_jxl(&img, None).unwrap();
        // Another brand in front, as some programs write it.
        let mut mif1 = avif.clone();
        mif1[8..12].copy_from_slice(b"mif1");
        mif1[16..20].copy_from_slice(b"avif");
        let path = dir.join("m.avif");
        std::fs::write(&path, &mif1).unwrap();
        assert_eq!(crate::viewers::util::decode_image_path(&path).unwrap().0.width(), 64);
        for (ext, good) in [("avif", &avif), ("jxl", &jxl)] {
            let path = dir.join(format!("d.{ext}"));
            for i in 0..good.len().min(600) {
                let mut bad = good.clone();
                let at = good.len() - 1 - i * good.len() / good.len().min(600);
                bad[at] ^= 0x5A;
                if i % 7 == 0 {
                    bad.truncate(at);
                }
                std::fs::write(&path, &bad).unwrap();
                let _ = crate::viewers::util::decode_image_path(&path);
                let _ = crate::viewers::raw::photo_facts(&path);
            }
        }
    }

    #[test]
    fn wide_colours_become_srgb() {
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let green = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 4, image::Rgb([100, 200, 100])));
        let got = crate::photo_codecs::to_srgb(green, &p3).to_rgb8().get_pixel(0, 0).0;
        assert!(got[0] < 80 && got[1] >= 200, "{got:?}");
    }

    /// Files written by another program: `cargo test -- --ignored ffmpeg`.
    #[test]
    #[ignore = "needs ffmpeg with libaom and libjxl"]
    fn reads_what_ffmpeg_writes() {
        let dir = scratch("ffmpeg");
        let no = AtomicBool::new(false);
        let src = dir.join("a.png");
        // Smooth, or the halved colour planes count as a difference.
        let img = image::RgbaImage::from_fn(4000, 3000, |x, y| image::Rgba([(x / 16) as u8, (y / 12) as u8, ((x + y) / 28) as u8, 255]));
        img.save(&src).unwrap();
        for (name, args) in [
            ("420.avif", "-c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv420p"),
            ("444.avif", "-c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv444p"),
            ("10bit.avif", "-c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv420p10le"),
            ("709.avif", "-vf scale=out_color_matrix=bt709 -colorspace bt709 -c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv420p"),
            ("a.jxl", "-c:v libjxl -distance 1"),
            ("a.jp2", "-c:v jpeg2000 -pix_fmt rgb24"),
        ] {
            let dst = dir.join(name);
            let out = std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-i"]).arg(&src).args(args.split(' ')).arg(&dst).output().unwrap();
            assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
            let start = std::time::Instant::now();
            let back = decode_image(&dst, &canon(name.rsplit('.').next().unwrap()), 0).unwrap().img.to_rgba8();
            println!("{name}: off by {:.2}, {:?}", apart(&img, &back), start.elapsed());
            assert!(apart(&img, &back) < 2.5, "{name}");
            // Within the limits of the viewer too.
            assert_eq!(crate::viewers::util::decode_image_path(&dst).unwrap().0.width(), 4000, "{name}");
        }
        for (ext, lossless) in [("jpg", false), ("webp", false), ("avif", false), ("jxl", false), ("jxl", true), ("webp", true), ("png", true)] {
            let dst = dir.join(format!("w{lossless}.{ext}"));
            let o = Photo { format: ext.into(), lossless, ..Default::default() };
            let start = std::time::Instant::now();
            convert_photo(&src, &dst, &o, Some(Path::new("ffmpeg")), &no).unwrap();
            let took = start.elapsed();
            let back = decode_image(&dst, ext, 0).unwrap().img.to_rgba8();
            println!("write {ext} {lossless}: {} KB, off by {:.2}, {took:?}", std::fs::metadata(&dst).unwrap().len() / 1024, apart(&img, &back));
            assert!(apart(&img, &back) < 2.5, "{ext}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
