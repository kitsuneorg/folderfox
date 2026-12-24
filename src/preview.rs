//! Preview pane (Alt+P). Each kind of file has its own view: pictures (also
//! SVG, PSD/PSB, camera RAW), PDF pages, Office documents (Explorer's preview
//! handlers on Windows or FolderFox's own text and tables), highlighted code,
//! Markdown, 3D models and STEP parts, archive contents, folder statistics,
//! audio tags and covers, video and program details, font samples. Every kind
//! can be switched off in the settings; the readers live in `viewers`.

use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::text::{RangeHighlight, TextView, TextViewState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::fs::{self, Category, Entry};
use crate::pane::DraggedFiles;
use crate::settings::PreviewSettings;
use crate::ui::{ButtonA11y as _, CenteredDialog as _};
use crate::viewers::{self, Bgra, Info};

#[path = "preview_kinds.rs"]
mod kinds;
pub use kinds::{FolderStats, KINDS};
pub(crate) use kinds::{Cancel, cached_stats, forget_stats, walk_into};
use kinds::*;


/// A loaded 3D model with its current view and last rendered image.
struct ModelState {
    mesh: Arc<crate::model3d::Mesh>,
    view: crate::model3d::View,
    image: Option<Arc<RenderImage>>,
    info: String,
    rendering: bool,
    /// The view changed while a render ran: render again when it finishes.
    dirty: bool,
    /// Mouse position and view at the start of a drag.
    drag: Option<(Point<Pixels>, crate::model3d::View)>,
}

/// A paged document (PDF, or Word/PowerPoint drawn by the storytold
/// crates) with the page shown.
struct PdfState {
    path: PathBuf,
    /// Word/PowerPoint pages (`docrender`) instead of PDF.
    doc: bool,
    pages: usize,
    page: usize,
    image: Option<Arc<RenderImage>>,
    rendering: bool,
    dirty: bool,
}

enum Content {
    Empty,
    Loading,
    /// A picture (image, drawing, page, cover, sample) above the details.
    Picture(Arc<RenderImage>),
    /// The icon of a file without a picture of its own: shown small.
    Icon(Arc<RenderImage>),
    Text {
        text: SharedString,
        truncated: bool,
        /// Syntax colours: byte range, RGB, bold, italic.
        spans: Option<Arc<Vec<viewers::code::Span>>>,
    },
    Markdown { truncated: bool, state: Entity<TextViewState> },
    /// A large text file streamed through a virtual list.
    Stream(StreamView),
    Folder(Arc<Mutex<FolderStats>>),
    Model(ModelState),
    Pdf(PdfState),
    Archive(ArchiveView),
    Video(VideoState),
    Document { doc: viewers::office::Doc, sheet: usize },
    Email(viewers::eml::ParsedEmail),
    Torrent(viewers::torrent::TorrentInfo),
    /// Raw bytes of a local file as a hex + ASCII dump.
    Hex { text: SharedString, total: u64, truncated: bool },
    /// Explorer's preview handler, started at the next render (it needs the window).
    HandlerPending(PathBuf),
    Handler(Rc<crate::prevhandler::Host>),
    /// A message instead of content (e.g. a model that failed to load).
    Note(SharedString),
    /// Nothing to show beyond the details.
    None,
}

/// One case-insensitive occurrence found in the visible text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FindMatch {
    start: usize,
    end: usize,
    line: usize,
    line_start: usize,
    line_end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindSupport {
    None,
    Text,
    Markdown,
    Table,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyTarget {
    MarkdownCode(u64),
    SheetCell(usize, usize),
}

impl Content {
    /// Images to free from the GPU atlas when this content goes away.
    fn images(&self) -> Vec<Arc<RenderImage>> {
        match self {
            Content::Picture(i) | Content::Icon(i) => vec![i.clone()],
            Content::Model(m) => m.image.iter().cloned().collect(),
            Content::Pdf(p) => p.image.iter().cloned().collect(),
            Content::Video(v) => v.image.iter().chain(v.poster.iter()).cloned().collect(),
            _ => Vec::new(),
        }
    }
}

/// A big text file shown line by line (see `viewers::textstream`).
struct StreamView {
    stream: Arc<viewers::textstream::TextStream>,
    scroll: UniformListScrollHandle,
    search_input: Option<Entity<InputState>>,
    search_sub: Option<Subscription>,
    search_status: Option<String>,
    current_match: Option<usize>,
    _search_task: Option<Task<()>>,
    _search_cancel: Option<Arc<AtomicBool>>,
    /// Repaints while indexing and picks up changes of the file.
    _poll: Task<()>,
}

/// Text files above this size are streamed (plain, complete) instead of cut
/// to the start; smaller ones keep syntax highlighting.
const STREAM_MIN: u64 = 256 * 1024;

const MODEL_PX: u32 = 384;

/// A video playing through libmpv and its newest frame.
struct VideoState {
    player: crate::player::Player,
    /// Music: no frames; the cover (if any) is shown instead.
    audio: bool,
    poster: Option<Arc<RenderImage>>,
    image: Option<Arc<RenderImage>>,
    seen: u64,
    /// What the controls showed last: second, paused, muted, volume.
    shown_state: (i64, bool, bool, i64),
    /// The video box, to size the frames mpv draws.
    frame_box: Rc<std::cell::Cell<(f32, f32)>>,
    bar_box: Rc<std::cell::Cell<Bounds<Pixels>>>,
    scrubbing: bool,
    volume: f64,
}

/// Unix timestamp from a `.torrent` creation date, within a safe calendar range.
fn torrent_time(secs: i64) -> Option<SystemTime> {
    const MIN: i64 = -62_135_596_800;
    const MAX: i64 = 253_402_300_799;
    if !(MIN..=MAX).contains(&secs) {
        return None;
    }
    if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs()))
    }
}

/// Volume of the last video, for the next one (0-100).
fn last_volume() -> f64 {
    LAST_VOLUME.load(Ordering::Relaxed) as f64
}
static LAST_VOLUME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(70);

/// Height of the video controls in the quick look window (design px).
pub const LOOK_BAR_H: f32 = 40.;

/// What the quick look window should be sized for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LookSize {
    /// A picture or video of this size. `grow`: it may be drawn larger (a page,
    /// a picture whose full size is still to come). `bar`: controls below.
    Media { w: f32, h: f32, grow: bool, bar: bool },
    /// Text, tables, lists.
    Page,
    /// An icon and some details.
    Card,
}

/// System icons are square with see-through corners; thumbnails are not.
fn looks_like_icon(w: u32, h: u32, bgra: &[u8]) -> bool {
    let at = |x: u32, y: u32| bgra.get((y as usize * w as usize + x as usize) * 4 + 3).copied();
    w > 1 && w == h && [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].iter().all(|&(x, y)| at(x, y) == Some(0))
}

/// An archive browsed in the preview: its totals and the folder open inside.
struct ArchiveView {
    arc: PathBuf,
    /// "a/b", '/'-separated; empty at the top.
    inner: String,
    overview: fs::archive::Overview,
    entries: Vec<Entry>,
    selected: Option<usize>,
}

impl ArchiveView {
    /// The path of an item inside the archive, as the panes and copying use it.
    fn path_of(&self, name: &str) -> PathBuf {
        let mut p = self.arc.clone();
        for seg in self.inner.split('/').filter(|s| !s.is_empty()) {
            p.push(seg);
        }
        p.push(name);
        p
    }
}

/// Folders first, then by name.
fn sorted(mut entries: Vec<Entry>) -> Vec<Entry> {
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name_lower.cmp(&b.name_lower)));
    entries
}

/// The label that follows the mouse when dragging out of an archive.
struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .child(self.0.clone())
    }
}

/// Magnifier over a picture: scale over the fitted size and offset from
/// the centre, in pixels; the drag start while panning.
#[derive(Clone, Copy, Default)]
struct Loupe {
    scale: f32,
    off: (f32, f32),
    drag: Option<(Point<Pixels>, (f32, f32))>,
}

impl Loupe {
    fn zoomed(&self) -> bool {
        self.scale > 1.001
    }
}

/// Where the loupe gets a sharper picture than the one shown.
#[derive(Clone)]
enum Sharp {
    /// The whole picture, BGRA, larger than the one shown.
    Raster(Arc<image::RgbaImage>),
    Pdf(PathBuf, usize),
    /// A Word or PowerPoint page.
    Doc(PathBuf, usize),
    Svg(PathBuf),
    Figma(PathBuf),
    /// The system thumbnail asked for again, larger (videos: an ffmpeg frame).
    Thumb(PathBuf),
}

/// Whether the system can give a larger thumbnail of `path` than the
/// preview first asks for.
fn thumb_grows(path: &Path) -> bool {
    !crate::cloud_vfs::is_cloud(path) && (cfg!(windows) || is_video(path))
}

/// Splits what a reader returned into the picture shown (at most
/// `MAX_SIDE`) and, when larger, the whole one for the loupe.
fn split_picture(bgra: Bgra) -> (Bgra, Option<Sharp>) {
    let (w, h, px) = bgra;
    if w.max(h) <= viewers::MAX_SIDE {
        return ((w, h, px), None);
    }
    let Some(full) = image::RgbaImage::from_raw(w, h, px) else { return ((0, 0, Vec::new()), None) };
    // Channel order does not matter for scaling.
    let k = viewers::MAX_SIDE as f32 / w.max(h) as f32;
    let (nw, nh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    let shown = image::imageops::thumbnail(&full, nw, nh);
    let (sw, sh) = shown.dimensions();
    ((sw, sh, shown.into_raw()), Some(Sharp::Raster(Arc::new(full))))
}

/// What part of the picture to draw sharp and in how many pixels.
type DetailKey = ([f32; 4], (u32, u32));

/// The sharp part over a zoomed picture: the region it covers (fractions of
/// the picture) and its image.
struct Detail {
    region: [f32; 4],
    image: Arc<RenderImage>,
}

/// Base scale that fits `image` inside `bx` like `object-fit: contain`.
/// Small standalone images stay at most 1:1; images backed by a sharper source
/// (downscaled large photos, PDFs, SVGs, shell thumbnails) grow to fill `bx`
/// so they match `LookWindow::fit` and leave no borders on all four sides.
fn loupe_fit(image: (f32, f32), bx: (f32, f32), allow_grow: bool) -> f32 {
    let fit = (bx.0 / image.0).min(bx.1 / image.1);
    if allow_grow { fit } else { fit.min(1.) }
}

/// Where the fitted and zoomed picture lies in the loupe box: left, top,
/// width, height in pixels.
fn placement(image: (f32, f32), bx: (f32, f32), l: &Loupe, allow_grow: bool) -> (f32, f32, f32, f32) {
    let fit = loupe_fit(image, bx, allow_grow);
    let s = fit * l.scale.max(1.);
    let (w, h) = (image.0 * s, image.1 * s);
    ((bx.0 - w) / 2. + l.off.0, (bx.1 - h) / 2. + l.off.1, w, h)
}

fn clamp_loupe_off(off: (f32, f32), image: (f32, f32), bx: (f32, f32), scale: f32, allow_grow: bool) -> (f32, f32) {
    if scale <= 1.001 || bx.0 <= 0. || bx.1 <= 0. || image.0 <= 0. || image.1 <= 0. {
        return (0., 0.);
    }
    let fit = loupe_fit(image, bx, allow_grow);
    let s = fit * scale.max(1.);
    let (w, h) = (image.0 * s, image.1 * s);
    let max_x = ((w - bx.0) / 2.).max(0.);
    let max_y = ((h - bx.1) / 2.).max(0.);
    (off.0.clamp(-max_x, max_x), off.1.clamp(-max_y, max_y))
}

/// Crops `r` (fractions) out of `img` and scales it to about `out`; the
/// region actually taken comes back with it (whole pixels).
fn crop_scale(img: &image::RgbaImage, r: [f32; 4], out: (u32, u32)) -> Result<(Bgra, [f32; 4]), String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err(tr("Пустой рисунок").into());
    }
    let (wf, hf) = (w as f32, h as f32);
    let x0 = ((r[0] * wf).floor().max(0.) as u32).min(w - 1);
    let y0 = ((r[1] * hf).floor().max(0.) as u32).min(h - 1);
    let x1 = ((r[2] * wf).ceil() as u32).clamp(x0 + 1, w);
    let y1 = ((r[3] * hf).ceil() as u32).clamp(y0 + 1, h);
    let taken = [x0 as f32 / wf, y0 as f32 / hf, x1 as f32 / wf, y1 as f32 / hf];
    let (cw, ch) = (x1 - x0, y1 - y0);
    // Output pixels per source pixel, kept for the slightly larger region.
    let k = out.0 as f32 / ((r[2] - r[0]) * wf).max(1e-3);
    let (ow, oh) = (((cw as f32 * k).round() as u32).clamp(1, 8192), ((ch as f32 * k).round() as u32).clamp(1, 8192));
    let crop = image::imageops::crop_imm(img, x0, y0, cw, ch).to_image();
    use image::imageops::FilterType;
    // Far past 1:1 the pixels themselves are shown, crisp.
    let filter = if k >= 3. {
        FilterType::Nearest
    } else if k > 1. {
        FilterType::Triangle
    } else {
        FilterType::CatmullRom
    };
    let scaled = image::imageops::resize(&crop, ow, oh, filter);
    Ok(((ow, oh, scaled.into_raw()), taken))
}

type WholeKey = (PathBuf, Option<SystemTime>, usize, &'static str);
static WHOLE: Mutex<Option<(WholeKey, u32, Arc<image::RgbaImage>)>> = Mutex::new(None);

/// Offloads the worker cache clear: the IPC can block up to `LIGHT_TIMEOUT`
/// and must never stall the UI thread when the preview closes.
fn clear_worker_caches_in_background() {
    use std::sync::{OnceLock, mpsc};
    static TX: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let _ = std::thread::Builder::new()
            .name("preview-cache-clear".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    viewers::pdf::clear_cache();
                    viewers::docrender::clear_cache();
                    viewers::svg::clear_cache();
                }
            });
        tx
    });
    // One queued clear is enough; a second request while a clear is already
    // pending is redundant.
    let _ = tx.try_send(());
}

/// Drops cached parsed PDF/SVG/DOCX documents and whole-page sharp bitmaps.
pub fn clear_all_caches() {
    *WHOLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    clear_worker_caches_in_background();
}

/// Renders `r` of the source into about `out` pixels.
fn render_sharp(src: &Sharp, r: [f32; 4], out: (u32, u32)) -> Result<(Bgra, [f32; 4]), String> {
    // Pages drawn whole at a larger size, the last one kept for panning.
    let whole = |path: &PathBuf, page: usize, kind: &'static str, render: &dyn Fn(u32) -> Result<Bgra, String>| {
        let side = ((out.0 as f32 / (r[2] - r[0]).max(1e-3)).max(out.1 as f32 / (r[3] - r[1]).max(1e-3)) as u32)
            .clamp(16, viewers::DETAIL_SIDE);
        // The file may have changed since: its time is part of the key.
        let key: WholeKey = (path.clone(), std::fs::metadata(path).and_then(|m| m.modified()).ok(), page, kind);
        let cached = WHOLE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let img = match cached {
            Some((k, s, img)) if k == key && s >= side => img,
            _ => {
                let (w, h, px) = render(side)?;
                let img = Arc::new(image::RgbaImage::from_raw(w, h, px).ok_or(tr("Страница не отрисовалась"))?);
                *WHOLE.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, side, img.clone()));
                img
            }
        };
        crop_scale(&img, r, out)
    };
    match src {
        Sharp::Raster(full) => crop_scale(full, r, out),
        Sharp::Pdf(path, page) => viewers::pdf::render_region(path, *page, r, out.0, out.1).map(|b| (b, r)),
        Sharp::Svg(path) => viewers::svg::render_region(path, r, out.0, out.1).map(|b| (b, r)),
        Sharp::Doc(path, page) => whole(path, *page, "doc", &|side| viewers::docrender::render_page(path, *page, side)),
        Sharp::Figma(path) => whole(path, 0, "figma", &|side| viewers::figma::render(path, side).map(|(b, _)| b)),
        Sharp::Thumb(path) => whole(path, 0, "thumb", &|side| {
            let side = side.max(PREVIEW_THUMB * 2);
            let frame = if is_video(path) { viewers::ffmpeg::frame(path, side) } else { None };
            let bitmap = frame.or_else(|| {
                let (tx, rx) = futures::channel::oneshot::channel();
                imp::request(path.clone(), side, tx);
                futures::executor::block_on(rx).ok().flatten()
            });
            bitmap.ok_or_else(|| tr("Страница не отрисовалась").to_string())
        }),
    }
}

/// A picture file decoded: frames with delays, its details and, when it is
/// larger than shown, the whole picture for the loupe.
fn decode_image(path: &Path) -> Result<(Vec<image::Frame>, Info, Option<Sharp>), String> {
    if let Some((frames, info)) = decode_animated_image(path) {
        return Ok((frames, info, None));
    }
    let (decoded, orient) = viewers::util::decode_image_path(path)?;
    let (w, h) = (decoded.width(), decoded.height());
    let mut info = vec![(tr("Разрешение").into(), format!("{w} × {h}"))];
    if let Some(note) = orient {
        info.push((tr("Поворот EXIF").into(), note));
    }
    let (shown, sharp) = split_picture(viewers::rgba_to_bgra(decoded.into_rgba8()));
    let (sw, sh, px) = shown;
    let frames = image::RgbaImage::from_raw(sw, sh, px).map(|b| vec![image::Frame::new(b)]).unwrap_or_default();
    Ok((frames, info, sharp))
}

