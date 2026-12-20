//! Fast exact/regex content search across plain text and Office documents.
//!
//! The walk runs on a background thread and streams hits over an unbounded
//! futures channel. A shared `AtomicBool` cancels it at any line, and closing
//! the receiver stops it as well.

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use regex::{Regex, RegexBuilder};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::viewers::office::{self, Doc};

/// Largest plain text file scanned (bytes).
pub const MAX_TEXT_SIZE: u64 = 16 * 1024 * 1024;
/// Largest Office document scanned (bytes).
pub const MAX_OFFICE_SIZE: u64 = 32 * 1024 * 1024;
/// Most hits streamed for one query.
pub const MAX_HITS: usize = 2_000;
/// Bytes checked for NUL when telling text from binary.
const BINARY_PROBE_BYTES: usize = 8 * 1024;
/// Largest extracted PDF text scanned (bytes).
const PDF_TEXT_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Folders that never hold user content worth searching.
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];
const SNIPPET_BEFORE: usize = 36;
const SNIPPET_AFTER: usize = 72;
const SNIPPET_MAX: usize = 160;

/// Common binary formats whose first bytes may lack a NUL; never scanned as
/// text even though they are not Office documents.
const BINARY_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "avif", "heic", "heif", "jxl",
    "psd", "eps", "mp3", "mp4", "m4a", "m4v", "mkv", "avi", "mov", "wmv", "flv", "webm",
    "wav", "flac", "ogg", "opus", "aac", "wma", "zip", "gz", "tgz", "bz2", "xz", "zst", "tar",
    "7z", "rar", "iso", "cab", "dmg", "exe", "dll", "so", "dylib", "msi", "class", "pyc", "o", "a",
    "obj", "lib", "wasm", "ttf", "otf", "woff", "woff2", "eot", "db", "sqlite", "sqlite3", "doc",
    "xls", "ppt", "rtf",
];

/// One matching line of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentHit {
    pub path: PathBuf,
    pub line_no: usize,
    pub snippet: String,
}

/// Options of one content search.
#[derive(Clone, Copy, Debug)]
pub struct SearchOptions {
    /// Treat the query as a case-insensitive regular expression.
    pub regex: bool,
    /// Stop after this many hits.
    pub max_hits: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self { regex: false, max_hits: MAX_HITS }
    }
}

/// Splits an optional `text:` prefix (and optional surrounding quotes) off a
/// search query. Returns `(had_prefix, query)`.
pub fn parse_query(raw: &str) -> (bool, String) {
    let trimmed = raw.trim();
    if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("text:")) {
        let mut rest = trimmed[5..].trim();
        if rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"') {
            rest = &rest[1..rest.len() - 1];
        }
        (true, rest.trim().to_string())
    } else {
        (false, trimmed.to_string())
    }
}

enum Kind {
    Plain { needle_lower: String, needle_chars: usize },
    Regex(Regex),
}

/// Compiled query: a plain case-insensitive substring (fast path) or a regex.
pub struct Matcher {
    kind: Kind,
}

impl Matcher {
    pub fn new(query: &str, regex: bool) -> Result<Self, String> {
        if regex {
            let re = RegexBuilder::new(query)
                .case_insensitive(true)
                .build()
                .map_err(|e| e.to_string())?;
            Ok(Self { kind: Kind::Regex(re) })
        } else {
            let needle_lower = query.to_lowercase();
            let needle_chars = needle_lower.chars().count();
            Ok(Self { kind: Kind::Plain { needle_lower, needle_chars } })
        }
    }

    /// Finds the first match in `line`, as a char range `(start, end)`.
    fn find_chars(&self, line: &str) -> Option<(usize, usize)> {
        match &self.kind {
            Kind::Plain { needle_lower, needle_chars } => {
                if needle_lower.is_empty() {
                    return None;
                }
                if line.is_ascii() && needle_lower.is_ascii() {
                    let hay = line.as_bytes();
                    let needle = needle_lower.as_bytes();
                    if needle.len() > hay.len() {
                        return None;
                    }
                    let start = hay.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle))?;
                    Some((start, start + needle.len()))
                } else {
                    let lowered = line.to_lowercase();
                    let byte = lowered.find(needle_lower.as_str())?;
                    let start = lowered[..byte].chars().count();
                    Some((start, start + *needle_chars))
                }
            }
            Kind::Regex(re) => {
                let m = re.find(line)?;
                let start = line[..m.start()].chars().count();
                let end = start + line[m.start()..m.end()].chars().count();
                Some((start, end))
            }
        }
    }
}

