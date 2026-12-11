//! STEP (ISO 10303-21): fast header/product info in-process, and tessellated
//! 3D mesh delegated out-of-process to `folderfox-preview-worker` (`truck`, `FEN-011`).

use crate::i18n::{tr, trf};
use std::io::Read;
use std::path::Path;

use super::Info;
use crate::model3d::Mesh;

pub const EXTS: &[&str] = &["step", "stp"];

/// Files above this size are not tessellated.
const MAX_MESH_BYTES: u64 = 60 << 20;
/// Files above this size are not even scanned for products / entity counts.
const MAX_SCAN_BYTES: u64 = 512 << 20;

/// A parsed STEP argument.
#[derive(Debug, Clone, PartialEq)]
enum Arg {
    Str(String),
    List(Vec<Arg>),
    Other(String),
}

/// Decodes `\X2\HHHH..\X0\` and `\X\HH` escapes of ISO 10303-21 strings.
fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(t) = tail.strip_prefix("\\X2\\") {
            if let Some(end) = t.find("\\X0\\") {
                let units: Vec<u16> = t.as_bytes()[..end]
                    .chunks(4)
                    .filter_map(|c| std::str::from_utf8(c).ok().and_then(|h| u16::from_str_radix(h, 16).ok()))
                    .collect();
                out.push_str(&String::from_utf16_lossy(&units));
                rest = &t[end + 4..];
                continue;
            }
        } else if let Some(t) = tail.strip_prefix("\\X\\")
            && let Some(b) = t.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(char::from(b));
                rest = &t[2..];
                continue;
            }
        out.push('\\');
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

/// Parses `(a,'b',(c,d),$)` starting at the first `(` of `s`.
fn parse_args(s: &str) -> Vec<Arg> {
    let Some(start) = s.find('(') else { return Vec::new() };
    let mut i = start + 1;
    parse_list(s.as_bytes(), &mut i, 1)
}