/// Unpacks `inner` of the archive `arc` into FolderFox's temporary folder (once
/// per archive version) and returns the file.
fn unpack_for_preview(arc: &Path, inner: &str, limit: u64) -> Result<PathBuf, String> {
    use std::hash::{Hash as _, Hasher as _};
    static SWEEP: std::sync::Once = std::sync::Once::new();
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // The user's own cache folder, not the shared temp: nobody else can
    // put files there for the preview to pick up.
    let base = dirs::cache_dir().ok_or(tr("Нет папки для временных файлов"))?.join("FolderFox").join("preview");
    let root = base.join(std::process::id().to_string());
    SWEEP.call_once(|| sweep_previews(&base, &root));
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    // Marks the folder as in use for other FolderFox runs sweeping.
    let _ = std::fs::write(root.join(".alive"), b"");
    let mtime = std::fs::metadata(arc).and_then(|m| m.modified()).ok();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (arc, mtime, inner).hash(&mut hasher);
    let dir = root.join(format!("{:016x}", hasher.finish()));
    let raw_name = inner.rsplit(['/', '\\']).next().unwrap_or(inner);
    let safe_name = Path::new(raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != ".." && !n.contains(['/', '\\', ':']))
        .unwrap_or("preview.bin");
    let out = dir.join(safe_name);
    if out.is_file() {
        return Ok(out);
    }
    // Into a folder of its own first: a file appears only when complete.
    let part = dir.join(format!(".part{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&part).map_err(|e| e.to_string())?;
    // The listed size can lie (an archive bomb): bounded by the preview limit.
    let result = fs::archive::extract_limited(arc, inner, &part, limit).and_then(|file| match std::fs::rename(&file, &out) {
        Ok(()) => Ok(out.clone()),
        Err(_) if out.is_file() => Ok(out.clone()),
        Err(e) => Err(e.to_string()),
    });
    let _ = std::fs::remove_dir_all(&part);
    result
}

/// Removes files other FolderFox runs unpacked for their previews: those
/// not used for a day (a running FolderFox touches `.alive` on every unpack).
fn sweep_previews(base: &Path, own: &Path) {
    let Ok(list) = std::fs::read_dir(base) else { return };
    for e in list.flatten() {
        let path = e.path();
        if path == own || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let used = std::fs::metadata(path.join(".alive")).or_else(|_| e.metadata()).and_then(|m| m.modified());
        let age = used.ok().and_then(|t| t.elapsed().ok());
        if age.is_none_or(|a| a > Duration::from_secs(24 * 3600)) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

pub struct Preview {
    focus: FocusHandle,
    last_lang: String,
    /// Path and modification time of what is shown, to skip needless reloads.
    shown: Option<(PathBuf, Option<SystemTime>)>,
    /// Reload the same item even though path and modification time match
    /// (settings or language changed).
    force_reload: bool,
    /// The item last asked for, to reload it when the settings change.
    item: Option<(PathBuf, Entry)>,
    entry: Option<Entry>,
    content: Content,
    /// Mouse selection in a text preview: (anchor, head) byte offsets.
    text_sel: Option<(usize, usize)>,
    text_drag: bool,
    /// Layout and text of the selectable text drawn last.
    text_layout: std::cell::RefCell<Option<(TextLayout, SharedString)>>,
    /// The sheet grid: scroll position, drag start (pointer, offset), whether
    /// the pointer moved (a drag, not a click), the selected cell, all selected.
    sheet_scroll: ScrollHandle,
    sheet_drag: Option<(Point<Pixels>, Point<Pixels>)>,
    sheet_moved: bool,
    sheet_cell: Option<(usize, usize)>,
    sheet_all: bool,
    /// Scroll position of the preview body (text, markdown, documents).
    text_scroll: ScrollHandle,
    /// Offset restored when a reload of the same path finishes.
    pending_scroll: Option<Point<Pixels>>,
    /// The same for a reloaded streamed text view.
    pending_stream_scroll: Option<Point<Pixels>>,
    /// In-preview find/filter bar (Ctrl+F).
    find_open: bool,
    find_input: Option<Entity<InputState>>,
    _find_sub: Option<Subscription>,
    find_query: String,
    find_matches: Vec<FindMatch>,
    find_active: usize,
    /// The text `find_matches` were computed against (also guards the markdown
    /// observer from reacting to highlight-only notifications).
    find_text: String,
    /// Whether a match landing (markdown parse) should scroll to the active one.
    find_follow: bool,
    /// Clear the input text on the next render (file changed outside a window context).
    clear_find_input: bool,
    /// The markdown view's observer, dropped with its content.
    _markdown_sub: Option<Subscription>,
    /// Brief feedback on copied markdown code / table cell.
    copy_flash: Option<CopyTarget>,
    _copy_flash_task: Option<Task<()>>,
    /// Format details (size, pages, tags...) under the content.
    info: Info,
    /// Multi-selection summary `(count, total_bytes)` shown in the inspector
    /// header when more than one item is selected in the active pane.
    multi_sel: Option<(usize, u64)>,
    /// Thumbnails replaced since the last render, to free from the GPU atlas.
    retired: Vec<Arc<RenderImage>>,
    /// Bumped whenever the content changes, so late background renders of a
    /// previous file (PDF page, model view) are dropped.
    generation: u64,
    /// Per-preview scope ID in `preview_client::RENDER` so one window never
    /// marks another window's preview requests as stale.
    render_scope: u64,
    /// Magnifier state of the picture shown, and the box it was last drawn in.
    loupe: Loupe,
    loupe_box: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Sharper source of the picture shown, the sharp part drawn over it,
    /// the part asked for and its render.
    sharp: Option<Sharp>,
    /// The archive (item and folder inside) a shown file was opened from.
    back: Option<(PathBuf, Entry, String)>,
    /// The settings the content was loaded with.
    loaded_with: PreviewSettings,
    /// Folder to open in this archive once it is listed (back from a file).
    pending_inner: Option<(PathBuf, String)>,
    /// Show the current local file as a hex dump instead of its normal preview.
    hex_mode: bool,
    /// Local file currently shown that can be inspected in hex mode.
    hex_path: Option<PathBuf>,
    detail: Option<Detail>,
    detail_want: Option<DetailKey>,
    _detail_task: Option<Task<()>>,
    _task: Option<Task<()>>,
    _walk: Option<Cancel>,
    _settings: Subscription,
    /// Shown in the quick look window: no frame, no hints, media plays, the
    /// details only with `quick_info`.
    quick: bool,
    pub quick_info: bool,
}

fn to_image((w, h, bgra): Bgra) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// Memory and frame budget for an animated GIF/WebP shown in the preview.
/// Animations above either limit fall back to their first frame.
const MAX_ANIM_BYTES: u64 = 64 << 20;
const MAX_ANIM_FRAMES: usize = 200;

/// Counts the frames in a GIF or animated WebP from its container without
/// decoding pixels. The reader is left at its starting position.
fn count_animation_frames<R: std::io::BufRead + std::io::Seek>(
    reader: &mut R,
    format: image::ImageFormat,
) -> Option<usize> {
    let start = reader.stream_position().ok()?;
    let count = match format {
        image::ImageFormat::Gif => count_gif_frames(reader),
        image::ImageFormat::WebP => count_webp_frames(reader),
        _ => None,
    };
    reader.seek(std::io::SeekFrom::Start(start)).ok()?;
    count
}

fn skip_gif_sub_blocks<R: std::io::Read>(r: &mut R) -> Option<()> {
    let mut n = [0u8; 1];
    loop {
        r.read_exact(&mut n).ok()?;
        if n[0] == 0 {
            return Some(());
        }
        let mut skip = [0u8; 255];
        r.read_exact(&mut skip[..usize::from(n[0])]).ok()?;
    }
}

fn count_gif_frames<R: std::io::Read>(r: &mut R) -> Option<usize> {
    let mut header = [0u8; 13];
    r.read_exact(&mut header).ok()?;
    if &header[..6] != b"GIF87a" && &header[..6] != b"GIF89a" {
        return None;
    }
    if header[10] & 0x80 != 0 {
        let len = 3usize * (1usize << (usize::from(header[10] & 7) + 1));
        let mut skip = vec![0u8; len];
        r.read_exact(&mut skip).ok()?;
    }
    let mut count = 0usize;
    loop {
        let mut marker = [0u8; 1];
        if r.read_exact(&mut marker).is_err() {
            break;
        }
        match marker[0] {
            0x3B => break,
            0x21 => {
                let mut label = [0u8; 1];
                r.read_exact(&mut label).ok()?;
                skip_gif_sub_blocks(r)?;
            }
            0x2C => {
                let mut desc = [0u8; 9];
                r.read_exact(&mut desc).ok()?;
                if desc[8] & 0x80 != 0 {
                    let len = 3usize * (1usize << (usize::from(desc[8] & 7) + 1));
                    let mut skip = vec![0u8; len];
                    r.read_exact(&mut skip).ok()?;
                }
                let mut lzw = [0u8; 1];
                r.read_exact(&mut lzw).ok()?;
                skip_gif_sub_blocks(r)?;
                count += 1;
            }
            _ => return None,
        }
    }
    Some(count)
}

fn count_webp_frames<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<usize> {
    use std::io::SeekFrom;
    let mut header = [0u8; 12];
    r.read_exact(&mut header).ok()?;
    if &header[..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return None;
    }
    let mut count = 0usize;
    loop {
        let mut chunk = [0u8; 8];
        if r.read_exact(&mut chunk).is_err() {
            break;
        }
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        if &chunk[..4] == b"ANMF" {
            count += 1;
        }
        let skip = i64::try_from(size + (size & 1)).ok()?;
        r.seek(SeekFrom::Current(skip)).ok()?;
    }
    Some(count)
}

fn animation_fits(frames: usize, (w, h): (u32, u32), max_bytes: u64, max_frames: usize) -> Option<()> {
    let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    if frame_bytes == 0 || frames > max_frames {
        return None;
    }
    (frame_bytes.checked_mul(frames as u64)? <= max_bytes).then_some(())
}

/// Decodes every frame of an animated GIF or WebP into BGRA frames with
/// delays, within `max_bytes` and `max_frames`. Returns `None` when the file is
/// not animated, damaged, or exceeds the budget, so the caller shows the first
/// frame instead.
fn decode_animation_with_limits<R: std::io::BufRead + std::io::Seek>(
    mut reader: R,
    format: image::ImageFormat,
    max_bytes: u64,
    max_frames: usize,
) -> Option<Vec<image::Frame>> {
    use image::{AnimationDecoder as _, ImageDecoder as _};

    let frame_count = count_animation_frames(&mut reader, format)?;
    if frame_count < 2 {
        return None;
    }

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(max_bytes.max(1));

    let frames = match format {
        image::ImageFormat::Gif => {
            let mut decoder = image::codecs::gif::GifDecoder::new(reader).ok()?;
            decoder.set_limits(limits).ok()?;
            let (w, h) = decoder.dimensions();
            ensure_frame_fits(w, h, max_bytes)?;
            animation_fits(frame_count, (w, h), max_bytes, max_frames)?;
            collect_animation_frames(decoder.into_frames(), frame_count, (w, h), max_bytes, max_frames)?
        }
        image::ImageFormat::WebP => {
            let mut decoder = image::codecs::webp::WebPDecoder::new(reader).ok()?;
            if !decoder.has_animation() {
                return None;
            }
            decoder.set_limits(limits).ok()?;
            let _ = decoder.set_background_color(image::Rgba([0, 0, 0, 0]));
            let (w, h) = decoder.dimensions();
            ensure_frame_fits(w, h, max_bytes)?;
            animation_fits(frame_count, (w, h), max_bytes, max_frames)?;
            collect_animation_frames(decoder.into_frames(), frame_count, (w, h), max_bytes, max_frames)?
        }
        _ => return None,
    };

    (frames.len() >= 2).then_some(frames)
}

fn ensure_frame_fits(w: u32, h: u32, max_bytes: u64) -> Option<()> {
    let bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    (bytes > 0 && bytes <= max_bytes).then_some(())
}

fn collect_animation_frames(
    mut frames: impl Iterator<Item = image::ImageResult<image::Frame>>,
    frame_count: usize,
    (w, h): (u32, u32),
    max_bytes: u64,
    max_frames: usize,
) -> Option<Vec<image::Frame>> {
    let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    let mut out = Vec::with_capacity(frame_count.min(max_frames));
    let mut total = 0u64;
    for _ in 0..frame_count {
        // Check the header-derived frame size before decoding/allocating the
        // next frame so the peak does not exceed the byte budget.
        if out.len() >= max_frames || total.saturating_add(frame_bytes) > max_bytes {
            return None;
        }
        let mut frame = frames.next()?.ok()?;
        let bytes = frame.buffer().as_raw().len() as u64;
        if bytes == 0 || total.saturating_add(bytes) > max_bytes {
            return None;
        }
        total += bytes;
        // GPUI's RenderImage expects straight-alpha BGRA in an RgbaImage buffer.
        for pixel in frame.buffer_mut().chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        out.push(frame);
    }
    Some(out)
}

/// An animated GIF/WebP decoded with delays and the first frame's resolution.
fn decode_animated_image(path: &Path) -> Option<(Vec<image::Frame>, Info)> {
    let format = match path.extension()?.to_string_lossy().to_ascii_lowercase().as_str() {
        "gif" => image::ImageFormat::Gif,
        "webp" => image::ImageFormat::WebP,
        _ => return None,
    };
    let reader = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let frames = decode_animation_with_limits(reader, format, MAX_ANIM_BYTES, MAX_ANIM_FRAMES)?;
    let (w, h) = frames.first()?.buffer().dimensions();
    Some((frames, vec![(tr("Разрешение").into(), format!("{w} × {h}"))]))
}

/// One picture from frames with delays, or a single-frame `to_image`.
fn frames_to_image(frames: Vec<image::Frame>) -> Option<Arc<RenderImage>> {
    if frames.is_empty() {
        return None;
    }
    Some(Arc::new(RenderImage::new(frames)))
}

fn rgb_of(color: Hsla) -> u32 {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    (byte(c.r) << 16) | (byte(c.g) << 8) | byte(c.b)
}

impl Drop for Preview {
    fn drop(&mut self) {
        crate::preview_client::drop_render_scope(self.render_scope);
    }
}

impl Preview {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = cx.observe_global::<PreviewSettings>(|this, cx| {
            // Folding a block or hiding hints changes nothing loaded: a
            // playing video goes on.
            let now = PreviewSettings::get(cx);
            let layout_only = |s: &PreviewSettings| PreviewSettings { props: true, details: true, hints: true, ..s.clone() };
            let same = layout_only(&now) == layout_only(&this.loaded_with);
            this.loaded_with = now;
            if same {
                cx.notify();
                return;
            }
            this.force_reload = true;
            let item = this.item.take();
            let back = this.back.take();
            this.show_item(item, cx);
            this.back = back;
        });
        // Details and messages are built in the language of the moment.
        cx.observe_global::<crate::settings::General>(|this, cx| {
            let lang = crate::settings::General::get(cx).language;
            if lang == this.last_lang {
                return;
            }
            this.last_lang = lang;
            this.force_reload = true;
            let item = this.item.take();
            let back = this.back.take();
            this.show_item(item, cx);
            this.back = back;
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            last_lang: crate::settings::General::get(cx).language,
            shown: None,
            force_reload: false,
            item: None,
            entry: None,
            content: Content::Empty,
            text_sel: None,
            text_drag: false,
            text_layout: Default::default(),
            sheet_scroll: ScrollHandle::new(),
            sheet_drag: None,
            sheet_moved: false,
            sheet_cell: None,
            sheet_all: false,
            text_scroll: ScrollHandle::new(),
            pending_scroll: None,
            pending_stream_scroll: None,
            find_open: false,
            find_input: None,
            _find_sub: None,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_active: 0,
            find_text: String::new(),
            find_follow: true,
            clear_find_input: false,
            _markdown_sub: None,
            copy_flash: None,
            _copy_flash_task: None,
            info: Vec::new(),
            multi_sel: None,
            retired: Vec::new(),
            generation: 0,
            render_scope: crate::preview_client::next_render_scope(),
            loupe: Loupe::default(),
            loupe_box: Default::default(),
            sharp: None,
            back: None,
            loaded_with: PreviewSettings::get(cx),
            pending_inner: None,
            hex_mode: false,
            hex_path: None,
            detail: None,
            detail_want: None,
            _detail_task: None,
            _task: None,
            _walk: None,
            _settings: settings,
            quick: false,
            quick_info: false,
        }
    }

    /// The preview of the quick look window (Space).
    pub fn new_quick(cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(cx);
        this.quick = true;
        this
    }

    /// Updates the multi-selection summary badge shown in the preview pane.
    pub fn set_multi_selection(&mut self, sel: Option<(usize, u64)>, cx: &mut Context<Self>) {
        if self.multi_sel != sel {
            self.multi_sel = sel;
            cx.notify();
        }
    }

    /// The size the window should take; None while loading.
    pub fn look_size(&self) -> Option<LookSize> {
        let media = |i: &Arc<RenderImage>, grow: bool| {
            let s = i.size(0);
            LookSize::Media { w: s.width.0.max(1) as f32, h: s.height.0.max(1) as f32, grow, bar: false }
        };
        Some(match &self.content {
            Content::Empty | Content::Loading => return None,
            Content::Picture(i) => media(i, self.sharp.is_some()),
            Content::Pdf(p) => media(p.image.as_ref()?, true),
            Content::Video(v) if v.audio => LookSize::Card,
            Content::Video(v) => match v.player.state().video {
                (0, _) | (_, 0) => return None,
                (w, h) => LookSize::Media { w: w as f32, h: h as f32, grow: false, bar: true },
            },
            Content::Model(_) => LookSize::Media { w: 640., h: 640., grow: false, bar: false },
            Content::Icon(_) | Content::Folder(_) | Content::Note(_) | Content::None => LookSize::Card,
            _ => LookSize::Page,
        })
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The search field of a big text file, or the preview's own find bar, has
    /// the keyboard (quick look lets letters and Space through while typing).
    pub fn typing(&self, window: &Window, cx: &App) -> bool {
        if self.find_open
            && self.find_input.as_ref().is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
        {
            return true;
        }
        match &self.content {
            Content::Stream(s) => s.search_input.as_ref().is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window)),
            _ => false,
        }
    }

    /// Stops playback/walks and releases cached documents and GPU images when closing preview.
    pub fn dispose(&mut self, window: &mut Window) {
        self._task = None;
        self._walk = None;
        self.shown = None;
        self.item = None;
        self.entry = None;
        self.back = None;
        self.pending_inner = None;
        self.hex_mode = false;
        self.hex_path = None;
        self.info.clear();
        self.find_open = false;
        self.find_query.clear();
        self.find_matches.clear();
        self.find_text.clear();
        self.find_active = 0;
        self.pending_scroll = None;
        self.pending_stream_scroll = None;
        self.copy_flash = None;
        self.set_content(Content::Empty);
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        clear_all_caches();
    }

    fn set_content(&mut self, content: Content) {
        self.generation += 1;
        crate::preview_client::set_render_generation(self.render_scope, self.generation);
        self.loupe = Loupe::default();
        self.sharp = None;
        self.drop_detail();
        self.clear_selection();
        self.sheet_scroll.set_offset(Point::default());
        let loading = matches!(content, Content::Loading);
        let old = std::mem::replace(&mut self.content, content);
        if matches!(old, Content::Markdown { .. }) {
            self._markdown_sub = None;
        }
        self.retired.extend(old.images());
        // Fresh content: matches are recomputed by the loader once it knows the
        // new text; until then the bar shows no stale positions.
        self.find_matches.clear();
        self.find_active = 0;
        self.find_text.clear();
        self.copy_flash = None;
        self._copy_flash_task = None;
        if !loading {
            if let Some(off) = self.pending_scroll.take() {
                self.text_scroll.set_offset(off);
            }
            if let Some(off) = self.pending_stream_scroll.take()
                && let Content::Stream(view) = &self.content
            {
                view.scroll.0.borrow().base_handle.set_offset(off);
            }
        }
    }

    /// Forgets the sharp part (the picture under it changed).
    fn drop_detail(&mut self) {
        self.detail_want = None;
        self._detail_task = None;
        if let Some(d) = self.detail.take() {
            self.retired.push(d.image);
        }
    }

    /// The picture under the loupe and where to get it sharper.
    fn loupe_source(&self) -> Option<(Arc<RenderImage>, Sharp)> {
        match &self.content {
            Content::Picture(image) => Some((image.clone(), self.sharp.clone()?)),
            // The page shown may be the previous one until it renders.
            Content::Pdf(p) if p.rendering => None,
            Content::Pdf(p) => {
                let src = if p.doc { Sharp::Doc(p.path.clone(), p.page) } else { Sharp::Pdf(p.path.clone(), p.page) };
                Some((p.image.clone()?, src))
            }
            _ => None,
        }
    }

    /// Asks for a sharp render of the visible part when the picture shown
    /// has fewer pixels than the screen gives it (zoomed, or a HiDPI screen).
    fn update_detail(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((base, src)) = self.loupe_source() else { return };
        let b = self.loupe_box.get();
        let bx = (f32::from(b.size.width), f32::from(b.size.height));
        if bx.0 <= 0. || bx.1 <= 0. {
            return;
        }
        let size = base.size(0);
        let (iw, ih) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
        let (left, top, w, h) = placement((iw, ih), bx, &self.loupe, true);
        let sf = window.scale_factor();
        let more = match &src {
            Sharp::Raster(full) => full.width() as f32 > iw + 0.5,
            _ => true,
        };
        if w * sf <= iw * 1.05 || !more {
            if self.detail.is_some() || self.detail_want.is_some() {
                self.drop_detail();
            }
            return;
        }
        // The visible part, in fractions of the picture, on a 1/512 grid so
        // small moves while panning reuse what is there.
        let q = |v: f32| ((v * 512.).round() / 512.).clamp(0., 1.);
        let r = [
            q((-left) / w),
            q((-top) / h),
            q((bx.0 - left) / w),
            q((bx.1 - top) / h),
        ];
        if r[2] <= r[0] || r[3] <= r[1] {
            return;
        }
        let out = (
            (((r[2] - r[0]) * w * sf).round() as u32).clamp(1, 8192),
            (((r[3] - r[1]) * h * sf).round() as u32).clamp(1, 8192),
        );
        let want = (r, out);
        if self.detail_want == Some(want) {
            return;
        }
        self.detail_want = Some(want);
        let (scope, generation) = (self.render_scope, self.generation);
        self._detail_task = Some(cx.spawn(async move |this, cx| {
            // Only once the wheel or the drag stops.
            cx.background_executor().timer(Duration::from_millis(140)).await;
            let rendered = cx
                .background_spawn(async move {
                    crate::preview_client::with_render_scope(scope, generation, || {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render_sharp(&src, r, out)))
                            .unwrap_or_else(|_| Err(tr("Страница не отрисовалась").into()))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.detail_want != Some(want) {
                    return;
                }
                if rendered.as_ref().err().is_some_and(|e| crate::preview_client::is_stale_error(e)) {
                    // Superseded by a newer preview request: keep the picture
                    // already shown and let a later pass retry this region.
                    this.detail_want = None;
                    return;
                }
                let new = rendered.ok().and_then(|(bgra, region)| Some(Detail { region, image: to_image(bgra)? }));
                // On failure the old part goes too: it may no longer fit.
                if let Some(old) = std::mem::replace(&mut this.detail, new) {
                    cx.drop_image(old.image, None);
                }
                cx.notify();
            });
        }));
    }

    /// Runs `load` in the background and shows its result.
    fn load<T: Send + 'static>(
        &mut self,
        delay: bool,
        load: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let load = move || {
            prof_scope!("preview load");
            load()
        };
        self.set_content(Content::Loading);
        let (scope, generation) = (self.render_scope, self.generation);
        self._task = Some(cx.spawn(async move |this, cx| {
            if delay {
                // Arrow keys move fast; only load where the cursor settles.
                cx.background_executor().timer(Duration::from_millis(90)).await;
            }
            let loaded = cx
                .background_spawn(async move {
                    crate::preview_client::with_render_scope(scope, generation, || {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(load))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match loaded {
                    Ok(loaded) => done(this, loaded, cx),
                    Err(_) => this.set_content(Content::Note(tr("Файл не удалось прочитать").into())),
                }
                cx.notify();
            });
        }));
    }

    /// Renders the model in the background; one render at a time.
    fn render_model(&mut self, cx: &mut Context<Self>) {
        let Content::Model(m) = &mut self.content else { return };
        if m.rendering {
            m.dirty = true;
            return;
        }
        m.rendering = true;
        let (mesh, view, generation) = (m.mesh.clone(), m.view, self.generation);
        cx.spawn(async move |this, cx| {
            let bgra = cx
                .background_spawn(async move { crate::model3d::render(&mesh, view, MODEL_PX, [190, 198, 212]) })
                .await;
            let image = to_image((MODEL_PX, MODEL_PX, bgra));
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    if let Some(image) = image {
                        cx.drop_image(image, None);
                    }
                    return;
                }
                let Content::Model(m) = &mut this.content else { return };
                if let Some(old) = std::mem::replace(&mut m.image, image) {
                    cx.drop_image(old, None);
                }
                let Content::Model(m) = &mut this.content else { return };
                m.rendering = false;
                if std::mem::take(&mut m.dirty) {
                    this.render_model(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_model(&mut self, mesh: crate::model3d::Mesh, cx: &mut Context<Self>) {
        let s = mesh.size();
        let info = trf("Треугольников: {} · {} × {} × {}", &[&mesh.tris.len(), &fs::decimal(f64::from(s[0]), 1), &fs::decimal(f64::from(s[1]), 1), &fs::decimal(f64::from(s[2]), 1)]);
        self.set_content(Content::Model(ModelState {
            mesh: Arc::new(mesh),
            view: Default::default(),
            image: None,
            info,
            rendering: false,
            dirty: false,
            drag: None,
        }));
        self.render_model(cx);
    }

    /// Renders the current PDF page in the background; one render at a time.
    fn render_pdf(&mut self, cx: &mut Context<Self>) {
        let Content::Pdf(p) = &mut self.content else { return };
        if p.rendering {
            p.dirty = true;
            return;
        }
        p.rendering = true;
        let (path, page, doc, scope, generation) = (p.path.clone(), p.page, p.doc, self.render_scope, self.generation);
        cx.spawn(async move |this, cx| {
            let page_image = cx
                .background_spawn(async move {
                    crate::preview_client::with_render_scope(scope, generation, || {
                        std::panic::catch_unwind(|| {
                            if doc {
                                viewers::docrender::render_page(&path, page, PAGE_PX)
                            } else {
                                viewers::pdf::render_page(&path, page, PAGE_PX)
                            }
                        })
                        .unwrap_or_else(|_| Err(tr("Страница не отрисовалась").into()))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if page_image.as_ref().err().is_some_and(|e| crate::preview_client::is_stale_error(e)) {
                    // Stale page request: keep the image already shown.
                    let retry = {
                        let Content::Pdf(p) = &mut this.content else { return };
                        p.rendering = false;
                        std::mem::take(&mut p.dirty)
                    };
                    if retry {
                        this.render_pdf(cx);
                    }
                    return;
                }
                this.drop_detail();
                let Content::Pdf(p) = &mut this.content else { return };
                p.rendering = false;
                match page_image.ok().and_then(to_image) {
                    Some(image) => {
                        if let Some(old) = p.image.replace(image) {
                            cx.drop_image(old, None);
                        }
                    }
                    None => {
                        if let Some(old) = p.image.take() {
                            cx.drop_image(old, None);
                        }
                    }
                }
                let Content::Pdf(p) = &mut this.content else { return };
                if std::mem::take(&mut p.dirty) {
                    this.render_pdf(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn turn_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Content::Pdf(p) = &mut self.content else { return };
        let next = (p.page as isize + delta).clamp(0, p.pages.saturating_sub(1) as isize) as usize;
        if next != p.page {
            p.page = next;
            self.loupe = Loupe::default();
            self.drop_detail();
            self.render_pdf(cx);
            cx.notify();
        }
    }

    /// Starts showing frames of `player`: a loop picks up new ones.
    fn show_video(&mut self, player: crate::player::Player, poster: Option<Option<Arc<RenderImage>>>, cx: &mut Context<Self>) {
        // `poster`: Some for music (with its cover, if any), None for video.
        if self.quick && PreviewSettings::get(cx).look_autoplay {
            player.toggle_pause();
        }
        self.set_content(Content::Video(VideoState {
            player,
            audio: poster.is_some(),
            poster: poster.flatten(),
            image: None,
            seen: 0,
            shown_state: (-1, true, false, -1),
            frame_box: Default::default(),
            bar_box: Default::default(),
            scrubbing: false,
            volume: last_volume(),
        }));
        let generation = self.generation;
        self._task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(15)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return false;
                    }
                    let Content::Video(v) = &mut this.content else { return false };
                    let frames = v.player.frames();
                    if frames == v.seen {
                        // The controls follow time, pause, mute and volume.
                        let s = v.player.state();
                        let now = (s.pos as i64, s.paused, s.muted, s.volume.round() as i64);
                        if now != v.shown_state {
                            v.shown_state = now;
                            v.volume = s.volume;
                            cx.notify();
                        }
                        return true;
                    }
                    v.seen = frames;
                    if let Some(e) = v.player.error() {
                        let msg = if v.audio {
                            trf("Аудио не воспроизводится: {}", &[&crate::i18n::say(&e)])
                        } else {
                            trf("Видео не воспроизводится: {}", &[&crate::i18n::say(&e)])
                        };
                        this.set_content(Content::Note(msg.into()));
                        cx.notify();
                        return false;
                    }
                    if let Some(image) = v.player.take_frame().and_then(to_image)
                        && let Some(old) = v.image.replace(image)
                    {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Shows a file listed in the archive browser, with a way back.
    fn open_in_archive(&mut self, path: PathBuf, entry: Entry, cx: &mut Context<Self>) {
        let (Content::Archive(view), Some(item)) = (&self.content, self.item.clone()) else { return };
        let back = (item.0, item.1, view.inner.clone());
        self.show_item(Some((path, entry)), cx);
        self.back = Some(back);
    }

    /// Back from a file of the archive browser to the archive.
    fn back_to_archive(&mut self, cx: &mut Context<Self>) {
        let Some((path, entry, inner)) = self.back.take() else { return };
        self.show_item(Some((path.clone(), entry)), cx);
        self.pending_inner = Some((path, inner));
    }

    /// Shows `item` (the active pane's cursor entry), loading in the background.
    pub fn show(&mut self, item: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        // Still on the archive a file of which is shown: stay on that file.
        let key = item.as_ref().map(|(p, e)| (p.clone(), e.modified));
        if let Some((p, e, _)) = &self.back {
            if key == Some((p.clone(), e.modified)) {
                return;
            }
            self.back = None;
        }
        self.show_item(item, cx);
    }

    fn show_item(&mut self, item: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        let key = item.as_ref().map(|(p, e)| (p.clone(), e.modified));
        let forced = std::mem::take(&mut self.force_reload);
        if key == self.shown && !forced {
            return;
        }
        // If we are already walking this exact folder, don't cancel and restart
        // from scratch just because its mtime ticked (e.g. `.git`, active builds, logs).
        if let Some((path, entry)) = &item
            && entry.is_dir
            && self.shown.as_ref().is_some_and(|(p, _)| p == path)
            && matches!(&self.content, Content::Folder(stats) if !stats.lock().unwrap_or_else(|e| e.into_inner()).done)
        {
            self.shown = key;
            self.entry = Some(entry.clone());
            self.item = item;
            self.hex_mode = false;
            self.hex_path = None;
            return;
        }
        // An external edit of the file already shown keeps the reader in place
        // (text offset, active find query); another file starts at the top.
        let same_path = match (&self.shown, &key) {
            (Some((old, _)), Some((new, _))) => old == new,
            _ => false,
        };
        let saved_scroll = if same_path { Some(self.text_scroll.offset()) } else { None };
        let saved_stream_scroll = if same_path {
            match &self.content {
                Content::Stream(view) => Some(view.scroll.0.borrow().base_handle.offset()),
                _ => None,
            }
        } else {
            None
        };
        if same_path {
            self.pending_scroll = saved_scroll;
            self.pending_stream_scroll = saved_stream_scroll;
            self.find_follow = false;
        } else {
            self.pending_scroll = Some(Point::default());
            self.pending_stream_scroll = None;
            self.find_open = false;
            self.find_query.clear();
            self.find_matches.clear();
            self.find_text.clear();
            self.find_active = 0;
            self.find_follow = true;
            self.clear_find_input = true;
            self.hex_mode = false;
            self.hex_path = None;
        }
        self.back = None;
        self.pending_inner = None;
        self.shown = key;
        self.item = item.clone();
        self.info = Vec::new();
        // Stop the walk of a folder shown before.
        self._walk = None;
        self._task = None;
        let Some((path, entry)) = item else {
            self.entry = None;
            self.hex_path = None;
            self.set_content(Content::Empty);
            cx.notify();
            return;
        };
        #[cfg(windows)]
        if !entry.is_dir && folderfox_win::syncroots::is_placeholder_path(&path) {
            self.entry = Some(entry);
            self.hex_path = None;
            self.set_content(Content::Note(
                tr("Файл хранится только в облаке (плейсхолдер) — предпросмотр пропущен без скачивания").into(),
            ));
            cx.notify();
            return;
        }
        self.entry = Some(entry.clone());
        let settings = PreviewSettings::get(cx);
        let mut kind = Kind::of(&entry, &path);
        if kind == Kind::Markdown && !settings.on("markdown") {
            kind = Kind::Text;
        }
        // Files inside archives and on phones have no file system path: only
        // folders (listed through FolderFox) and shell thumbnails work there,
        // unless archive files are unpacked for the preview.
        let packed = fs::archive::split(&path).filter(|(_, inner)| !inner.is_empty());
        let virtual_path = entry.full().is_some() || fs::is_shell_path(&path) || packed.is_some();
        let can_hex = !entry.is_dir
            && !virtual_path
            && !fs::is_home(&path)
            && !crate::gvfs::is_uri(&path)
            && !crate::cloud_vfs::is_cloud(&path);
        self.hex_path = can_hex.then(|| path.clone());
        if self.hex_mode && can_hex {
            self.load_hex(path, cx);
            cx.notify();
            return;
        }
        let unpack = packed.filter(|_| settings.archive_files && !entry.is_dir && entry.full().is_none());
        if virtual_path && unpack.is_none() && !matches!(kind, Kind::Folder | Kind::Shell) {
            kind = Kind::Shell;
        }
        if !settings.on(kind.key()) {
            self.set_content(Content::None);
            cx.notify();
            return;
        }
        let base_limit = settings.max_mb.saturating_mul(1 << 20);
        let effective_limit = kind.size_limit(base_limit).or_else(|| unpack.as_ref().and(Some(base_limit).filter(|&l| l > 0)));
        if let Some(limit) = effective_limit
            && entry.size > limit
        {
            self.set_content(Content::Note(
                trf("Файл больше {} — предпросмотр пропущен (Настройки → Предпросмотр)", &[&fs::format_size(limit)])
                .into(),
            ));
            cx.notify();
            return;
        }
        if let Some((arc, inner)) = unpack {
            let unpack_limit = if base_limit > 0 { base_limit } else { 4 << 30 };
            self.set_content(Content::Loading);
            let key = self.shown.clone();
            self._task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(90)).await;
                let file = cx
                    .background_spawn(async move {
                        std::panic::catch_unwind(|| unpack_for_preview(&arc, &inner, unpack_limit))
                            .unwrap_or_else(|_| Err(tr("Файл не удалось прочитать").into()))
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.shown != key {
                        return;
                    }
                    match file {
                        Ok(file) => this.show_kind(file, entry, kind, false, cx),
                        Err(e) => this.set_content(Content::Note(trf("Не удалось распаковать: {}", &[&crate::i18n::say(&e)]).into())),
                    }
                    cx.notify();
                });
            }));
            cx.notify();
            return;
        }
        self.show_kind(path, entry, kind, virtual_path, cx);
        cx.notify();
    }

    /// Starts the view of `kind` for the file at `path` (a real file, or
    /// a virtual one when `virtual_path`).
    fn show_kind(&mut self, path: PathBuf, entry: Entry, kind: Kind, virtual_path: bool, cx: &mut Context<Self>) {
        let settings = PreviewSettings::get(cx);
        let ext = entry.ext;
        let theme = cx.theme();
        let dark = theme.is_dark();
        let fg = rgb_of(theme.foreground);
        match kind {
            Kind::Folder => self.show_folder(path, cx),
            Kind::Model => self.load(
                false,
                move || crate::model3d::load(&path, &ext),
                |this, loaded, cx| match loaded {
                    Ok(mesh) => this.show_model(mesh, cx),
                    Err(e) => this.set_content(Content::Note(trf("Модель не открылась: {}", &[&crate::i18n::say(&e)]).into())),
                },
                cx,
            ),
            Kind::Step => self.load(
                false,
                move || viewers::step::load(&path),
                |this, (info, mesh), cx| {
                    this.info = info;
                    match mesh {
                        Ok(mesh) => this.show_model(mesh, cx),
                        Err(e) if crate::preview_client::is_stale_error(&e) => {}
                        Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                    }
                },
                cx,
            ),
            Kind::Pdf => self.load(
                true,
                move || viewers::pdf::info(&path).map(|i| (path, i)),
                |this, loaded, cx| match loaded {
                    Ok((path, (pages, info))) if pages > 0 => {
                        this.info = info;
                        this.set_content(Content::Pdf(PdfState {
                            path,
                            doc: false,
                            pages,
                            page: 0,
                            image: None,
                            rendering: false,
                            dirty: false,
                        }));
                        this.render_pdf(cx);
                    }
                    Ok((_, (_, info))) => {
                        this.info = info;
                        this.set_content(Content::Note(tr("Пустой документ PDF").into()));
                    }
                    Err(e) if crate::preview_client::is_stale_error(&e) => {}
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            ),
            Kind::Svg => {
                let sharp = Sharp::Svg(path.clone());
                self.load_picture(move || viewers::svg::render(&path, PAGE_PX), Some(sharp), cx)
            }
            Kind::Figma => {
                let sharp = Sharp::Figma(path.clone());
                self.load_picture(move || viewers::figma::render(&path, PAGE_PX), Some(sharp), cx)
            }
            Kind::Psd => self.load_picture_or_thumb(path.clone(), move || viewers::psd::load(&path), cx),
            Kind::Raw => self.load_picture_or_thumb(path.clone(), move || viewers::raw::load(&path), cx),
            Kind::Font => {
                let color = [(fg >> 16) as u8, (fg >> 8) as u8, fg as u8];
                self.load_picture(move || viewers::font::load(&path, color), None, cx)
            }
            Kind::Image => {
                // Decoded here at full size for the loupe; files it
                // cannot read through system thumbnails.
                let thumb = path.clone();
                self.load(
                    true,
                    move || match decode_image(&path) {
                        Ok(found) => Ok(found),
                        Err(_) => Err(image_info(&path)),
                    },
                    move |this, loaded, cx| match loaded {
                        Ok((frames, info, sharp)) => {
                            this.info = info;
                            this.set_content(frames_to_image(frames).map(Content::Picture).unwrap_or(Content::None));
                            this.sharp = sharp;
                        }
                        Err(info) => this.load_thumb(thumb, info, cx),
                    },
                    cx,
                )
            }
            Kind::Archive => self.load(
                true,
                move || {
                    let overview = fs::archive::overview(&path).map_err(|e| e.to_string())?;
                    let entries = fs::archive::list(&path, "").map_err(|e| e.to_string())?;
                    Ok::<_, String>((path, overview, entries))
                },
                |this, loaded, cx| match loaded {
                    Ok((arc, overview, entries)) => {
                        this.set_content(Content::Archive(ArchiveView {
                            arc,
                            inner: String::new(),
                            overview,
                            entries: sorted(entries),
                            selected: None,
                        }));
                        // Back from one of its files: the folder it was in.
                        let pending = this.pending_inner.take();
                        if let (Some((p, inner)), Content::Archive(view)) = (pending, &this.content)
                            && p == view.arc
                            && !inner.is_empty()
                        {
                            this.archive_enter(inner, cx);
                        }
                    }
                    Err(e) => this.set_content(Content::Note(trf("Архив не открылся: {}", &[&crate::i18n::say(&e)]).into())),
                },
                cx,
            ),
            Kind::Office => {
                if cfg!(windows) && settings.office_system && crate::prevhandler::available(&ext) {
                    // Handlers start whole programs: only where the cursor settles.
                    self.set_content(Content::Loading);
                    self._task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(150)).await;
                        let _ = this.update(cx, |this, cx| {
                            this.set_content(Content::HandlerPending(path));
                            cx.notify();
                        });
                    }));
                } else if viewers::docrender::EXTS.contains(&ext.as_str()) {
                    self.load_pages(path, ext, cx);
                } else {
                    self.load_document(path, ext, cx);
                }
            }
            Kind::Email => self.load(
                true,
                move || viewers::eml::load(&path),
                |this, loaded, cx| match loaded {
                    Ok(email) => {
                        this.set_content(Content::Email(email));
                        this.refresh_find(cx, false);
                    }
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            ),
            Kind::Torrent => self.load(
                true,
                move || viewers::torrent::load(&path),
                |this, loaded, _cx| match loaded {
                    Ok(info) => this.set_content(Content::Torrent(info)),
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            ),
            Kind::Audio => {
                // Played through mpv too when it is there; tags and cover first.
                let play = settings.player && !virtual_path && crate::player::available();
                let file = path.clone();
                self.load(
                true,
                move || {
                    let (info, cover) = viewers::audio::load(&path)?;
                    let (cover, sharp) = match cover.map(split_picture) {
                        Some((c, s)) => (Some(c), s),
                        None => (None, None),
                    };
                    Ok::<_, String>((info, cover, sharp))
                },
                move |this, loaded, cx| match loaded {
                    Ok((info, cover, sharp)) => {
                        this.info = info;
                        let cover = cover.and_then(to_image);
                        if play {
                            match crate::player::Player::open(&file, last_volume(), false) {
                                Ok(player) => return this.show_video(player, Some(cover), cx),
                                Err(e) => this.info.push((tr("Плеер").into(), crate::i18n::say(&e))),
                            }
                        }
                        this.set_content(match cover {
                            Some(image) => Content::Picture(image),
                            None => Content::None,
                        });
                        this.sharp = sharp;
                    }
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            )
            }
            Kind::Video => {
                let (p, key) = (path.clone(), self.shown.clone());
                if settings.player && !virtual_path && crate::player::available() {
                    // Only where the cursor settles: each player is a whole mpv.
                    self.set_content(Content::Loading);
                    let video = path;
                    self._task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(150)).await;
                        let _ = this.update(cx, |this, cx| {
                            match crate::player::Player::open(&video, last_volume(), true) {
                                Ok(player) => this.show_video(player, None, cx),
                                Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                            }
                            cx.notify();
                        });
                    }));
                } else {
                    if settings.player && !crate::player::available() {
                        self.info.push((tr("Плеер").into(), tr("для воспроизведения установите mpv (libmpv)").into()));
                    }
                    self.load_thumb(path, Vec::new(), cx);
                }
                // Details arrive separately from the frame.
                cx.spawn(async move |this, cx| {
                    let info = cx
                        .background_spawn(async move {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| media_info(&p))).unwrap_or_default()
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.shown != key {
                            return;
                        }
                        // After a note the frame loader may have added.
                        let notes: Info = std::mem::take(&mut this.info);
                        this.info = info;
                        this.info.extend(notes);
                        cx.notify();
                    });
                })
                .detach();
            }
            Kind::Exe => {
                let (p, key) = (path.clone(), self.shown.clone());
                self.load_thumb(path, Vec::new(), cx);
                cx.spawn(async move |this, cx| {
                    let info = cx
                        .background_spawn(async move {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| viewers::exe::info(&p)))
                                .unwrap_or_else(|_| Err(tr("Файл не удалось прочитать").into()))
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.shown != key {
                            return;
                        }
                        match info {
                            Ok(info) => this.info = info,
                            Err(e) => this.info = vec![(tr("Программа").into(), crate::i18n::say(&e))],
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            Kind::Text | Kind::Markdown => self.load_text(path, ext, kind == Kind::Markdown, &settings, dark, cx),
            Kind::Shell => {
                // Unknown files: text if it looks like text, else the thumbnail.
                if settings.on("text") && !virtual_path {
                    self.load_text(path, ext, false, &settings, dark, cx);
                } else {
                    self.load_thumb(path, Vec::new(), cx);
                }
            }
        }
    }

    fn show_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(stats) = cached_stats(&path) {
            self.set_content(Content::Folder(stats));
            return;
        }
        let stats = Arc::new(Mutex::new(FolderStats::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        self._walk = Some(Cancel(cancel.clone()));
        self.set_content(Content::Folder(stats.clone()));
        let walk_stats = stats.clone();
        if std::thread::Builder::new()
            .name("folderfox-folder-size".into())
            .spawn(move || walk(path, walk_stats, cancel))
            .is_err()
        {
            stats.lock().unwrap_or_else(|e| e.into_inner()).done = true;
            return;
        }
        // Redraw the counters while the walk runs.
        self._task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let done = stats.lock().unwrap_or_else(|e| e.into_inner()).done;
                if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                    break;
                }
            }
        }));
    }

    fn load_picture(
        &mut self,
        load: impl FnOnce() -> Result<(Bgra, Info), String> + Send + 'static,
        sharp: Option<Sharp>,
        cx: &mut Context<Self>,
    ) {
        self.load(
            true,
            move || {
                load().map(|(bgra, info)| {
                    let (bgra, own) = split_picture(bgra);
                    (bgra, info, own)
                })
            },
            move |this, loaded, _| match loaded {
                Ok((bgra, info, own)) => {
                    this.info = info;
                    this.set_content(to_image(bgra).map(Content::Picture).unwrap_or(Content::None));
                    this.sharp = sharp.or(own);
                }
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
            },
            cx,
        );
    }

    /// Own reader first; if it fails, the shell thumbnail with the error noted.
    fn load_picture_or_thumb(
        &mut self,
        path: PathBuf,
        load: impl FnOnce() -> Result<(Bgra, Info), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.load(
            true,
            move || {
                load().map(|(bgra, info)| {
                    let (bgra, sharp) = split_picture(bgra);
                    (bgra, info, sharp)
                })
            },
            move |this, loaded, cx| match loaded {
                Ok((bgra, info, sharp)) => {
                    this.info = info;
                    this.set_content(to_image(bgra).map(Content::Picture).unwrap_or(Content::None));
                    this.sharp = sharp;
                }
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                Err(e) => this.load_thumb(path, vec![(tr("Предпросмотр").into(), crate::i18n::say(&e))], cx),
            },
            cx,
        );
    }

    fn load_thumb(&mut self, path: PathBuf, info: Info, cx: &mut Context<Self>) {
        self.info.extend(info);
        self.set_content(Content::Loading);
        self._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(90)).await;
            let image = if crate::cloud_vfs::is_cloud(&path) {
                cloud_thumbnail(path.clone(), PREVIEW_THUMB).await
            } else {
                thumbnail(path.clone(), PREVIEW_THUMB).await
            };
            let _ = this.update(cx, |this, cx| {
                let found = image.is_some();
                this.set_content(match image {
                    Some(i) => {
                        let s = i.size(0);
                        let icon = i.as_bytes(0).is_some_and(|b| looks_like_icon(s.width.0 as u32, s.height.0 as u32, b));
                        if icon { Content::Icon(i) } else { Content::Picture(i) }
                    }
                    None => Content::None,
                });
                if found && thumb_grows(&path) && matches!(this.content, Content::Picture(_)) {
                    this.sharp = Some(Sharp::Thumb(path));
                }
                cx.notify();
            });
        }));
    }

    fn load_text(
        &mut self,
        path: PathBuf,
        ext: String,
        markdown: bool,
        settings: &PreviewSettings,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let highlight = settings.on("highlight") && !markdown;
        let shell = settings.on("shell");
        let thumb_path = path.clone();
        self.load(
            true,
            move || {
                if !markdown {
                    let known = TEXT_EXTS.contains(&ext.as_str()) || is_text_name(&path);
                    if let viewers::textstream::Open::Stream(s) = viewers::textstream::open(&path, known, STREAM_MIN) {
                        return Loaded::Stream(s);
                    }
                }
                let Some((text, truncated)) = read_text(&path, &ext) else { return Loaded::Nothing };
                if !markdown && matches!(ext.as_str(), "csv" | "tsv") {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let delimiter = sniff_delimiter(&text, &ext);
                    return Loaded::Sheet(delimited_sheet(&name, &text, delimiter));
                }
                let spans = if highlight {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    viewers::code::highlight(&text, &name, &ext, dark).map(Arc::new)
                } else {
                    None
                };
                Loaded::Text((text, truncated), spans)
            },
            move |this, loaded, cx| match loaded {
                Loaded::Stream(stream) => this.show_stream(stream, cx),
                Loaded::Text((text, truncated), _) if markdown => {
                    let state = cx.new(|cx| TextViewState::markdown(&text, cx));
                    this.set_content(Content::Markdown { truncated, state });
                    if let Content::Markdown { state, .. } = &this.content {
                        let state = state.clone();
                        let sub = cx.observe(&state, |this, state, cx| {
                            let current =
                                matches!(&this.content, Content::Markdown { state: cur, .. } if cur.entity_id() == state.entity_id());
                            if !current {
                                return;
                            }
                            let rendered = state.read(cx).rendered_text().as_str().to_string();
                            if rendered == this.find_text {
                                return;
                            }
                            this.refresh_find(cx, this.find_follow);
                        });
                        this._markdown_sub = Some(sub);
                    }
                    this.refresh_find(cx, false);
                }
                Loaded::Text((text, truncated), spans) => {
                    this.set_content(Content::Text { text: text.into(), truncated, spans });
                    this.refresh_find(cx, false);
                }
                Loaded::Sheet(sheet) => {
                    this.set_content(Content::Document { doc: viewers::office::Doc::Sheets(vec![sheet]), sheet: 0 });
                    this.refresh_find(cx, false);
                }
                Loaded::Nothing if shell => this.load_thumb(thumb_path, Vec::new(), cx),
                Loaded::Nothing => this.set_content(Content::None),
            },
            cx,
        );
    }

    /// Loads the start of the current local file as a hex + ASCII dump.
    fn load_hex(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.load(
            false,
            move || viewers::hex::load_slice(&path, 0, viewers::hex::DEFAULT_LIMIT),
            |this, loaded, _| match loaded {
                Ok((text, total, truncated)) => {
                    this.set_content(Content::Hex { text: text.into(), total, truncated });
                }
                Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
            },
            cx,
        );
    }

    /// Switches the current local file between its normal preview and hex.
    fn toggle_hex(&mut self, cx: &mut Context<Self>) {
        if self.hex_path.is_none() {
            return;
        }
        self.hex_mode = !self.hex_mode;
        self.text_scroll.set_offset(Point::default());
        self.force_reload = true;
        let item = self.item.clone();
        let back = self.back.take();
        self.show_item(item, cx);
        self.back = back;
        cx.notify();
    }

    /// Shows a streamed text file; a task repaints it while it is indexed.
    fn show_stream(&mut self, stream: Arc<viewers::textstream::TextStream>, cx: &mut Context<Self>) {
        let watched = stream.clone();
        let mut last_lines = watched.lines();
        let mut last_done = watched.is_done();
        let mut last_pending = watched.pending();
        let mut last_loaded = watched.blocks_loaded();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let busy = !watched.is_done() || watched.pending() > 0 || watched.blocks_loaded() == 0;
                let wait = if busy { 80 } else { 1000 };
                cx.background_executor().timer(Duration::from_millis(wait)).await;
                let w = watched.clone();
                let changed = cx.background_spawn(async move { w.refresh() }).await;
                let lines = watched.lines();
                let done = watched.is_done();
                let pending = watched.pending();
                let loaded = watched.blocks_loaded();
                let dirty = changed
                    || lines != last_lines
                    || done != last_done
                    || pending != last_pending
                    || loaded != last_loaded;
                last_lines = lines;
                last_done = done;
                last_pending = pending;
                last_loaded = loaded;
                if dirty && this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        self.set_content(Content::Stream(StreamView {
            stream,
            scroll: UniformListScrollHandle::new(),
            search_input: None,
            search_sub: None,
            search_status: None,
            current_match: None,
            _search_task: None,
            _search_cancel: None,
            _poll: poll,
        }));
    }

    /// Ensures `StreamView` has its lazy search/jump `InputState` once a `Window` is available.
    fn ensure_stream_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Content::Stream(view) = &mut self.content else { return };
        if view.search_input.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск или :строка…")));
        let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let query = input.read(cx).value().to_string();
                this.stream_submit_query(&query, false, cx);
            }
        });
        view.search_input = Some(input);
        view.search_sub = Some(sub);
    }

    fn stream_submit_query(&mut self, query: &str, backwards: bool, cx: &mut Context<Self>) {
        let trimmed = query.trim();
        let Content::Stream(view) = &mut self.content else { return };
        if let Some(cancel) = view._search_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        view._search_task = None;
        if trimmed.is_empty() {
            view.current_match = None;
            view.search_status = None;
            cx.notify();
            return;
        }
        if let Some(rest) = trimmed.strip_prefix(':')
            && let Ok(num) = rest.trim().parse::<usize>()
        {
            let total = view.stream.lines();
            if total > 0 {
                let target = num.saturating_sub(1).min(total - 1);
                view.current_match = Some(target);
                view.search_status = Some(trf("Строка {}", &[&(target + 1)]));
                view.scroll.scroll_to_item(target, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        }
        let stream = view.stream.clone();
        let total = stream.lines();
        if total == 0 {
            return;
        }
        let from_line = match view.current_match {
            Some(cur) if !backwards => (cur + 1) % total,
            Some(cur) if backwards => cur.checked_sub(1).unwrap_or(total - 1),
            _ if backwards => total - 1,
            _ => 0,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        view._search_cancel = Some(cancel.clone());
        view.search_status = Some(tr("Поиск…").to_string());
        let needle = trimmed.to_string();
        let generation = self.generation;
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { stream.find_line(&needle, from_line, backwards, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let Content::Stream(view) = &mut this.content else { return };
                match found {
                    Some(idx) => {
                        view.current_match = Some(idx);
                        view.search_status = Some(trf("Строка {}", &[&(idx + 1)]));
                        view.scroll.scroll_to_item(idx, ScrollStrategy::Center);
                    }
                    None => {
                        view.search_status = Some(tr("Не найдено").to_string());
                    }
                }
                cx.notify();
            });
        });
        view._search_task = Some(task);
        cx.notify();
    }

    /// Word and PowerPoint as real pages; on failure FolderFox's text view.
    fn load_pages(&mut self, path: PathBuf, ext: String, cx: &mut Context<Self>) {
        let fallback = path.clone();
        self.load(
            true,
            move || viewers::docrender::open(&path).map(|i| (path, i)),
            move |this, loaded, cx| match loaded {
                Ok((path, (pages, info))) if pages > 0 => {
                    this.info = info;
                    this.set_content(Content::Pdf(PdfState {
                        path,
                        doc: true,
                        pages,
                        page: 0,
                        image: None,
                        rendering: false,
                        dirty: false,
                    }));
                    this.render_pdf(cx);
                }
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                _ => this.load_document(fallback, ext, cx),
            },
            cx,
        );
    }

    /// Opens a folder inside the archive shown ("" = the top).
    fn archive_enter(&mut self, inner: String, cx: &mut Context<Self>) {
        let Content::Archive(view) = &self.content else { return };
        let (arc, generation) = (view.arc.clone(), self.generation);
        let target = inner.clone();
        cx.spawn(async move |this, cx| {
            let listed = cx.background_spawn(async move { fs::archive::list(&arc, &target) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if let (Content::Archive(view), Ok(entries)) = (&mut this.content, listed) {
                    view.inner = inner;
                    view.entries = sorted(entries);
                    view.selected = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn load_document(&mut self, path: PathBuf, ext: String, cx: &mut Context<Self>) {
        let thumb_path = path.clone();
        self.load(
            true,
            move || viewers::office::load(&path, &ext),
            move |this, loaded, cx| match loaded {
                Ok((doc, info)) => {
                    this.info = info;
                    this.set_content(Content::Document { doc, sheet: 0 });
                    this.refresh_find(cx, false);
                }
                // Legacy formats without a handler: at least the thumbnail.
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                Err(e) => this.load_thumb(thumb_path, vec![(tr("Документ").into(), crate::i18n::say(&e))], cx),
            },
            cx,
        );
    }

    /// Starts Explorer's preview handler now that the window is at hand.
    fn start_handler(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let ext = self.entry.as_ref().map(|e| e.ext.clone()).unwrap_or_default();
        let theme = cx.theme();
        let colors = (rgb_of(theme.background), rgb_of(theme.foreground));
        let (tx, rx) = futures::channel::oneshot::channel();
        let fallback = |this: &mut Self, path: PathBuf, ext: String, cx: &mut Context<Self>| {
            if viewers::docrender::EXTS.contains(&ext.as_str()) {
                this.load_pages(path, ext, cx);
            } else {
                this.load_document(path, ext, cx);
            }
        };
        match crate::prevhandler::Host::open(window, path.clone(), &ext, colors, tx) {
            Some(host) => {
                self.set_content(Content::Handler(Rc::new(host)));
                self._task = Some(cx.spawn(async move |this, cx| {
                    let result = rx.await.unwrap_or_else(|_| Err(tr("Обработчик предпросмотра не ответил").into()));
                    if let Err(e) = result {
                        let _ = this.update(cx, |this, cx| {
                            this.info.push(("Windows".into(), e));
                            if viewers::docrender::EXTS.contains(&ext.as_str()) {
                                this.load_pages(path, ext, cx);
                            } else {
                                this.load_document(path, ext, cx);
                            }
                            cx.notify();
                        });
                    }
                }));
            }
            None => fallback(self, path, ext, cx),
        }
    }
}


/// What the background part of the text preview produced.
enum Loaded {
    Stream(Arc<viewers::textstream::TextStream>),
    Text((String, bool), Option<Arc<Vec<viewers::code::Span>>>),
    /// A CSV/TSV file shown as a table.
    Sheet(viewers::office::Sheet),
    Nothing,
}

/// The start of a text file, for known text extensions or any small file
/// without NUL bytes: (text, truncated).
fn read_text(path: &Path, ext: &str) -> Option<(String, bool)> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; TEXT_LIMIT + 1];
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(_) => return None,
        }
    }
    buf.truncate(len);
    let known = TEXT_EXTS.contains(&ext) || ext == "md" || ext == "markdown" || is_text_name(path);
    let sniff = &buf[..buf.len().min(8192)];
    let utf16_le = buf.starts_with(&[0xFF, 0xFE]);
    let utf16_be = buf.starts_with(&[0xFE, 0xFF]);
    let utf16 = utf16_le || utf16_be;
    let valid_utf8_prefix = match std::str::from_utf8(sniff) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    if !known && !utf16 && (buf.is_empty() || sniff.contains(&0) || !valid_utf8_prefix) {
        return None;
    }
    let mut truncated = buf.len() > TEXT_LIMIT;
    buf.truncate(TEXT_LIMIT);
    let text = if utf16_le {
        let units: Vec<u16> = buf[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else if utf16_be {
        let units: Vec<u16> = buf[2..].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        let mut raw = buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf);
        if truncated && let Err(e) = std::str::from_utf8(raw)
            && e.error_len().is_none()
            && raw.len() - e.valid_up_to() <= 3
        {
            raw = &raw[..e.valid_up_to()];
        }
        String::from_utf8_lossy(raw).into_owned()
    };
    let mut text = text.replace("\r\n", "\n").replace('\t', "    ");
    if let Some((cut, _)) = text.match_indices('\n').nth(TEXT_LINES) {
        text.truncate(cut);
        truncated = true;
    }
    Some((text, truncated))
}

/// Pixel size of a raster image from its header.
fn image_info(path: &Path) -> Info {
    image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.into_dimensions().ok())
        .map(|(w, h)| vec![(tr("Разрешение").to_string(), format!("{w} × {h}"))])
        .unwrap_or_default()
}

/// "1:02:03" or "2:03".
pub fn format_duration(secs: u64) -> String {
    viewers::util::format_duration(secs as f64)
}

/// Video duration, frame size, frame rate and bit rate: the shell property
/// system on Windows, `ffprobe` (if installed) elsewhere.
fn media_info(path: &Path) -> Info {
    #[cfg(windows)]
    {
        imp::media_info(path)
    }
    #[cfg(not(windows))]
    {
        let Some(ffprobe) = viewers::ffmpeg::find_tool("ffprobe") else { return Vec::new() };
        let mut cmd = std::process::Command::new(ffprobe);
        cmd.args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .arg("stream=width,height,codec_name,r_frame_rate:format=duration,bit_rate")
            .args(["-of", "default=noprint_wrappers=1"])
            .arg(path);
        let Some(out) = viewers::ffmpeg::run_captured(&mut cmd, Duration::from_secs(4), 64 * 1024) else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out);
        let get = |k: &str| {
            let prefix = format!("{k}=");
            text.lines().find_map(|l| l.strip_prefix(&prefix)).map(str::to_string).filter(|v| v != "N/A")
        };
        let mut info = Vec::new();
        if let Some(d) = get("duration").and_then(|d| d.parse::<f64>().ok()) {
            info.push((tr("Длительность").into(), format_duration(d as u64)));
        }
        if let (Some(w), Some(h)) = (get("width"), get("height")) {
            info.push((tr("Кадр").into(), format!("{w} × {h}")));
        }
        if let Some(fps) = get("r_frame_rate").and_then(|r| {
            let (a, b) = r.split_once('/')?;
            let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
            (b > 0.).then(|| a / b)
        }) {
            info.push((tr("Частота кадров").into(), trf("{} к/с", &[&fs::decimal(fps, 2)])));
        }
        if let Some(c) = get("codec_name") {
            info.push((tr("Кодек").into(), c));
        }
        if let Some(b) = get("bit_rate").and_then(|b| b.parse::<u64>().ok()) {
            info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&(b / 1000)])));
        }
        info
    }
}

