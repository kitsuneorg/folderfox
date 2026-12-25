//! Pure-Rust content extraction and chunking for text, code, Office XML,
//! PDF, images, and video keyframes.

use std::fs::{self, File};
use std::io::{Cursor, Read as _};
use std::path::Path;
use std::process::{Command, Stdio};

const MAX_TEXT_FILE: u64 = 2 * 1024 * 1024;
const MAX_OFFICE_FILE: u64 = 25 * 1024 * 1024;
const MAX_IMAGE_FILE: u64 = 40 * 1024 * 1024;
const PDF_TEXT_BUDGET: u64 = 2 * 1024 * 1024;
const CHUNK_CHARS: usize = 1000;
const CHUNK_OVERLAP: usize = 150;
const MAX_CHUNKS_PER_FILE: usize = 24;

#[derive(Clone, Debug)]
pub enum ExtractedItem {
    Text {
        title: String,
        text: String,
        snippet: String,
        location: String,
    },
    Image {
        jpeg: Vec<u8>,
        fallback_text: String,
        snippet: String,
        location: String,
    },
}

#[derive(Clone, Debug)]
pub struct ExtractedFile {
    pub kind: &'static str,
    pub items: Vec<ExtractedItem>,
}

pub fn classify_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cc" | "java" | "kt" | "kts"
        | "go" | "cs" | "rb" | "php" | "swift" | "sh" | "bash" | "zsh" | "ps1" | "bat" | "sql" | "lua" | "zig"
        | "vue" | "svelte" | "css" | "scss" | "html" | "htm" => Some("code"),
        "txt" | "md" | "markdown" | "rst" | "org" | "json" | "toml" | "yaml" | "yml" | "xml" | "csv" | "tsv"
        | "ini" | "conf" | "cfg" | "env" | "log" => Some("text"),
        "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "epub" => Some("doc"),
        "pdf" => Some("pdf"),
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif" | "tif" | "tiff" => Some("image"),
        "mp4" | "mkv" | "webm" | "mov" | "avi" => Some("video"),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "opus" => Some("audio"),
        _ => None,
    }
}