fn parse_list(b: &[u8], i: &mut usize, depth: usize) -> Vec<Arg> {
    let mut out = Vec::new();
    let mut cur = String::new();
    fn flush(cur: &mut String, out: &mut Vec<Arg>) {
        let t = cur.trim();
        if !t.is_empty() {
            out.push(Arg::Other(t.to_string()));
        }
        cur.clear();
    }
    while *i < b.len() {
        match b[*i] {
            b'\'' => {
                let mut j = *i + 1;
                let mut buf = Vec::new();
                while j < b.len() {
                    if b[j] == b'\'' {
                        if b.get(j + 1) == Some(&b'\'') {
                            buf.push(b'\'');
                            j += 2;
                            continue;
                        }
                        break;
                    }
                    buf.push(b[j]);
                    j += 1;
                }
                out.push(Arg::Str(unescape(&String::from_utf8_lossy(&buf))));
                *i = j + 1;
            }
            b'(' => {
                *i += 1;
                if depth < 8 {
                    out.push(Arg::List(parse_list(b, i, depth + 1)));
                } else {
                    // Too deep: skip to the matching paren.
                    let mut d = 1;
                    while *i < b.len() && d > 0 {
                        match b[*i] {
                            b'(' => d += 1,
                            b')' => d -= 1,
                            _ => {}
                        }
                        *i += 1;
                    }
                }
            }
            b')' => {
                flush(&mut cur, &mut out);
                *i += 1;
                return out;
            }
            b',' => {
                flush(&mut cur, &mut out);
                *i += 1;
            }
            c => {
                cur.push(char::from(c));
                *i += 1;
            }
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn text(a: Option<&Arg>) -> String {
    match a {
        Some(Arg::Str(s)) => s.trim().to_string(),
        Some(Arg::List(l)) => l.iter().map(|x| text(Some(x))).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
        _ => String::new(),
    }
}

/// Splits `src` into statements (`;` outside strings) and calls `f` for each.
fn for_each_statement(src: &str, mut f: impl FnMut(&str)) {
    let b = src.as_bytes();
    let mut in_str = false;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\'' => in_str = !in_str,
            b'/' if !in_str && b.get(i + 1) == Some(&b'*') => match src.get(i + 2..).and_then(|t| t.find("*/")) {
                Some(e) => {
                    let after = i + e + 4;
                    if src[start..i].trim().is_empty() {
                        start = after;
                    }
                    i = after;
                    continue;
                }
                None => return,
            },
            b';' if !in_str => {
                if let Some(s) = src.get(start..i) {
                    f(s.trim());
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
}

fn header_info(src: &str, info: &mut Info) {
    let mut end = src.find("ENDSEC").unwrap_or(src.len()).min(1 << 20);
    while !src.is_char_boundary(end) {
        end -= 1;
    }
    for_each_statement(&src[..end], |st| {
        let name_end = st.find('(').unwrap_or(st.len());
        let name = st[..name_end].trim().to_ascii_uppercase();
        let args = parse_args(st);
        match name.as_str() {
            "FILE_DESCRIPTION" => {
                let d = text(args.first());
                if !d.is_empty() && d != "ViewDefinition []" {
                    info.push((tr("Описание").into(), d));
                }
            }
            "FILE_NAME" => {
                let labels =
                    [(0, tr("Имя в файле")), (1, tr("Дата")), (2, tr("Автор")), (3, tr("Организация")), (4, tr("Препроцессор")), (5, tr("Система-источник"))];
                for (i, label) in labels {
                    let v = text(args.get(i));
                    if !v.is_empty() {
                        info.push((label.into(), v));
                    }
                }
            }
            "FILE_SCHEMA" => {
                let v = text(args.first());
                if !v.is_empty() {
                    info.push((tr("Схема").into(), v));
                }
            }
            _ => {}
        }
    });
}

fn data_info(src: &str, info: &mut Info) {
    let Some(d) = src.find("DATA;") else { return };
    let mut entities = 0usize;
    let mut products: Vec<String> = Vec::new();
    for_each_statement(&src[d + 5..], |st| {
        if !st.starts_with('#') {
            return;
        }
        entities += 1;
        if products.len() >= 10 {
            return;
        }
        let Some(eq) = st.find('=') else { return };
        let rhs = st[eq + 1..].trim_start();
        if rhs.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("PRODUCT(")) {
            let args = parse_args(rhs);
            let n = text(args.get(1));
            let n = if n.is_empty() { text(args.first()) } else { n };
            if !n.is_empty() && !products.contains(&n) {
                products.push(n);
            }
        }
    });
    if !products.is_empty() {
        info.push((tr("Изделия").into(), products.join("; ")));
    }
    info.push((tr("Сущностей").into(), entities.to_string()));
}

fn read_text(path: &Path, limit: u64) -> Result<(String, u64), String> {
    let f = std::fs::File::open(path).map_err(|e| trf("Не удалось открыть файл: {}", &[&crate::i18n::say(&e)]))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = Vec::new();
    f.take(limit).read_to_end(&mut buf).map_err(|e| trf("Ошибка чтения: {}", &[&crate::i18n::say(&e)]))?;
    Ok((String::from_utf8_lossy(&buf).into_owned(), len))
}

pub fn load(path: &Path) -> (Info, Result<Mesh, String>) {
    let mut info = Info::new();
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let scan_cap = if len > MAX_MESH_BYTES { 4 << 20 } else { MAX_SCAN_BYTES };
    let (src, len) = match read_text(path, scan_cap) {
        Ok(x) => x,
        Err(e) => return (info, Err(e)),
    };
    if !src.trim_start().starts_with("ISO-10303-21") {
        return (info, Err(tr("3D-вид для этого STEP не получился: это не STEP-файл").into()));
    }
    header_info(&src, &mut info);
    data_info(&src, &mut info);
    if len > MAX_MESH_BYTES {
        return (info, Err(tr("3D-вид для этого STEP не получился: файл слишком большой").into()));
    }
    let mesh = match crate::preview_client::step_tessellate(path) {
        Ok(tris) => Mesh::new(tris).map_err(|e| trf("3D-вид для этого STEP не получился: {}", &[&crate::i18n::say(&e)])),
        Err(e) => Err(trf("3D-вид для этого STEP не получился: {}", &[&crate::i18n::say(&e)])),
    };
    (info, mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION(('Test part'),'2;1');\n\
FILE_NAME('part.stp','2024-01-02T03:04:05',('Ivan Petrov'),('ACME'),'PrePro 1.0','CAD 9','');\n\
FILE_SCHEMA(('AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }'));\nENDSEC;\nDATA;\n\
#1=PRODUCT('P1','Bracket','',(#2));\n#2=PRODUCT_CONTEXT('',#3,'mechanical');\nENDSEC;\nEND-ISO-10303-21;\n";

    #[test]
    fn header_and_products() {
        let mut info = Info::new();
        header_info(HEADER, &mut info);
        data_info(HEADER, &mut info);
        let get = |k: &str| info.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        assert_eq!(get("Автор").as_deref(), Some("Ivan Petrov"));
        assert_eq!(get("Организация").as_deref(), Some("ACME"));
        assert_eq!(get("Имя в файле").as_deref(), Some("part.stp"));
        assert_eq!(get("Изделия").as_deref(), Some("Bracket"));
        assert_eq!(get("Сущностей").as_deref(), Some("2"));
        assert!(get("Схема").unwrap().contains("AUTOMOTIVE"));
    }

    #[test]
    fn unescape_x2() {
        assert_eq!(unescape("\\X2\\041F0440\\X0\\ok"), "Прok");
    }

    #[test]
    fn no_shells_is_error_with_info() {
        let dir = std::env::temp_dir().join(format!("folderfox-step-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.stp");
        std::fs::write(&p, HEADER).unwrap();
        let (info, mesh) = load(&p);
        assert!(!info.is_empty());
        assert!(matches!(mesh, Err(e) if e.starts_with("3D-вид для этого STEP не получился")));
        let _ = std::fs::remove_dir_all(dir);
    }
}
