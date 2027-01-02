//! Preview format classification, extension tables, and cached folder stats walker.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::fs::{self, Category, Entry};
use crate::viewers;

/// Kinds of preview that can be switched off: key, label, what it covers.
pub const KINDS: &[(&str, &str, &str)] = &[
    ("image", "Картинки", "PNG, JPEG, WebP, GIF, TIFF, EXR, HDR, DDS, TGA…"),
    ("svg", "SVG", "векторные рисунки"),
    ("figma", "Figma / FigCraft", "макеты .fig и .figcraft"),
    ("raw", "RAW-фото", "встроенное в снимок превью камеры"),
    ("psd", "Photoshop", "PSD и PSB: итоговое изображение, слои"),
    ("pdf", "PDF", "страницы с листанием; также .ai"),
    ("office", "Документы", "Word, Excel, PowerPoint, OpenDocument, письма"),
    ("text", "Текст", "начало текстовых файлов"),
    ("highlight", "Подсветка кода", "цвета синтаксиса для исходников"),
    ("markdown", "Markdown", "как оформленная страница"),
    ("model", "3D-модели", "STL, OBJ, PLY, 3MF, glTF — вращать мышью"),
    ("step", "STEP / STP", "сведения о детали и 3D-вид"),
    ("archive", "Архивы", "содержимое zip, 7z, tar"),
    ("folder", "Папки", "состав по типам и общий вес"),
    ("audio", "Аудио", "длительность, теги, обложка"),
    ("video", "Видео", "кадр, длительность, разрешение"),
    ("font", "Шрифты", "образец текста"),
    ("exe", "Программы", "версия, издатель, разрядность exe и dll"),
    ("shell", "Остальное", "миниатюры Windows для прочих файлов"),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Folder,
    Image,
    Svg,
    Figma,
    Raw,
    Psd,
    Pdf,
    Office,
    Email,
    Torrent,
    Text,
    Markdown,
    Model,
    Step,
    Archive,
    Audio,
    Video,
    Font,
    Exe,
    Shell,
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::Image => "image",
            Kind::Svg => "svg",
            Kind::Figma => "figma",
            Kind::Raw => "raw",
            Kind::Psd => "psd",
            Kind::Pdf => "pdf",
            Kind::Office | Kind::Email => "office",
            Kind::Torrent => "archive",
            Kind::Text => "text",
            Kind::Markdown => "markdown",
            Kind::Model => "model",
            Kind::Step => "step",
            Kind::Archive => "archive",
            Kind::Audio => "audio",
            Kind::Video => "video",
            Kind::Font => "font",
            Kind::Exe => "exe",
            Kind::Shell => "shell",
        }
    }

    /// Formats whose readers load the whole file: skipped above the size limit.
    pub fn heavy(self) -> bool {
        matches!(self, Kind::Model | Kind::Step | Kind::Psd | Kind::Pdf | Kind::Raw | Kind::Archive | Kind::Figma)
    }

    pub fn size_limit(self, base_limit: u64) -> Option<u64> {
        if self == Kind::Email {
            let cap = viewers::eml::MAX_EML_BYTES as u64;
            return Some(if base_limit == 0 { cap } else { base_limit.min(cap) });
        }
        if self == Kind::Torrent {
            let cap = viewers::torrent::MAX_TORRENT_BYTES as u64;
            return Some(if base_limit == 0 { cap } else { base_limit.min(cap) });
        }
        if base_limit == 0 {
            return None;
        }
        if self.heavy() {
            Some(base_limit)
        } else if matches!(self, Kind::Image | Kind::Svg | Kind::Office | Kind::Font) {
            Some(base_limit.max(64 << 20))
        } else {
            None
        }
    }

    pub fn of(entry: &Entry, path: &Path) -> Kind {
        if entry.is_dir {
            return Kind::Folder;
        }
        let ext = entry.ext.as_str();
        let has = |list: &[&str]| list.contains(&ext);
        if fs::archive::is_archive_name(&entry.name_lower) {
            Kind::Archive
        } else if has(viewers::svg::EXTS) {
            Kind::Svg
        } else if has(viewers::figma::EXTS) {
            Kind::Figma
        } else if has(viewers::raw::EXTS) {
            Kind::Raw
        } else if has(viewers::psd::EXTS) {
            Kind::Psd
        } else if has(viewers::pdf::EXTS) {
            Kind::Pdf
        } else if has(crate::model3d::EXTS) {
            Kind::Model
        } else if has(viewers::step::EXTS) {
            Kind::Step
        } else if has(IMAGE_EXTS) || has(DECODED_EXTS) {
            Kind::Image
        } else if ext == "eml" {
            Kind::Email
        } else if ext == "torrent" {
            Kind::Torrent
        } else if has(viewers::office::EXTS) || has(HANDLER_EXTS) {
            Kind::Office
        } else if has(viewers::epub::EXTS) {
            Kind::Text
        } else if has(viewers::audio::EXTS) {
            Kind::Audio
        } else if has(VIDEO_EXTS) {
            Kind::Video
        } else if has(viewers::font::EXTS) {
            Kind::Font
        } else if has(viewers::exe::EXTS) {
            Kind::Exe
        } else if ext == "md" || ext == "markdown" {
            Kind::Markdown
        } else if has(TEXT_EXTS) || is_text_name(path) {
            Kind::Text
        } else {
            Kind::Shell
        }
    }
}