/// Thumbnails for the tile and icon views, keyed by path and mtime. Evicted
/// images are freed across all windows immediately via GPUI `App::drop_image`.
pub struct ThumbCache {
    map: std::collections::HashMap<ThumbKey, (Option<Arc<RenderImage>>, u64)>,
    /// Lazy-compacted LRU timestamps `(key, stamp)` for O(1) amortized hits.
    order: std::collections::VecDeque<(ThumbKey, u64)>,
    clock: u64,
    /// Monotonic generation bumped by `clear_all()` so in-flight background
    /// thumbnail tasks started earlier discard their results instead of refilling RAM.
    generation: u64,
    /// Memory of the pictures in `map`.
    bytes: usize,
    /// LIFO waiting queue + O(1) membership set.
    queue: std::collections::VecDeque<ThumbKey>,
    queued: std::collections::HashSet<ThumbKey>,
    running: std::collections::HashSet<ThumbKey>,
    /// Files without a thumbnail, and when that was found out.
    failed: std::collections::HashMap<ThumbKey, std::time::Instant>,
}

type ThumbKey = (PathBuf, Option<SystemTime>);

struct GlobalThumbs(Entity<ThumbCache>);
impl Global for GlobalThumbs {}

/// The cache holds at most this many pictures and this much memory.
const THUMB_CACHE: usize = 600;
const THUMB_MEMORY: usize = 128 << 20;
/// Loading at once; more waiting than this were scrolled past.
const THUMB_RUN: usize = 8;
const THUMB_WAIT: usize = 400;
/// A file without a thumbnail is asked again after this time.
const THUMB_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
const THUMB_FAILED: usize = 5000;

