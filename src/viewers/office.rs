//! Office documents (OOXML and ODF) read as plain text / cell grids / slide
//! text with `zip` + `quick-xml`. No styling, no layout: just the content.

use crate::i18n::tr;
use folderfox_preview_protocol::{SheetAlign, SheetData};
use std::collections::HashMap;
use std::path::Path;

use folderfox_archive::zip_arc::ZipReader;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use super::Info;

pub const EXTS: &[&str] =
    &["docx", "docm", "dotx", "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp"];

pub enum Doc {
    Text(String),
    Sheets(Vec<Sheet>),
    Slides(Vec<String>),
}

pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
    /// The look of each cell of `rows`; empty when the format keeps none (ODF).
    pub styles: Vec<Vec<CellStyle>>,
    /// Column widths in pixels as the file sets them: 0 hidden, negative
    /// unset (sized by the content). Empty when the file sets none.
    pub widths: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// Numbers right, text left.
    #[default]
    Auto,
    Left,
    Center,
    Right,
}

/// How a cell looks: font, fill (`0xRRGGBB`) and alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellStyle {
    pub bold: bool,
    pub italic: bool,
    pub color: Option<u32>,
    pub fill: Option<u32>,
    pub align: Align,
    /// The value is a number (aligned right unless the format says otherwise).
    pub number: bool,
}

const MAX_TEXT: usize = 64 * 1024;
const MAX_ROWS: usize = 200;
const MAX_COLS: usize = 30;
const MAX_SHEETS: usize = 10;
const MAX_SLIDES: usize = 100;
const MAX_CELL_CHARS: usize = 300;
/// Largest XML part we are willing to inflate.
const MAX_PART: u64 = 96 << 20;

type Zip = ZipReader;

fn part(z: &mut Zip, name: &str) -> Option<String> {
    z.read_entry_string(name, MAX_PART)
}

fn reader(s: &str) -> Reader<&[u8]> {
    Reader::from_str(s)
}

fn attr(e: &BytesStart, local: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == local).map(|a| {
        a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_else(|_| a.value.to_string())
    })
}

/// The `r:id` style attribute (any prefix), as opposed to a plain `id`.
fn rid(e: &BytesStart) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.as_ref().ends_with(":id")).map(|a| a.value.to_string())
}

fn txt(t: &quick_xml::events::BytesText) -> String {
    t.xml10_content().into_owned()
}

/// `&amp;`, `&#39;` and the like: the reader gives them apart from the text.
fn entity(r: &quick_xml::events::BytesRef) -> String {
    let whole = format!("&{};", &**r);
    quick_xml::escape::unescape(&whole).map(|s| s.into_owned()).unwrap_or(whole)
}

fn truncate_chars(s: &mut String, max: usize) {
    if s.chars().count() > max {
        *s = s.chars().take(max).collect::<String>() + "…";
    }
}