/// What a folder holds, filled in by a background walk.
#[derive(Default)]
pub struct FolderStats {
    /// Direct children.
    pub dirs: u64,
    pub files: u64,
    /// Everything below, recursively.
    pub total_dirs: u64,
    pub total_files: u64,
    pub bytes: u64,
    /// Files per kind: (count, bytes).
    pub by_kind: BTreeMap<Category, (u64, u64)>,
    pub unreadable: u64,
    pub done: bool,
}

/// Sets the flag when dropped, so a walk stops once its preview goes away.
pub struct Cancel(pub Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Finished folder counts, reused for a while: moving the cursor back over
/// a folder used to walk its whole tree again (most of `fs::list_dir` in
/// traces).
type StatsCacheEntry = (PathBuf, std::time::Instant, Arc<Mutex<FolderStats>>);

static STATS_CACHE: Mutex<Vec<StatsCacheEntry>> = Mutex::new(Vec::new());
pub const STATS_TTL: Duration = Duration::from_secs(60);
pub const STATS_KEEP: usize = 64;

/// Counts of `dir` finished less than a minute ago.
pub fn cached_stats(dir: &Path) -> Option<Arc<Mutex<FolderStats>>> {
    let mut c = STATS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|(_, at, _)| at.elapsed() < STATS_TTL);
    c.iter().find(|(p, _, _)| crate::util::path_eq(p, dir)).map(|(_, _, s)| s.clone())
}

fn store_stats(dir: PathBuf, stats: Arc<Mutex<FolderStats>>) {
    let mut c = STATS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|(p, at, _)| !crate::util::path_eq(p, &dir) && at.elapsed() < STATS_TTL);
    c.push((dir, std::time::Instant::now(), stats));
    let extra = c.len().saturating_sub(STATS_KEEP);
    c.drain(..extra);
}

/// Drops cached counts of `dir`, of the folders above it (their totals
/// include it) and of those inside it. Called when a folder's listing changes.
pub fn forget_stats(dir: &Path) {
    let mut c = STATS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|(p, _, _)| !crate::util::path_starts_with(dir, p) && !crate::util::path_starts_with(p, dir));
}

/// Walks `root` (not following links), updating `stats` as it goes.
pub fn walk(root: PathBuf, stats: Arc<Mutex<FolderStats>>, cancel: Arc<AtomicBool>) {
    let complete = walk_into(root.clone(), &stats, &cancel);
    stats.lock().unwrap_or_else(|e| e.into_inner()).done = true;
    if complete {
        store_stats(root, stats);
    }
}

