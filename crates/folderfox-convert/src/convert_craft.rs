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
/// Hard caps for spreadsheet-to-CSV export: a sparse sheet with cells at the
/// far grid edge would otherwise materialise billions of empty fields.
const MAX_CSV_FIELDS: usize = 10_000_000;
const MAX_CSV_BYTES: usize = 128 << 20;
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
        "json" => "JSON",
        "png" => "PNG",
        "jpg" => "JPEG",
        "webp" => "WebP",
        "avif" => "AVIF",
        "jxl" => "JPEG XL",
        "bmp" => "BMP",
        "tiff" => "TIFF",
        "ico" => "ICO",
        "pdf" => "PDF",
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
        "json" => "json",
        "png" => "png",
        "jpg" => "jpg",
        "webp" => "webp",
        "avif" => "avif",
        "jxl" => "jxl",
        "bmp" => "bmp",
        "tiff" => "tiff",
        "ico" => "ico",
        "pdf" => "pdf",
        _ => "",
    }
}

/// Targets for a source extension (lowercase, no dot). Empty = not convertible here.
pub fn targets(src_ext: &str) -> Vec<Target> {
    let src = canon(src_ext);
    let Some(kind) = kind_of(&src) else { return Vec::new() };
    let list: &[&str] = match kind {
        Kind::Text => &["docx", "odt", "rtf", "md", "html"],
        Kind::Sheet => &["xlsx", "ods", "csv", "json", "md", "html"],
        Kind::Image => &["png", "jpg", "webp", "avif", "jxl", "bmp", "tiff", "ico", "pdf"],
    };
    list.iter()
        .filter(|t| kind == Kind::Image || **t != src)
        .map(|t| {
            let lossy = match kind {
                Kind::Text => text_rank(t) < text_rank(&src),
                // Values only: formulas, styles, number formats and all but the first sheet (csv) are dropped.
                Kind::Sheet => src != "csv" || matches!(*t, "json" | "md" | "html"),
                Kind::Image => {
                    matches!(*t, "jpg" | "ico" | "avif" | "pdf")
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
    crate::viewers::regular::read(src, MAX_DOC_BYTES).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidInput => tr("Не удалось прочитать файл: это не обычный файл").to_string(),
        std::io::ErrorKind::FileTooLarge => tr("Файл слишком большой (больше 512 МБ)").to_string(),
        _ => format!("{}: {e}", tr("Не удалось прочитать файл")),
    })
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
        "csv" => write_csv(&sheets)?,
        "json" => write_json(&sheets)?,
        "md" => write_md(&sheets)?,
        "html" => write_html(&sheets)?,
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
            let strings = crate::viewers::spreadsheet::strings(&mut package).map_err(|e| bad(&e))?;
            for entry in workbook.sheets.iter().filter(|e| e.kind == SheetKind::Worksheet && e.part.is_some()) {
                let mut cells = BTreeMap::new();
                let part = package
                    .sheet(entry, |row| {
                        for cell in &row.cells {
                            crate::viewers::spreadsheet::check_string(&cell.value, &strings)?;
                            let v = cell.value.resolve(&strings, workbook.date_1904);
                            if !v.is_empty() && (cell.at.row as usize) < MAX_ROWS && (cell.at.col as usize) < MAX_COLS {
                                cells.insert((cell.at.row, cell.at.col), v);
                            }
                        }
                        Ok(())
                    })
                    .map_err(|e| bad(&e))?;
                if let Some(reason) = part.damaged {
                    return Err(bad(&reason));
                }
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

/// Highest used row and column (both inclusive), or `None` for an empty sheet.
fn sheet_bounds(sheet: &Sheet) -> Option<(u32, u32)> {
    let max_row = sheet.cells.keys().map(|k| k.0).max()?;
    let max_col = sheet.cells.keys().map(|k| k.1).max()?;
    Some((max_row, max_col))
}

fn cell_text(sheet: &Sheet, r: u32, c: u32) -> String {
    match sheet.cells.get(&(r, c)) {
        Some(v) => value_text(v),
        None => String::new(),
    }
}

fn json_cell(v: Option<&Value>) -> serde_json::Value {
    use serde_json::Value as Json;
    match v {
        None | Some(Value::Empty) => Json::Null,
        Some(Value::Number(n)) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                Json::Number(serde_json::Number::from(*n as i64))
            } else {
                serde_json::Number::from_f64(*n).map(Json::Number).unwrap_or(Json::Null)
            }
        }
        Some(Value::Bool(b)) => Json::Bool(*b),
        Some(Value::Text(t)) => Json::String(t.to_string()),
        Some(Value::Error(e)) => Json::String(e.to_string()),
    }
}

/// Column names from the first row: empty ones become `col_1`, `col_2`, ...,
/// duplicates get a numeric suffix.
fn json_headers(sheet: &Sheet) -> Vec<String> {
    let cols = sheet.cells.keys().map(|k| k.1).max().map_or(0, |m| m as usize + 1);
    let mut used = std::collections::HashSet::new();
    let mut next = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(cols);
    for c in 0..cols as u32 {
        let base = match sheet.cells.get(&(0, c)) {
            Some(v) => {
                let t = value_text(v);
                if t.trim().is_empty() { String::new() } else { t }
            }
            None => String::new(),
        };
        let base = if base.is_empty() { format!("col_{}", c + 1) } else { base };
        let mut candidate = base.clone();
        let n = next.entry(base.to_ascii_lowercase()).or_insert(2);
        while !used.insert(candidate.to_ascii_lowercase()) {
            candidate = format!("{base}_{n}");
            *n += 1;
        }
        out.push(candidate);
    }
    out
}

/// JSON duplicates every header per row and stores a full map in memory.
/// Bound the whole workbook before expanding even one sparse rectangle.
fn check_dense_export(sheets: &[Sheet], json: bool) -> Result<(), String> {
    let mut fields_left = if json { 1_000_000 } else { MAX_CSV_FIELDS };
    let mut bytes_left = MAX_CSV_BYTES;
    let too_large = || tr("Книга слишком большая для конвертации").to_string();
    for sheet in sheets {
        let Some((r, c)) = sheet_bounds(sheet) else { continue };
        let rows = r as usize + 1;
        let fields = rows.saturating_mul(c as usize + 1);
        fields_left = fields_left.checked_sub(fields).ok_or_else(too_large)?;
        // Minimum per-field overhead, plus the content that is copied.
        bytes_left = bytes_left.checked_sub(fields.saturating_mul(10)).ok_or_else(too_large)?;
        for (&(row, _), v) in &sheet.cells {
            let copies = if json && row == 0 { rows } else { 1 };
            bytes_left = bytes_left.checked_sub(value_text(v).len().saturating_mul(copies)).ok_or_else(too_large)?;
        }
    }
    Ok(())
}

fn sheet_json_rows(sheet: &Sheet) -> Vec<serde_json::Value> {
    let Some((max_row, _)) = sheet_bounds(sheet) else { return Vec::new() };
    let headers = json_headers(sheet);
    let mut rows = Vec::new();
    for r in 1..=max_row {
        let mut obj = serde_json::Map::new();
        for (c, header) in headers.iter().enumerate() {
            obj.insert(header.clone(), json_cell(sheet.cells.get(&(r, c as u32))));
        }
        rows.push(serde_json::Value::Object(obj));
    }
    rows
}

fn write_json(sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    check_dense_export(sheets, true)?;
    let root = if sheets.len() == 1 {
        serde_json::Value::Array(sheet_json_rows(&sheets[0]))
    } else {
        let mut map = serde_json::Map::new();
        let mut used: Vec<String> = Vec::new();
        for (i, sheet) in sheets.iter().enumerate() {
            let base = if sheet.name.trim().is_empty() { format!("Sheet{}", i + 1) } else { sheet.name.clone() };
            let mut name = base.clone();
            let mut n = 2;
            while used.contains(&name.to_lowercase()) {
                name = format!("{base} ({n})");
                n += 1;
            }
            used.push(name.to_lowercase());
            map.insert(name, serde_json::Value::Array(sheet_json_rows(sheet)));
        }
        serde_json::Value::Object(map)
    };
    let mut bytes = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn md_cell(text: &str) -> String {
    text.replace("\r\n", "<br>").replace('\n', "<br>").replace('\r', "<br>").replace('|', "\\|")
}

fn md_row(sheet: &Sheet, r: u32, max_col: u32) -> String {
    let mut line = String::from("|");
    for c in 0..=max_col {
        line.push(' ');
        line.push_str(&md_cell(&cell_text(sheet, r, c)));
        line.push_str(" |");
    }
    line.push('\n');
    line
}

fn write_md(sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    check_dense_export(sheets, false)?;
    let multi = sheets.len() > 1;
    let mut out = String::new();
    for sheet in sheets {
        if multi {
            out.push_str(&format!("## {}\n\n", sheet.name.replace('\n', " ").replace('\r', " ")));
        }
        let Some((max_row, max_col)) = sheet_bounds(sheet) else { continue };
        out.push_str(&md_row(sheet, 0, max_col));
        out.push('|');
        for _ in 0..=max_col {
            out.push_str(" --- |");
        }
        out.push('\n');
        for r in 1..=max_row {
            out.push_str(&md_row(sheet, r, max_col));
        }
        out.push('\n');
    }
    Ok(out.into_bytes())
}

fn html_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn write_html(sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    check_dense_export(sheets, false)?;
    let title = sheets.first().map_or("Spreadsheet", |s| s.name.as_str());
    let mut out = String::from("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str(&format!("<title>{}</title>\n", html_esc(title)));
    out.push_str(
        "<style>\n\
table { border-collapse: collapse; }\n\
th, td { border: 1px solid #ccc; padding: 4px 8px; text-align: left; vertical-align: top; }\n\
th { background: #f2f2f2; }\n\
</style>\n</head>\n<body>\n",
    );
    let multi = sheets.len() > 1;
    for sheet in sheets {
        if multi {
            out.push_str(&format!("<h2>{}</h2>\n", html_esc(&sheet.name)));
        }
        out.push_str("<table>\n");
        if let Some((max_row, max_col)) = sheet_bounds(sheet) {
            out.push_str("<thead>\n<tr>");
            for c in 0..=max_col {
                out.push_str(&format!("<th>{}</th>", html_esc(&cell_text(sheet, 0, c))));
            }
            out.push_str("</tr>\n</thead>\n<tbody>\n");
            for r in 1..=max_row {
                out.push_str("<tr>");
                for c in 0..=max_col {
                    out.push_str(&format!("<td>{}</td>", html_esc(&cell_text(sheet, r, c))));
                }
                out.push_str("</tr>\n");
            }
            out.push_str("</tbody>\n");
        }
        out.push_str("</table>\n");
    }
    out.push_str("</body>\n</html>\n");
    Ok(out.into_bytes())
}

/// First sheet only, values only, UTF-8 with BOM (Excel needs it for Cyrillic).
fn write_csv(sheets: &[Sheet]) -> Result<Vec<u8>, String> {
    write_csv_limited(sheets, MAX_CSV_FIELDS, MAX_CSV_BYTES)
}

fn write_csv_limited(sheets: &[Sheet], max_fields: usize, max_bytes: usize) -> Result<Vec<u8>, String> {
    let too_big = || tr("Книга слишком большая для конвертации").to_string();
    let mut out = String::from("\u{feff}");
    if out.len() > max_bytes {
        return Err(too_big());
    }
    let mut fields = 0usize;
    if let Some(sheet) = sheets.first() {
        let rows = sheet.cells.keys().map(|k| k.0).max().map_or(0, |m| m as usize + 1);
        let mut by_row: BTreeMap<u32, Vec<(u32, &Value)>> = BTreeMap::new();
        for ((r, c), v) in &sheet.cells {
            by_row.entry(*r).or_default().push((*c, v));
        }
        for r in 0..rows as u32 {
            let cols = by_row.get(&r).map(Vec::as_slice).unwrap_or(&[]);
            let width = cols.last().map_or(0, |(c, _)| *c as usize + 1);
            if width > max_fields.saturating_sub(fields) {
                return Err(too_big());
            }
            fields += width;
            let mut line = String::new();
            let mut ci = cols.iter().peekable();
            for c in 0..width as u32 {
                if c > 0 {
                    line.push(',');
                }
                if let Some((col, v)) = ci.peek()
                    && *col == c
                {
                    let text = value_text(v);
                    let used = out.len().saturating_add(line.len()).saturating_add(2);
                    if text.len() > max_bytes.saturating_sub(used) {
                        return Err(too_big());
                    }
                    craft_csv::push_field(&mut line, &text, ',');
                    ci.next();
                }
                let used = out.len().saturating_add(line.len()).saturating_add(2);
                if used > max_bytes {
                    return Err(too_big());
                }
            }
            out.push_str(&line);
            out.push_str("\r\n");
        }
    }
    Ok(out.into_bytes())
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
    let bytes = craft_xlsx::testing::workbook(&sheet_args, &string_args)
        .map_err(|e| format!("{}: {e}", tr("Не удалось создать XLSX")))?;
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

/// Page size in points (3/4 of a pixel at 96 DPI), scaled into PDF's valid page range
/// `[72, 14400]` while keeping the aspect ratio where the range allows it.
fn pdf_page_size(w: u32, h: u32) -> (f64, f64) {
    const MIN: f64 = 72.0;
    const MAX: f64 = 14_400.0;
    let mut pw = f64::from(w.max(1)) * 0.75;
    let mut ph = f64::from(h.max(1)) * 0.75;
    let longest = pw.max(ph);
    if longest > MAX {
        let k = MAX / longest;
        pw *= k;
        ph *= k;
    }
    let shortest = pw.min(ph);
    if shortest < MIN && shortest > 0.0 {
        let k = MIN / shortest;
        pw *= k;
        ph *= k;
    }
    (pw.clamp(MIN, MAX), ph.clamp(MIN, MAX))
}

/// Minimal valid single-page PDF 1.4 holding one RGB JPEG as a DCTDecode image XObject
/// that fills the page. No dependencies: byte offsets in the xref table are tracked as written.
fn pdf_from_jpeg(jpeg: &[u8], img_w: u32, img_h: u32) -> Vec<u8> {
    let (pw, ph) = pdf_page_size(img_w, img_h);
    let content = format!("q\n{pw:.2} 0 0 {ph:.2} 0 0 cm\n/Im0 Do\nQ\n");
    let mut out = Vec::with_capacity(jpeg.len() + content.len() + 1024);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = [0usize; 5];

    offsets[0] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets[1] = out.len();
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    offsets[2] = out.len();
    out.extend_from_slice(
        format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n"
        )
        .as_bytes(),
    );

    offsets[3] = out.len();
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {img_w} /Height {img_h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    offsets[4] = out.len();
    out.extend_from_slice(format!("5 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    out.extend_from_slice(content.as_bytes());
    out.extend_from_slice(b"\nendstream\nendobj\n");

    let xref = out.len();
    out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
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
    if matches!(dst_ext, "avif" | "jxl" | "bmp" | "ico" | "pdf")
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
        "pdf" => {
            // Transparent pixels go over a white page instead of turning black.
            let rgb = flatten_on(&img, 255);
            let mut jpeg = Vec::new();
            let enc = JpegEncoder::new_with_quality(&mut jpeg, photo.map_or(90, |o| o.quality.clamp(1, 100)));
            enc.write_image(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8).map_err(|e| bad(&e))?;
            let pdf = pdf_from_jpeg(&jpeg, rgb.width(), rgb.height());
            w.write_all(&pdf).map_err(|e| bad(&e))?;
        }
        _ => return Err(tr("Неподдерживаемый формат назначения").to_string()),
    }
    w.flush().map_err(|e| bad(&e))
}

#[cfg(test)]
#[path = "convert_craft_tests.rs"]
mod tests;

#[cfg(test)]
mod same_format_tests {
    use super::*;

    #[test]
    fn targets_include_same_format_for_images_only() {
        assert!(targets("jpg").iter().any(|t| t.ext == "jpg" && t.lossy));
        assert!(targets("jpeg").iter().any(|t| t.ext == "jpg"));
        assert!(targets("png").iter().any(|t| t.ext == "png" && !t.lossy));
        assert!(targets("webp").iter().any(|t| t.ext == "webp"));
        assert!(targets("tif").iter().any(|t| t.ext == "tiff"));
        assert!(!targets("docx").iter().any(|t| t.ext == "docx"));
        assert!(!targets("xlsx").iter().any(|t| t.ext == "xlsx"));
    }

    #[test]
    fn convert_same_format_image_refuses_overwrite() {
        let dir = std::env::temp_dir().join(format!("folderfox-same-fmt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("photo.png");
        image::RgbImage::from_pixel(12, 8, image::Rgb([40, 120, 200])).save(&src).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(convert(&src, &src, &cancel).is_err());
        let dst = dir.join("photo (2).png");
        convert(&src, &dst, &cancel).unwrap();
        assert_eq!(image::image_dimensions(&dst).unwrap(), (12, 8));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
