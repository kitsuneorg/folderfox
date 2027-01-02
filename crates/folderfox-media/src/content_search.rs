//! Fast exact/regex content search across plain text and Office documents.
//!
//! A background thread walks the tree and feeds a bounded queue consumed by a
//! small scoped worker pool, streaming hits over an unbounded futures channel.
//! A shared `AtomicBool` cancels it at any line, and closing the receiver stops
//! it as well.

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use regex::{Regex, RegexBuilder};
use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use crate::viewers::office::{self, Doc};

/// Largest plain text file scanned (bytes).
pub const MAX_TEXT_SIZE: u64 = 16 * 1024 * 1024;
/// Largest Office document scanned (bytes).
pub const MAX_OFFICE_SIZE: u64 = 32 * 1024 * 1024;
/// Largest PDF scanned (bytes), checked before extraction.
pub const MAX_PDF_SIZE: u64 = 32 * 1024 * 1024;
/// Most hits streamed for one query.
pub const MAX_HITS: usize = 2_000;
/// Bytes checked for NUL when telling text from binary.
const BINARY_PROBE_BYTES: usize = 8 * 1024;
/// Bytes read from a plain text file at a time.
const READ_CHUNK: usize = 64 * 1024;
/// Largest read buffer a worker keeps between files.
const KEEP_BUFFER: usize = 1024 * 1024;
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

/// Configurable file-size and extracted-text limits for content search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentSearchLimits {
    /// Largest plain text file scanned (bytes).
    pub max_text_bytes: u64,
    /// Largest Office document scanned (bytes).
    pub max_office_bytes: u64,
    /// Largest PDF scanned (bytes), checked before extraction.
    pub max_pdf_bytes: u64,
    /// Largest extracted PDF text scanned (bytes).
    pub pdf_text_max_bytes: usize,
}

impl Default for ContentSearchLimits {
    fn default() -> Self {
        Self {
            max_text_bytes: MAX_TEXT_SIZE,
            max_office_bytes: MAX_OFFICE_SIZE,
            max_pdf_bytes: MAX_PDF_SIZE,
            pdf_text_max_bytes: PDF_TEXT_MAX_BYTES,
        }
    }
}

/// Summary of one completed content search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchSummary {
    /// PDF documents whose extracted text hit `pdf_text_max_bytes`.
    pub truncated_files: usize,
    /// Files skipped because they exceeded the configured size limits.
    pub skipped_large: usize,
}

/// Options of one content search.
#[derive(Clone, Copy, Debug)]
pub struct SearchOptions {
    /// Treat the query as a case-insensitive regular expression.
    pub regex: bool,
    /// Stop after this many hits across all files.
    pub max_hits: usize,
    /// Stop scanning one file after this many hits.
    pub max_hits_per_file: usize,
    /// File-size and extracted-text limits.
    pub limits: ContentSearchLimits,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            regex: false,
            max_hits: MAX_HITS,
            max_hits_per_file: 1,
            limits: ContentSearchLimits::default(),
        }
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
    Plain {
        needle_lower: String,
        needle_chars: usize,
        needle_ascii: bool,
        compiled: std::sync::OnceLock<Option<Regex>>,
    },
    Regex(Regex),
}

/// Compiled query: a plain case-insensitive substring (fast path) or a regex.
pub struct Matcher {
    kind: Kind,
    /// Byte-level test for a plain query that rules out a whole block of text
    /// without splitting it into lines. `None` when every line has to be read.
    prefilter: Option<regex::bytes::Regex>,
}

/// Lowercases to two chars (`i` + U+0307), which regex case folding does not know.
const DOTTED_CAPITAL_I: &[u8] = "\u{130}".as_bytes();

fn build_prefilter(needle_lower: &str) -> Option<regex::bytes::Regex> {
    // Invalid bytes only turn into U+FFFD after decoding, so raw bytes cannot
    // answer for a query that contains it.
    if needle_lower.is_empty() || needle_lower.contains('\u{fffd}') {
        return None;
    }
    if !needle_lower.chars().all(regex_folds) {
        return None;
    }
    // ASCII queries use ASCII folding, like the line matcher.
    regex::bytes::RegexBuilder::new(&regex::escape(needle_lower))
        .unicode(!needle_lower.is_ascii())
        .case_insensitive(true)
        .build()
        .ok()
}

/// Whether regex case folding knows the capital of `ch`. The standard library
/// follows a newer Unicode than `regex`, so it lowercases a few letters that
/// regex folding would miss.
fn regex_folds(ch: char) -> bool {
    let mut upper = ch.to_uppercase();
    let (Some(capital), None) = (upper.next(), upper.next()) else {
        return true;
    };
    if capital.is_ascii() || !capital.to_lowercase().eq(std::iter::once(ch)) {
        return true;
    }
    RegexBuilder::new(&regex::escape(ch.encode_utf8(&mut [0; 4])))
        .case_insensitive(true)
        .build()
        .is_ok_and(|re| re.is_match(capital.encode_utf8(&mut [0; 4])))
}