/// `walk` without setting `done`, for adding up several folders. False when
/// cancelled before the end.
pub fn walk_into(root: PathBuf, stats: &Mutex<FolderStats>, cancel: &AtomicBool) -> bool {
    let mut stack = vec![(root, true)];
    while let Some((dir, top)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(entries) = fs::list_dir(&dir) else {
            stats.lock().unwrap_or_else(|e| e.into_inner()).unreadable += 1;
            continue;
        };
        let mut s = stats.lock().unwrap_or_else(|e| e.into_inner());
        for e in &entries {
            if e.is_dir {
                s.total_dirs = s.total_dirs.saturating_add(1);
                if top {
                    s.dirs = s.dirs.saturating_add(1);
                }
                if !e.link {
                    stack.push((dir.join(&e.name), false));
                }
            } else {
                s.total_files = s.total_files.saturating_add(1);
                s.bytes = s.bytes.saturating_add(e.size);
                if top {
                    s.files = s.files.saturating_add(1);
                }
                let slot = s.by_kind.entry(Category::of(e)).or_default();
                slot.0 = slot.0.saturating_add(1);
                slot.1 = slot.1.saturating_add(e.size);
            }
        }
    }
    true
}

/// Bytes and lines of a text file shown at most (GPUI lays out all of it).
pub const TEXT_LIMIT: usize = 32 * 1024;
pub const TEXT_LINES: usize = 400;
pub const THUMB_SIZE: i32 = 320;
/// System thumbnails asked for the preview pane (the tiles use `THUMB_SIZE`).
pub const PREVIEW_THUMB: u32 = 1024;
/// Longer side of rendered pages and drawings, in pixels.
pub const PAGE_PX: u32 = 1100;

/// Raster images Windows thumbnails well (decoded here elsewhere).
pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "gif", "webp", "bmp", "ico", "tif", "tiff", "heic", "heif", "avif", "jxl", "jp2", "j2k",
    "jpx", "jpf", "j2c", "jpc",
];
/// Raster images FolderFox decodes itself on every system.
pub const DECODED_EXTS: &[&str] = &["exr", "hdr", "dds", "tga", "qoi", "pnm", "pbm", "pgm", "ppm", "pam"];
pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "mts", "3gp", "ogv",
];
/// Documents only Explorer's preview handlers show (besides `office::EXTS`).
pub const HANDLER_EXTS: &[&str] = &[
    "doc", "dot", "rtf", "xls", "xlt", "xlsb", "ppt", "pps", "pot", "ppsx", "msg", "vsd", "vsdx", "pub",
    "xps", "oxps",
];
pub const TEXT_EXTS: &[&str] = &[
    "txt", "log", "ini", "cfg", "conf", "toml", "yaml", "yml", "json", "jsonc", "xml", "html", "htm", "css",
    "scss", "less", "js", "mjs", "cjs", "ts", "tsx", "jsx", "py", "rs", "go", "java", "kt", "kts", "c", "h",
    "cpp", "hpp", "cc", "cs", "fs", "swift", "rb", "php", "lua", "sh", "bash", "zsh", "fish", "ps1", "psm1",
    "bat", "cmd", "sql", "csv", "tsv", "gradle", "properties", "env", "gitignore", "gitattributes",
    "editorconfig", "dockerfile", "makefile", "cmake", "nfo", "srt", "ass", "vtt", "reg", "vue", "svelte",
    "dart", "r", "pl", "nix", "zig", "hs", "ex", "exs", "erl", "clj", "scala", "groovy", "tf", "hcl", "proto",
    "graphql", "csproj", "vcxproj", "props", "sln", "patch", "diff", "asm", "s", "vb", "vbs", "m", "mm",
    "tex", "bib", "rst", "adoc", "org", "lock",
];

pub fn is_text_name(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(name.as_str(), "dockerfile" | "makefile" | "license" | "readme" | "containerfile" | "gnumakefile")
}