/// Resolves a relationship target relative to the part that owns the rels file.
fn resolve(base_dir: &str, target: &str) -> String {
    if let Some(t) = target.strip_prefix('/') {
        return t.to_string();
    }
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn rels(z: &mut Zip, path: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let Some(xml) = part(z, path) else { return m };
    let mut r = reader(&xml);
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "Relationship" => {
                if let (Some(id), Some(t)) = (attr(&e, "Id"), attr(&e, "Target")) {
                    m.insert(id, t);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    m
}

// ---------------------------------------------------------------- metadata

/// Core properties from `docProps/core.xml` (OOXML) or `meta.xml` (ODF).
fn core_info(z: &mut Zip, odf: bool, info: &mut Info) {
    let name = if odf { "meta.xml" } else { "docProps/core.xml" };
    let Some(xml) = part(z, name) else { return };
    let mut r = reader(&xml);
    let (mut cur, mut text) = (String::new(), String::new());
    let (mut title, mut author, mut modby, mut date) = (String::new(), String::new(), String::new(), String::new());
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => {
                cur = e.local_name().as_ref().to_string();
                text.clear();
            }
            Event::Text(t) => text.push_str(&txt(&t)),
            Event::GeneralRef(r) => text.push_str(&entity(&r)),
            Event::End(_) => {
                let v = std::mem::take(&mut text).trim().to_string();
                let tag = std::mem::take(&mut cur);
                if v.is_empty() {
                    continue;
                }
                match (odf, tag.as_str()) {
                    (_, "title") => title = v,
                    (false, "creator") | (true, "initial-creator") => author = v,
                    (false, "lastModifiedBy") | (true, "creator") => modby = v,
                    (false, "modified") | (true, "date") => date = v,
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    for (k, v) in [(tr("Заголовок"), title), (tr("Автор"), author), (tr("Изменил"), modby), (tr("Изменён"), date)] {
        if !v.is_empty() {
            info.push((k.into(), v));
        }
    }
}

fn app_pages(z: &mut Zip) -> Option<String> {
    let xml = part(z, "docProps/app.xml")?;
    let i = xml.find("<Pages>")? + 7;
    let j = xml[i..].find('<')?;
    let v = xml[i..i + j].trim();
    (v != "0" && !v.is_empty()).then(|| v.to_string())
}

// -------------------------------------------------------------------- docx

fn docx(z: &mut Zip) -> Result<String, String> {
    let xml = part(z, "word/document.xml").ok_or(tr("В файле нет word/document.xml"))?;
    let mut r = reader(&xml);
    let mut out = String::new();
    let mut in_t = false;
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => match e.local_name().as_ref() {
                "t" => in_t = true,
                "tab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                _ => {}
            },
            Event::Empty(e) => match e.local_name().as_ref() {
                "tab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                _ => {}
            },
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "p" => out.push('\n'),
                _ => {}
            },
            Event::Text(t) if in_t => out.push_str(&txt(&t)),
            Event::GeneralRef(r) if in_t => out.push_str(&entity(&r)),
            Event::Eof => break,
            _ => {}
        }
        if out.len() > MAX_TEXT {
            break;
        }
    }
    Ok(cap_text(out))
}

fn cap_text(mut s: String) -> String {
    if s.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n…");
    }
    s.trim_end().to_string()
}

// -------------------------------------------------------------------- xlsx

/// Largest workbook read whole into memory for the preview.
const MAX_WORKBOOK: u64 = 128 << 20;

fn locale() -> super::numfmt::Locale {
    use super::numfmt::Locale;
    if crate::i18n::language() == 0 { Locale::RU } else { Locale::EN }
}

/// Excel column width (characters of the default font) in pixels.
fn width_px(chars: f64) -> f32 {
    ((chars * 7.0 + 5.0) as f32).clamp(24.0, 480.0)
}

/// What the styles say about one cell format: its number format and look.
struct XfLook {
    code: Option<String>,
    style: CellStyle,
}

fn looks(styles: &craft_xlsx::Styles, loc: super::numfmt::Locale) -> Vec<XfLook> {
    use craft_xlsx::{Fill, HAlign, Pattern};
    let palette: &[u32] = if styles.indexed_colors.is_empty() { &craft_xlsx::DEFAULT_PALETTE } else { &styles.indexed_colors };
    // First definition of each id wins, as a linear search would find it.
    let mut codes: std::collections::HashMap<u32, &str> = std::collections::HashMap::new();
    for (id, code) in &styles.num_fmts {
        codes.entry(*id).or_insert(code.as_str());
    }
    styles
        .cell_xfs
        .iter()
        .map(|xf| {
            let code = codes
                .get(&xf.num_fmt_id)
                .map(|c| c.to_string())
                .or_else(|| super::numfmt::builtin(xf.num_fmt_id, loc).map(str::to_string))
                .filter(|c| !c.eq_ignore_ascii_case("general"));
            let font = styles.fonts.get(xf.font_id as usize);
            let fill = match styles.fills.get(xf.fill_id as usize) {
                Some(Fill::Pattern(p)) if p.pattern.is_some_and(|p| p != Pattern::None) => {
                    // A theme colour has no RGB here: a neutral tint marks the fill.
                    Some(p.fg.and_then(|c| c.rgb(palette)).unwrap_or(0xD9D9D9))
                }
                Some(Fill::Gradient(g)) => g.stops.first().and_then(|(_, c)| c.rgb(palette)),
                _ => None,
            };
            let align = match xf.alignment.as_ref().and_then(|a| a.horizontal) {
                Some(HAlign::Left) => Align::Left,
                Some(HAlign::Center | HAlign::CenterAcross) => Align::Center,
                Some(HAlign::Right) => Align::Right,
                _ => Align::Auto,
            };
            let style = CellStyle {
                bold: font.and_then(|f| f.bold).unwrap_or(false),
                italic: font.and_then(|f| f.italic).unwrap_or(false),
                color: font.and_then(|f| f.color).and_then(|c| c.rgb(palette)),
                fill,
                align,
                number: false,
            };
            XfLook { code, style }
        })
        .collect()
}

/// A cell's text and look.
fn cell_view(
    cell: &craft_xlsx::Cell,
    strings: &[craft_xlsx::StringItem],
    date_1904: bool,
    looks: &[XfLook],
    loc: super::numfmt::Locale,
) -> (String, CellStyle) {
    use craft_xlsx::Value;
    let look = looks.get(cell.style as usize);
    let mut style = look.map(|l| l.style).unwrap_or_default();
    let mut text = match cell.value.resolve(strings, date_1904) {
        Value::Empty => match &cell.formula {
            // A formula never calculated: its text.
            Some(f) if !f.text.is_empty() => format!("={}", f.text),
            _ => String::new(),
        },
        Value::Number(n) => {
            style.number = true;
            match look.and_then(|l| l.code.as_deref()) {
                Some(code) => super::numfmt::format(n, code, date_1904, loc),
                None => super::numfmt::general(n, loc),
            }
        }
        Value::Text(t) => t.to_string(),
        Value::Bool(b) => (if b { "TRUE" } else { "FALSE" }).to_string(),
        Value::Error(e) => {
            style.align = Align::Center;
            e.as_str().to_string()
        }
    };
    truncate_chars(&mut text, MAX_CELL_CHARS);
    (text, style)
}

fn xlsx(path: &Path) -> Result<(Vec<Sheet>, usize), String> {
    use craft_xlsx::{Limits, Package, SheetKind, Visibility};
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > MAX_WORKBOOK {
        return Err(tr("Книга слишком большая для просмотра").into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let broken = || tr("Файл повреждён или это не документ Office").to_string();
    // Tighter than the defaults (512 MB a part, 1 GB in all): enough for any
    // sheet worth previewing, and a zip bomb stops early.
    let mut limits = Limits::default();
    limits.package.max_entries = 20_000;
    limits.package.max_part = 64 << 20;
    limits.package.max_total = 256 << 20;
    limits.package.max_work = 256 << 20;
    limits.xml.max_input = 64 << 20;
    let mut package = Package::open(&bytes, &limits).map_err(|_| broken())?;
    let workbook = package.workbook().map_err(|_| broken())?;
    let strings = package.shared_strings().unwrap_or_default();
    let loc = locale();
    let looks = package.styles().ok().flatten().map(|s| looks(&s, loc)).unwrap_or_default();
    let entries: Vec<_> = workbook
        .sheets
        .iter()
        .filter(|e| e.kind == SheetKind::Worksheet && e.visibility == Visibility::Visible && e.part.is_some())
        .collect();
    let total = entries.len();
    let mut sheets = Vec::new();
    for entry in entries.into_iter().take(MAX_SHEETS) {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut styles: Vec<Vec<CellStyle>> = Vec::new();
        let read = package.sheet(entry, |row| {
            let r = row.index as usize;
            if r >= MAX_ROWS {
                // Enough rows: stop reading the part.
                return Err(craft_xlsx::Error::TooLarge("preview rows".into()));
            }
            for cell in &row.cells {
                let c = cell.at.col as usize;
                if c >= MAX_COLS {
                    continue;
                }
                let (text, style) = cell_view(cell, &strings, workbook.date_1904, &looks, loc);
                if text.is_empty() && style.fill.is_none() {
                    continue;
                }
                if rows.len() <= r {
                    rows.resize_with(r + 1, Vec::new);
                    styles.resize_with(r + 1, Vec::new);
                }
                if rows[r].len() <= c {
                    rows[r].resize(c + 1, String::new());
                    styles[r].resize(c + 1, CellStyle::default());
                }
                rows[r][c] = text;
                styles[r][c] = style;
            }
            Ok(())
        });
        // Rows past the limit stop the read before the column widths are known.
        let widths = match read {
            Ok(part) => {
                let mut w: Vec<f32> = Vec::new();
                for col in &part.columns {
                    for c in col.first..=col.last.min(MAX_COLS as u32 - 1) {
                        let c = c as usize;
                        if w.len() <= c {
                            w.resize(c + 1, -1.0);
                        }
                        w[c] = if col.hidden { 0.0 } else { col.width.map_or(-1.0, width_px) };
                    }
                }
                w
            }
            Err(craft_xlsx::Error::TooLarge(_)) => Vec::new(),
            Err(_) if !rows.is_empty() => Vec::new(),
            Err(_) => return Err(broken()),
        };
        let rows = normalize_rows(rows);
        let cols = rows.first().map_or(0, Vec::len);
        styles.truncate(rows.len());
        styles.resize_with(rows.len(), Vec::new);
        for s in &mut styles {
            s.resize(cols, CellStyle::default());
        }
        sheets.push(Sheet { name: entry.name.clone(), rows, styles, widths });
    }
    if sheets.is_empty() {
        return Err(tr("В книге нет листов").into());
    }
    Ok((sheets, total))
}

fn normalize_rows(mut rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    while rows.last().is_some_and(|r| r.iter().all(String::is_empty)) {
        rows.pop();
    }
    let w = rows.iter().map(Vec::len).max().unwrap_or(0).min(MAX_COLS);
    for r in &mut rows {
        r.resize(w, String::new());
    }
    rows.truncate(MAX_ROWS);
    rows
}

// -------------------------------------------------------------------- pptx

fn slide_text(xml: &str) -> String {
    let mut r = reader(xml);
    let mut out = String::new();
    let mut in_t = false;
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => match e.local_name().as_ref() {
                "t" => in_t = true,
                "br" => out.push('\n'),
                _ => {}
            },
            Event::Empty(e) if e.local_name().as_ref() == "br" => out.push('\n'),
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "p" if !out.ends_with('\n') && !out.is_empty() => out.push('\n'),
                _ => {}
            },
            Event::Text(t) if in_t => out.push_str(&txt(&t)),
            Event::GeneralRef(r) if in_t => out.push_str(&entity(&r)),
            Event::Eof => break,
            _ => {}
        }
        if out.len() > MAX_TEXT {
            break;
        }
    }
    out.trim().to_string()
}