impl Matcher {
    pub fn new(query: &str, regex: bool) -> Result<Self, String> {
        if regex {
            let re = RegexBuilder::new(query)
                .case_insensitive(true)
                .build()
                .map_err(|e| e.to_string())?;
            Ok(Self { kind: Kind::Regex(re), prefilter: None })
        } else {
            let needle_lower = query.to_lowercase();
            let needle_chars = needle_lower.chars().count();
            let needle_ascii = needle_lower.is_ascii();
            let prefilter = build_prefilter(&needle_lower);
            Ok(Self {
                prefilter,
                kind: Kind::Plain {
                    needle_lower,
                    needle_chars,
                    needle_ascii,
                    compiled: std::sync::OnceLock::new(),
                },
            })
        }
    }

    /// `false` only when no line of `block` can match.
    fn may_match(&self, block: &[u8]) -> bool {
        let Some(prefilter) = &self.prefilter else {
            return true;
        };
        if prefilter.is_match(block) {
            return true;
        }
        let Kind::Plain { needle_lower, needle_ascii: false, .. } = &self.kind else {
            return false;
        };
        needle_lower.contains(['i', '\u{307}'])
            && memchr::memmem::find(block, DOTTED_CAPITAL_I).is_some()
    }

    /// Finds the first match in `line`, as a char range `(start, end)`.
    fn find_chars(&self, line: &str) -> Option<(usize, usize)> {
        match &self.kind {
            Kind::Plain { needle_lower, needle_chars, needle_ascii, compiled } => {
                if needle_lower.is_empty() {
                    return None;
                }
                if *needle_ascii {
                    // ASCII bytes never appear inside multibyte UTF-8 sequences, so a
                    // bytewise scan is safe and avoids allocating a lowercased line.
                    let hay = line.as_bytes();
                    let needle = needle_lower.as_bytes();
                    if needle.len() > hay.len() {
                        return None;
                    }
                    // Compile only when a single scan can amortize the setup cost.
                    // Probe the prefix first so early hits never pay for compilation.
                    let positions = hay.len() - needle.len() + 1;
                    let mut windows = hay.windows(needle.len());
                    let matches = |w: &[u8]| w.eq_ignore_ascii_case(needle);
                    let byte_start = if positions < 131_072 && needle.len() == 1 {
                        hay.iter().position(|b| b.eq_ignore_ascii_case(&needle[0]))?
                    } else if needle.len() > 1024 || positions < 131_072.max(needle.len() * 512) {
                        windows.position(matches)?
                    } else if let Some(hit) = windows.by_ref().take(64).position(matches) {
                        hit
                    } else {
                        let re = compiled.get_or_init(|| {
                            // Unicode folding would also match 'ſ' for ASCII 's'.
                            RegexBuilder::new(&regex::escape(needle_lower))
                                .unicode(false)
                                .case_insensitive(true)
                                .build()
                                .ok()
                        });
                        match re {
                            Some(re) => re.find(line)?.start(),
                            None => 64 + windows.position(matches)?,
                        }
                    };
                    let start = line[..byte_start].chars().count();
                    Some((start, start + *needle_chars))
                } else {
                    let lowered = line.to_lowercase();
                    let byte = lowered.find(needle_lower.as_str())?;
                    if line.chars().count() == lowered.chars().count() {
                        let start = lowered[..byte].chars().count();
                        Some((start, start + *needle_chars))
                    } else {
                        // Case folding changed char length (e.g. 'İ' -> "i\u{307}").
                        // Map back to original char indices by folding one char at a time.
                        let mut acc = 0usize;
                        let mut start_char = None;
                        let mut end_char = None;
                        let match_end = byte + needle_lower.len();
                        for (ci, ch) in line.chars().enumerate() {
                            let next = acc + ch.to_lowercase().map(char::len_utf8).sum::<usize>();
                            if start_char.is_none() && next > byte {
                                start_char = Some(ci);
                            }
                            if start_char.is_some() && next >= match_end {
                                end_char = Some(ci + 1);
                                break;
                            }
                            acc = next;
                        }
                        Some((start_char?, end_char.unwrap_or_else(|| line.chars().count())))
                    }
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
    /// Hits emitted for the file currently being scanned.
    hits: usize,
    /// Read buffer a worker reuses from file to file.
    buf: Vec<u8>,
}

struct QueueState {
    files: VecDeque<PathBuf>,
    closed: bool,
}

/// Bounded producer/consumer queue with cancellation that also wakes a
/// blocked producer, so early worker exit can never deadlock the walker.
struct FileQueue {
    capacity: usize,
    state: Mutex<QueueState>,
    not_empty: Condvar,
    not_full: Condvar,
    stop: AtomicBool,
}

impl FileQueue {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(QueueState { files: VecDeque::new(), closed: false }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn stop(&self) {
        // Hold the mutex across store + notify so no waiter can miss the flag.
        let _state = self.lock();
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }

    fn push(&self, path: PathBuf) -> bool {
        let mut state = self.lock();
        while state.files.len() >= self.capacity
            && !state.closed
            && !self.stop.load(Ordering::Acquire)
        {
            state = self.not_full.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.closed || self.stop.load(Ordering::Acquire) {
            return false;
        }
        state.files.push_back(path);
        self.not_empty.notify_one();
        true
    }

    fn pop(&self) -> Option<PathBuf> {
        let mut state = self.lock();
        loop {
            if self.stop.load(Ordering::Acquire) {
                return None;
            }
            if let Some(path) = state.files.pop_front() {
                self.not_full.notify_one();
                return Some(path);
            }
            if state.closed {
                return None;
            }
            state = self.not_empty.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        self.not_empty.notify_all();
    }
}

struct SearchShared<'a> {
    matcher: &'a Matcher,
    options: &'a SearchOptions,
    cancel: &'a AtomicBool,
    tx: &'a UnboundedSender<ContentHit>,
    total_hits: AtomicUsize,
    truncated_files: AtomicUsize,
    skipped_large: AtomicUsize,
    queue: FileQueue,
    /// Serializes heavy external/document decoders (`scan_pdf`, `scan_office`) to
    /// one search worker, so the remaining workers keep scanning plain text and
    /// interactive preview never has several search threads queued on `META`.
    worker_gate: Mutex<()>,
}

impl<'a> SearchShared<'a> {
    fn new(
        matcher: &'a Matcher,
        options: &'a SearchOptions,
        cancel: &'a AtomicBool,
        tx: &'a UnboundedSender<ContentHit>,
        queue_capacity: usize,
    ) -> Self {
        Self {
            matcher,
            options,
            cancel,
            tx,
            total_hits: AtomicUsize::new(0),
            truncated_files: AtomicUsize::new(0),
            skipped_large: AtomicUsize::new(0),
            queue: FileQueue::new(queue_capacity),
            worker_gate: Mutex::new(()),
        }
    }

    fn request_stop(&self) {
        self.queue.stop();
    }

    fn is_stopped(&self) -> bool {
        self.queue.is_stopped()
            || self.cancel.load(Ordering::Relaxed)
            || self.tx.is_closed()
            || self.total_hits.load(Ordering::Relaxed) >= self.options.max_hits
    }

    /// Checks cancellation and propagates it to every queue waiter.
    fn should_stop(&self) -> bool {
        let stopped = self.is_stopped();
        if stopped && !self.queue.is_stopped() {
            self.request_stop();
        }
        stopped
    }

    /// Reserves one global hit slot without ever exceeding `max_hits`.
    fn reserve_hit(&self) -> bool {
        let max = self.options.max_hits;
        self.total_hits
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                (current < max).then_some(current + 1)
            })
            .is_ok()
    }
}

fn scan_line(
    path: &Path,
    line_no: usize,
    line: &str,
    shared: &SearchShared<'_>,
    state: &mut ScanState,
) -> bool {
    if state.hits >= shared.options.max_hits_per_file {
        return false;
    }
    let Some((start, end)) = shared.matcher.find_chars(line) else {
        return true;
    };
    if !shared.reserve_hit() {
        shared.request_stop();
        return false;
    }
    let snippet = make_snippet(line, start, end);
    let hit = ContentHit { path: path.to_path_buf(), line_no, snippet };
    if shared.tx.unbounded_send(hit).is_err() {
        shared.request_stop();
        return false;
    }
    state.hits += 1;
    let stopped = shared.should_stop();
    state.hits < shared.options.max_hits_per_file && !stopped
}

fn scan_text_lines<'a>(
    path: &Path,
    mut lines: impl Iterator<Item = &'a str>,
    shared: &SearchShared<'_>,
    state: &mut ScanState,
) {
    let mut line_no = 0usize;
    loop {
        if state.hits >= shared.options.max_hits_per_file || shared.should_stop() {
            break;
        }
        let Some(line) = lines.next() else {
            break;
        };
        line_no += 1;
        if !scan_line(path, line_no, line, shared, state) {
            break;
        }
    }
}

/// Scans already-extracted document text with the same line/snippet/regex
/// rules as plain text files.
fn scan_extracted_text(
    path: &Path,
    text: &str,
    shared: &SearchShared<'_>,
    state: &mut ScanState,
) {
    if shared.matcher.may_match(text.as_bytes()) {
        scan_text_lines(path, text.lines(), shared, state);
    }
}

fn scan_pdf(path: &Path, shared: &SearchShared<'_>, state: &mut ScanState) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > shared.options.limits.max_pdf_bytes {
        shared.skipped_large.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if shared.should_stop() {
        return;
    }
    let extracted = {
        let _gate = shared.worker_gate.lock().unwrap_or_else(|e| e.into_inner());
        if shared.should_stop() {
            return;
        }
        crate::preview_client::extract_pdf_text_cancellable(
            path,
            shared.options.limits.pdf_text_max_bytes,
            shared.cancel,
        )
    };
    let Ok(extracted) = extracted else {
        return;
    };
    if extracted.truncated {
        shared.truncated_files.fetch_add(1, Ordering::Relaxed);
    }
    scan_extracted_text(path, &extracted.text, shared, state);
}

fn scan_office(path: &Path, ext: &str, shared: &SearchShared<'_>, state: &mut ScanState) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > shared.options.limits.max_office_bytes {
        shared.skipped_large.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if shared.should_stop() {
        return;
    }
    let loaded = if matches!(ext, "xlsx" | "xlsm" | "xls" | "ods") {
        // Spreadsheets delegate to `preview_client`, so gate them to one search
        // worker at a time; in-process docx/pptx/odt keep running in parallel.
        let _gate = shared.worker_gate.lock().unwrap_or_else(|e| e.into_inner());
        if shared.should_stop() {
            return;
        }
        office::load(path, ext)
    } else {
        office::load(path, ext)
    };
    let Ok((doc, _info)) = loaded else {
        return;
    };
    match doc {
        Doc::Text(text) => {
            scan_extracted_text(path, &text, shared, state);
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
            scan_text_lines(path, lines.iter().map(String::as_str), shared, state);
        }
        Doc::Slides(slides) => {
            let mut lines: Vec<String> = Vec::new();
            for slide in slides {
                lines.extend(slide.lines().map(str::to_string));
            }
            scan_text_lines(path, lines.iter().map(String::as_str), shared, state);
        }
    }
}

/// Appends up to `want` more bytes of `file` to `buf`, returning how many
/// arrived; fewer than `want` means the end of the file.
fn read_more(file: &mut File, buf: &mut Vec<u8>, want: usize) -> std::io::Result<usize> {
    file.take(want as u64).read_to_end(buf)
}

/// Scans whole lines of `block`, the first of which is line `first_line`.
/// Returns `false` once this file needs no more reading.
fn scan_block(
    path: &Path,
    block: &[u8],
    first_line: usize,
    shared: &SearchShared<'_>,
    state: &mut ScanState,
) -> bool {
    let mut line_no = first_line;
    for raw in block.split_inclusive(|&b| b == b'\n') {
        if state.hits >= shared.options.max_hits_per_file || shared.should_stop() {
            return false;
        }
        let text = String::from_utf8_lossy(raw);
        let mut line = text.trim_end_matches(['\n', '\r']);
        if line_no == 1 {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if !scan_line(path, line_no, line, shared, state) {
            return false;
        }
        line_no += 1;
    }
    true
}

fn scan_text_file(path: &Path, shared: &SearchShared<'_>, state: &mut ScanState) {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if BINARY_EXTS.contains(&ext.as_str()) {
        return;
    }
    let Ok(mut file) = File::open(path) else {
        return;
    };
    // Size from the open handle: asking by path opens the file a second time
    // on Windows.
    let Ok(meta) = file.metadata() else {
        return;
    };
    if meta.len() > shared.options.limits.max_text_bytes {
        shared.skipped_large.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut buf = std::mem::take(&mut state.buf);
    buf.clear();
    scan_open_file(path, &mut file, &mut buf, shared, state);
    buf.clear();
    buf.shrink_to(KEEP_BUFFER);
    state.buf = buf;
}

/// Reads `file` in blocks and scans the whole lines of each one; the unfinished
/// last line is carried over to the next block.
fn scan_open_file(
    path: &Path,
    file: &mut File,
    buf: &mut Vec<u8>,
    shared: &SearchShared<'_>,
    state: &mut ScanState,
) {
    let Ok(read) = read_more(file, buf, READ_CHUNK) else {
        return;
    };
    let mut end_of_file = read < READ_CHUNK;
    // Binary check: a NUL byte in the first 8 KiB.
    if buf[..buf.len().min(BINARY_PROBE_BYTES)].contains(&0) {
        return;
    }
    let mut line_no = 1usize;
    // Bytes at the front of `buf` already known to hold no line break.
    let mut searched = 0usize;
    loop {
        if state.hits >= shared.options.max_hits_per_file || shared.should_stop() {
            return;
        }
        let complete = if end_of_file {
            buf.len()
        } else {
            memchr::memrchr(b'\n', &buf[searched..]).map_or(0, |at| searched + at + 1)
        };
        if complete > 0 {
            let block = &buf[..complete];
            if shared.matcher.may_match(block)
                && !scan_block(path, block, line_no, shared, state)
            {
                return;
            }
            if !end_of_file {
                line_no += memchr::memchr_iter(b'\n', block).count();
            }
            buf.drain(..complete);
        }
        if end_of_file {
            return;
        }
        searched = buf.len();
        let Ok(read) = read_more(file, buf, READ_CHUNK) else {
            return;
        };
        end_of_file = read < READ_CHUNK;
    }
}

fn scan_file(path: &Path, shared: &SearchShared<'_>, state: &mut ScanState) {
    if state.hits >= shared.options.max_hits_per_file || shared.should_stop() {
        return;
    }
    // Skip Windows Cloud Files placeholders BEFORE dispatching to PDF/Office/text
    // decoders so content search never triggers unwanted OneDrive hydration.
    #[cfg(windows)]
    if folderfox_win::syncroots::is_placeholder_path(path) {
        return;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "pdf" {
        scan_pdf(path, shared, state);
    } else if office::EXTS.contains(&ext.as_str()) {
        scan_office(path, &ext, shared, state);
    } else {
        scan_text_file(path, shared, state);
    }
}

struct StopOnUnwind<'a>(&'a FileQueue);

impl Drop for StopOnUnwind<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.stop();
        }
    }
}

/// Searches `root` recursively, sending hits on `tx` until done, cancelled,
/// the receiver is gone, or `options.max_hits` is reached.
#[cfg(test)]
pub fn search_blocking(
    root: &Path,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    tx: &UnboundedSender<ContentHit>,
) {
    let _ = search_blocking_with_summary(root, matcher, options, cancel, tx);
}

/// Like [`search_blocking`], returning how many PDFs were truncated at
/// `PDF_TEXT_MAX_BYTES`.
pub fn search_blocking_with_summary(
    root: &Path,
    matcher: &Matcher,
    options: &SearchOptions,
    cancel: &AtomicBool,
    tx: &UnboundedSender<ContentHit>,
) -> SearchSummary {
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 6));
    let shared = SearchShared::new(matcher, options, cancel, tx, workers * 64);
    let mut span = crate::perf::span("search.content");
    let mut files = 0u64;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let _ = scope.spawn(|| {
                let _stop_on_unwind = StopOnUnwind(&shared.queue);
                let mut state = ScanState { hits: 0, buf: Vec::new() };
                while let Some(path) = shared.queue.pop() {
                    if shared.should_stop() {
                        break;
                    }
                    state.hits = 0;
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        scan_file(&path, &shared, &mut state);
                    }));
                }
                shared.should_stop();
            });
        }

        // Producer: recursive directory walk on the current thread.
        let mut stack = vec![root.to_path_buf()];
        'walk: while let Some(dir) = stack.pop() {
            if shared.should_stop() {
                break;
            }
            let Ok(reader) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<std::fs::DirEntry> = reader.flatten().collect();
            entries.sort_by_cached_key(|e| e.file_name());
            for entry in entries {
                if shared.should_stop() {
                    break 'walk;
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
                    if !shared.queue.push(path) {
                        break 'walk;
                    }
                    files += 1;
                }
            }
        }
        shared.queue.close();
    });
    // Items: files handed to the workers.
    span.items(files);
    if cancel.load(Ordering::Relaxed) {
        span.outcome("cancelled");
    }
    drop(span);
    SearchSummary {
        truncated_files: shared.truncated_files.load(Ordering::Relaxed),
        skipped_large: shared.skipped_large.load(Ordering::Relaxed),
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
            let summary = search_blocking_with_summary(&root, &matcher, &options, &cancel, &tx);
            if summary.truncated_files > 0 {
                eprintln!(
                    "folderfox: content search truncated {} PDF file(s) at {} bytes",
                    summary.truncated_files, options.limits.pdf_text_max_bytes
                );
            }
            if summary.skipped_large > 0 {
                eprintln!(
                    "folderfox: content search skipped {} oversized file(s)",
                    summary.skipped_large
                );
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits_in_with(
        dir: &Path,
        query: &str,
        regex: bool,
        options: SearchOptions,
    ) -> Vec<ContentHit> {
        let matcher = Matcher::new(query, regex).unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        search_blocking(dir, &matcher, &options, &cancel, &tx);
        drop(tx);
        let mut hits = Vec::new();
        while let Ok(hit) = rx.try_recv() {
            hits.push(hit);
        }
        hits
    }

    fn hits_in(dir: &Path, query: &str, regex: bool) -> Vec<ContentHit> {
        hits_in_with(dir, query, regex, SearchOptions::default())
    }

    #[test]
    fn search_summary_reports_no_truncated_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "needle in plain text\n").unwrap();
        let matcher = Matcher::new("needle", false).unwrap();
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        let summary = search_blocking_with_summary(
            dir.path(),
            &matcher,
            &SearchOptions::default(),
            &cancel,
            &tx,
        );
        assert_eq!(summary, SearchSummary::default());
        assert_eq!(summary.truncated_files, 0);
        assert_eq!(summary.skipped_large, 0);
    }

    #[test]
    fn configurable_limits_skip_and_count_large_files() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.txt");
        let large = dir.path().join("large.txt");
        let pdf = dir.path().join("big.pdf");
        std::fs::write(&small, "needle\n").unwrap();
        std::fs::write(&large, "needle ".repeat(30)).unwrap();
        std::fs::write(&pdf, vec![b'x'; 200]).unwrap();

        let limits = ContentSearchLimits {
            max_text_bytes: 50,
            max_pdf_bytes: 100,
            max_office_bytes: 50,
            pdf_text_max_bytes: 1024,
        };
        let options = SearchOptions { limits, ..Default::default() };
        let matcher = Matcher::new("needle", false).unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        let summary = search_blocking_with_summary(dir.path(), &matcher, &options, &cancel, &tx);
        drop(tx);

        let mut hits = Vec::new();
        while let Ok(hit) = rx.try_recv() {
            hits.push(hit);
        }
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, small);
        assert_eq!(summary.skipped_large, 2);
        assert_eq!(summary.truncated_files, 0);
    }

    #[test]
    fn default_limits_match_legacy_constants() {
        let limits = ContentSearchLimits::default();
        assert_eq!(limits.max_text_bytes, MAX_TEXT_SIZE);
        assert_eq!(limits.max_office_bytes, MAX_OFFICE_SIZE);
        assert_eq!(limits.max_pdf_bytes, MAX_PDF_SIZE);
        assert_eq!(limits.pdf_text_max_bytes, PDF_TEXT_MAX_BYTES);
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

    /// Lines that straddle read blocks, and lines in blocks that were skipped
    /// without being split, still count.
    #[test]
    fn hits_past_the_first_block_keep_their_line_number() {
        let dir = tempfile::tempdir().unwrap();
        for (name, filler) in [("short.txt", 40), ("long.txt", 3 * READ_CHUNK)] {
            let mut text = String::new();
            let mut lines = 0;
            while text.len() < 5 * READ_CHUNK {
                text.push_str(&"x".repeat(filler));
                text.push_str("\r\n");
                lines += 1;
            }
            text.push_str("Ёж и NEEDLE");
            std::fs::write(dir.path().join(name), &text).unwrap();
            for query in ["needle", "ёж"] {
                let hits = hits_in(dir.path(), query, false);
                let hit = hits.iter().find(|h| h.path.ends_with(name)).unwrap();
                assert_eq!(hit.line_no, lines + 1, "{name} {query}");
                assert_eq!(hit.snippet, "Ёж и NEEDLE");
            }
        }
    }

    /// The block test must accept every char the line matcher accepts.
    #[test]
    fn prefilter_accepts_what_lowercasing_matches() {
        for ch in (0x80..=0x10_FFFF).filter_map(char::from_u32) {
            let lowered = ch.to_lowercase().to_string();
            if lowered == ch.to_string() {
                continue;
            }
            for query in [lowered.clone(), format!("ё{lowered}")] {
                let matcher = Matcher::new(&query, false).unwrap();
                let line = if query == lowered { ch.to_string() } else { format!("Ё{ch}") };
                if matcher.find_chars(&line).is_some() {
                    assert!(matcher.may_match(line.as_bytes()), "{ch:?}");
                }
            }
        }
        // A query that only matches part of the two chars `İ` lowercases to.
        let matcher = Matcher::new("жi", false).unwrap();
        assert!(matcher.find_chars("Жİ").is_some());
        assert!(matcher.may_match("Жİ".as_bytes()));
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
        let options = SearchOptions::default();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let cancel = AtomicBool::new(false);
        {
            let shared = SearchShared::new(&matcher, &options, &cancel, &tx, 16);
            let mut state = ScanState { hits: 0, buf: Vec::new() };
            scan_text_file(&plain, &shared, &mut state);
        }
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
        {
            let shared = SearchShared::new(&matcher, &options, &cancel, &tx, 16);
            let mut state = ScanState { hits: 0, buf: Vec::new() };
            scan_extracted_text(&pdf, extracted, &shared, &mut state);
        }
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

    #[test]
    fn noisy_file_hits_are_capped_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let noisy = dir.path().join("00_noisy.log");
        let mut body = String::new();
        for i in 0..3_000 {
            body.push_str(&format!("line {i} needle noisy entry\n"));
        }
        std::fs::write(&noisy, body).unwrap();
        let sibling_a = dir.path().join("sibling_a.txt");
        let sibling_b = dir.path().join("sibling_b.txt");
        std::fs::write(&sibling_a, "needle in sibling a\n").unwrap();
        std::fs::write(&sibling_b, "needle in sibling b\n").unwrap();

        let options = SearchOptions { max_hits: 10, ..Default::default() };
        let hits = hits_in_with(dir.path(), "needle", false, options);
        let mut paths: Vec<PathBuf> = hits.iter().map(|hit| hit.path.clone()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), 3, "all matching files should be reported: {paths:?}");
        assert_eq!(hits.iter().filter(|hit| hit.path == noisy).count(), 1);
        assert_eq!(hits.len(), 3);
    }

    #[test]
    fn parallel_search_finds_all_files_and_respects_max_hits() {
        let dir = tempfile::tempdir().unwrap();
        let mut expected = Vec::new();
        for sub in 0..6 {
            let subdir = dir.path().join(format!("dir{sub}"));
            std::fs::create_dir_all(&subdir).unwrap();
            for file in 0..6 {
                let path = subdir.join(format!("file{file}.txt"));
                std::fs::write(&path, format!("needle in {sub}-{file}\n")).unwrap();
                expected.push(path);
            }
        }
        assert!(expected.len() >= 30);

        let all_options = SearchOptions { max_hits: 100, ..Default::default() };
        let all_hits = hits_in_with(dir.path(), "needle", false, all_options);
        let found: std::collections::HashSet<PathBuf> =
            all_hits.iter().map(|hit| hit.path.clone()).collect();
        let want: std::collections::HashSet<PathBuf> = expected.into_iter().collect();
        assert_eq!(all_hits.len(), want.len());
        assert_eq!(found, want);

        let capped_options = SearchOptions { max_hits: 10, ..Default::default() };
        let capped_hits = hits_in_with(dir.path(), "needle", false, capped_options);
        assert_eq!(capped_hits.len(), 10);
        let capped_paths: std::collections::HashSet<PathBuf> =
            capped_hits.iter().map(|hit| hit.path.clone()).collect();
        assert_eq!(capped_paths.len(), 10, "per-file cap keeps one hit per file");
    }

    #[test]
    fn ascii_literal_matches_byte_scan() {
        let oversized = "a".repeat(1025);
        for query in ["", "s", "k", "K", "aAa", "Exception", r".*+[x]?$^(){}|\", "\0\n", &oversized]
        {
            let matcher = Matcher::new(query, false).unwrap();
            let lower = query.to_lowercase();
            let needle = lower.as_bytes();
            for line in [
                "",
                "ſK",
                "🦊ſK Sk",
                "aaaaA",
                "EXCEPTION exception",
                "не найдено",
                &format!("🦊字{}!", lower.to_ascii_uppercase()),
                &format!("ſK{}🦊字{}!", "x".repeat(128), lower.to_ascii_uppercase()),
            ] {
                let expected = if needle.is_empty() {
                    None
                } else {
                    line.as_bytes()
                        .windows(needle.len())
                        .position(|w| w.eq_ignore_ascii_case(needle))
                        .map(|byte| {
                            let start = line[..byte].chars().count();
                            (start, start + needle.len())
                        })
                };
                assert_eq!(matcher.find_chars(line), expected, "{query:?} in {line:?}");
            }
        }
        assert_eq!(Matcher::new("мир", false).unwrap().find_chars("🦊МИР"), Some((1, 4)));
        assert_eq!(Matcher::new("s", true).unwrap().find_chars("ſ"), Some((0, 1)));
    }

    fn check_scan(matcher: &Matcher, query: &str, line: &str) {
        let lower = query.to_lowercase();
        assert!(lower.is_ascii());
        let expected = line
            .as_bytes()
            .windows(lower.len())
            .position(|w| w.eq_ignore_ascii_case(lower.as_bytes()))
            .map(|byte| {
                let start = line[..byte].chars().count();
                (start, start + lower.len())
            });
        assert_eq!(matcher.find_chars(line), expected, "{query:?} in {line:?}");
    }

    #[test]
    fn ascii_random_differential() {
        let mut seed = 0x5eed_f00d_u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for len in (1..=64).chain([1023, 1024, 1025]) {
            let query: String = (0..len).map(|_| (next() % 128) as u8 as char).collect();
            let matcher = Matcher::new(&query, false).unwrap();
            for n in [127, 128, 129, 131071, 131072, 131073, 256, 4096] {
                let mut line = String::new();
                while line.len() < n {
                    let c = match next() % 3 {
                        0 => char::from_u32(next() % 0x110000).unwrap_or('ſ'),
                        1 => (next() % 128) as u8 as char,
                        _ => '!',
                    };
                    line.push(if line.len() + c.len_utf8() <= n { c } else { '?' });
                }
                check_scan(&matcher, &query, &line);
                line.push_str(&query.to_ascii_uppercase());
                check_scan(&matcher, &query, &line);
                line.push_str(&query);
                check_scan(&matcher, &query, &line);
            }
        }
    }

    #[test]
    fn ascii_compile_boundaries() {
        for len in [1, 128, 1023, 1024, 1025] {
            let query = "s".repeat(len);
            let matcher = Matcher::new(&query, false).unwrap();
            let Kind::Plain { compiled, .. } = &matcher.kind else { unreachable!() };
            let budget = 131072.max(len * 512);
            let line = "x".repeat(budget + len - 2);
            check_scan(&matcher, &query, &line);
            assert!(compiled.get().is_none());
            check_scan(&matcher, &query, &format!("{line}ſ"));
            assert_eq!(compiled.get().is_some_and(Option::is_some), len <= 1024);
            check_scan(&matcher, &query, &format!("{line}ſ{}", query.to_ascii_uppercase()));
        }
    }

    #[test]
    fn ascii_concurrent_first_search() {
        let query = r"sK.[a]+?\";
        let matcher = Matcher::new(query, false).unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for id in 0..8 {
                let mut line = "ſK🦊".repeat(16384 + id);
                if id % 2 == 0 {
                    line.push_str(&query.to_ascii_uppercase());
                }
                let (matcher, barrier) = (&matcher, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..8 {
                        check_scan(matcher, query, &line);
                    }
                });
            }
        });
    }

    #[test]
    fn ascii_fast_path_and_utf8_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mixed.txt");
        std::fs::write(
            &file,
            "first TODO line\nsecond ToDo line\nтретий todo мир\n🦊 emoji ToDo end\nno match\n",
        )
        .unwrap();
        let options =
            SearchOptions { max_hits: 100, max_hits_per_file: 10, ..Default::default() };
        let hits = hits_in_with(dir.path(), "todo", false, options);
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].line_no, 1);
        assert_eq!(hits[1].line_no, 2);
        assert_eq!(hits[2].line_no, 3);
        assert_eq!(hits[3].line_no, 4);
        assert!(hits[0].snippet.contains("TODO"));
        assert!(hits[1].snippet.contains("ToDo"));
        assert!(hits[2].snippet.contains("todo"));
        assert!(hits[3].snippet.contains("ToDo"));
        assert!(hits[3].snippet.contains('🦊'));

        // Non-ASCII needle keeps the Unicode-safe lowercase path.
        let ru = dir.path().join("ru.txt");
        std::fs::write(&ru, "  ПРИВЕТ 🦊 мир  \n").unwrap();
        let ru_hits = hits_in(dir.path(), "привет", false);
        assert_eq!(ru_hits.len(), 1);
        assert_eq!(ru_hits[0].path, ru);
        assert_eq!(ru_hits[0].line_no, 1);
        assert_eq!(ru_hits[0].snippet, "ПРИВЕТ 🦊 мир");
    }

    #[test]
    fn queue_never_deadlocks_if_worker_panics() {
        let queue = FileQueue::new(1);
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let _guard = StopOnUnwind(&queue);
                let _ = queue.pop();
                panic!("simulated worker panic");
            });
            let mut stopped = false;
            for i in 0..16 {
                if !queue.push(PathBuf::from(format!("f{i}.txt"))) {
                    stopped = true;
                    break;
                }
            }
            let _ = worker.join();
            stopped
        });
        assert!(result, "producer must unblock once a panicking worker drops StopOnUnwind");
    }

    #[test]
    fn cancelled_pdf_exits_immediately_and_mixed_directory_completes() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "needle in plain text\n").unwrap();
        let pdf = dir.path().join("cancel.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\nneedle inside pdf\n").unwrap();

        let matcher = Matcher::new("needle", false).unwrap();
        let options = SearchOptions::default();
        let cancel = AtomicBool::new(true);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let start = Instant::now();
        {
            let shared = SearchShared::new(&matcher, &options, &cancel, &tx, 16);
            let mut state = ScanState { hits: 0, buf: Vec::new() };
            scan_pdf(&pdf, &shared, &mut state);
            assert_eq!(state.hits, 0);
        }
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "cancelled scan_pdf blocked for {:?}",
            start.elapsed()
        );
        drop(tx);
        assert!(rx.try_recv().is_err());

        // A full search over a directory holding both text and a PDF completes
        // cleanly when cancellation is already set.
        let cancel = AtomicBool::new(true);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let start = Instant::now();
        search_blocking(dir.path(), &matcher, &options, &cancel, &tx);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "cancelled directory search blocked for {:?}",
            start.elapsed()
        );
        drop(tx);
        assert!(rx.try_recv().is_err());
    }
}

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "content_search_bench.rs"]
mod bench;