/// A trimmed single-line snippet centered around `[start, end]` (char indices).
/// Works entirely in chars, so multibyte text can never split a code point.
fn make_snippet(line: &str, start: usize, end: usize) -> String {
    let total = line.chars().count();
    if total == 0 {
        return String::new();
    }
    let lead = line.chars().take_while(|c| c.is_whitespace()).count();
    let trail = line.chars().rev().take_while(|c| c.is_whitespace()).count();
    let content_end = total.saturating_sub(trail).max(lead);
    let s = start.clamp(lead, content_end);
    let e = end.clamp(s, content_end);
    let mut win_start = s.saturating_sub(SNIPPET_BEFORE).max(lead);
    let mut win_end = e.saturating_add(SNIPPET_AFTER).min(content_end);
    if win_end.saturating_sub(win_start) > SNIPPET_MAX {
        win_start = s.saturating_sub(SNIPPET_BEFORE / 2).max(lead);
        win_end = (win_start + SNIPPET_MAX).min(content_end);
    }
    if win_end <= win_start {
        return String::new();
    }
    let mut out = String::new();
    if win_start > lead {
        out.push('…');
    }
    for c in line.chars().skip(win_start).take(win_end - win_start) {
        out.push(if c.is_whitespace() { ' ' } else { c });
    }
    if win_end < content_end {
        out.push('…');
    }
    // Collapse runs of spaces without touching the ellipses.
    let mut clean = String::with_capacity(out.len());
    let mut space = false;
    for c in out.chars() {
        if c == ' ' {
            if !space && !clean.is_empty() {
                clean.push(' ');
            }
            space = true;
        } else {
            clean.push(c);
            space = false;
        }
    }
    clean.trim_end().to_string()
}

struct ScanState {
    hits: usize,
}

fn scan_line(
    path: &Path,
    line_no: usize,
    line: &str,
    matcher: &Matcher,
    options: &SearchOptions,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) -> bool {
    let Some((start, end)) = matcher.find_chars(line) else {
        return true;
    };
    let snippet = make_snippet(line, start, end);
    let hit = ContentHit { path: path.to_path_buf(), line_no, snippet };
    if tx.unbounded_send(hit).is_err() {
        return false;
    }
    state.hits += 1;
    state.hits < options.max_hits
}

fn scan_text_lines<'a>(
    path: &Path,
    mut lines: impl Iterator<Item = &'a str>,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) {
    let mut line_no = 0usize;
    loop {
        if cancel.load(Ordering::Relaxed) || tx.is_closed() || state.hits >= options.max_hits {
            break;
        }
        let Some(line) = lines.next() else {
            break;
        };
        line_no += 1;
        if !scan_line(path, line_no, line, matcher, options, state, tx) {
            break;
        }
    }
}

/// Scans already-extracted document text with the same line/snippet/regex
/// rules as plain text files.
fn scan_extracted_text(
    path: &Path,
    text: &str,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) {
    scan_text_lines(path, text.lines(), matcher, options, cancel, state, tx);
}

fn scan_pdf(
    path: &Path,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > MAX_OFFICE_SIZE {
        return;
    }
    if cancel.load(Ordering::Relaxed) || tx.is_closed() {
        return;
    }
    let Ok(text) = crate::preview_client::extract_pdf_text(path, PDF_TEXT_MAX_BYTES) else {
        return;
    };
    scan_extracted_text(path, &text, matcher, options, cancel, state, tx);
}

fn scan_office(
    path: &Path,
    ext: &str,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > MAX_OFFICE_SIZE {
        return;
    }
    if cancel.load(Ordering::Relaxed) || tx.is_closed() {
        return;
    }
    let Ok((doc, _info)) = office::load(path, ext) else {
        return;
    };
    match doc {
        Doc::Text(text) => {
            scan_extracted_text(path, &text, matcher, options, cancel, state, tx);
        }
        Doc::Sheets(sheets) => {
            let mut lines: Vec<String> = Vec::new();
            for sheet in sheets {
                for row in sheet.rows {
                    let cells: Vec<String> = row.into_iter().filter(|c| !c.is_empty()).collect();
                    if !cells.is_empty() {
                        lines.push(cells.join("\t"));
                    }
                }
            }
            scan_text_lines(
                path,
                lines.iter().map(String::as_str),
                matcher,
                options,
                cancel,
                state,
                tx,
            );
        }
        Doc::Slides(slides) => {
            let mut lines: Vec<String> = Vec::new();
            for slide in slides {
                lines.extend(slide.lines().map(str::to_string));
            }
            scan_text_lines(
                path,
                lines.iter().map(String::as_str),
                matcher,
                options,
                cancel,
                state,
                tx,
            );
        }
    }
}