fn thumb_bytes(image: &Option<Arc<RenderImage>>) -> usize {
    image.as_ref().and_then(|i| i.as_bytes(0)).map_or(0, <[u8]>::len)
}

impl ThumbCache {
    fn new_empty() -> Self {
        Self {
            map: Default::default(),
            order: Default::default(),
            clock: 0,
            generation: 0,
            bytes: 0,
            queue: Default::default(),
            queued: Default::default(),
            running: Default::default(),
            failed: Default::default(),
        }
    }

    pub fn init(cx: &mut App) {
        let cache = cx.new(|_| Self::new_empty());
        cx.set_global(GlobalThumbs(cache));
    }

    pub fn global(cx: &App) -> Entity<ThumbCache> {
        cx.global::<GlobalThumbs>().0.clone()
    }

    fn compact_order(&mut self) {
        let map = &self.map;
        self.order.retain(|(k, stamp)| map.get(k).is_some_and(|(_, s)| *s == *stamp));
    }

    /// Drops all cached thumbnail bitmaps and frees their GPU textures across all windows.
    /// Bumps `generation` so any in-flight background decode discards its result cleanly.
    pub fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        for (_, (image, _)) in self.map.drain() {
            if let Some(img) = image {
                cx.drop_image(img, None);
            }
        }
        self.order.clear();
        self.queue.clear();
        self.queued.clear();
        self.running.clear();
        self.failed.clear();
        self.bytes = 0;
    }

    fn enqueue(&mut self, key: ThumbKey) {
        if self.queued.insert(key.clone()) {
            self.queue.push_back(key);
            while self.queue.len() > THUMB_WAIT {
                if let Some(oldest) = self.queue.pop_front() {
                    self.queued.remove(&oldest);
                }
            }
        }
    }

    fn touch_hit(&mut self, key: &ThumbKey) -> Option<Option<Arc<RenderImage>>> {
        let (img, stamp_slot) = self.map.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        *stamp_slot = stamp;
        let out = img.clone();
        self.order.push_back((key.clone(), stamp));
        if self.order.len() > self.map.len().saturating_mul(2).saturating_add(64) {
            self.compact_order();
        }
        Some(out)
    }

    /// The thumbnail if loaded; otherwise starts loading it and returns None.
    pub fn get(
        &mut self,
        path: PathBuf,
        modified: Option<SystemTime>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let key = (path, modified);
        if let Some(hit) = self.touch_hit(&key) {
            return hit;
        }
        // Else every frame would start the decoder again.
        if self.failed.get(&key).is_some_and(|t| t.elapsed() < THUMB_RETRY) {
            return None;
        }
        if !self.running.contains(&key) {
            self.enqueue(key);
            self.start_next(cx);
        }
        None
    }

    fn start_next(&mut self, cx: &mut Context<Self>) {
        while self.running.len() < THUMB_RUN
            && let Some(key) = self.queue.pop_back()
        {
            self.queued.remove(&key);
            self.running.insert(key.clone());
            let generation = self.generation;
            cx.spawn(async move |this, cx| {
                let image = thumbnail_any(key.0.clone()).await;
                let _ = this.update(cx, |c, cx| {
                    c.finish_decode(generation, key, image, cx);
                });
            })
            .detach();
        }
    }

    fn finish_decode(
        &mut self,
        generation: u64,
        key: ThumbKey,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation {
            // Cache was cleared while this decode was in flight: drop GPU image and do not refill.
            if let Some(img) = image {
                cx.drop_image(img, None);
            }
            return;
        }
        self.running.remove(&key);
        self.start_next(cx);
        // A failed cloud thumbnail is remembered (until evicted or
        // the file changes), else every frame would retry it.
        let failed_cloud = image.is_none() && crate::cloud_vfs::is_cloud(&key.0);
        if image.is_some() || failed_cloud {
            let evicted = self.keep_returning_evicted(key, image);
            for img in evicted {
                cx.drop_image(img, None);
            }
            cx.notify();
        } else {
            if self.failed.len() >= THUMB_FAILED {
                self.failed.clear();
            }
            self.failed.insert(key, std::time::Instant::now());
        }
    }

    fn keep_returning_evicted(&mut self, key: ThumbKey, image: Option<Arc<RenderImage>>) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        self.bytes += thumb_bytes(&image);
        if let Some((old, _)) = self.map.insert(key.clone(), (image, stamp)) {
            self.bytes = self.bytes.saturating_sub(thumb_bytes(&old));
            evicted.extend(old);
        }
        self.order.push_back((key, stamp));
        while self.map.len() > 1 && (self.map.len() > THUMB_CACHE || self.bytes > THUMB_MEMORY) {
            let Some((old_key, old_stamp)) = self.order.pop_front() else { break };
            if self.map.get(&old_key).is_some_and(|(_, s)| *s == old_stamp)
                && let Some((img, _)) = self.map.remove(&old_key)
            {
                self.bytes = self.bytes.saturating_sub(thumb_bytes(&img));
                evicted.extend(img);
            }
        }
        if self.order.len() > self.map.len().saturating_mul(2).saturating_add(64) {
            self.compact_order();
        }
        evicted
    }

}

/// Shell thumbnails on Windows; elsewhere images decoded and scaled here.
async fn thumbnail_any(path: PathBuf) -> Option<Arc<RenderImage>> {
    if crate::cloud_vfs::is_cloud(&path) {
        return cloud_thumbnail(path, THUMB_SIZE as u32).await;
    }
    if cfg!(windows) {
        // Formats a plain Windows shows as an icon.
        let own = path.extension().is_some_and(|e| crate::photo_codecs::OWN_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str()));
        if !own {
            return thumbnail(path, THUMB_SIZE as u32).await;
        }
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    let p = path.clone();
    std::thread::spawn(move || {
        let decoded = viewers::util::thumbnail_path(&p, THUMB_SIZE as u32).ok();
        let _ = tx.send(decoded);
    });
    match rx.await.ok().flatten() {
        Some(bitmap) => to_image(bitmap),
        // Videos, PDFs, documents: the freedesktop thumbnails.
        None => thumbnail(path, THUMB_SIZE as u32).await,
    }
}

/// A picture of a cloud image: its small preview or the downloaded file,
/// decoded here on every platform (never the shell or freedesktop, which
/// would not understand the address).
async fn cloud_thumbnail(path: PathBuf, size: u32) -> Option<Arc<RenderImage>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let decoded = crate::cloud_vfs::thumbnail_source(&path).and_then(|local| {
            viewers::util::thumbnail_path(&local, size).ok()
        });
        let _ = tx.send(decoded);
    });
    to_image(rx.await.ok().flatten()?)
}

/// The shell's picture of `path`: the icon of a program. Needs a COM thread.
#[cfg(windows)]
pub fn shell_icon(path: &Path, size: u32) -> Option<Bgra> {
    imp::thumbnail(path, size)
}

/// The system's thumbnail (Windows shell, freedesktop cache and
/// thumbnailers on Linux); for videos without one a frame from ffmpeg.
async fn thumbnail(path: PathBuf, size: u32) -> Option<Arc<RenderImage>> {
    if crate::cloud_vfs::is_cloud(&path) {
        return None;
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    imp::request(path.clone(), size, tx);
    let bitmap = match rx.await.ok().flatten() {
        Some(b) => Some(b),
        None if is_video(&path) => {
            let (tx, rx) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(viewers::ffmpeg::frame(&path, size));
            });
            rx.await.ok().flatten()
        }
        None => None,
    };
    to_image(bitmap?)
}

fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| VIDEO_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("preview render");
        let _part = crate::perf::part("preview");
        // First: it may retire the sharp part drawn before.
        self.update_detail(window, cx);
        for image in self.retired.drain(..) {
            cx.drop_image(image, None);
        }
        if let Content::HandlerPending(path) = &self.content {
            let path = path.clone();
            self.start_handler(path, window, cx);
        }
        if matches!(self.content, Content::Stream(_)) {
            self.ensure_stream_input(window, cx);
        }
        if std::mem::take(&mut self.clear_find_input)
            && let Some(input) = self.find_input.clone()
        {
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            });
        }
        let settings = PreviewSettings::get(cx);
        let quick = self.quick;
        let hints = settings.hints && !quick;
        // A dialog drawn over the pane would hide behind the handler's window.
        let covered = window.has_active_dialog(cx);
        let theme = cx.theme();
        let (border, muted, fg, primary, find_bg) =
            (theme.border, theme.muted_foreground, theme.foreground, theme.primary, theme.muted);

        let big_icon = |icon: IconName| {
            div()
                .flex()
                .justify_center()
                .py_6()
                .child(Icon::new(icon).size_16().text_color(muted))
        };
        let note = |text: &str| div().text_xs().text_color(muted).child(text.to_string());
        let mut fills = false;
        let body: AnyElement = match &self.content {
            Content::Empty => div().text_sm().text_color(muted).child(tr("Выберите файл")).into_any_element(),
            Content::Loading | Content::HandlerPending(_) => {
                div().text_sm().text_color(muted).child(tr("Загрузка…")).into_any_element()
            }
            Content::Picture(image) => {
                fills = true;
                self.render_loupe(image, hints, cx)
            }
            Content::Icon(image) => div()
                .flex()
                .justify_center()
                .py_4()
                .child(img(image.clone()).size(crate::ui::s(64.)).object_fit(ObjectFit::Contain))
                .into_any_element(),
            Content::Text { text, truncated, spans } => {
                let spans: Vec<_> = spans
                    .iter()
                    .flat_map(|s| s.iter())
                    .map(|(range, [r, g, b], bold, italic)| {
                        let color = gpui_kit::rgb((*r as u32) << 16 | (*g as u32) << 8 | *b as u32);
                        (
                            range.clone(),
                            HighlightStyle {
                                color: Some(color.into()),
                                font_weight: bold.then_some(FontWeight::BOLD),
                                font_style: italic.then_some(FontStyle::Italic),
                                ..Default::default()
                            },
                        )
                    })
                    .collect();
                let block = div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(fg)
                    .child(self.selectable_text(text.clone(), spans, cx));
                v_flex()
                    .gap_1()
                    .child(block)
                    .when(*truncated, |d| d.child(note(tr("… показано начало файла"))))
                    .into_any_element()
            }
            Content::Stream(view) => {
                fills = true;
                let stream = view.stream.clone();
                let (scanned, size, done) = stream.progress();
                let lines = stream.lines();
                let status = if stream.failed() {
                    trf("Строк: {} · ошибка чтения файла", &[&lines])
                } else if done {
                    trf("Строк: {}", &[&lines])
                } else {
                    trf("индексация… {} строк ({}%)", &[&lines, &(scanned * 100 / size.max(1)).min(100)])
                };
                let digits = lines.to_string().len().max(3) as f32;
                let gutter = crate::ui::s(digits * 7. + 10.);
                let rows = stream;
                let match_line = view.current_match;
                let accent = theme.accent;
                let list = uniform_list("preview-stream", lines, move |range, _, _| {
                    range
                        .map(|i| {
                            let text = rows.line(i);
                            h_flex()
                                .id(("stream-line", i))
                                .h(crate::ui::s(16.))
                                .gap_2()
                                .when(match_line == Some(i), |d| d.bg(accent))
                                .child(div().w(gutter).flex_shrink_0().text_color(muted).child((i + 1).to_string()))
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(text.unwrap_or_else(|| "…".to_string())),
                                )
                        })
                        .collect()
                })
                .track_scroll(&view.scroll)
                .size_full();
                let search_input = view.search_input.clone();
                let search_status = view.search_status.clone();
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(quick, |d| d.px_2().pb_1())
                    .gap_1()
                    .when_some(search_input, |d, input| {
                        let prev_in = input.clone();
                        let next_in = input.clone();
                        d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Input::new(&input).xsmall()))
                                .child(
                                    Button::new("stream-prev")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ChevronUp)
                                        .named_tooltip(tr("Предыдущее совпадение"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let q = prev_in.read(cx).value().to_string();
                                            this.stream_submit_query(&q, true, cx);
                                        })),
                                )
                                .child(
                                    Button::new("stream-next")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ChevronDown)
                                        .named_tooltip(tr("Следующее совпадение"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let q = next_in.read(cx).value().to_string();
                                            this.stream_submit_query(&q, false, cx);
                                        })),
                                )
                                .when_some(search_status.clone(), |d, s| d.child(note(&s))),
                        )
                    })
                    .child(note(&status))
                    .child(
                        v_flex()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(fg)
                            .child(list)
                            .child(gpui_kit::component::scroll::Scrollbar::vertical(&view.scroll)),
                    )
                    .into_any_element()
            }
            Content::Markdown { truncated, state } => {
                let copied_key = match self.copy_flash {
                    Some(CopyTarget::MarkdownCode(key)) => Some(key),
                    _ => None,
                };
                let weak = cx.entity().downgrade();
                let scroll = self.text_scroll.clone();
                let expanded = *truncated;
                v_flex()
                    .gap_1()
                    .child(
                        TextView::new(state)
                            .selectable(true)
                            .text_sm()
                            .w_full()
                            .on_reveal(move |line, _, _| {
                                let viewport = scroll.bounds();
                                let mut offset = scroll.offset();
                                if line.bottom() > viewport.bottom() {
                                    offset.y -= line.bottom() - viewport.bottom();
                                } else if line.top() < viewport.top() {
                                    offset.y += viewport.top() - line.top();
                                }
                                scroll.set_offset(offset);
                            })
                            .code_block_actions(move |block, _window, _cx| {
                                let code = block.code().to_string();
                                let key = code_hash(&code);
                                let copied = copied_key == Some(key);
                                let weak = weak.clone();
                                Button::new(("md-code-copy", key))
                                    .ghost()
                                    .xsmall()
                                    .icon(if copied { IconName::Check } else { IconName::Copy })
                                    .named_tooltip(if copied { tr("Скопировано") } else { tr("Копировать") })
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                                        let _ = weak.update(cx, |this, cx| {
                                            this.flash_copy(CopyTarget::MarkdownCode(key), cx);
                                        });
                                    })
                                    .into_any_element()
                            })
                            .on_link_click(|url, _, window, cx| open_markdown_link(url.as_ref(), window, cx)),
                    )
                    .when(expanded, |d| d.child(note(tr("… показано начало файла"))))
                    .into_any_element()
            }
            Content::Folder(stats) => {
                let s = stats.lock().unwrap_or_else(|e| e.into_inner());
                let mut kinds: Vec<(Category, (u64, u64))> = s.by_kind.iter().map(|(k, v)| (*k, *v)).collect();
                kinds.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(b.1.0.cmp(&a.1.0)));
                let total = s.bytes.max(1);
                v_flex()
                    .gap_2()
                    .child(big_icon(IconName::Folder))
                    .child(div().text_sm().text_color(fg).child(trf("Папок: {} · файлов: {}", &[&s.dirs, &s.files])))
                    .child(div().text_sm().text_color(fg).child(trf("Вес: {}{}", &[&fs::format_size(s.bytes), &if s.done { "" } else { tr("  (считаю…)") }])))
                    .child(note(&trf("Всего внутри: файлов {}, папок {}{}", &[&s.total_files, &s.total_dirs, &(if s.unreadable > 0 { trf(", без доступа: {}", &[&s.unreadable]) } else { String::new() })])))
                    .children(kinds.into_iter().map(|(kind, (count, bytes))| {
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .text_xs()
                                    .child(div().text_color(fg).child(kind.label()))
                                    .child(div().text_color(muted).child(format!("{count} · {}", fs::format_size(bytes)))),
                            )
                            .child(
                                div().h(crate::ui::s(3.)).w_full().rounded_full().bg(border).child(
                                    div().h_full().rounded_full().bg(primary).w(relative(bytes as f32 / total as f32)),
                                ),
                            )
                    }))
                    .into_any_element()
            }
            Content::Archive(view) => {
                let o = &view.overview;
                let packed = self.entry.as_ref().map(|e| e.size).unwrap_or(0);
                const ROWS: usize = 2000;
                let accent = cx.theme().accent;
                v_flex()
                    .gap_2()
                    .child(div().text_sm().text_color(fg).child(trf("Файлов: {} · папок: {}", &[&o.files, &o.dirs])))
                    .child(div().text_sm().text_color(fg).child(trf("Распаковано: {}{}", &[&fs::format_size(o.bytes), &(if o.bytes > 0 && packed > 0 && packed < o.bytes {
                            trf(" · сжато до {}%", &[&((packed as f64 * 100. / o.bytes as f64).round().clamp(1., 99.))])
                        } else {
                            String::new()
                        })])))
                    .when(hints, |d| d.child(note(tr("Клик — предпросмотр, двойной клик — открыть, перетащите в панель — распаковать"))))
                    .child(
                        v_flex()
                            .gap_0p5()
                            .pt_1()
                            .border_t_1()
                            .border_color(border)
                            .child(div().text_xs().text_color(muted).truncate().child(fs::archive::single_line_name(&format!(
                                "{}/{}",
                                self.entry.as_ref().map(|e| e.name.clone()).unwrap_or_default(),
                                view.inner
                            ))))
                            .when(!view.inner.is_empty(), |d| {
                                let up = view.inner.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default();
                                d.child(
                                    h_flex()
                                        .id("archive-up")
                                        .gap_2()
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(accent))
                                        .child(Icon::new(IconName::ArrowUp).size_3().text_color(muted))
                                        .child(div().text_color(fg).child(".."))
                                        .on_click(cx.listener(move |this, _, _, cx| this.archive_enter(up.clone(), cx))),
                                )
                            })
                            .children(view.entries.iter().take(ROWS).enumerate().map(|(i, e)| {
                                let path = view.path_of(&e.name);
                                let child = if view.inner.is_empty() {
                                    e.name.clone()
                                } else {
                                    format!("{}/{}", view.inner, e.name)
                                };
                                let is_dir = e.is_dir;
                                let open_path = path.clone();
                                let shown_name = fs::archive::single_line_name(&e.name);
                                let label: SharedString = shown_name.clone().into();
                                let selected = view.selected == Some(i);
                                h_flex()
                                    .id(("archive-row", i))
                                    .gap_2()
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .cursor_pointer()
                                    .when(selected, |d| d.bg(accent))
                                    .hover(move |s| s.bg(accent))
                                    .child(
                                        Icon::new(if is_dir { IconName::Folder } else { IconName::File })
                                            .size_3()
                                            .text_color(muted),
                                    )
                                    .child(div().flex_1().min_w_0().truncate().text_color(fg).child(shown_name))
                                    .when(!is_dir, |d| {
                                        let preview_path = open_path.clone();
                                        d.child(div().flex_shrink_0().text_color(muted).child(fs::format_size(e.size)))
                                            .child(
                                                Button::new(("archive-eye", i))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Eye)
                                                    .named_tooltip(tr("Просмотр"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Content::Archive(view) = &mut this.content
                                                            && let Some(entry) = view.entries.get(i).cloned()
                                                        {
                                                            view.selected = Some(i);
                                                            this.open_in_archive(preview_path.clone(), entry, cx);
                                                        }
                                                    })),
                                            )
                                    })
                                    .on_drag(DraggedFiles { paths: Arc::from([path]) }, move |_, _, _, cx| {
                                        cx.new(|_| DragLabel(label.clone()))
                                    })
                                    // On press, like the panes: a click that moves
                                    // the mouse a little starts a drag instead of
                                    // a click and would do nothing.
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                            if ev.click_count < 2 {
                                                if let Content::Archive(view) = &mut this.content {
                                                    view.selected = Some(i);
                                                }
                                            } else if is_dir {
                                                this.archive_enter(child.clone(), cx);
                                            } else {
                                                crate::ops::open_reporting(open_path.clone(), window, cx);
                                            }
                                            cx.notify();
                                        }),
                                    )
                            }))
                            .when(view.entries.len() > ROWS, |d| {
                                d.child(note(&trf("… и ещё {}", &[&(view.entries.len() - ROWS)])))
                            }),
                    )
                    .into_any_element()
            }
            Content::Document { doc, sheet } => {
                fills = matches!(doc, viewers::office::Doc::Sheets(_));
                self.render_document(doc, *sheet, cx)
            }
            Content::Email(email) => {
                let rows = [
                    (tr("Тема"), email.subject.as_str(), true),
                    (tr("От"), email.from.as_str(), false),
                    (tr("Кому"), email.to.as_str(), false),
                    (tr("Копия"), email.cc.as_str(), false),
                    (tr("Дата"), email.date.as_str(), false),
                ];
                let mut card = v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(theme.secondary);
                for (label, value, bold) in rows {
                    if value.is_empty() {
                        continue;
                    }
                    card = card.child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .text_xs()
                            .child(div().w(crate::ui::s(56.)).flex_shrink_0().text_color(muted).child(label))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(fg)
                                    .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(value.to_string()),
                            ),
                    );
                }
                let attachments = (!email.attachments.is_empty()).then(|| {
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .bg(theme.secondary)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr("Вложения")),
                        )
                        .children(email.attachments.iter().map(|a| {
                            let detail = if a.content_type.is_empty() {
                                fs::format_size(a.size_bytes as u64)
                            } else {
                                format!("{} · {}", fs::format_size(a.size_bytes as u64), a.content_type)
                            };
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .child(div().flex_1().min_w_0().truncate().text_color(fg).child(a.name.clone()))
                                .child(div().flex_shrink_0().text_color(muted).child(detail))
                        }))
                });
                let body = div()
                    .p_2()
                    .text_sm()
                    .text_color(fg)
                    .child(self.selectable_text(email.body.clone().into(), Vec::new(), cx));
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(card)
                    .when_some(attachments, |d, a| d.child(a))
                    .child(body)
                    .into_any_element()
            }
            Content::Torrent(info) => {
                const ROWS: usize = 2000;
                let mut rows: Vec<(&'static str, String)> = vec![
                    (tr("Общий размер"), fs::format_size(info.total_size)),
                    (tr("Файлов"), info.files.len().to_string()),
                    (
                        tr("Части"),
                        format!("{} × {}", info.piece_count, fs::format_size(info.piece_length)),
                    ),
                ];
                if let Some(created) = info
                    .creation_date
                    .and_then(torrent_time)
                    .map(|t| fs::format_time(Some(t)))
                    .filter(|s| !s.is_empty())
                {
                    rows.push((tr("Дата создания"), created));
                }
                if !info.created_by.is_empty() {
                    rows.push((tr("Создано программой"), info.created_by.clone()));
                }
                if !info.comment.is_empty() {
                    rows.push((tr("Комментарий"), info.comment.clone()));
                }
                if !info.trackers.is_empty() {
                    let shown = info.trackers.iter().take(3).cloned().collect::<Vec<_>>().join("\n");
                    let extra = info.trackers.len().saturating_sub(3);
                    let text = if extra > 0 {
                        format!("{shown}\n{}", trf("… и ещё {}", &[&extra]))
                    } else {
                        shown
                    };
                    rows.push((tr("Трекеры"), text));
                }
                let magnet = info.magnet.clone();
                let mut card = v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(fg)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(info.name.clone()),
                            )
                            .when(info.private, |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(primary)
                                        .text_color(theme.primary_foreground)
                                        .text_xs()
                                        .child(tr("Приватный")),
                                )
                            }),
                    );
                for (label, value) in rows {
                    card = card.child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .text_xs()
                            .child(div().w(crate::ui::s(88.)).flex_shrink_0().text_color(muted).child(label))
                            .child(div().flex_1().min_w_0().text_color(fg).child(value)),
                    );
                }
                card = card.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(div().w(crate::ui::s(88.)).flex_shrink_0().text_color(muted).child(tr("Инфо-хэш")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(fg)
                                .child(info.info_hash.clone()),
                        )
                        .child(
                            Button::new("torrent-copy-magnet")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .label(tr("Копировать magnet"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(magnet.clone()));
                                }),
                        ),
                );
                let mut list = v_flex()
                    .gap_0p5()
                    .pt_1()
                    .border_t_1()
                    .border_color(border)
                    .children(info.files.iter().take(ROWS).enumerate().map(|(i, file)| {
                        h_flex()
                            .id(("torrent-row", i))
                            .gap_2()
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .child(Icon::new(IconName::File).size_3().text_color(muted))
                            .child(div().flex_1().min_w_0().truncate().text_color(fg).child(file.path.clone()))
                            .child(div().flex_shrink_0().text_color(muted).child(fs::format_size(file.size)))
                    }));
                if info.files.len() > ROWS {
                    list = list.child(note(&trf("… и ещё {}", &[&(info.files.len() - ROWS)])));
                }
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(card)
                    .child(list)
                    .into_any_element()
            }
            Content::Hex { text, total, truncated } => v_flex()
                .gap_1()
                .w_full()
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(fg)
                        .child(self.selectable_text(text.clone(), Vec::new(), cx)),
                )
                .when(*truncated, |d| {
                    d.child(note(&trf(
                        "Показаны первые {} из {}",
                        &[&fs::format_size(viewers::hex::DEFAULT_LIMIT as u64), &fs::format_size(*total)],
                    )))
                })
                .into_any_element(),
            Content::Video(v) => {
                fills = true;
                self.render_video(v, hints, window, cx)
            }
            Content::Pdf(p) => {
                fills = true;
                let (page, pages) = (p.page, p.pages);
                v_flex()
                    .flex_1()
                    .min_h(crate::ui::s(200.))
                    .gap_2()
                    .child(match &p.image {
                        Some(image) => self.render_loupe(image, hints, cx),
                        None if p.rendering => div().flex_1().text_sm().text_color(muted).child(tr("Рендер…")).into_any_element(),
                        None => note(tr("Страница не отрисовалась")).into_any_element(),
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_center()
                            .child(
                                Button::new("pdf-prev")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronLeft)
                                    .named_tooltip(tr("Назад"))
                                    .disabled(page == 0)
                                    .on_click(cx.listener(|this, _, _, cx| this.turn_page(-1, cx))),
                            )
                            .child(div().text_xs().text_color(muted).child(format!("{} / {}", page + 1, pages)))
                            .child(
                                Button::new("pdf-next")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronRight)
                                    .named_tooltip(tr("Вперёд"))
                                    .disabled(page + 1 >= pages)
                                    .on_click(cx.listener(|this, _, _, cx| this.turn_page(1, cx))),
                            ),
                    )
                    .into_any_element()
            }
            Content::Handler(host) => {
                fills = true;
                let host = host.clone();
                div()
                    .flex_1()
                    .w_full()
                    .min_h(crate::ui::s(240.))
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                if covered {
                                    host.place(None);
                                    return;
                                }
                                let scale = window.scale_factor();
                                let p = |v: Pixels| (f32::from(v) * scale).round() as i32;
                                host.place(Some((
                                    p(bounds.origin.x),
                                    p(bounds.origin.y),
                                    p(bounds.size.width),
                                    p(bounds.size.height),
                                )));
                            },
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    )
                    .into_any_element()
            }
            Content::None => {
                let mut d = v_flex().gap_2().child(big_icon(IconName::File));
                if self.hex_path.is_some() && !self.hex_mode {
                    d = d.child(
                        Button::new("preview-show-hex")
                            .ghost()
                            .xsmall()
                            .label(tr("Показать в Hex"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                    );
                }
                d.into_any_element()
            }
            Content::Note(text) => {
                let mut d = v_flex().gap_2().child(div().text_sm().text_color(muted).child(text.clone()));
                if self.hex_path.is_some() && !self.hex_mode {
                    d = d.child(
                        Button::new("preview-show-hex")
                            .ghost()
                            .xsmall()
                            .label(tr("Показать в Hex"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                    );
                }
                d.into_any_element()
            }
            Content::Model(m) => v_flex()
                .gap_1()
                .child(
                    div()
                        .id("model-view")
                        .w_full()
                        .h(crate::ui::s(THUMB_SIZE as f32))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_grab()
                        .child(match &m.image {
                            Some(image) => img(image.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .into_any_element(),
                            None => div().text_sm().text_color(muted).child(tr("Рендер…")).into_any_element(),
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                if let Content::Model(m) = &mut this.content {
                                    m.drag = Some((ev.position, m.view));
                                }
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| {
                                if let Content::Model(m) = &mut this.content {
                                    m.drag = None;
                                }
                            }),
                        )
                        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                            let Content::Model(m) = &mut this.content else { return };
                            let Some((start, view)) = m.drag else { return };
                            if ev.pressed_button != Some(MouseButton::Left) {
                                m.drag = None;
                                return;
                            }
                            let dx = f32::from(ev.position.x - start.x);
                            let dy = f32::from(ev.position.y - start.y);
                            m.view.yaw = view.yaw + dx * 0.012;
                            m.view.pitch = (view.pitch + dy * 0.012).clamp(-1.55, 1.55);
                            this.render_model(cx);
                        }))
                        .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                            let Content::Model(m) = &mut this.content else { return };
                            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                            m.view.zoom = (m.view.zoom * (1. + dy * 0.004)).clamp(0.2, 12.);
                            cx.stop_propagation();
                            this.render_model(cx);
                        })),
                )
                .child(note(&m.info))
                .when(hints, |d| d.child(note(tr("Мышь — вращать, колесо — масштаб"))))
                .into_any_element(),
        };

        // A chevron that folds a block away; remembered in the settings.
        let fold = |id: &'static str, open: bool, next: PreviewSettings, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex_shrink_0()
                .cursor_pointer()
                .text_color(muted)
                .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size_3())
                .on_click(cx.listener(move |_, _, _, cx| crate::settings::set_preview_settings(next.clone(), cx)))
        };
        let info = (!self.info.is_empty()).then(|| {
            let open = settings.props;
            let next = PreviewSettings { props: !open, ..settings.clone() };
            v_flex()
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .text_color(muted)
                        .child(fold("fold-props", open, next, cx))
                        .child(tr("Свойства")),
                )
                .when(open, |d| {
                    d.children(self.info.iter().map(|(label, value)| {
                        h_flex()
                            .gap_2()
                            .items_start()
                            .text_xs()
                            .child(div().w(crate::ui::s(110.)).flex_shrink_0().text_color(muted).child(label.clone()))
                            .child(div().flex_1().min_w_0().text_color(fg).child(value.clone()))
                    }))
                })
        });

        let details = self.entry.as_ref().map(|e| {
            let open = settings.details;
            let next = PreviewSettings { details: !open, ..settings.clone() };
            let line = |label: &'static str, value: String| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_xs()
                    .child(div().w(crate::ui::s(110.)).flex_shrink_0().text_color(muted).child(label))
                    .child(div().flex_1().min_w_0().text_color(fg).child(value))
            };
            v_flex()
                .gap_0p5()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .child(
                    h_flex()
                        .gap_1()
                        .child(fold("fold-details", open, next, cx))
                        .child(div().min_w_0().truncate().text_sm().text_color(fg).child(fs::archive::single_line_name(&e.name))),
                )
                .when(open, |d| {
                    d.child(line(tr("Тип"), e.type_label()))
                        .when(!e.is_dir, |d| d.child(line(tr("Размер"), fs::format_size(e.size))))
                        .child(line(tr("Изменён"), fs::format_time(e.modified)))
                })
        });

        let back: Option<AnyElement> = self.back.as_ref().map(|(_, e, inner)| {
            let label = fs::archive::single_line_name(&if inner.is_empty() { e.name.clone() } else { format!("{}/{}", e.name, inner) });
            h_flex()
                .id("preview-back")
                .gap_2()
                .px_1()
                .py_0p5()
                .rounded_sm()
                .text_xs()
                .text_color(fg)
                .cursor_pointer()
                .hover(move |s| s.bg(find_bg))
                .child(Icon::new(IconName::ArrowLeft).size_3())
                .child(div().truncate().child(label))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.back_to_archive(cx);
                    cx.notify();
                }))
                .into_any_element()
        });
        let searchable = self.find_supported();
        let hex_toggle = !quick && self.hex_path.is_some();
        let header_title = (!quick && back.is_none()).then(|| {
            if let Some((count, bytes)) = self.multi_sel {
                Some(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(trf("Выбрано: {} · {}", &[&count, &fs::format_size(bytes)])),
                )
            } else {
                self.entry.as_ref().map(|e| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(fs::archive::single_line_name(&e.name))
                })
            }
        }).flatten();
        let header: Option<AnyElement> = if back.is_some() || hex_toggle || (!quick && (searchable || self.multi_sel.is_some())) {
            Some(
                h_flex()
                    .gap_2()
                    .items_center()
                    .w_full()
                    .children(back)
                    .children(header_title)
                    .child(div().flex_1())
                    .when(!quick && searchable, |d| {
                        d.child(
                            Button::new("preview-find-toggle")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Search)
                                .selected(self.find_open)
                                .named_tooltip(tr("Поиск в предпросмотре (Ctrl+F)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.find_open {
                                        this.close_find(window, cx);
                                    } else {
                                        this.open_find(window, cx);
                                    }
                                })),
                        )
                    })
                    .when(hex_toggle, |d| {
                        d.child(
                            Button::new("preview-hex-toggle")
                                .ghost()
                                .xsmall()
                                .label("Hex")
                                .selected(self.hex_mode)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                        )
                    })
                    .into_any_element(),
            )
        } else {
            None
        };
        let find_bar: Option<AnyElement> = if self.find_open
            && matches!(self.find_support(), FindSupport::Text | FindSupport::Markdown | FindSupport::Table)
        {
            let status = self.find_status_text();
            let is_table = self.find_support() == FindSupport::Table;
            let no_matches = !is_table && self.find_matches.is_empty();
            self.find_input.clone().map(|input| {
                h_flex()
                    .gap_1()
                    .items_center()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(find_bg)
                    .child(div().flex_1().min_w_0().child(Input::new(&input).xsmall()))
                    .when_some(status, |d, s| {
                        d.child(div().flex_shrink_0().text_xs().text_color(muted).child(s))
                    })
                    .when(!is_table, |d| {
                        d.child(
                            Button::new("preview-find-prev")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronUp)
                                .named_tooltip(tr("Предыдущее совпадение"))
                                .disabled(no_matches)
                                .on_click(cx.listener(|this, _, _, cx| this.step_match(-1, cx))),
                        )
                        .child(
                            Button::new("preview-find-next")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronDown)
                                .named_tooltip(tr("Следующее совпадение"))
                                .disabled(no_matches)
                                .on_click(cx.listener(|this, _, _, cx| this.step_match(1, cx))),
                        )
                    })
                    .child(
                        Button::new("preview-find-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .named_tooltip(tr("Закрыть"))
                            .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                    )
                    .into_any_element()
            })
        } else {
            None
        };
        let has_top = header.is_some() || find_bar.is_some();
        let top = v_flex().gap_1().w_full().children(header).children(find_bar);
        let root = v_flex()
            .id("preview")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &crate::workspace::FocusFilter, window, cx| {
                if this.find_supported() {
                    this.open_find(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                let m = &ev.keystroke.modifiers;
                if key == "escape"
                    && !m.control
                    && !m.alt
                    && !m.platform
                    && this.dismiss_find(window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                if (m.control || m.platform) && !m.alt && !m.shift {
                    if key == "f" {
                        if this.find_supported() {
                            this.open_find(window, cx);
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if matches!(key, "c" | "insert") {
                        if let Some(text) = this.copy_text() {
                            let cell = match (&this.content, this.sheet_cell) {
                                (Content::Document { doc: viewers::office::Doc::Sheets(_), .. }, Some(cell)) => {
                                    Some(cell)
                                }
                                _ => None,
                            };
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            if let Some((r, c)) = cell {
                                this.flash_copy(CopyTarget::SheetCell(r, c), cx);
                            }
                            cx.stop_propagation();
                            return;
                        }
                    } else if key == "a" && this.select_all() {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                match &this.content {
                    Content::Pdf(_) => {
                        // Quick Look steps between files with Left/Right, so
                        // there only PageUp/PageDown turn the pages.
                        let zoomed = this.loupe.zoomed();
                        let arrows_turn = !this.quick && !zoomed;
                        if key == "pageup" || (arrows_turn && key == "left") {
                            this.turn_page(-1, cx);
                            cx.stop_propagation();
                        } else if key == "pagedown" || (arrows_turn && key == "right") {
                            this.turn_page(1, cx);
                            cx.stop_propagation();
                        }
                    }
                    Content::Video(v) if key == "space" => {
                        v.player.toggle_pause();
                        cx.stop_propagation();
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .size_full()
            .map(|d| match (quick, fills) {
                // Edge to edge: the window has the shape of the file.
                (true, true) => d.gap_2(),
                (true, false) => d.p_3().gap_3(),
                _ => d.p_3().gap_3().border_l_1().border_color(border),
            })
            .when(has_top, |d| d.child(top));
        // Next to an icon the details are all there is to see.
        let about = !quick || self.quick_info || matches!(self.look_size(), Some(LookSize::Card));
        let bare = info.is_none();
        let (info, details) = (info.filter(|_| about), details.filter(|_| about && (bare || !quick || self.quick_info)));
        if quick && fills {
            let has = info.is_some() || details.is_some();
            let below = v_flex().px_3().pb_2().gap_2().flex_shrink_0().children(info).children(details);
            let content = v_flex().flex_1().min_h_0().w_full().child(body);
            return crate::motion::fade("preview-in", root.overflow_hidden().child(content).when(has, |d| d.child(below)));
        }
        // Pictures, pages and the handler's window take the free height;
        // nothing scrolls. Text-like content scrolls inside a tracked body so
        // the find bar stays put and an external reload can keep the offset.
        if fills {
            let has = info.is_some() || details.is_some();
            let below = v_flex().gap_2().flex_shrink_0().children(info).children(details);
            let content = v_flex().flex_1().min_h_0().w_full().child(body);
            return crate::motion::fade("preview-in", root.overflow_hidden().child(content).when(has, |d| d.child(below)));
        }
        let content = div()
            .id("preview-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.text_scroll)
            .child(v_flex().gap_3().w_full().child(body).children(info).children(details))
            .into_any_element();
        crate::motion::fade("preview-in", root.overflow_hidden().child(content))
    }
}

impl Preview {
    /// The playing video: frames sized to the box, click to pause, a seek
    /// bar, time and volume.
    fn render_video(&self, v: &VideoState, hints: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, primary) = (theme.muted_foreground, theme.border, theme.primary);
        let s = v.player.state();
        let sf = window.scale_factor();
        let (bw, bh) = v.frame_box.get();
        if bw > 0. && bh > 0. {
            v.player.set_size((bw * sf) as u32, (bh * sf) as u32);
        }
        let cell = v.frame_box.clone();
        let picture = match (&v.image, &v.poster) {
            (_, Some(cover)) if v.audio => img(cover.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            _ if v.audio => Icon::empty().path("icons/music.svg").size_16().text_color(muted).into_any_element(),
            (Some(image), _) => img(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            (None, _) => div().text_sm().text_color(muted).child(tr("Загрузка…")).into_any_element(),
        };
        let (audio, bare) = (v.audio, v.audio && v.poster.is_none());
        let frac = if s.duration > 0. { (s.pos / s.duration).clamp(0., 1.) as f32 } else { 0. };
        let duration = s.duration;
        let bar_box = v.bar_box.clone();
        let bar_cell = bar_box.clone();
        let time = format!("{} / {}", format_duration(s.pos as u64), format_duration(s.duration as u64));
        let volume = s.volume.clamp(0., 100.).max(0.);
        let _shown_vol = if v.scrubbing { s.volume } else { v.volume };
        v_flex()
            .flex_1()
            .min_h(crate::ui::s(160.))
            .gap_1()
            .child(
                div()
                    .id("video")
                    .relative()
                    // Music without a cover: a note sign, not a whole black screen.
                    .when(!bare, |d| d.flex_1())
                    .when(bare, |d| d.h(crate::ui::s(140.)))
                    .w_full()
                    .min_h(crate::ui::s(120.))
                    .when(!audio, |d| d.bg(gpui_kit::black()))
                    .when(!self.quick, |d| d.rounded_md())
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        canvas(
                            move |b, window, _| {
                                let size = (f32::from(b.size.width), f32::from(b.size.height));
                                if cell.get() != size {
                                    cell.set(size);
                                    window.refresh();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(picture)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Content::Video(v) = &this.content {
                            v.player.toggle_pause();
                        }
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .when(self.quick, |d| d.h(crate::ui::s(LOOK_BAR_H)).px_3())
                    .child(
                        // Plain buttons, not ghost: on the dark bar a ghost
                        // button looked transparent.
                        Button::new("video-play")
                            .small()
                            .icon(if s.paused { IconName::Play } else { IconName::Pause })
                            .named_tooltip(if s.paused { tr("Продолжить") } else { tr("Пауза") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Content::Video(v) = &this.content {
                                    v.player.toggle_pause();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("video-seek")
                            .relative()
                            .flex_1()
                            .h(crate::ui::s(14.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .child(
                                canvas(move |b, _, _| bar_cell.set(b), |_, _, _, _| {}).absolute().size_full(),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(crate::ui::s(4.))
                                    .rounded_full()
                                    .bg(border)
                                    .child(div().h_full().rounded_full().bg(primary).w(relative(frac))),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    let b = this.content_video_bar().unwrap_or_else(|| bar_box.get());
                                    let w = f32::from(b.size.width);
                                    if let Content::Video(v) = &mut this.content {
                                        v.scrubbing = true;
                                        if w > 0. && duration > 0. {
                                            let x = (f32::from(ev.position.x - b.origin.x) / w).clamp(0., 1.);
                                            v.player.seek(duration * x as f64);
                                        }
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                let Content::Video(v) = &mut this.content else { return };
                                if !v.scrubbing {
                                    return;
                                }
                                if ev.pressed_button != Some(MouseButton::Left) {
                                    v.scrubbing = false;
                                    return;
                                }
                                let b = v.bar_box.get();
                                let w = f32::from(b.size.width);
                                let dur = v.player.state().duration;
                                if w > 0. && dur > 0. {
                                    let x = (f32::from(ev.position.x - b.origin.x) / w).clamp(0., 1.);
                                    v.player.seek(dur * x as f64);
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Content::Video(v) = &mut this.content {
                                        v.scrubbing = false;
                                        cx.notify();
                                    }
                                }),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(time))
                    .child(
                        // Plain buttons, not ghost: on the dark bar a ghost
                        // button looked transparent.
                        Button::new("video-mute")
                            .small()
                            .icon(Icon::default().data(if s.muted || volume <= 0. { VOLUME_OFF_SVG } else { VOLUME_ON_SVG }))
                            .named_tooltip(if s.muted || volume <= 0. { tr("Звук") } else { tr("Без звука") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Content::Video(v) = &this.content {
                                    v.player.toggle_mute();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("video-volume")
                            .text_xs()
                            .text_color(muted)
                            .w(crate::ui::s(34.))
                            .child(format!("{}%", volume.round()))
                            // The wheel over the number changes the volume.
                            .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                                let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                                if let Content::Video(v) = &mut this.content {
                                    let base = v.player.state().volume;
                                    let next = (base + if dy > 0. { 5. } else { -5. }).clamp(0., 100.);
                                    LAST_VOLUME.store(next as u32, Ordering::Relaxed);
                                    v.volume = next;
                                    v.player.set_volume(next);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    ),
            )
            .when(hints, |d| {
                d.child(div().text_xs().text_color(muted).child(if audio {
                    tr("Клик по обложке — пауза · колесо над громкостью — громче/тише")
                } else {
                    tr("Клик по кадру — пауза · колесо над громкостью — громче/тише")
                }))
            })
            .into_any_element()
    }

    /// A picture with a magnifier: the wheel zooms at the cursor, dragging
    /// pans, a double click switches between fitted and 1:1.
    fn render_loupe(&self, image: &Arc<RenderImage>, hints: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let size = image.size(0);
        let (iw, ih) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
        let bounds = self.loupe_box.get();
        let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let l = self.loupe;
        let allow_grow = self.loupe_source().is_some();
        let cell = self.loupe_box.clone();
        let frame = div()
            .id("loupe")
            .relative()
            .w_full()
            .flex_1()
            .min_h(crate::ui::s(120.))
            .overflow_hidden()
            .when(l.zoomed(), |d| d.cursor_grab())
            .child(
                canvas(
                    move |b, window, _| {
                        if cell.get() != b {
                            cell.set(b);
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        let mut sharp = None;
        let picture = if bw > 0. && bh > 0. {
            let (left, top, w, h) = placement((iw, ih), (bw, bh), &l, allow_grow);
            // The sharp part, where it lies now (also while a newer one renders).
            if let Some(d) = &self.detail {
                let r = d.region;
                sharp = Some(
                    img(d.image.clone())
                        .absolute()
                        .left(px(left + r[0] * w))
                        .top(px(top + r[1] * h))
                        .w(px((r[2] - r[0]) * w))
                        .h(px((r[3] - r[1]) * h))
                        .into_any_element(),
                );
            }
            img(image.clone())
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(w))
                .h(px(h))
                .into_any_element()
        } else {
            img(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element()
        };
        v_flex()
            .flex_1()
            .w_full()
            .min_h(crate::ui::s(120.))
            .gap_1()
            .child(
                frame
                    .child(checkerboard((iw, ih), l, allow_grow, cx))
                    .child(picture)
                    .children(sharp)
                    .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                        let dy = -f32::from(ev.delta.pixel_delta(px(20.)).y);
                        let b = this.loupe_box.get();
                        let bw = f32::from(b.size.width);
                        let bh = f32::from(b.size.height);
                        let c = (
                            f32::from(ev.position.x - b.origin.x) - bw / 2.,
                            f32::from(ev.position.y - b.origin.y) - bh / 2.,
                        );
                        this.zoom_loupe((1. + dy * 0.004).clamp(0.5, 2.), c, (iw, ih), (bw, bh));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let b = this.loupe_box.get();
                            let bw = f32::from(b.size.width);
                            let bh = f32::from(b.size.height);
                            if bw <= 0. || bh <= 0. {
                                return;
                            }
                            let c = (
                                f32::from(ev.position.x - b.origin.x) - bw / 2.,
                                f32::from(ev.position.y - b.origin.y) - bh / 2.,
                            );
                            if ev.click_count == 2 {
                                if this.loupe.zoomed() {
                                    this.loupe = Loupe::default();
                                } else {
                                    // 1:1 pixels, or twice the size for small pictures.
                                    let fit = loupe_fit((iw, ih), (bw, bh), allow_grow);
                                    let target = if fit < 0.99 { 1. / fit } else { 2. };
                                    this.zoom_loupe(target, c, (iw, ih), (bw, bh));
                                }
                            } else if this.loupe.zoomed() {
                                this.loupe.drag = Some((ev.position, this.loupe.off));
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.loupe.drag = None),
                    )
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                        let Some((start, off)) = this.loupe.drag else { return };
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.loupe.drag = None;
                            return;
                        }
                        let raw = (off.0 + f32::from(ev.position.x - start.x), off.1 + f32::from(ev.position.y - start.y));
                        let b = this.loupe_box.get();
                        let allow_grow = this.loupe_source().is_some();
                        this.loupe.off = clamp_loupe_off(
                            raw,
                            (iw, ih),
                            (f32::from(b.size.width), f32::from(b.size.height)),
                            this.loupe.scale,
                            allow_grow,
                        );
                        cx.notify();
                    })),
            )
            .when(hints, |d| {
                d.child(div().text_xs().text_color(muted).child(if l.zoomed() {
                    trf("Увеличение ×{} · двойной клик — вписать", &[&fs::decimal(f64::from(l.scale), 1)])
                } else {
                    tr("Колесо — лупа · двойной клик — 1:1").to_string()
                }))
            })
            .into_any_element()
    }

    fn content_video_bar(&self) -> Option<Bounds<Pixels>> {
        if let Content::Video(v) = &self.content {
            Some(v.bar_box.get())
        } else {
            None
        }
    }

    /// Multiplies the magnification by `factor` keeping the point `c`
    /// (relative to the box centre) under the cursor.
    fn zoom_loupe(&mut self, factor: f32, c: (f32, f32), image_sz: (f32, f32), box_sz: (f32, f32)) {
        let old = self.loupe.scale.max(1.);
        let new = (old * factor).clamp(1., 64.);
        let k = new / old;
        let (ox, oy) = self.loupe.off;
        self.loupe.scale = new;
        let off = if new <= 1.001 { (0., 0.) } else { (c.0 - (c.0 - ox) * k, c.1 - (c.1 - oy) * k) };
        let allow_grow = self.loupe_source().is_some();
        self.loupe.off = clamp_loupe_off(off, image_sz, box_sz, new, allow_grow);
    }

    fn clear_selection(&mut self) {
        self.text_sel = None;
        self.text_drag = false;
        *self.text_layout.borrow_mut() = None;
        self.sheet_drag = None;
        self.sheet_cell = None;
        self.sheet_all = false;
    }

    /// Whether the current content can be searched or filtered.
    fn find_support(&self) -> FindSupport {
        use viewers::office::Doc;
        match &self.content {
            Content::Text { .. } | Content::Document { doc: Doc::Text(_), .. } | Content::Email(_) => FindSupport::Text,
            Content::Markdown { .. } => FindSupport::Markdown,
            Content::Document { doc: Doc::Sheets(_), .. } => FindSupport::Table,
            Content::Stream(_) => FindSupport::Stream,
            _ => FindSupport::None,
        }
    }

    fn find_supported(&self) -> bool {
        self.find_support() != FindSupport::None
    }

    /// Creates the find input lazily, once a window exists for it.
    fn ensure_find_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти в предпросмотре…")));
        let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                let query = input.read(cx).value().to_string();
                this.set_find_query(query, cx);
            }
            InputEvent::PressEnter { shift, .. } => {
                if matches!(this.find_support(), FindSupport::Table) {
                    window.focus(&this.focus, cx);
                } else {
                    this.step_match(if *shift { -1 } else { 1 }, cx);
                }
            }
            _ => {}
        });
        self.find_input = Some(input);
        self._find_sub = Some(sub);
    }

    /// Opens (or refocuses) the find/filter bar; for streamed text it focuses
    /// the stream's own search field.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.find_support() {
            FindSupport::None => return,
            FindSupport::Stream => {
                self.ensure_stream_input(window, cx);
                let input = match &self.content {
                    Content::Stream(view) => view.search_input.clone(),
                    _ => None,
                };
                if let Some(input) = input {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
                return;
            }
            _ => {}
        }
        self.ensure_find_input(window, cx);
        self.find_open = true;
        if let Some(input) = self.find_input.clone() {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Closes the find bar, clearing the query and all highlights/filters.
    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        if let Some(input) = self.find_input.clone() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.find_query.clear();
        self.find_matches.clear();
        self.find_text.clear();
        self.find_active = 0;
        self.sheet_cell = None;
        self.sheet_all = false;
        self.apply_markdown_highlights(cx, false);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Esc in the quick-look window: closes the find bar if open and reports
    /// whether it consumed the key (so the window stays open).
    pub fn dismiss_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.find_open {
            self.close_find(window, cx);
            true
        } else {
            false
        }
    }

    fn set_find_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.find_query == query {
            return;
        }
        self.find_query = query;
        self.find_follow = true;
        match self.find_support() {
            FindSupport::Table => {
                self.find_matches.clear();
                self.find_text.clear();
                self.find_active = 0;
                self.sheet_cell = None;
                self.sheet_all = false;
            }
            FindSupport::Text | FindSupport::Markdown => {
                self.find_active = 0;
                self.refresh_find(cx, true);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Computes matches for the current content and query and repaints the
    /// highlights. `reveal` scrolls the active match into view.
    fn refresh_find(&mut self, cx: &mut Context<Self>, reveal: bool) {
        use viewers::office::Doc;
        let text = match &self.content {
            Content::Text { text, .. } => Some(text.to_string()),
            Content::Markdown { state, .. } => Some(state.read(cx).rendered_text().as_str().to_string()),
            Content::Document { doc: Doc::Text(text), .. } => Some(text.clone()),
            Content::Email(email) => Some(email.body.clone()),
            _ => None,
        };
        if let Some(text) = text {
            self.find_matches = find_matches(&text, &self.find_query);
            self.find_text = text;
            if self.find_active >= self.find_matches.len() {
                self.find_active = 0;
            }
        } else {
            self.find_matches.clear();
            self.find_text.clear();
            self.find_active = 0;
        }
        self.apply_markdown_highlights(cx, reveal);
        if reveal {
            self.scroll_to_active_match();
        }
    }

    /// Paints match lines (and the active match) in a Markdown view, and asks
    /// it to scroll to the active match when `reveal` is set.
    fn apply_markdown_highlights(&self, cx: &mut Context<Self>, reveal: bool) {
        let Content::Markdown { state, .. } = &self.content else { return };
        let state = state.clone();
        let (line_bg, active_bg) = {
            let theme = cx.theme();
            (theme.selection, theme.accent)
        };
        let mut highlights = Vec::new();
        let mut last_line = None;
        for m in &self.find_matches {
            if last_line != Some(m.line) {
                last_line = Some(m.line);
                if m.line_start < m.line_end {
                    highlights.push(RangeHighlight::new(m.line_start..m.line_end, line_bg));
                }
            }
        }
        let active = self.find_matches.get(self.find_active).cloned();
        if let Some(m) = &active {
            highlights.push(RangeHighlight::new(m.start..m.end, active_bg));
        }
        state.update(cx, |state, cx| {
            let _ = state.set_range_highlights(highlights, cx);
            if reveal && let Some(m) = active {
                let _ = state.reveal_range(m.start..m.end, cx);
            }
        });
    }

    /// Scrolls the preview body so the active text match is visible.
    fn scroll_to_active_match(&self) {
        use viewers::office::Doc;
        if !matches!(&self.content, Content::Text { .. } | Content::Document { doc: Doc::Text(_), .. }) {
            return;
        }
        let Some(m) = self.find_matches.get(self.find_active) else { return };
        let (pos, line_h) = {
            let held = self.text_layout.borrow();
            let Some((layout, _)) = held.as_ref() else { return };
            let Some(pos) = layout.position_for_index(m.start) else { return };
            (pos, layout.line_height())
        };
        let scroll = &self.text_scroll;
        let viewport = scroll.bounds();
        if viewport.size.height <= px(0.) {
            return;
        }
        let mut off = scroll.offset();
        let desired_top = viewport.top() + (viewport.size.height - line_h) / 2.;
        off.y += desired_top - pos.y;
        let max = scroll.max_offset();
        off.y = off.y.clamp(-max.y, px(0.));
        scroll.set_offset(off);
    }

    fn step_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.find_matches.len();
        if n == 0 {
            return;
        }
        let next = (self.find_active as isize + delta).rem_euclid(n as isize) as usize;
        self.find_active = next;
        self.find_follow = true;
        self.apply_markdown_highlights(cx, true);
        self.scroll_to_active_match();
        cx.notify();
    }

    /// "1 / N" for text/markdown, "matched / total" for tables (matched data
    /// rows out of all data rows, with row 0 always kept as the header).
    fn find_status_text(&self) -> Option<String> {
        if self.find_query.trim().is_empty() {
            return None;
        }
        match self.find_support() {
            FindSupport::Table => {
                let Content::Document { doc: viewers::office::Doc::Sheets(sheets), sheet } = &self.content else {
                    return None;
                };
                let current = sheets.get(*sheet).or(sheets.first())?;
                let (matched, total) = sheet_match_counts(&current.rows, &self.find_query);
                Some(format!("{matched} / {total}"))
            }
            FindSupport::Text | FindSupport::Markdown => {
                if self.find_matches.is_empty() {
                    Some(tr("Не найдено").to_string())
                } else {
                    Some(format!("{} / {}", self.find_active + 1, self.find_matches.len()))
                }
            }
            _ => None,
        }
    }

    /// Shows a short "copied" check on the source button, then clears it.
    fn flash_copy(&mut self, target: CopyTarget, cx: &mut Context<Self>) {
        self.copy_flash = Some(target);
        self._copy_flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |this, cx| {
                if this.copy_flash == Some(target) {
                    this.copy_flash = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn sheet_cell_value(&self, r: usize, c: usize) -> Option<String> {
        let Content::Document { doc: viewers::office::Doc::Sheets(sheets), sheet } = &self.content else { return None };
        let current = sheets.get(*sheet).or(sheets.first())?;
        current.rows.get(r).and_then(|row| row.get(c)).cloned()
    }

    fn copy_cell(&mut self, r: usize, c: usize, cx: &mut Context<Self>) {
        let Some(text) = self.sheet_cell_value(r, c) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash_copy(CopyTarget::SheetCell(r, c), cx);
    }

    /// Text the mouse can select (Ctrl+C copies it, Ctrl+A selects all),
    /// drawn with `spans` (sorted, disjoint byte ranges).
    fn selectable_text(&self, text: SharedString, spans: Vec<(std::ops::Range<usize>, HighlightStyle)>, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let bg = theme.selection;
        let accent = theme.accent;
        let mut overlays: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        if !self.find_matches.is_empty() {
            let mut last_line = None;
            for m in &self.find_matches {
                if last_line != Some(m.line) {
                    last_line = Some(m.line);
                    if m.line_start < m.line_end && m.line_end <= text.len() {
                        overlays.push((
                            m.line_start..m.line_end,
                            HighlightStyle { background_color: Some(bg), ..Default::default() },
                        ));
                    }
                }
            }
            if let Some(m) = self.find_matches.get(self.find_active)
                && m.start < m.end
                && m.end <= text.len()
            {
                overlays.push((
                    m.start..m.end,
                    HighlightStyle { background_color: Some(accent), ..Default::default() },
                ));
            }
        }
        if let Some((a, b)) = self.text_sel
            && let (s, e) = (a.min(b).min(text.len()), a.max(b).min(text.len()))
            && s < e
        {
            overlays.push((
                s..e,
                HighlightStyle { background_color: Some(bg), ..Default::default() },
            ));
        }
        let highlights = with_highlights(spans, overlays, text.len());
        let styled = StyledText::new(text.clone()).with_highlights(highlights);
        *self.text_layout.borrow_mut() = Some((styled.layout().clone(), text));
        div()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    let Some(ix) = this.text_index(ev.position) else { return };
                    this.text_sel = Some((ix, ix));
                    this.text_drag = true;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if !this.text_drag {
                    return;
                }
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.text_drag = false;
                    return;
                }
                if let (Some(ix), Some((anchor, _))) = (this.text_index(ev.position), this.text_sel) {
                    this.text_sel = Some((anchor, ix));
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.text_drag = false))
            .child(styled)
    }

    /// Byte offset in the selectable text under `pos`.
    fn text_index(&self, pos: Point<Pixels>) -> Option<usize> {
        let held = self.text_layout.borrow();
        let (layout, _) = held.as_ref()?;
        Some(match layout.index_for_position(pos) {
            Ok(i) | Err(i) => i,
        })
    }

    /// What Ctrl+C copies: the selected text, or the selected cell / whole
    /// sheet as tab-separated text.
    fn copy_text(&self) -> Option<String> {
        if let (Some((a, b)), Some((_, text))) = (self.text_sel, self.text_layout.borrow().as_ref()) {
            let (s, e) = (a.min(b), a.max(b));
            return text.get(s..e).filter(|t| !t.is_empty()).map(str::to_string);
        }
        let Content::Document { doc: viewers::office::Doc::Sheets(sheets), sheet } = &self.content else { return None };
        let current = sheets.get(*sheet).or(sheets.first())?;
        if self.sheet_all {
            return Some(current.rows.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\n"));
        }
        let (r, c) = self.sheet_cell?;
        current.rows.get(r).and_then(|row| row.get(c)).cloned()
    }

    /// Ctrl+A: the whole text or the whole sheet. False when nothing selectable is shown.
    fn select_all(&mut self) -> bool {
        if let Content::Document { doc: viewers::office::Doc::Sheets(_), .. } = &self.content {
            self.sheet_all = true;
            self.sheet_cell = None;
            return true;
        }
        let len = self.text_layout.borrow().as_ref().map(|(_, t)| t.len());
        match len {
            Some(len) => {
                self.text_sel = Some((0, len));
                true
            }
            None => false,
        }
    }

    /// FolderFox's own view of a document: text, sheets as a grid, slides.
    fn render_document(&self, doc: &viewers::office::Doc, sheet: usize, cx: &mut Context<Self>) -> AnyElement {
        use viewers::office::Doc;
        let theme = cx.theme();
        let (border, muted, fg) = (theme.border, theme.muted_foreground, theme.foreground);
        match doc {
            Doc::Text(text) => div()
                .text_sm()
                .text_color(fg)
                .child(self.selectable_text(text.clone().into(), Vec::new(), cx))
                .into_any_element(),
            Doc::Slides(slides) => {
                // One selectable text: slide headings in muted colour.
                let mut all = String::new();
                let mut spans = Vec::new();
                for (i, text) in slides.iter().enumerate() {
                    if i > 0 {
                        all.push_str("\n\n");
                    }
                    let head = trf("Слайд {}", &[&(i + 1)]);
                    spans.push((all.len()..all.len() + head.len(), HighlightStyle { color: Some(muted), ..Default::default() }));
                    all.push_str(&head);
                    all.push('\n');
                    all.push_str(text);
                }
                div().text_sm().text_color(fg).child(self.selectable_text(all.into(), spans, cx)).into_any_element()
            }
            Doc::Sheets(sheets) => {
                let Some(current) = sheets.get(sheet).or(sheets.first()) else {
                    return div().text_sm().text_color(muted).child(tr("Пустая книга")).into_any_element();
                };
                let cols = current.rows.iter().map(Vec::len).max().unwrap_or(0);
                let widths = sheet_widths(current, cols);
                let header_bg = theme.muted;
                let dark = theme.mode.is_dark();
                let head = |w: f32, text: String, right: bool| {
                    div()
                        .w(crate::ui::s(w))
                        .h(crate::ui::s(22.))
                        .flex_shrink_0()
                        .px_1()
                        .flex()
                        .items_center()
                        .when(right, |d| d.justify_end())
                        .when(!right, |d| d.justify_center())
                        .bg(header_bg)
                        .border_r_1()
                        .border_b_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(text)
                };
                let total_w: f32 = ROW_NUM_W + widths.iter().filter(|&&w| w > 0.0).sum::<f32>();
                let header = h_flex()
                    .w(crate::ui::s(total_w))
                    .flex_shrink_0()
                    .child(head(ROW_NUM_W, String::new(), false))
                    .children((0..cols).filter(|&c| widths[c] > 0.0).map(|c| head(widths[c], column_name(c), false)));
                let sel_bg = theme.selection;
                let (picked, all) = (self.sheet_cell, self.sheet_all);
                let visible = visible_sheet_rows(&current.rows, &self.find_query);
                let body = visible.iter().map(|&r| {
                    let row = &current.rows[r];
                    h_flex().w(crate::ui::s(total_w)).flex_shrink_0().child(head(ROW_NUM_W, (r + 1).to_string(), true)).children(
                        (0..cols).filter(|&c| widths[c] > 0.0).map(|c| {
                            let style = current.styles.get(r).and_then(|s| s.get(c)).copied().unwrap_or_default();
                            let on = all || picked == Some((r, c));
                            sheet_cell(widths[c], row.get(c).cloned().unwrap_or_default(), style, fg, border, dark)
                                .when(on, |d| d.bg(sel_bg))
                                .id(("cell", r * 100_000 + c))
                                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                    if !this.sheet_moved {
                                        this.sheet_cell = Some((r, c));
                                        this.sheet_all = false;
                                        window.focus(&this.focus, cx);
                                        if ev.click_count() >= 2 {
                                            this.copy_cell(r, c, cx);
                                        }
                                        cx.notify();
                                    }
                                }))
                        }),
                    )
                });
                let copied_cell = matches!(
                    (self.copy_flash, picked),
                    (Some(CopyTarget::SheetCell(r, c)), Some((pr, pc))) if r == pr && c == pc
                );
                v_flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .gap_2()
                    .child({
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .items_center()
                            .children(sheets.iter().enumerate().map(|(i, s)| {
                                Button::new(("sheet", i))
                                    .xsmall()
                                    .label(s.name.clone())
                                    .selected(i == sheet)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Content::Document { sheet, .. } = &mut this.content {
                                            *sheet = i;
                                            this.sheet_cell = None;
                                            this.sheet_all = false;
                                            this.sheet_scroll.set_offset(Point::default());
                                            cx.notify();
                                        }
                                    }))
                            }))
                            .child(
                                Button::new("sheet-copy-cell")
                                    .ghost()
                                    .xsmall()
                                    .icon(if copied_cell && picked.is_some() { IconName::Check } else { IconName::Copy })
                                    .named_tooltip(if copied_cell && picked.is_some() {
                                        tr("Скопировано")
                                    } else {
                                        tr("Копировать ячейку")
                                    })
                                    .disabled(picked.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some((r, c)) = this.sheet_cell {
                                            this.copy_cell(r, c, cx);
                                        }
                                    })),
                            )
                    })
                    .child(
                        div()
                            .id("sheet-grid")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_scroll()
                            .track_scroll(&self.sheet_scroll)
                            .cursor(CursorStyle::OpenHand)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                    this.sheet_drag = Some((ev.position, this.sheet_scroll.offset()));
                                    this.sheet_moved = false;
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                let Some((start, off)) = this.sheet_drag else { return };
                                if ev.pressed_button != Some(MouseButton::Left) {
                                    this.sheet_drag = None;
                                    return;
                                }
                                let d = ev.position - start;
                                if f32::from(d.x).abs() + f32::from(d.y).abs() > 4.0 {
                                    this.sheet_moved = true;
                                }
                                if this.sheet_moved {
                                    let max = this.sheet_scroll.max_offset();
                                    let x = (off.x + d.x).clamp(-max.x, px(0.));
                                    let y = (off.y + d.y).clamp(-max.y, px(0.));
                                    this.sheet_scroll.set_offset(point(x, y));
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.sheet_drag = None))
                            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.sheet_drag = None))
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                if ev.modifiers.shift {
                                    let delta = ev.delta.pixel_delta(crate::ui::s(24.));
                                    let dx = if f32::from(delta.x).abs() > 0.1 { delta.x } else { delta.y };
                                    let off = this.sheet_scroll.offset();
                                    let max = this.sheet_scroll.max_offset();
                                    let next_x = (off.x + dx).clamp(-max.x, px(0.));
                                    this.sheet_scroll.set_offset(point(next_x, off.y));
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            }))
                            .child(
                                v_flex()
                                    .w(crate::ui::s(total_w))
                                    .flex_shrink_0()
                                    .border_t_1()
                                    .border_l_1()
                                    .border_color(border)
                                    .child(header)
                                    .children(body),
                            ),
                    )
                    .into_any_element()
            }
        }
    }
}

/// `spans` (sorted, disjoint) with the selection's background laid over
/// them; the result is sorted and disjoint too.
#[cfg(test)]
fn with_selection(
    spans: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    sel: Option<(usize, usize)>,
    len: usize,
    bg: Hsla,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let Some((a, b)) = sel else { return spans };
    let (s, e) = (a.min(b).min(len), a.max(b).min(len));
    if s >= e {
        return spans;
    }
    fn push(out: &mut Vec<(std::ops::Range<usize>, HighlightStyle)>, r: std::ops::Range<usize>, st: HighlightStyle, sel: (usize, usize), bg: Hsla) {
        let (s, e) = sel;
        for (lo, hi, on) in [(r.start, r.end.min(s), false), (r.start.max(s), r.end.min(e), true), (r.start.max(e), r.end, false)] {
            if lo < hi {
                let mut st = st;
                if on {
                    st.background_color = Some(bg);
                }
                if st != HighlightStyle::default() {
                    out.push((lo..hi, st));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut at = 0;
    for (r, st) in spans {
        if r.start > at {
            push(&mut out, at..r.start, HighlightStyle::default(), (s, e), bg);
        }
        at = at.max(r.end);
        push(&mut out, r, st, (s, e), bg);
    }
    if at < len {
        push(&mut out, at..len, HighlightStyle::default(), (s, e), bg);
    }
    out
}

/// Overlays background highlights (search lines, active match, selection) on
/// top of syntax spans. The result is sorted, disjoint and clamped to `len`.
fn with_highlights(
    base: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    mut overlays: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    len: usize,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let clip = |r: &std::ops::Range<usize>| r.start.min(len)..r.end.min(len);
    let mut base: Vec<_> = base
        .into_iter()
        .filter_map(|(r, st)| {
            let r = clip(&r);
            (r.start < r.end).then_some((r, st))
        })
        .collect();
    base.sort_by_key(|(r, _)| r.start);
    overlays = overlays
        .into_iter()
        .filter_map(|(r, st)| {
            let r = clip(&r);
            (r.start < r.end).then_some((r, st))
        })
        .collect();
    // Stable sort keeps the push order for highlights starting together:
    // line, active match, selection.
    overlays.sort_by_key(|(r, _)| r.start);
    if base.is_empty() && overlays.is_empty() {
        return Vec::new();
    }
    let mut points: Vec<usize> = vec![0, len];
    for (r, _) in &base {
        points.push(r.start);
        points.push(r.end);
    }
    for (r, _) in &overlays {
        points.push(r.start);
        points.push(r.end);
    }
    points.sort_unstable();
    points.dedup();
    let mut out: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
    let mut base_ix = 0usize;
    let mut next_ov = 0usize;
    let mut active_ov: Vec<usize> = Vec::new();
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        while base_ix < base.len() && base[base_ix].0.end <= a {
            base_ix += 1;
        }
        let mut st = if base_ix < base.len() && base[base_ix].0.start <= a && base[base_ix].0.end >= b {
            base[base_ix].1
        } else {
            HighlightStyle::default()
        };
        while next_ov < overlays.len() && overlays[next_ov].0.start <= a {
            active_ov.push(next_ov);
            next_ov += 1;
        }
        active_ov.retain(|&i| overlays[i].0.end > a);
        for &i in &active_ov {
            if let Some(bg) = overlays[i].1.background_color {
                st.background_color = Some(bg);
            }
        }
        if st != HighlightStyle::default() {
            if let Some((last_r, last_st)) = out.last_mut()
                && last_r.end == a
                && *last_st == st
            {
                last_r.end = b;
            } else {
                out.push((a..b, st));
            }
        }
    }
    out
}

/// Lowercase for case-insensitive matching (handles Unicode expansions).
fn fold_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.extend(ch.to_lowercase());
    }
    out
}

/// Case-insensitive, non-overlapping occurrences of `query` in `text`,
/// returning byte ranges and their line spans. An empty/blank query matches
/// nothing.
fn find_matches(text: &str, query: &str) -> Vec<FindMatch> {
    if query.trim().is_empty() || text.is_empty() {
        return Vec::new();
    }
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut folded: Vec<(char, usize, usize)> = Vec::new();
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        for lower in ch.to_lowercase() {
            folded.push((lower, start, end));
        }
    }
    let mut line_starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= folded.len() {
        if folded[i].0 == needle[0]
            && folded[i..i + needle.len()].iter().map(|c| c.0).eq(needle.iter().copied())
        {
            let start = folded[i].1;
            let end = folded[i + needle.len() - 1].2;
            let line = line_starts.partition_point(|&s| s <= start).saturating_sub(1);
            let line_start = line_starts.get(line).copied().unwrap_or(0);
            let line_end = line_starts.get(line + 1).map_or(text.len(), |&s| s.saturating_sub(1));
            out.push(FindMatch { start, end, line, line_start, line_end });
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

fn sheet_row_matches(row: &[String], needle_lower: &str) -> bool {
    row.iter().any(|cell| fold_lower(cell).contains(needle_lower))
}

/// Row indices visible while filtering a table: row 0 (the header row) always
/// stays, and data rows match when any cell contains the query.
fn visible_sheet_rows(rows: &[Vec<String>], query: &str) -> Vec<usize> {
    if rows.is_empty() {
        return Vec::new();
    }
    let needle = fold_lower(query.trim());
    if needle.is_empty() {
        return (0..rows.len()).collect();
    }
    let mut visible = vec![0];
    for (r, row) in rows.iter().enumerate().skip(1) {
        if sheet_row_matches(row, &needle) {
            visible.push(r);
        }
    }
    visible
}

/// (matching data rows, all data rows), excluding the kept header row 0.
fn sheet_match_counts(rows: &[Vec<String>], query: &str) -> (usize, usize) {
    let total = rows.len().saturating_sub(1);
    let needle = fold_lower(query.trim());
    if needle.is_empty() {
        return (total, total);
    }
    let matched = rows.iter().skip(1).filter(|row| sheet_row_matches(row, &needle)).count();
    (matched, total)
}

const SHEET_MAX_ROWS: usize = 200;
const SHEET_MAX_COLS: usize = 30;

/// Picks tab, comma or semicolon from the first line (outside quotes).
fn sniff_delimiter(text: &str, ext: &str) -> char {
    if ext == "tsv" {
        return '\t';
    }
    let first = text.lines().next().unwrap_or("");
    let mut counts = [('\t', 0usize), (',', 0usize), (';', 0usize)];
    let mut in_quotes = false;
    for ch in first.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if in_quotes {
            continue;
        }
        if let Some((_, n)) = counts.iter_mut().find(|(c, _)| *c == ch) {
            *n += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(c, n)| (n, c == ','))
        .filter(|&(_, n)| n > 0)
        .map_or(',', |(c, _)| c)
}

/// A delimited text file (CSV/TSV) as a one-sheet table. Quoted fields may
/// contain the delimiter, newlines and doubled quotes.
fn delimited_sheet(name: &str, text: &str, delimiter: char) -> viewers::office::Sheet {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            if row.len() < SHEET_MAX_COLS {
                row.push(std::mem::take(&mut field));
            } else {
                field.clear();
            }
        } else if ch == '\n' || ch == '\r' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if row.len() < SHEET_MAX_COLS {
                row.push(std::mem::take(&mut field));
            }
            field.clear();
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            if rows.len() >= SHEET_MAX_ROWS {
                break;
            }
        } else {
            field.push(ch);
        }
    }
    if (!field.is_empty() || !row.is_empty()) && rows.len() < SHEET_MAX_ROWS {
        if row.len() < SHEET_MAX_COLS {
            row.push(field);
        }
        if !row.is_empty() {
            rows.push(row);
        }
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0).min(SHEET_MAX_COLS);
    for row in &mut rows {
        row.resize(width, String::new());
    }
    viewers::office::Sheet { name: name.to_string(), rows, styles: Vec::new(), widths: Vec::new() }
}

fn code_hash(code: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut h);
    h.finish()
}

/// Width of the row number column of a sheet.
const ROW_NUM_W: f32 = 40.0;

/// "A", "Z", "AA"... for a zero-based column.
fn column_name(mut c: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Pixel width of each column: the file's own, else sized by the content.
fn sheet_widths(sheet: &viewers::office::Sheet, cols: usize) -> Vec<f32> {
    (0..cols)
        .map(|c| match sheet.widths.get(c) {
            Some(&w) if w >= 0.0 => w,
            _ => {
                let chars = sheet.rows.iter().filter_map(|r| r.get(c)).map(|t| t.chars().count()).max().unwrap_or(0);
                (chars as f32 * 7.0 + 12.0).clamp(56.0, 320.0)
            }
        })
        .collect()
}

/// One cell of a sheet with its fill, font and alignment. Font colours that
/// would vanish on the theme's background are dropped.
fn sheet_cell(
    w: f32,
    text: String,
    style: viewers::office::CellStyle,
    fg: Hsla,
    border: Hsla,
    dark: bool,
) -> gpui_kit::Div {
    use viewers::office::Align;
    let luma = |c: u32| {
        let (r, g, b) = ((c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
        (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
    };
    let color = match (style.fill, style.color) {
        // On a fill: the file's colour, or black/white by the fill.
        (Some(fill), c) => Some(c.unwrap_or(if luma(fill) > 0.5 { 0x000000 } else { 0xFFFFFF })),
        (None, Some(c)) if (dark && luma(c) > 0.35) || (!dark && luma(c) < 0.75) => Some(c),
        _ => None,
    };
    let right = match style.align {
        Align::Right => true,
        Align::Auto => style.number,
        _ => false,
    };
    div()
        .w(crate::ui::s(w))
        .h(crate::ui::s(22.))
        .flex_shrink_0()
        .px_1()
        .flex()
        .items_center()
        .overflow_hidden()
        .when(style.align == Align::Center, |d| d.justify_center())
        .when(right, |d| d.justify_end())
        .when_some(style.fill, |d, f| d.bg(gpui_kit::rgb(f)))
        .border_r_1()
        .border_b_1()
        .border_color(border)
        .text_xs()
        .text_color(color.map_or(fg, |c| gpui_kit::rgb(c).into()))
        .when(style.bold, |d| d.font_weight(gpui_kit::FontWeight::BOLD))
        .when(style.italic, |d| d.italic())
        .child(div().w_full().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text))
}

type Bitmap = (u32, u32, Vec<u8>);
type Reply = futures::channel::oneshot::Sender<Option<Bitmap>>;

#[cfg(windows)]
mod imp {
    use crate::i18n::{tr, trf};
    use super::{Bitmap, Reply};
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock, mpsc};
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SIIGBF_RESIZETOFIT};

    /// One STA thread for thumbnails; thumbnail handlers can be slow.
    static QUEUE: OnceLock<Mutex<mpsc::Sender<(PathBuf, u32, Reply)>>> = OnceLock::new();

    pub fn request(path: PathBuf, size: u32, reply: Reply) {
        let queue = QUEUE.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<(PathBuf, u32, Reply)>();
            let _ = std::thread::Builder::new().name("folderfox-thumbs".into()).spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }
                for (path, size, reply) in rx {
                    // Skip requests the UI no longer waits for.
                    if reply.is_canceled() {
                        continue;
                    }
                    let _ = reply.send(thumbnail(&path, size));
                }
            });
            Mutex::new(tx)
        });
        if let Ok(tx) = queue.lock() {
            let _ = tx.send((path, size, reply));
        }
    }

    /// Video details from the shell property system.
    pub fn media_info(path: &std::path::Path) -> crate::viewers::Info {
        use windows::Win32::Storage::EnhancedStorage::{
            PKEY_Media_Duration, PKEY_Video_EncodingBitrate, PKEY_Video_FrameHeight, PKEY_Video_FrameRate,
            PKEY_Video_FrameWidth, PKEY_Video_TotalBitrate,
        };
        use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromIDList};
        let path = path.to_path_buf();
        // A thread of its own: the property handler may be slow and needs COM.
        let run = move || -> crate::viewers::Info {
            let mut info = Vec::new();
            let _com = crate::winutil::ComGuard::sta();
            unsafe {
                let Ok(pidl) = crate::fs::shell_pidl(&path) else { return info };
                let Some(pidl) = crate::winutil::OwnedPidl::from_raw(pidl) else { return info };
                let item: windows::core::Result<IShellItem2> = SHCreateItemFromIDList(pidl.as_ptr());
                let Ok(item) = item else { return info };
                if let Ok(d) = item.GetUInt64(&PKEY_Media_Duration)
                    && d > 0
                {
                    info.push((tr("Длительность").into(), super::format_duration(d / 10_000_000)));
                }
                if let (Ok(w), Ok(h)) = (item.GetUInt32(&PKEY_Video_FrameWidth), item.GetUInt32(&PKEY_Video_FrameHeight))
                    && w > 0
                    && h > 0
                {
                    info.push((tr("Кадр").into(), format!("{w} × {h}")));
                }
                if let Ok(r) = item.GetUInt32(&PKEY_Video_FrameRate)
                    && r > 0
                {
                    info.push((tr("Частота кадров").into(), trf("{} к/с", &[&crate::fs::decimal(r as f64 / 1000., 2)])));
                }
                if let Ok(b) = item
                    .GetUInt32(&PKEY_Video_TotalBitrate)
                    .or_else(|_| item.GetUInt32(&PKEY_Video_EncodingBitrate))
                    && b > 0
                {
                    info.push((tr("Битрейт").into(), trf("{} кбит/с", &[&(b / 1000)])));
                }
            }
            info
        };
        std::thread::spawn(run).join().unwrap_or_default()
    }

    pub fn thumbnail(path: &std::path::Path, size: u32) -> Option<Bitmap> {
        unsafe {
            use windows::Win32::UI::Shell::SHCreateItemFromIDList;
            let pidl = crate::fs::shell_pidl(path).ok()?;
            let pidl = crate::winutil::OwnedPidl::from_raw(pidl)?;
            let factory: windows::core::Result<IShellItemImageFactory> = SHCreateItemFromIDList(pidl.as_ptr());
            let factory = factory.ok()?;
            let bitmap = factory
                .GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_RESIZETOFIT)
                .ok()?;
            let result = to_bgra(bitmap);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            result
        }
    }

    /// 32-bit top-down BGRA with straight alpha, as GPUI expects.
    unsafe fn to_bgra(bitmap: HBITMAP) -> Option<Bitmap> {
        unsafe {
            let mut bm = BITMAP::default();
            let got = GetObjectW(
                HGDIOBJ(bitmap.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut BITMAP as *mut c_void),
            );
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 8192 || bm.bmHeight > 8192 {
                return None;
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight);
            let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; len];
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
            let _ = DeleteDC(dc);
            if lines == 0 {
                return None;
            }
            if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                // No alpha channel (photos, video frames): fully opaque.
                px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
            } else {
                // Shell thumbnails carry premultiplied alpha.
                for p in px.as_chunks_mut::<4>().0 {
                    let a = p[3] as u32;
                    if a > 0 && a < 255 {
                        for c in &mut p[..3] {
                            *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                        }
                    }
                }
            }
            Some((w as u32, h as u32, px))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Reply;
    use std::path::PathBuf;

    /// Thumbnails by the freedesktop standard: the shared cache, else the
    /// installed thumbnailers (ffmpegthumbnailer, totem, evince...).
    pub fn request(path: PathBuf, size: u32, reply: Reply) {
        std::thread::spawn(move || {
            if reply.is_canceled() {
                return;
            }
            let _ = reply.send(crate::viewers::xdg::thumbnail(&path, size));
        });
    }
}

/// A checkerboard where the picture lies (same placement as the image), so
/// its transparent parts show. Placement is computed at paint time from the
/// frame's own bounds.
fn checkerboard(image: (f32, f32), loupe: Loupe, allow_grow: bool, cx: &App) -> AnyElement {
    let (c1, c2) = (cx.theme().background, cx.theme().border);
    canvas(
        |_, _, _| (),
        move |frame, _, window, _| {
            let (fw, fh) = (f32::from(frame.size.width), f32::from(frame.size.height));
            if fw <= 0. || fh <= 0. {
                return;
            }
            let (left, top, w, h) = placement(image, (fw, fh), &loupe, allow_grow);
            let pic = Bounds::new(
                point(frame.origin.x + px(left), frame.origin.y + px(top)),
                size(px(w), px(h)),
            );
            let visible = pic.intersect(&frame);
            if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
                return;
            }
            window.paint_quad(fill(visible, c1));
            let step = 8f32;
            let (x0, y0) = (f32::from(pic.origin.x), f32::from(pic.origin.y));
            let (vx0, vy0) = (f32::from(visible.origin.x), f32::from(visible.origin.y));
            let (vx1, vy1) = (vx0 + f32::from(visible.size.width), vy0 + f32::from(visible.size.height));
            let (i0, j0) = (((vx0 - x0) / step).floor() as i64, ((vy0 - y0) / step).floor() as i64);
            let (i1, j1) = (((vx1 - x0) / step).ceil() as i64, ((vy1 - y0) / step).ceil() as i64);
            for j in j0..j1 {
                for i in i0..i1 {
                    if (i + j).rem_euclid(2) == 0 {
                        continue;
                    }
                    let sq = Bounds::new(point(px(x0 + i as f32 * step), px(y0 + j as f32 * step)), size(px(step), px(step)))
                        .intersect(&visible);
                    window.paint_quad(fill(sq, c2));
                }
            }
        },
    )
    .absolute()
    .size_full()
    .into_any_element()
}