fn pptx(z: &mut Zip) -> Result<(Vec<String>, usize), String> {
    let mut paths: Vec<String> = Vec::new();
    if let Some(p) = part(z, "ppt/presentation.xml") {
        let rel = rels(z, "ppt/_rels/presentation.xml.rels");
        let mut r = reader(&p);
        while let Ok(ev) = r.read_event() {
            match ev {
                Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "sldId" => {
                    if let Some(t) = rid(&e).and_then(|id| rel.get(&id)) {
                        paths.push(resolve("ppt", t));
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    if paths.is_empty() {
        let mut names: Vec<(usize, String)> = z
            .file_names()
            .filter_map(|n| {
                let num = n.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse::<usize>().ok()?;
                Some((num, n.to_string()))
            })
            .collect();
        names.sort();
        paths = names.into_iter().map(|(_, n)| n).collect();
    }
    if paths.is_empty() {
        return Err(tr("В презентации нет слайдов").into());
    }
    let total = paths.len();
    let slides = paths.iter().take(MAX_SLIDES).map(|p| part(z, p).map(|x| slide_text(&x)).unwrap_or_default()).collect();
    Ok((slides, total))
}

// --------------------------------------------------------------------- ODF

enum OdfKind {
    Text,
    Sheets,
    Slides,
}

struct Odf {
    text: String,
    sheets: Vec<Sheet>,
    slides: Vec<String>,
    pages: Option<String>,
}

fn rep(e: &BytesStart, name: &str) -> usize {
    attr(e, name).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1)
}

fn odf(z: &mut Zip, kind: &OdfKind) -> Result<Odf, String> {
    let xml = part(z, "content.xml").ok_or(tr("В файле нет content.xml"))?;
    let mut r = reader(&xml);
    let mut o = Odf { text: String::new(), sheets: Vec::new(), slides: Vec::new(), pages: None };
    let mut para = String::new();
    let mut para_depth = 0usize;
    // Sheet state.
    let mut table_depth = 0usize;
    let mut sheet = Sheet { name: String::new(), rows: Vec::new(), styles: Vec::new(), widths: Vec::new() };
    let mut row: Vec<String> = Vec::new();
    let mut row_rep = 1usize;
    let mut cell = String::new();
    let mut cell_rep = 1usize;
    let mut in_cell = false;
    // Slide state.
    let mut page: Option<String> = None;

    let end_cell = |cell: &mut String, cell_rep: usize, row: &mut Vec<String>| {
        let mut v = std::mem::take(cell);
        truncate_chars(&mut v, MAX_CELL_CHARS);
        let n = if v.is_empty() { cell_rep.min(1) } else { cell_rep };
        for _ in 0..n {
            if row.len() >= MAX_COLS {
                break;
            }
            row.push(v.clone());
        }
        if v.is_empty() && cell_rep > 1 && row.len() < MAX_COLS {
            // Long runs of empty cells only pad to the cap.
            let pad = (cell_rep - 1).min(MAX_COLS - row.len());
            row.extend(std::iter::repeat_n(String::new(), pad));
        }
    };

    while let Ok(ev) = r.read_event() {
        let finish_para = |line: String,
                           in_cell: bool,
                           cell: &mut String,
                           page: &mut Option<String>,
                           o: &mut Odf| {
            if in_cell {
                if !cell.is_empty() {
                    cell.push('\n');
                }
                cell.push_str(&line);
            } else if let Some(p) = page.as_mut() {
                if !line.trim().is_empty() {
                    p.push_str(line.trim_end());
                    p.push('\n');
                }
            } else if matches!(kind, OdfKind::Text) {
                o.text.push_str(&line);
                o.text.push('\n');
            }
        };

        let finish_row = |row: &mut Vec<String>, row_rep: usize, sheet: &mut Sheet| {
            let empty = row.iter().all(String::is_empty);
            let n = if empty { 1 } else { row_rep.min(MAX_ROWS) };
            for _ in 0..n {
                if sheet.rows.len() < MAX_ROWS {
                    sheet.rows.push(row.clone());
                }
            }
            row.clear();
        };

        match ev {
            Event::Start(e) => match e.name().local_name().as_ref() {
                "p" | "h" if matches!(kind, OdfKind::Text | OdfKind::Sheets | OdfKind::Slides) => {
                    if para_depth == 0 {
                        para.clear();
                    }
                    para_depth += 1;
                }
                "tab" if para_depth > 0 => para.push('\t'),
                "line-break" if para_depth > 0 => para.push('\n'),
                "s" if para_depth > 0 => para.extend(std::iter::repeat_n(' ', rep(&e, "c").min(64))),
                "table" if matches!(kind, OdfKind::Sheets) => {
                    table_depth += 1;
                    if table_depth == 1 {
                        sheet = Sheet { name: attr(&e, "name").unwrap_or_default(), rows: Vec::new(), styles: Vec::new(), widths: Vec::new() };
                    }
                }
                "table-row" if table_depth == 1 => {
                    row.clear();
                    row_rep = rep(&e, "number-rows-repeated");
                }
                "table-cell" | "covered-table-cell" if table_depth == 1 => {
                    cell.clear();
                    cell_rep = rep(&e, "number-columns-repeated");
                    in_cell = true;
                }
                "page" if matches!(kind, OdfKind::Slides) => page = Some(String::new()),
                _ => {}
            },
            Event::Empty(e) => match e.name().local_name().as_ref() {
                "p" | "h" if matches!(kind, OdfKind::Text | OdfKind::Sheets | OdfKind::Slides) => {
                    if para_depth == 0 {
                        finish_para(String::new(), in_cell, &mut cell, &mut page, &mut o);
                    }
                }
                "tab" if para_depth > 0 => para.push('\t'),
                "line-break" if para_depth > 0 => para.push('\n'),
                "s" if para_depth > 0 => para.extend(std::iter::repeat_n(' ', rep(&e, "c").min(64))),
                "table" if matches!(kind, OdfKind::Sheets) && table_depth == 0 => {
                    let name = attr(&e, "name").unwrap_or_default();
                    if o.sheets.len() < MAX_SHEETS {
                        o.sheets.push(Sheet { name, rows: Vec::new(), styles: Vec::new(), widths: Vec::new() });
                    }
                }
                "table-row" if table_depth == 1 => {
                    let mut empty_row = Vec::new();
                    let r_rep = rep(&e, "number-rows-repeated");
                    finish_row(&mut empty_row, r_rep, &mut sheet);
                }
                "table-cell" | "covered-table-cell" if table_depth == 1 && !in_cell => {
                    let mut empty_cell = String::new();
                    let c_rep = rep(&e, "number-columns-repeated");
                    end_cell(&mut empty_cell, c_rep, &mut row);
                }
                "page" if matches!(kind, OdfKind::Slides) && o.slides.len() < MAX_SLIDES => {
                    o.slides.push(String::new());
                }
                _ => {}
            },
            Event::End(e) => match e.name().local_name().as_ref() {
                "p" | "h" if para_depth > 0 => {
                    para_depth -= 1;
                    if para_depth == 0 {
                        let line = std::mem::take(&mut para);
                        finish_para(line, in_cell, &mut cell, &mut page, &mut o);
                    }
                }
                "table-cell" | "covered-table-cell" if table_depth == 1 && in_cell => {
                    in_cell = false;
                    end_cell(&mut cell, cell_rep, &mut row);
                }
                "table-row" if table_depth == 1 => {
                    finish_row(&mut row, row_rep, &mut sheet);
                }
                "table" if matches!(kind, OdfKind::Sheets) && table_depth > 0 => {
                    table_depth -= 1;
                    if table_depth == 0 {
                        let rows = normalize_rows(std::mem::take(&mut sheet.rows));
                        if o.sheets.len() < MAX_SHEETS {
                            o.sheets.push(Sheet { name: std::mem::take(&mut sheet.name), rows, styles: Vec::new(), widths: Vec::new() });
                        }
                    }
                }
                "page" if matches!(kind, OdfKind::Slides) => {
                    if let Some(p) = page.take()
                        && o.slides.len() < MAX_SLIDES {
                            o.slides.push(p.trim().to_string());
                        }
                }
                _ => {}
            },
            Event::Text(t) if para_depth > 0 => para.push_str(&txt(&t)),
            Event::GeneralRef(r) if para_depth > 0 => para.push_str(&entity(&r)),
            Event::Eof => break,
            _ => {}
        }
        if o.text.len() > MAX_TEXT {
            break;
        }
    }
    o.text = cap_text(o.text);
    // Page count from meta.xml.
    if let Some(m) = part(z, "meta.xml") {
        let key = "meta:page-count=\"";
        if let Some(i) = m.find(key) {
            let rest = &m[i + key.len()..];
            if let Some(j) = rest.find('"') {
                o.pages = Some(rest[..j].to_string());
            }
        }
    }
    Ok(o)
}

// ------------------------------------------------------------------ entry

fn proto_sheet(data: SheetData) -> Sheet {
    let rows: Vec<Vec<String>> = data
        .rows
        .iter()
        .map(|r| r.iter().map(|c| c.text.clone()).collect())
        .collect();
    let styles: Vec<Vec<CellStyle>> = data
        .rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|c| CellStyle {
                    bold: c.bold,
                    italic: c.italic,
                    color: c.color,
                    fill: c.fill,
                    align: match c.align {
                        SheetAlign::Auto => Align::Auto,
                        SheetAlign::Left => Align::Left,
                        SheetAlign::Center => Align::Center,
                        SheetAlign::Right => Align::Right,
                    },
                    number: c.number,
                })
                .collect()
        })
        .collect();
    Sheet { name: data.name, rows, styles, widths: data.widths }
}

pub fn load(path: &Path, ext: &str) -> Result<(Doc, Info), String> {
    let ext = ext.to_ascii_lowercase();
    if matches!(ext.as_str(), "xlsx" | "xlsm" | "ods" | "xls") {
        match crate::preview_client::read_sheet(
            path,
            &ext,
            crate::i18n::language() == 0,
            crate::preview_client::active_render_generation(),
        ) {
            Ok(result) => {
                let mut info = Info::new();
                info.push((tr("Листов").into(), result.total_sheets.to_string()));
                for (label, value) in [
                    (tr("Заголовок"), result.meta.title),
                    (tr("Автор"), result.meta.author),
                    (tr("Изменил"), result.meta.modified_by),
                    (tr("Изменён"), result.meta.modified),
                ] {
                    if let Some(v) = value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
                        info.push((label.into(), v));
                    }
                }
                let sheets = result.sheets.into_iter().map(proto_sheet).collect();
                return Ok((Doc::Sheets(sheets), info));
            }
            Err(crate::preview_client::WorkerError::Unavailable) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let mut z = ZipReader::open(path).map_err(|_| tr("Файл повреждён или это не документ Office").to_string())?;
    let mut info = Info::new();
    let doc = match ext.as_str() {
        "docx" | "docm" | "dotx" => {
            if let Some(p) = app_pages(&mut z) {
                info.push((tr("Страниц").into(), p));
            }
            Doc::Text(docx(&mut z)?)
        }
        "xlsx" | "xlsm" => {
            let (sheets, total) = xlsx(path)?;
            info.push((tr("Листов").into(), total.to_string()));
            Doc::Sheets(sheets)
        }
        "pptx" | "pptm" => {
            let (slides, total) = pptx(&mut z)?;
            info.push((tr("Слайдов").into(), total.to_string()));
            Doc::Slides(slides)
        }
        "odt" | "ods" | "odp" => {
            let kind = match ext.as_str() {
                "odt" => OdfKind::Text,
                "ods" => OdfKind::Sheets,
                _ => OdfKind::Slides,
            };
            let o = odf(&mut z, &kind)?;
            match kind {
                OdfKind::Text => {
                    if let Some(p) = o.pages {
                        info.push((tr("Страниц").into(), p));
                    }
                    Doc::Text(o.text)
                }
                OdfKind::Sheets => {
                    info.push((tr("Листов").into(), o.sheets.len().to_string()));
                    Doc::Sheets(o.sheets)
                }
                OdfKind::Slides => {
                    info.push((tr("Слайдов").into(), o.slides.len().to_string()));
                    Doc::Slides(o.slides)
                }
            }
        }
        _ => return Err(tr("Неподдерживаемый формат документа").into()),
    };
    core_info(&mut z, ext.starts_with("od"), &mut info);
    Ok((doc, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-office-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let entries: Vec<(&str, &[u8])> = files.iter().map(|(n, c)| (*n, c.as_bytes())).collect();
        folderfox_archive::zip_arc::write_memory_entries(&p, &entries).unwrap();
        p
    }

    const CORE: &str = r#"<cp:coreProperties xmlns:cp="a" xmlns:dc="b" xmlns:dcterms="c"><dc:title>T</dc:title><dc:creator>Ann &amp; Co</dc:creator><cp:lastModifiedBy>Bob</cp:lastModifiedBy><dcterms:modified>2024-01-01T00:00:00Z</dcterms:modified></cp:coreProperties>"#;

    #[test]
    fn docx_text() {
        let p = make(
            "a.docx",
            &[
                ("word/document.xml", r#"<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>Привет</w:t></w:r><w:r><w:tab/><w:t>мир</w:t></w:r></w:p><w:p><w:r><w:t>Line &lt;2&gt; &#38; 3</w:t></w:r></w:p></w:body></w:document>"#),
                ("docProps/core.xml", CORE),
                ("docProps/app.xml", "<Properties><Pages>3</Pages></Properties>"),
            ],
        );
        let (doc, info) = load(&p, "docx").unwrap();
        let Doc::Text(t) = doc else { panic!() };
        assert_eq!(t, "Привет\tмир\nLine <2> & 3");
        assert!(info.contains(&("Автор".into(), "Ann & Co".into())));
        assert!(info.contains(&("Изменил".into(), "Bob".into())));
        assert!(info.contains(&("Страниц".into(), "3".into())));
    }

    #[test]
    fn xlsx_cells() {
        const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        const P: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
        let types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;
        let root_rels = format!(r#"<Relationships xmlns="{P}"><Relationship Id="rId1" Type="{R}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#);
        let wb = format!(r#"<workbook xmlns="{S}" xmlns:r="{R}"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#);
        let wb_rels = format!(
            r#"<Relationships xmlns="{P}"><Relationship Id="rId1" Type="{R}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{R}/sharedStrings" Target="sharedStrings.xml"/><Relationship Id="rId3" Type="{R}/styles" Target="styles.xml"/></Relationships>"#
        );
        let sst = format!(r#"<sst xmlns="{S}"><si><t>Имя</t></si><si><r><t>A</t></r><r><t>B</t></r></si></sst>"#);
        let styles = format!(
            r#"<styleSheet xmlns="{S}"><numFmts count="1"><numFmt numFmtId="164" formatCode="dd.mm.yyyy"/></numFmts><fonts><font/><font><b/></font></fonts><fills><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/></patternFill></fill></fills><cellXfs><xf numFmtId="0" fontId="0" fillId="0"/><xf numFmtId="164" fontId="0" fillId="0"/><xf numFmtId="10" fontId="1" fillId="2"/></cellXfs></styleSheet>"#
        );
        let sheet = format!(
            r#"<worksheet xmlns="{S}"><cols><col min="2" max="2" width="20" customWidth="1"/></cols><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="inlineStr"><is><t>in</t></is></c></row><row r="3"><c r="B3"><v>42</v></c><c r="C3" s="1"><v>46027</v></c><c r="D3" t="b"><v>1</v></c><c r="E3" t="s"><v>1</v></c><c r="F3" s="2"><v>0.256</v></c><c r="G3"><f>1+1</f></c></row></sheetData></worksheet>"#
        );
        let p = make(
            "a.xlsx",
            &[
                ("[Content_Types].xml", types),
                ("_rels/.rels", &root_rels),
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", &wb_rels),
                ("xl/sharedStrings.xml", &sst),
                ("xl/styles.xml", &styles),
                ("xl/worksheets/sheet1.xml", &sheet),
            ],
        );
        let (doc, info) = load(&p, "xlsx").unwrap();
        let Doc::Sheets(s) = doc else { panic!() };
        let s = &s[0];
        assert_eq!(s.name, "Data");
        assert_eq!(s.rows.len(), 3);
        assert_eq!(s.rows[0][0], "Имя");
        assert_eq!(s.rows[0][2], "in");
        assert_eq!(s.rows[2][1], "42");
        assert_eq!(s.rows[2][2], "05.01.2026");
        assert_eq!(s.rows[2][3], "TRUE");
        assert_eq!(s.rows[2][4], "AB");
        assert!(s.rows[2][5].starts_with("25") && s.rows[2][5].ends_with('%'), "{}", s.rows[2][5]);
        assert_eq!(s.rows[2][6], "=1+1");
        let pct = s.styles[2][5];
        assert!(pct.bold && pct.number);
        assert_eq!(pct.fill, Some(0xFFFF00));
        assert!(s.styles[2][1].number && !s.styles[0][0].number);
        assert_eq!(s.widths.get(1).copied(), Some(145.0));
        assert!(info.contains(&("Листов".into(), "1".into())));
    }

    #[test]
    fn pptx_slides_in_order() {
        let p = make(
            "a.pptx",
            &[
                ("ppt/presentation.xml", r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId1"/></p:sldIdLst></p:presentation>"#),
                ("ppt/_rels/presentation.xml.rels", r#"<Relationships><Relationship Id="rId1" Target="slides/slide1.xml"/><Relationship Id="rId2" Target="slides/slide2.xml"/></Relationships>"#),
                ("ppt/slides/slide1.xml", r#"<p:sld xmlns:a="a" xmlns:p="p"><a:p><a:r><a:t>First</a:t></a:r></a:p></p:sld>"#),
                ("ppt/slides/slide2.xml", r#"<p:sld xmlns:a="a" xmlns:p="p"><a:p><a:r><a:t>Title</a:t></a:r></a:p><a:p><a:r><a:t>Body</a:t></a:r></a:p></p:sld>"#),
            ],
        );
        let (doc, info) = load(&p, "pptx").unwrap();
        let Doc::Slides(s) = doc else { panic!() };
        assert_eq!(s, vec!["Title\nBody".to_string(), "First".to_string()]);
        assert!(info.contains(&("Слайдов".into(), "2".into())));
    }

    #[test]
    fn ods_repeats_are_capped() {
        let content = r#"<office:document-content xmlns:office="o" xmlns:table="t" xmlns:text="x"><office:body><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell><table:table-cell table:number-columns-repeated="2"><text:p>b</text:p></table:table-cell></table:table-row><table:table-row table:number-rows-repeated="1048576"><table:table-cell table:number-columns-repeated="16384"/></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let p = make("a.ods", &[("content.xml", content)]);
        let (doc, _) = load(&p, "ods").unwrap();
        let Doc::Sheets(s) = doc else { panic!() };
        assert_eq!(s[0].name, "S1");
        assert_eq!(s[0].rows, vec![vec!["a".to_string(), "b".into(), "b".into()]]);
    }

    #[test]
    fn odt_and_odp() {
        let t = r#"<office:document-content xmlns:office="o" xmlns:text="x"><office:body><office:text><text:h>Head</text:h><text:p>a<text:s text:c="2"/>b<text:tab/>c</text:p></office:text></office:body></office:document-content>"#;
        let p = make("a.odt", &[("content.xml", t)]);
        let (Doc::Text(s), _) = load(&p, "odt").unwrap() else { panic!() };
        assert_eq!(s, "Head\na  b\tc");
        let d = r#"<office:document-content xmlns:office="o" xmlns:text="x" xmlns:draw="d"><office:body><office:presentation><draw:page><text:p>One</text:p></draw:page><draw:page><text:p>Two</text:p></draw:page></office:presentation></office:body></office:document-content>"#;
        let p = make("a.odp", &[("content.xml", d)]);
        let (Doc::Slides(s), _) = load(&p, "odp").unwrap() else { panic!() };
        assert_eq!(s, vec!["One".to_string(), "Two".to_string()]);
    }

    #[test]
    fn odf_empty_tags_keep_paragraphs_and_cells() {
        let odt = r#"<office:document-content xmlns:office="o" xmlns:text="x"><office:body><office:text><text:p>One</text:p><text:p/><text:p>Two</text:p></office:text></office:body></office:document-content>"#;
        let p = make("empty.odt", &[("content.xml", odt)]);
        let (Doc::Text(s), _) = load(&p, "odt").unwrap() else { panic!() };
        assert_eq!(s, "One\n\nTwo");
        let ods = r#"<office:document-content xmlns:office="o" xmlns:table="t" xmlns:text="x"><office:body><office:spreadsheet><table:table table:name="S"><table:table-row><table:table-cell/><table:table-cell office:value-type="string"><text:p>B1</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let p = make("empty.ods", &[("content.xml", ods)]);
        let (Doc::Sheets(sh), _) = load(&p, "ods").unwrap() else { panic!() };
        assert_eq!(sh[0].rows, vec![vec![String::new(), "B1".to_string()]]);
    }

    #[test]
    fn garbage_is_error() {
        let dir = std::env::temp_dir().join(format!("folderfox-office-g-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.docx");
        std::fs::write(&p, b"not a zip").unwrap();
        assert!(load(&p, "docx").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