/// True when `path` is a Windows online-only Cloud Files placeholder (OneDrive,
/// Proton Drive, etc.) whose contents must not be opened automatically.
#[cfg(windows)]
pub fn is_cloud_placeholder_path(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    fs::symlink_metadata(path)
        .map(|m| {
            m.file_attributes()
                & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                != 0
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_cloud_placeholder_path(_path: &Path) -> bool {
    false
}

pub fn extract_file(path: &Path, size: u64, include_media: bool, ffmpeg: Option<&Path>) -> Option<ExtractedFile> {
    #[cfg(windows)]
    if is_cloud_placeholder_path(path) {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let kind = classify_extension(&ext)?;
    let title = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();

    match kind {
        "code" | "text" => {
            if size == 0 || size > MAX_TEXT_FILE {
                return None;
            }
            let bytes = fs::read(path).ok()?;
            if bytes.iter().take(4096).any(|&b| b == 0) {
                return None;
            }
            let text = String::from_utf8_lossy(&bytes);
            let items = chunk_text(&title, &text);
            (!items.is_empty()).then_some(ExtractedFile { kind, items })
        }
        "doc" => {
            if size == 0 || size > MAX_OFFICE_FILE {
                return None;
            }
            let text = extract_office_xml(path).unwrap_or_default();
            let items = if text.trim().is_empty() {
                vec![metadata_item(path, &title, kind)]
            } else {
                chunk_text(&title, &text)
            };
            Some(ExtractedFile { kind, items })
        }
        "pdf" => {
            if size == 0 || size > MAX_OFFICE_FILE {
                return None;
            }
            let text = extract_pdf_text(path).unwrap_or_default();
            let items = if text.trim().is_empty() {
                vec![metadata_item(path, &title, kind)]
            } else {
                chunk_text(&title, &text)
            };
            Some(ExtractedFile { kind, items })
        }
        "image" => {
            if !include_media || size == 0 || size > MAX_IMAGE_FILE {
                return Some(ExtractedFile { kind, items: vec![metadata_item(path, &title, kind)] });
            }
            match prepare_image_jpeg(path) {
                Some((jpeg, w, h)) => {
                    let parent = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
                    let fallback = format!("Image {title} ({w}x{h}) in {parent}");
                    let snippet = format!("{w}×{h}");
                    Some(ExtractedFile {
                        kind,
                        items: vec![ExtractedItem::Image {
                            jpeg,
                            fallback_text: fallback,
                            snippet,
                            location: String::new(),
                        }],
                    })
                }
                None => Some(ExtractedFile { kind, items: vec![metadata_item(path, &title, kind)] }),
            }
        }
        "video" => {
            if include_media {
                if let Some(ff) = ffmpeg {
                    if let Some(jpeg) = extract_video_frame(ff, path) {
                        let parent = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
                        return Some(ExtractedFile {
                            kind,
                            items: vec![ExtractedItem::Image {
                                jpeg,
                                fallback_text: format!("Video {title} in {parent}"),
                                snippet: title.clone(),
                                location: "00:02".into(),
                            }],
                        });
                    }
                }
            }
            Some(ExtractedFile { kind, items: vec![metadata_item(path, &title, kind)] })
        }
        "audio" => Some(ExtractedFile { kind, items: vec![metadata_item(path, &title, kind)] }),
        _ => None,
    }
}

fn metadata_item(path: &Path, title: &str, kind: &str) -> ExtractedItem {
    let parent = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let text = format!("{kind} file {title} in folder {parent}");
    ExtractedItem::Text {
        title: title.to_string(),
        text,
        snippet: title.to_string(),
        location: String::new(),
    }
}

pub fn chunk_text(title: &str, text: &str) -> Vec<ExtractedItem> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < lines.len() && out.len() < MAX_CHUNKS_PER_FILE {
        let start_line = i + 1;
        let mut buf = String::new();
        let mut j = i;
        while j < lines.len() {
            let line = lines[j].trim_end();
            if !buf.is_empty() && buf.len() + line.len() + 1 > CHUNK_CHARS {
                break;
            }
            if !buf.is_empty() {
                buf.push('\n');
            }
            if line.len() > CHUNK_CHARS {
                let cut: String = line.chars().take(CHUNK_CHARS).collect();
                buf.push_str(&cut);
                j += 1;
                break;
            }
            buf.push_str(line);
            j += 1;
        }
        if j == i {
            j += 1;
        }
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            let location = if start_line == j {
                format!("L{start_line}")
            } else {
                format!("L{start_line}–L{j}")
            };
            out.push(ExtractedItem::Text {
                title: title.to_string(),
                text: trimmed.to_string(),
                snippet: make_snippet(trimmed),
                location,
            });
        }
        if j >= lines.len() {
            break;
        }
        // Step back slightly for overlap.
        let mut back = 0usize;
        let mut overlap = 0usize;
        while j > i + 1 && overlap < CHUNK_OVERLAP {
            j -= 1;
            overlap += lines[j].len() + 1;
            back += 1;
            if back >= 6 {
                break;
            }
        }
        i = j.max(i + 1);
    }
    out
}

fn make_snippet(text: &str) -> String {
    let mut s = String::with_capacity(144);
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !s.is_empty() {
                s.push(' ');
                prev_ws = true;
            }
        } else {
            s.push(ch);
            prev_ws = false;
        }
        if s.chars().count() >= 136 {
            s.push('…');
            break;
        }
    }
    s
}

/// Pure-Rust ZIP + XML text extraction for `.docx`, `.xlsx`, `.pptx`, `.odt`, `.ods`, `.epub`.
fn extract_office_xml(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(file).ok()?;
    let mut out = String::new();
    for i in 0..zip.len() {
        let Ok(mut entry) = zip.by_index(i) else { continue };
        let Ok(raw_name) = entry.name() else { continue };
        let name = raw_name.to_ascii_lowercase();
        let interesting = name.ends_with(".xml") || name.ends_with(".xhtml") || name.ends_with(".html");
        if !interesting || entry.size() > 8 * 1024 * 1024 {
            continue;
        }
        // Skip style/relationship noise in OOXML.
        if name.contains("styles.xml") || name.contains("theme/") || name.contains("_rels/") || name.contains("fonttable") {
            continue;
        }
        let mut xml = String::new();
        if entry.read_to_string(&mut xml).is_ok() {
            strip_xml_tags_into(&xml, &mut out);
            out.push('\n');
            if out.len() > 200_000 {
                break;
            }
        }
    }
    Some(out)
}