fn is_safe_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    let bytes = trimmed.as_bytes();
    bytes.get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || bytes.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
}

fn open_markdown_link(raw_url: &str, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::dialog::DialogId;
    let url = raw_url.trim().to_string();
    if url.is_empty() {
        return;
    }
    if is_safe_web_url(&url) {
        cx.open_url(&url);
        return;
    }
    let display = if url.chars().count() > 240 {
        let head: String = url.chars().take(240).collect();
        format!("{head}…")
    } else {
        url.clone()
    };
    let dialog_id: Rc<std::cell::Cell<Option<DialogId>>> = Rc::new(std::cell::Cell::new(None));
    let id_slot = dialog_id.clone();
    let opened = window.open_centered(cx, move |d, _, cx| {
        let target = url.clone();
        let target_btn = url.clone();
        let shown = display.clone();
        let muted = cx.theme().muted_foreground;
        let id_ok = id_slot.clone();
        let id_open = id_slot.clone();
        let id_cancel = id_slot.clone();
        let close = move |window: &mut Window, cx: &mut App, slot: &Rc<std::cell::Cell<Option<DialogId>>>| match slot.get() {
            Some(id) => window.close_dialog_by_id(id, cx),
            None => window.close_dialog(cx),
        };
        let close_ok = close.clone();
        let close_open = close.clone();
        let close_cancel = close;
        d.title(tr("Открыть внешнюю ссылку?"))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child(tr("Эта ссылка не является веб-страницей (http/https). Открывайте её только если доверяете файлу:")))
                    .child(div().text_xs().text_color(muted).child(shown)),
            )
            .on_ok(move |_, window, cx| {
                cx.open_url(&target);
                close_ok(window, cx, &id_ok);
                false
            })
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("md-link-cancel")
                            .label(tr("Отмена"))
                            .on_click(move |_, w, cx| close_cancel(w, cx, &id_cancel)),
                    )
                    .child(
                        Button::new("md-link-open")
                            .primary()
                            .label(tr("Открыть"))
                            .on_click(move |_, w, cx| {
                                cx.open_url(&target_btn);
                                close_open(w, cx, &id_open);
                            }),
                    ),
            )
    });
    dialog_id.set(Some(opened));
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn safe_web_url_allows_only_http_and_https() {
        assert!(is_safe_web_url("https://example.com/a"));
        assert!(is_safe_web_url("  HTTP://example.com "));
        assert!(!is_safe_web_url("file:///etc/passwd"));
        assert!(!is_safe_web_url("ms-msdt:/id"));
        assert!(!is_safe_web_url("C:\\Windows\\System32\\cmd.exe"));
        assert!(!is_safe_web_url("javascript:alert(1)"));
        assert!(!is_safe_web_url(""));
        assert!(!is_safe_web_url("привет"));
        assert!(!is_safe_web_url("приветhttps://example.com"));
    }

    #[test]
    fn selection_splits_highlights() {
        let red = HighlightStyle { color: Some(gpui_kit::rgb(0xff0000).into()), ..Default::default() };
        let bg: Hsla = gpui_kit::rgb(0x0000ff).into();
        let spans = vec![(2..6, red)];
        assert_eq!(with_selection(spans.clone(), None, 10, bg), spans);
        let out = with_selection(spans, Some((8, 4)), 10, bg);
        let ranges: Vec<_> = out.iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(ranges, vec![2..4, 4..6, 6..8]);
        assert_eq!(out[0].1.background_color, None);
        assert_eq!(out[1].1.background_color, Some(bg));
        assert_eq!(out[1].1.color, red.color);
        assert_eq!(out[2].1.color, None);
        assert_eq!(out[2].1.background_color, Some(bg));
    }

    #[test]
    fn find_matches_is_case_insensitive_and_line_aware() {
        let text = "Hello world\nfoo BAR\nbar foo\nпривет Мир";
        let found = find_matches(text, "bar");
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].start..found[0].end], "BAR");
        assert_eq!(found[0].line, 1);
        assert_eq!(found[0].line_start, 12);
        assert_eq!(found[0].line_end, 19);
        assert_eq!(&text[found[1].start..found[1].end], "bar");
        assert_eq!(found[1].line, 2);
        assert_eq!(found[1].line_start, 20);
        assert_eq!(found[1].line_end, 27);

        let cyr = "Привет МИР\nещё мир";
        let found = find_matches(cyr, "мир");
        assert_eq!(found.len(), 2);
        assert_eq!(&cyr[found[0].start..found[0].end], "МИР");
        assert_eq!(found[0].line, 0);
        assert_eq!(&cyr[found[1].start..found[1].end], "мир");
        assert_eq!(found[1].line, 1);

        assert!(find_matches("text", "").is_empty());
        assert!(find_matches("text", "   ").is_empty());
        assert!(find_matches("text", "zzz").is_empty());
    }

    #[test]
    fn find_matches_are_non_overlapping() {
        let text = "aaaa";
        let found = find_matches(text, "aa");
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].start, found[0].end), (0, 2));
        assert_eq!((found[1].start, found[1].end), (2, 4));
    }

    #[test]
    fn table_filter_keeps_header_and_counts_data_rows() {
        let rows = vec![
            vec!["Name".to_string(), "City".to_string()],
            vec!["Alice".to_string(), "Paris".to_string()],
            vec!["Bob".to_string(), "London".to_string()],
            vec!["ALINA".to_string(), "paris".to_string()],
        ];
        assert_eq!(visible_sheet_rows(&rows, ""), vec![0, 1, 2, 3]);
        assert_eq!(visible_sheet_rows(&rows, "  paris "), vec![0, 1, 3]);
        // Row 0 stays visible even when only the header contains the query.
        assert_eq!(visible_sheet_rows(&rows, "name"), vec![0]);
        assert_eq!(visible_sheet_rows(&rows, "zzz"), vec![0]);
        assert_eq!(sheet_match_counts(&rows, ""), (3, 3));
        assert_eq!(sheet_match_counts(&rows, "paris"), (2, 3));
        assert_eq!(sheet_match_counts(&rows, "name"), (0, 3));
        assert_eq!(sheet_match_counts(&rows, "zzz"), (0, 3));
    }

    #[test]
    fn delimited_files_become_tables() {
        let sheet = delimited_sheet("t.csv", "id,name,qty\n1,apple,10\n2,\"plum, red\",7\n", ',');
        assert_eq!(
            sheet.rows,
            vec![
                vec!["id", "name", "qty"],
                vec!["1", "apple", "10"],
                vec!["2", "plum, red", "7"],
            ]
        );
        let tsv = delimited_sheet("t.tsv", "a\tb\n1\t2\n", '\t');
        assert_eq!(tsv.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert_eq!(sniff_delimiter("a;b;c\n1;2;3", "csv"), ';');
        assert_eq!(sniff_delimiter("a,b;c", "csv"), ',');
        assert_eq!(sniff_delimiter("anything", "tsv"), '\t');
    }

    #[test]
    fn highlight_overlays_split_and_override_backgrounds() {
        let blue: Hsla = gpui_kit::rgb(0x0000ff).into();
        let red: Hsla = gpui_kit::rgb(0xff0000).into();
        let base = vec![(0..6, HighlightStyle { color: Some(blue), ..Default::default() })];
        let overlays = vec![
            (1..4, HighlightStyle { background_color: Some(blue), ..Default::default() }),
            (2..3, HighlightStyle { background_color: Some(red), ..Default::default() }),
        ];
        let out = with_highlights(base, overlays, 6);
        let ranges: Vec<_> = out.iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(ranges, vec![0..1, 1..2, 2..3, 3..4, 4..6]);
        assert_eq!(out[0].1.background_color, None);
        assert_eq!(out[1].1.background_color, Some(blue));
        assert_eq!(out[2].1.background_color, Some(red));
        assert_eq!(out[3].1.background_color, Some(blue));
        assert_eq!(out[4].1.background_color, None);
        assert_eq!(out[2].1.color, Some(blue));
    }

    #[test]
    fn single_line_name_collapses_line_breaks() {
        assert_eq!(fs::archive::single_line_name("one line"), "one line");
        assert_eq!(fs::archive::single_line_name("a\nb"), "a b");
        assert_eq!(fs::archive::single_line_name("a\r\nb"), "a b");
        assert_eq!(fs::archive::single_line_name("a\n\nb"), "a b");
        assert_eq!(fs::archive::single_line_name("a\tb"), "a b");
        assert_eq!(fs::archive::single_line_name("a  \tb"), "a   b");
        assert_eq!(fs::archive::single_line_name("\r\n"), " ");
        assert_eq!(fs::archive::single_line_name("строка\nвторая"), "строка вторая");
    }

    fn animated_gif_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
            encoder.set_repeat(image::codecs::gif::Repeat::Infinite).expect("repeat");
            for (i, delay_ms) in [120u32, 240].into_iter().enumerate() {
                let color = if i == 0 { [255, 0, 0, 255] } else { [0, 255, 0, 255] };
                let buffer = image::RgbaImage::from_pixel(2, 2, image::Rgba(color));
                let delay = image::Delay::from_numer_denom_ms(delay_ms, 1);
                encoder.encode_frame(image::Frame::from_parts(buffer, 0, 0, delay)).expect("frame");
            }
        }
        out
    }

    #[test]
    fn animated_gif_frames_keep_their_delays() {
        let gif = animated_gif_bytes();
        let frames = decode_animation_with_limits(
            std::io::Cursor::new(&gif),
            image::ImageFormat::Gif,
            MAX_ANIM_BYTES,
            MAX_ANIM_FRAMES,
        )
        .expect("two-frame animation");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().dimensions(), (2, 2));
        assert_eq!(frames[0].delay().numer_denom_ms(), (120, 1));
        assert_eq!(frames[1].delay().numer_denom_ms(), (240, 1));
        // RGBA from the decoder is handed to GPUI as BGRA.
        let px = frames[0].buffer().as_raw();
        assert!(px[2] > 128 && px[0] < 128, "red must move to the blue channel: {px:?}");
    }

    #[test]
    fn animated_gif_over_the_budget_falls_back_to_the_first_frame() {
        let gif = animated_gif_bytes();
        let both = 2 * 2 * 4 * 2;
        assert!(
            decode_animation_with_limits(std::io::Cursor::new(&gif), image::ImageFormat::Gif, both, 200).is_some()
        );
        assert!(
            decode_animation_with_limits(std::io::Cursor::new(&gif), image::ImageFormat::Gif, both - 1, 200)
                .is_none()
        );
        assert!(
            decode_animation_with_limits(std::io::Cursor::new(&gif), image::ImageFormat::Gif, MAX_ANIM_BYTES, 1)
                .is_none()
        );
    }

    #[test]
    fn column_names() {
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(25), "Z");
        assert_eq!(column_name(26), "AA");
        assert_eq!(column_name(701), "ZZ");
        assert_eq!(column_name(702), "AAA");
    }
}

