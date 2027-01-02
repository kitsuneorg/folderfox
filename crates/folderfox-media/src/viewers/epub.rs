//! Bounded, safe EPUB text preview using `folderfox-archive` ZIP reader and
//! `quick-xml`. Extracts OPF metadata (`title`, `creator`, `language`) and
//! spine XHTML chapters stripped to plain paragraphs.

use std::collections::HashMap;
use std::path::Path;

use folderfox_archive::zip_arc::ZipReader;
use quick_xml::Reader;
use quick_xml::events::{BytesRef, BytesStart, Event};

use crate::i18n::{tr, trf};

pub const EXTS: &[&str] = &["epub"];

/// Largest EPUB archive opened for preview.
pub const MAX_EPUB_BYTES: u64 = 128 << 20;
/// Largest single decompressed XML/XHTML chapter entry (zip-bomb guard).
const MAX_ENTRY_BYTES: u64 = 2 << 20;
/// Largest `container.xml` or OPF package document read.
const MAX_META_ENTRY_BYTES: u64 = 512 * 1024;
/// Maximum spine chapters scanned per preview.
const MAX_CHAPTERS: usize = 16;
/// Maximum extracted plain-text bytes returned to the preview pane.
const MAX_TEXT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpubPreview {
    pub title: Option<String>,
    pub creator: Option<String>,
    pub language: Option<String>,
    pub text: String,
    pub truncated: bool,
}

#[derive(Default)]
struct OpfData {
    title: Option<String>,
    creator: Option<String>,
    language: Option<String>,
    manifest: HashMap<String, (String, String)>,
    spine: Vec<String>,
    spine_truncated: bool,
}

fn attr(e: &BytesStart<'_>, local: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == local)
        .map(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|v| v.into_owned())
                .unwrap_or_else(|_| a.value.to_string())
        })
}

fn entity(r: &BytesRef<'_>) -> String {
    let whole = format!("&{};", &**r);
    quick_xml::escape::unescape(&whole).map(|s| s.into_owned()).unwrap_or(whole)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_val(hi), hex_val(lo))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolves an OPF-relative href inside the archive without escaping root.