fn strip_xml_tags_into(xml: &str, out: &mut String) {
    let mut in_tag = false;
    let mut need_space = false;
    for ch in xml.chars() {
        match ch {
            '<' => {
                in_tag = true;
                need_space = true;
            }
            '>' => {
                in_tag = false;
            }
            c if !in_tag => {
                if need_space && !out.ends_with(char::is_whitespace) && !out.is_empty() {
                    out.push(' ');
                }
                need_space = false;
                out.push(c);
            }
            _ => {}
        }
    }
}

/// Extracts text from PDF via `pdftotext` when available, otherwise scans literal strings.
fn extract_pdf_text(path: &Path) -> Option<String> {
    let mut cmd = Command::new("pdftotext");
    cmd.arg("-q").arg("-enc").arg("UTF-8").arg(path).arg("-");
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(mut child) = cmd.spawn() {
        let mut raw = Vec::new();
        let mut failed = false;
        if let Some(stdout) = child.stdout.take() {
            if stdout.take(PDF_TEXT_BUDGET + 1).read_to_end(&mut raw).is_err() {
                failed = true;
            }
        } else {
            failed = true;
        }
        let over = raw.len() as u64 > PDF_TEXT_BUDGET;
        if over || failed {
            let _ = child.kill();
        }
        let status = child.wait();
        if !over && !failed && status.is_ok_and(|s| s.success()) {
            let text = String::from_utf8_lossy(&raw).into_owned();
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    // Lightweight pure-Rust fallback: collect printable parenthesized PDF literals.
    let bytes = fs::read(path).ok()?;
    let mut text = String::new();
    let mut i = 0usize;
    while i < bytes.len() && text.len() < 120_000 {
        if bytes[i] == b'(' {
            i += 1;
            let mut run = String::new();
            let mut depth = 1u32;
            while i < bytes.len() && depth > 0 {
                let b = bytes[i];
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'(' {
                    depth += 1;
                } else if b == b')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                } else if (0x20..=0x7e).contains(&b) {
                    run.push(b as char);
                }
                i += 1;
            }
            if run.len() >= 4 && run.chars().any(char::is_alphabetic) {
                text.push_str(&run);
                text.push(' ');
            }
        }
        i += 1;
    }
    Some(text)
}

fn prepare_image_jpeg(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::open(path).ok()?;
    let (w, h) = (img.width(), img.height());
    let resized = if w > 768 || h > 768 {
        img.thumbnail(768, 768)
    } else {
        img
    };
    let mut buf = Cursor::new(Vec::new());
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 85);
    enc.encode_image(&resized.to_rgb8()).ok()?;
    Some((buf.into_inner(), w, h))
}

fn extract_video_frame(ffmpeg: &Path, path: &Path) -> Option<Vec<u8>> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-ss", "00:00:02", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", "scale='min(768,iw)':-2", "-f", "image2pipe", "-vcodec", "mjpeg", "pipe:1"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_text_with_line_locations() {
        let body = (1..=60).map(|i| format!("Line {i}: some searchable content here")).collect::<Vec<_>>().join("\n");
        let chunks = chunk_text("notes.txt", &body);
        assert!(chunks.len() >= 2);
        if let ExtractedItem::Text { location, snippet, .. } = &chunks[0] {
            assert!(location.starts_with("L1"));
            assert!(snippet.contains("Line 1"));
        } else {
            panic!("expected text chunk");
        }
    }

    #[test]
    fn strips_xml_cleanly() {
        let mut out = String::new();
        strip_xml_tags_into("<w:p><w:t>Hello</w:t><w:t>World</w:t></w:p>", &mut out);
        assert_eq!(out.trim(), "Hello World");
    }
}