#[cfg(test)]
mod thumb_cache_tests {
    use super::*;
    use core::prelude::v1::test;

    #[gpui_kit::test]
    fn clear_all_generation_discards_inflight_results_and_queue_is_deduped(cx: &mut gpui_kit::TestAppContext) {
        let img1 = to_image((2, 2, vec![255; 16])).expect("valid 2x2 image");
        let img2 = to_image((2, 2, vec![128; 16])).expect("valid 2x2 image");
        let cache = cx.new(|_| ThumbCache::new_empty());
        let k1 = (PathBuf::from("/tmp/a.png"), None);
        let k2 = (PathBuf::from("/tmp/b.png"), None);

        let old_gen = cache.update(cx, |c, cx| {
            c.enqueue(k1.clone());
            c.enqueue(k1.clone());
            c.enqueue(k2.clone());
            assert_eq!(c.queue.len(), 2);
            let old_gen = c.generation;
            c.running.insert(k1.clone());
            // Real clear_all while k1 is in flight: bumps generation and clears queues.
            c.clear_all(cx);
            old_gen
        });

        // Stale completion passes through real production `finish_decode` and must be discarded.
        cache.update(cx, |c, cx| {
            c.finish_decode(old_gen, k1.clone(), Some(img1), cx);
            assert!(c.map.is_empty(), "stale decode must not refill cleared cache");
            assert_eq!(c.bytes, 0);

            // Current-generation completion populates cache via real `finish_decode` and compacts LRU order.
            let cur_gen = c.generation;
            c.running.insert(k2.clone());
            c.finish_decode(cur_gen, k2.clone(), Some(img2), cx);
            assert!(c.map.contains_key(&k2));
            for _ in 0..300 {
                assert!(c.touch_hit(&k2).is_some());
            }
            assert!(c.order.len() <= 128, "order queue leaked: {}", c.order.len());
        });
    }