fn scan_text_file(
    path: &Path,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > MAX_TEXT_SIZE {
        return;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if BINARY_EXTS.contains(&ext.as_str()) {
        return;
    }
    let Ok(mut file) = File::open(path) else {
        return;
    };
    // Binary check: a NUL byte in the first 8 KiB.
    let mut probe = [0u8; BINARY_PROBE_BYTES];
    let mut filled = 0usize;
    while filled < probe.len() {
        match file.read(&mut probe[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return,
        }
    }
    if probe[..filled].contains(&0) {
        return;
    }
    if file.seek(SeekFrom::Start(0)).is_err() {
        return;
    }
    let mut reader = BufReader::new(file);
    let mut buf: Vec<u8> = Vec::new();
    let mut line_no = 0usize;
    loop {
        if cancel.load(Ordering::Relaxed) || tx.is_closed() || state.hits >= options.max_hits {
            break;
        }
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        if n == 0 {
            break;
        }
        line_no += 1;
        let text = String::from_utf8_lossy(&buf);
        let mut line = text.trim_end_matches(['\n', '\r']);
        if line_no == 1 {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if !scan_line(path, line_no, line, matcher, options, state, tx) {
            break;
        }
    }
}

fn scan_file(
    path: &Path,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    state: &mut ScanState,
    tx: &UnboundedSender<ContentHit>,
) {
    if cancel.load(Ordering::Relaxed) || tx.is_closed() || state.hits >= options.max_hits {
        return;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "pdf" {
        scan_pdf(path, matcher, options, cancel, state, tx);
    } else if office::EXTS.contains(&ext.as_str()) {
        scan_office(path, &ext, matcher, options, cancel, state, tx);
    } else {
        scan_text_file(path, matcher, options, cancel, state, tx);
    }
}

/// Searches `root` recursively, sending hits on `tx` until done, cancelled,
/// the receiver is gone, or `options.max_hits` is reached.
pub fn search_blocking(
    root: &Path,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    tx: &UnboundedSender<ContentHit>,
) {
    let mut state = ScanState { hits: 0 };
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || tx.is_closed() || state.hits >= options.max_hits {
            break;
        }
        let Ok(reader) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<std::fs::DirEntry> = reader.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if cancel.load(Ordering::Relaxed) || tx.is_closed() || state.hits >= options.max_hits {
                return;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if entry.file_name().to_str().is_some_and(|name| SKIP_DIRS.contains(&name)) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                scan_file(&path, matcher, options, cancel, &mut state, tx);
            }
        }
    }
}

/// Starts a background search and returns the streaming receiver. The caller
/// cancels it by setting `cancel` to `true` (or by dropping the receiver).
pub fn spawn(
    root: PathBuf,
    query: String,
    options: SearchOptions,
    cancel: Arc<AtomicBool>,
) -> Result<UnboundedReceiver<ContentHit>, String> {
    let matcher = Matcher::new(&query, options.regex)?;
    let (tx, rx) = futures::channel::mpsc::unbounded();
    std::thread::Builder::new()
        .name("folderfox-content-search".into())
        .spawn(move || {
            search_blocking(&root, &matcher, &options, &cancel, &tx);
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits_in(dir: &Path, query: &str, regex: bool) -> Vec<ContentHit> {
        let matcher = Matcher::new(query, regex).unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        search_blocking(dir, &matcher, &SearchOptions::default(), &cancel, &tx);
        drop(tx);
        let mut hits = Vec::new();
        while let Ok(hit) = rx.try_recv() {
            hits.push(hit);
        }
        hits
    }

    #[test]
    fn plain_text_match_reports_line_number_and_snippet() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "alpha\nbeta\n  find TODO here  \nlast\n").unwrap();
        let hits = hits_in(dir.path(), "todo", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, file);
        assert_eq!(hits[0].line_no, 3);
        assert_eq!(hits[0].snippet, "find TODO here");
    }

    #[test]
    fn binary_files_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        // A text extension with a NUL byte inside the probe window.
        std::fs::write(dir.path().join("nul.txt"), b"TODO\x00more TODO").unwrap();
        std::fs::write(dir.path().join("image.png"), b"TODO without a NUL in text").unwrap();
        assert!(hits_in(dir.path(), "TODO", false).is_empty());
    }

    #[test]
    fn cancellation_is_respected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
        let matcher = Matcher::new("needle", false).unwrap();
        let cancel = AtomicBool::new(true);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        search_blocking(dir.path(), &matcher, &SearchOptions::default(), &cancel, &tx);
        drop(tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn utf8_multibyte_snippet_is_safe() {
        let dir = tempfile::tempdir().unwrap();
        let line = format!(
            "{}ЦЕЛЬ{}",
            "Привет мир ".repeat(10),
            " и ещё немного текста ёжик 🦊".repeat(5)
        );
        let file = dir.path().join("utf8.txt");
        std::fs::write(&file, format!("{line}\n")).unwrap();
        let hits = hits_in(dir.path(), "цель", false);
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit.line_no, 1);
        assert!(hit.snippet.contains("ЦЕЛЬ"), "{}", hit.snippet);
        assert!(hit.snippet.starts_with('…'), "long prefix should be elided: {}", hit.snippet);
        assert!(hit.snippet.chars().count() <= SNIPPET_MAX + 2);

        // Regex captures spanning multibyte text stay valid UTF-8.
        let hits = hits_in(dir.path(), "цель.*ёжик", true);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("ЦЕЛЬ"), "{}", hits[0].snippet);
        assert!(hits[0].snippet.contains('ё'), "{}", hits[0].snippet);
    }

    #[test]
    fn regex_search_is_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("code.rs"), "fn main() {}\nlet todo = 42;\n").unwrap();
        let hits = hits_in(dir.path(), r"TODO\s*=\s*\d+", true);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line_no, 2);
        assert!(hits[0].snippet.contains("todo = 42"));
    }

    #[test]
    fn parses_text_prefix_and_quotes() {
        assert_eq!(parse_query("  text:TODO "), (true, "TODO".to_string()));
        assert_eq!(parse_query("text:\"hello world\""), (true, "hello world".to_string()));
        assert_eq!(parse_query("plain"), (false, "plain".to_string()));
    }

    #[test]
    fn skipped_directories_are_not_searched() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".git", "node_modules", "target"] {
            let sub = dir.path().join(name);
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("hidden.txt"), "needle here\n").unwrap();
        }
        let keep = dir.path().join("visible.txt");
        std::fs::write(&keep, "needle here\n").unwrap();
        let hits = hits_in(dir.path(), "needle", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, keep);
    }

    #[test]
    fn pdf_is_not_binary_and_extracted_text_matches() {
        assert!(!BINARY_EXTS.contains(&"pdf"));
        let dir = tempfile::tempdir().unwrap();
        // A NUL-free .pdf is no longer rejected by the binary filter.
        let plain = dir.path().join("raw.pdf");
        std::fs::write(&plain, "hello pdf needle\n").unwrap();
        let matcher = Matcher::new("needle", false).unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        let mut state = ScanState { hits: 0 };
        scan_text_file(&plain, &matcher, &SearchOptions::default(), &cancel, &mut state, &tx);
        drop(tx);
        let mut raw_hits = Vec::new();
        while let Ok(hit) = rx.try_recv() {
            raw_hits.push(hit);
        }
        assert_eq!(raw_hits.len(), 1);
        assert_eq!(raw_hits[0].path, plain);
        assert_eq!(raw_hits[0].line_no, 1);

        // Extracted PDF text reuses the same line/snippet logic as Office.
        let pdf = dir.path().join("doc.pdf");
        let extracted = "First page line\n  find PDF NEEDLE here  \nLast line\n";
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        let mut state = ScanState { hits: 0 };
        scan_extracted_text(
            &pdf,
            extracted,
            &matcher,
            &SearchOptions::default(),
            &cancel,
            &mut state,
            &tx,
        );
        drop(tx);
        let mut found = Vec::new();
        while let Ok(hit) = rx.try_recv() {
            found.push(hit);
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, pdf);
        assert_eq!(found[0].line_no, 2);
        assert_eq!(found[0].snippet, "find PDF NEEDLE here");
    }

    #[test]
    fn searches_docx_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.docx");
        let xml = r#"<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:p><w:r><w:t>find SECRET inside</w:t></w:r></w:p></w:body></w:document>"#;
        let entries: Vec<(&str, &[u8])> = vec![("word/document.xml", xml.as_bytes())];
        folderfox_archive::zip_arc::write_memory_entries(&path, &entries).unwrap();
        let hits = hits_in(dir.path(), "secret", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line_no, 2);
        assert!(hits[0].snippet.contains("SECRET"), "{}", hits[0].snippet);
    }
}