fn resolve_zip_path(base_dir: &str, href: &str) -> Option<String> {
    let without_frag = href.split('#').next().unwrap_or(href);
    let decoded = percent_decode(without_frag).replace('\\', "/");
    let raw = if let Some(stripped) = decoded.strip_prefix('/') {
        stripped.to_string()
    } else if base_dir.is_empty() {
        decoded
    } else {
        format!("{base_dir}/{decoded}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn parse_container_rootfile(xml: &str) -> Option<String> {
    let mut r = Reader::from_str(xml);
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "rootfile" => {
                if let Some(full_path) = attr(&e, "full-path").filter(|s| !s.trim().is_empty()) {
                    return resolve_zip_path("", full_path.trim());
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    None
}

fn parse_opf(xml: &str, opf_dir: &str) -> OpfData {
    let mut data = OpfData::default();
    let mut r = Reader::from_str(xml);
    let mut in_meta_field: Option<&'static str> = None;
    let mut buf = String::new();

    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => match e.local_name().as_ref() {
                "title" => {
                    in_meta_field = Some("title");
                    buf.clear();
                }
                "creator" => {
                    in_meta_field = Some("creator");
                    buf.clear();
                }
                "language" => {
                    in_meta_field = Some("language");
                    buf.clear();
                }
                "item" => {
                    insert_manifest_item(&mut data.manifest, &e, opf_dir);
                }
                "itemref" => {
                    push_spine_item(&mut data, &e);
                }
                _ => {}
            },
            Event::Empty(e) => match e.local_name().as_ref() {
                "item" => {
                    insert_manifest_item(&mut data.manifest, &e, opf_dir);
                }
                "itemref" => {
                    push_spine_item(&mut data, &e);
                }
                _ => {}
            },
            Event::Text(t) if in_meta_field.is_some() => {
                buf.push_str(&t.xml10_content());
            }
            Event::GeneralRef(gr) if in_meta_field.is_some() => {
                buf.push_str(&entity(&gr));
            }
            Event::End(e) => {
                let name = e.local_name();
                if matches!(name.as_ref(), "title" | "creator" | "language")
                    && let Some(field) = in_meta_field.take()
                {
                    let val = buf.trim();
                    if !val.is_empty() {
                        match field {
                            "title" if data.title.is_none() => data.title = Some(val.to_string()),
                            "creator" if data.creator.is_none() => data.creator = Some(val.to_string()),
                            "language" if data.language.is_none() => data.language = Some(val.to_string()),
                            _ => {}
                        }
                    }
                    buf.clear();
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    data
}

fn insert_manifest_item(manifest: &mut HashMap<String, (String, String)>, e: &BytesStart<'_>, opf_dir: &str) {
    let (Some(id), Some(href)) = (attr(e, "id"), attr(e, "href")) else { return };
    if let Some(resolved) = resolve_zip_path(opf_dir, &href) {
        let media_type = attr(e, "media-type").unwrap_or_default().to_ascii_lowercase();
        manifest.insert(id, (resolved, media_type));
    }
}

fn push_spine_item(data: &mut OpfData, e: &BytesStart<'_>) {
    let Some(idref) = attr(e, "idref") else { return };
    if data.spine.len() < MAX_CHAPTERS {
        data.spine.push(idref);
    } else {
        data.spine_truncated = true;
    }
}

fn is_readable_media_type(media_type: &str) -> bool {
    media_type.is_empty()
        || media_type == "application/xhtml+xml"
        || media_type == "text/html"
        || media_type == "application/xml"
}

fn is_skip_tag(name: &str) -> bool {
    matches!(name, "script" | "style" | "head" | "title" | "svg" | "noscript")
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "li"
            | "tr"
            | "blockquote"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "pre"
            | "hr"
    )
}

fn push_paragraph_break(out: &mut String, max_bytes: usize) {
    if out.is_empty() || out.ends_with("\n\n") {
        return;
    }
    let trimmed_len = out.trim_end_matches([' ', '\t']).len();
    out.truncate(trimmed_len);
    if out.is_empty() || out.ends_with("\n\n") {
        return;
    }
    let sep = if out.ends_with('\n') { "\n" } else { "\n\n" };
    if out.len().saturating_add(sep.len()) <= max_bytes {
        out.push_str(sep);
    }
}

fn push_collapsed_text(out: &mut String, text: &str, max_bytes: usize, pending_space: &mut bool) -> bool {
    for ch in text.chars() {
        if ch.is_whitespace() {
            *pending_space = true;
            continue;
        }
        if *pending_space && !out.is_empty() && !out.ends_with(['\n', ' ']) {
            if out.len().saturating_add(1) > max_bytes {
                return true;
            }
            out.push(' ');
        }
        *pending_space = false;
        let ch_len = ch.len_utf8();
        if out.len().saturating_add(ch_len) > max_bytes {
            return true;
        }
        out.push(ch);
    }
    false
}

/// Strips XHTML markup into readable paragraphs, capped at `max_bytes`.
/// Returns `(text, truncated)`.
fn extract_xhtml_text(xhtml: &str, max_bytes: usize) -> (String, bool) {
    if max_bytes == 0 {
        return (String::new(), !xhtml.trim().is_empty());
    }
    let mut r = Reader::from_str(xhtml);
    let mut out = String::new();
    let mut skip_depth = 0usize;
    let mut pending_space = false;
    let mut truncated = false;

    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => {
                let local = e.local_name();
                let name = local.as_ref().to_ascii_lowercase();
                if is_skip_tag(&name) {
                    skip_depth = skip_depth.saturating_add(1);
                } else if skip_depth == 0 && is_block_tag(&name) {
                    pending_space = false;
                    push_paragraph_break(&mut out, max_bytes);
                }
            }
            Event::Empty(e) => {
                if skip_depth == 0 {
                    let local = e.local_name();
                    let name = local.as_ref().to_ascii_lowercase();
                    if name == "br" {
                        pending_space = false;
                        if !out.is_empty() && !out.ends_with('\n') && out.len() < max_bytes {
                            out.push('\n');
                        }
                    } else if is_block_tag(&name) {
                        pending_space = false;
                        push_paragraph_break(&mut out, max_bytes);
                    }
                }
            }
            Event::End(e) => {
                let local = e.local_name();
                let name = local.as_ref().to_ascii_lowercase();
                if is_skip_tag(&name) {
                    skip_depth = skip_depth.saturating_sub(1);
                } else if skip_depth == 0 && is_block_tag(&name) {
                    pending_space = false;
                    push_paragraph_break(&mut out, max_bytes);
                }
            }
            Event::Text(t) if skip_depth == 0 => {
                let content = t.xml10_content();
                if push_collapsed_text(&mut out, &content, max_bytes, &mut pending_space) {
                    truncated = true;
                    break;
                }
            }
            Event::CData(c) if skip_depth == 0 => {
                if push_collapsed_text(&mut out, &c, max_bytes, &mut pending_space) {
                    truncated = true;
                    break;
                }
            }
            Event::GeneralRef(gr) if skip_depth == 0 => {
                let decoded = entity(&gr);
                if push_collapsed_text(&mut out, &decoded, max_bytes, &mut pending_space) {
                    truncated = true;
                    break;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    (out.trim().to_string(), truncated)
}

/// Loads metadata and bounded chapter text from an EPUB file.
pub fn load(path: &Path) -> Result<EpubPreview, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| trf("Не удалось открыть файл: {}", &[&crate::i18n::say(&e)]))?;
    if meta.len() > MAX_EPUB_BYTES {
        return Err(tr("Файл слишком большой для предпросмотра").to_string());
    }
    let mut zip = ZipReader::open(path).map_err(|_| tr("Не удалось открыть EPUB-архив").to_string())?;
    let container_xml = zip
        .read_entry_string_strict("META-INF/container.xml", MAX_META_ENTRY_BYTES)
        .map_err(|_| tr("В EPUB отсутствует META-INF/container.xml").to_string())?;
    let opf_path = parse_container_rootfile(&container_xml)
        .ok_or_else(|| tr("Не удалось найти файл содержания OPF в EPUB").to_string())?;
    let opf_xml = zip
        .read_entry_string_strict(&opf_path, MAX_META_ENTRY_BYTES)
        .map_err(|_| tr("Не удалось прочитать файл содержания OPF в EPUB").to_string())?;
    let opf_dir = parent_dir(&opf_path);
    let opf = parse_opf(&opf_xml, opf_dir);

    let mut text = String::new();
    let mut truncated = opf.spine_truncated;

    for idref in &opf.spine {
        let Some((href, media_type)) = opf.manifest.get(idref) else { continue };
        if !is_readable_media_type(media_type) {
            continue;
        }
        let remaining = MAX_TEXT_BYTES.saturating_sub(text.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        let Some(xhtml) = zip.read_entry_string(href, MAX_ENTRY_BYTES) else { continue };
        let (chapter_text, chapter_truncated) = extract_xhtml_text(&xhtml, remaining);
        if !chapter_text.is_empty() {
            if !text.is_empty() {
                if text.len().saturating_add(2) > MAX_TEXT_BYTES {
                    truncated = true;
                    break;
                }
                text.push_str("\n\n");
            }
            let room = MAX_TEXT_BYTES.saturating_sub(text.len());
            if chapter_text.len() <= room {
                text.push_str(&chapter_text);
            } else {
                let mut cut = room;
                while cut > 0 && !chapter_text.is_char_boundary(cut) {
                    cut -= 1;
                }
                if let Some(prefix) = chapter_text.get(..cut) {
                    text.push_str(prefix.trim_end());
                }
                truncated = true;
                break;
            }
        }
        if chapter_truncated {
            truncated = true;
            break;
        }
    }

    Ok(EpubPreview {
        title: opf.title,
        creator: opf.creator,
        language: opf.language,
        text,
        truncated,
    })
}

/// Formats EPUB metadata and extracted text for the plain-text preview pane.
pub fn preview_text(path: &Path) -> Result<(String, bool), String> {
    let epub = load(path)?;
    let mut out = String::new();
    if let Some(title) = epub.title.as_deref() {
        out.push_str(&format!("{}: {title}\n", tr("Название")));
    }
    if let Some(creator) = epub.creator.as_deref() {
        out.push_str(&format!("{}: {creator}\n", tr("Автор")));
    }
    if let Some(language) = epub.language.as_deref() {
        out.push_str(&format!("{}: {language}\n", tr("Язык")));
    }
    if !out.is_empty() && !epub.text.is_empty() {
        out.push('\n');
    }
    let remaining = MAX_TEXT_BYTES.saturating_sub(out.len());
    let mut truncated = epub.truncated;
    if epub.text.len() <= remaining {
        out.push_str(&epub.text);
    } else {
        let mut cut = remaining;
        while cut > 0 && !epub.text.is_char_boundary(cut) {
            cut -= 1;
        }
        if let Some(prefix) = epub.text.get(..cut) {
            out.push_str(prefix.trim_end());
        }
        truncated = true;
    }
    if out.len() > MAX_TEXT_BYTES {
        let mut cut = MAX_TEXT_BYTES;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        truncated = true;
    }
    Ok((out, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_minimal_epub(path: &Path) {
        let container = br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

        let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Test Book</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ch1" href="chapter%201.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="chapter2.xhtml" media-type="application/xhtml+xml"/>
    <item id="img" href="cover.png" media-type="image/png"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;

        let ch1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Ignored</title><style>p { color: red; }</style></head>
  <body>
    <h1>Chapter One</h1>
    <p>Hello   <b>world</b> &amp; friends.</p>
    <script>var secret = 1;</script>
  </body>
</html>"#;

        let ch2 = br#"<html xmlns="http://www.w3.org/1999/xhtml">
  <body><p>Second chapter text.</p></body>
</html>"#;

        folderfox_archive::zip_arc::write_memory_entries(
            path,
            &[
                ("META-INF/container.xml", container),
                ("OEBPS/content.opf", opf),
                ("OEBPS/chapter 1.xhtml", ch1),
                ("OEBPS/chapter2.xhtml", ch2),
                ("OEBPS/cover.png", b"\x89PNG"),
            ],
        )
        .unwrap();
    }

    #[test]
    fn loads_minimal_valid_epub() {
        let dir = tempfile::tempdir().unwrap();
        let epub_path = dir.path().join("book.epub");
        write_minimal_epub(&epub_path);

        let parsed = load(&epub_path).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Test Book"));
        assert_eq!(parsed.creator.as_deref(), Some("Ada Lovelace"));
        assert_eq!(parsed.language.as_deref(), Some("en"));
        assert!(!parsed.truncated);
        assert!(parsed.text.contains("Chapter One"));
        assert!(parsed.text.contains("Hello world & friends."));
        assert!(parsed.text.contains("Second chapter text."));
        assert!(!parsed.text.contains("Ignored"));
        assert!(!parsed.text.contains("color: red"));
        assert!(!parsed.text.contains("secret"));

        let (formatted, truncated) = preview_text(&epub_path).unwrap();
        assert!(!truncated);
        assert!(formatted.contains("Test Book"));
        assert!(formatted.contains("Ada Lovelace"));
        assert!(formatted.contains("en"));
    }

    #[test]
    fn rejects_malformed_and_truncated_zip() {
        let dir = tempfile::tempdir().unwrap();
        let bad_path = dir.path().join("bad.epub");
        std::fs::write(&bad_path, b"PK\x03\x04truncated").unwrap();
        assert!(load(&bad_path).is_err());

        let empty_zip = dir.path().join("empty.epub");
        folderfox_archive::zip_arc::write_memory_entries(&empty_zip, &[("hello.txt", b"hi")]).unwrap();
        assert!(load(&empty_zip).is_err());
    }

    #[test]
    fn xhtml_extraction_truncates_on_utf8_boundary() {
        let long_para = format!("<p>{}</p>", "Привет ".repeat(300));
        let (text, truncated) = extract_xhtml_text(&long_para, 64);
        assert!(truncated);
        assert!(text.len() <= 64);
        assert!(text.starts_with("Привет"));
    }
}