    struct ThumbHost {
        image: Arc<RenderImage>,
    }

    impl Render for ThumbHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(img(self.image.clone()).size(px(16.)))
        }
    }

    #[gpui_kit::test]
    fn closing_one_of_two_windows_with_active_thumbnails_keeps_other_healthy(cx: &mut gpui_kit::TestAppContext) {
        let image = to_image((2, 2, vec![255; 16])).expect("valid 2x2 image");
        let cache = cx.new(|_| ThumbCache::new_empty());
        let k = (PathBuf::from("/tmp/multi-win.png"), None);
        cache.update(cx, |c, _| {
            assert!(c.keep_returning_evicted(k.clone(), Some(image.clone())).is_empty());
        });

        let img1 = image.clone();
        let w1 = cx.add_window(|_, _| ThumbHost { image: img1 });
        let img2 = image.clone();
        let w2 = cx.add_window(|_, _| ThumbHost { image: img2 });
        cx.run_until_parked();

        // Close the first window while both windows have active thumbnails.
        let _ = w1.update(cx, |_, window, _| window.remove_window());
        cx.run_until_parked();

        // Clearing the cache drops GPU textures across all remaining windows via App::drop_image.
        let gen_before = cache.read_with(cx, |c, _| c.generation);
        cache.update(cx, |c, cx| c.clear_all(cx));
        let _ = w2.update(cx, |_, window, _| window.refresh());
        cx.run_until_parked();

        cache.read_with(cx, |c, _| {
            assert_eq!(c.generation, gen_before.wrapping_add(1));
            assert!(c.map.is_empty());
            assert_eq!(c.bytes, 0);
        });
    }

    #[gpui_kit::test]
    fn sheet_preview_has_horizontal_scroll_and_accepts_offset(cx: &mut gpui_kit::TestAppContext) {
        use crate::viewers::office::{Doc, Sheet};

        crate::test_support::init_app(cx);
        let sheet = Sheet {
            name: "Wide".into(),
            rows: vec![
                (0..14).map(|i| format!("Header Column {i} with extra text")).collect(),
                (0..14).map(|i| format!("Long cell value #{i} — 0123456789abcdef")).collect(),
                (0..14).map(|i| format!("Row 2 col {i}")).collect(),
            ],
            styles: Vec::new(),
            widths: Vec::new(),
        };

        let preview_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Preview>>>> = Default::default();
        let slot = preview_slot.clone();
        let win = cx.open_window(size(px(400.), px(300.)), move |window, cx| {
            let preview = cx.new(|cx| {
                let mut p = Preview::new(cx);
                p.content = Content::Document {
                    doc: Doc::Sheets(vec![sheet]),
                    sheet: 0,
                };
                p
            });
            *slot.borrow_mut() = Some(preview.clone());
            gpui_kit::component::Root::new(preview, window, cx)
        });
        let preview = preview_slot.borrow().clone().unwrap();
        let vcx = &mut gpui_kit::VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();

        let (max_x, off_after) = preview.update(vcx, |p, _cx| {
            let max = p.sheet_scroll.max_offset();
            p.sheet_scroll.set_offset(point(-px(120.).min(max.x), px(0.)));
            (max.x, p.sheet_scroll.offset().x)
        });

        assert!(max_x > px(0.), "wide spreadsheet must overflow horizontally, max_x={max_x:?}");
        assert!(off_after < px(0.), "sheet_scroll must accept horizontal offset, got {off_after:?}");
    }

    #[gpui_kit::test]
    fn stream_preview_has_nonzero_list_viewport(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = std::env::temp_dir().join(format!("folderfox-stream-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("big.html");
        let mut body = String::with_capacity(700_000);
        for i in 0..10_000 {
            body.push_str(&format!("<div class=\"msg\">Line {i}: hello folderfox stream preview</div>\n"));
        }
        std::fs::write(&path, &body).unwrap();

        let stream = match viewers::textstream::open(&path, true, 1024) {
            viewers::textstream::Open::Stream(s) => s,
            _ => panic!("expected Open::Stream"),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !stream.is_done() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(stream.lines() >= 10_000);

        struct LookWrap {
            preview: Entity<Preview>,
        }
        impl Render for LookWrap {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .size_full()
                    .child(div().h(px(34.)).w_full())
                    .child(v_flex().flex_1().min_h_0().w_full().child(self.preview.clone()))
            }
        }

        let preview_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Preview>>>> = Default::default();
        let slot = preview_slot.clone();
        let win = cx.open_window(size(px(860.), px(600.)), move |window, cx| {
            let preview = cx.new(|cx| {
                let mut p = Preview::new(cx);
                p.quick = true;
                p.show_stream(stream.clone(), cx);
                p
            });
            *slot.borrow_mut() = Some(preview.clone());
            let wrap = cx.new(|_| LookWrap { preview });
            gpui_kit::component::Root::new(wrap, window, cx)
        });
        let preview = preview_slot.borrow().clone().unwrap();
        let vcx = &mut gpui_kit::VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        preview.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        preview.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();

        let (item_size, bounds) = preview.read_with(vcx, |p, _cx| match &p.content {
            Content::Stream(v) => {
                let s = v.scroll.0.borrow();
                (s.last_item_size, s.base_handle.bounds())
            }
            _ => panic!("expected Content::Stream"),
        });
        let _ = std::fs::remove_dir_all(&dir);

        let item_size = item_size.expect("uniform_list must have been prepainted");
        assert!(
            item_size.item.height > px(100.) && item_size.item.width > px(100.),
            "stream uniform_list viewport collapsed: item_size={item_size:?}, bounds={bounds:?}"
        );
    }

    #[test]
    fn loupe_placement_grows_sharp_backed_images_without_all_side_borders() {
        let l = Loupe::default();
        // Downscaled preview (1600x900) backed by a larger original inside a 2140x1204 Quick Look box.
        let (left, top, w, h) = placement((1600., 900.), (2140., 1204.), &l, true);
        assert!(w > 2138. && h > 1202., "sharp-backed image must fill viewport, got ({left}, {top}, {w}, {h})");
        assert!(left.abs() < 1.5 && top.abs() < 1.5, "expected no all-side borders, got left={left}, top={top}");

        // Small standalone image (200x150) without a sharper source stays 1:1.
        let (left, top, w, h) = placement((200., 150.), (600., 400.), &l, false);
        assert_eq!((w, h), (200., 150.));
        assert_eq!((left, top), (200., 125.));
    }
}
