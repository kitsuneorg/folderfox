//! Two-file comparison modal: visual image comparison (side-by-side, split
//! curtain slider, pixel diff), line-by-line text diff, and binary SHA-256 /
//! metadata comparison.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffMode, DiffParseOptions, DiffSide, DiffState,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::design::{empty_state, inline_error_banner, modal_footer, modal_header};
use crate::i18n::{tr, trf};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};

const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 1_200;
const DIFF_CONTEXT_LINES: usize = 3;

/// Applies syntax highlighting through the isolated preview worker, with a
/// per-installation call budget and size limits for diff fragments.
struct DiffHighlighter {
    dark: bool,
    calls: Arc<AtomicUsize>,
}

impl DiffHighlighter {
    fn new(dark: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(crate::viewers::code::DIFF_MAX_CALLS));
        Self { dark, calls }
    }

    fn is_dark(&self) -> bool {
        self.dark
    }

    fn reset(&self) {
        self.calls
            .store(crate::viewers::code::DIFF_MAX_CALLS, Ordering::Relaxed);
    }

    fn build(&self) -> impl Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static {
        let dark = self.dark;
        let calls = self.calls.clone();
        move |language, text| {
            crate::viewers::code::highlight_language_fragment(text, language, dark, &calls)
                .into_iter()
                .map(|(range, [r, g, b], bold, italic)| {
                    let color = gpui_kit::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
                    (
                        range,
                        HighlightStyle {
                            color: Some(color.into()),
                            font_weight: bold.then_some(FontWeight::BOLD),
                            font_style: italic.then_some(FontStyle::Italic),
                            ..Default::default()
                        },
                    )
                })
                .collect()
        }
    }
}

#[derive(Clone, Debug)]
struct FileMeta {
    name: String,
    size: u64,
    sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PatchTag {
    Equal,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextLine {
    text: String,
    terminated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

#[derive(Clone, Debug)]
struct PatchLine {
    tag: PatchTag,
    left: Option<usize>,
    right: Option<usize>,
}

#[derive(Clone, Debug)]
struct RawHunk {
    left_start: usize,
    left_count: usize,
    right_start: usize,
    right_count: usize,
    left_block: Vec<String>,
    right_block: Vec<String>,
    side: DiffSide,
    line: usize,
}

/// One contiguous block of non-equal lines. `left_start`/`right_start` are
/// 0-based line positions in the left and right files; `annotation` is the
/// target line under which the copy buttons are drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    left_start: usize,
    left_count: usize,
    right_start: usize,
    right_count: usize,
    left_block: Vec<String>,
    right_block: Vec<String>,
    annotation: DiffLinePosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HunkDirection {
    LeftToRight,
    RightToLeft,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageMode {
    SideBySide,
    Curtain,
    Diff,
}

struct ImagePair {
    left_img: Arc<RenderImage>,
    right_img: Arc<RenderImage>,
    diff_img: Arc<RenderImage>,
    left_dims: (u32, u32),
    right_dims: (u32, u32),
    diff_percent: f32,
}

enum CompareBody {
    Loading,
    Closed,
    Error(String),
    Images(ImagePair),
    Text {
        files: Vec<DiffFile>,
        hunks: Vec<Hunk>,
        added: usize,
        removed: usize,
    },
    Binary,
}

struct CompareResult {
    left: FileMeta,
    right: FileMeta,
    identical: bool,
    body: CompareBody,
}

pub struct CompareFilesModal {
    left_path: PathBuf,
    right_path: PathBuf,
    left_meta: Option<FileMeta>,
    right_meta: Option<FileMeta>,
    identical: bool,
    body: CompareBody,
    only_diffs: bool,
    saving: bool,
    image_mode: ImageMode,
    curtain_pct: u8,
    closed: bool,
    diff_state: Entity<DiffState>,
    highlighter: DiffHighlighter,
    _diff_sub: Subscription,
    _task: Option<Task<()>>,
}

pub fn subtitle(left: &Path, right: &Path) -> SharedString {
    trf(
        "Слева: {}  |  Справа: {}",
        &[&crate::fs::display_name(left), &crate::fs::display_name(right)],
    )
    .into()
}

/// Builds an embeddable two-file comparison view.
pub fn open_view(left: PathBuf, right: PathBuf, cx: &mut App) -> Entity<CompareFilesModal> {
    cx.new(|cx| CompareFilesModal::new(left, right, cx))
}

pub fn open(left: PathBuf, right: PathBuf, window: &mut Window, cx: &mut App) {
    let subtitle_text = subtitle(&left, &right);
    let view = cx.new(|cx| CompareFilesModal::new(left, right, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(880., 660., 560., 400.), move |dialog, _, cx| {
        let view_close = view.clone();
        let view_footer = view.clone();
        dialog
            .title(modal_header(
                Lucide::FileDiff,
                tr("Сравнение файлов"),
                Some(subtitle_text.clone()),
                cx,
            ))
            .child(view.clone())
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    Button::new("cmp-files-close")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(move |_, window, cx| {
                            let _ = view_footer.update(cx, |v, cx| v.release_images(cx));
                            window.close_dialog(cx);
                        }),
                ),
            )
            .on_close(move |_, _, cx| {
                let _ = view_close.update(cx, |v, cx| v.release_images(cx));
            })
    });
}

fn is_image_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "tga" | "qoi" | "pnm" | "svg"
            | "jxl" | "avif" | "heic" | "heif" | "jp2"
    )
}

fn read_meta(path: &Path) -> Result<FileMeta, String> {
    #[cfg(windows)]
    if folderfox_win::syncroots::is_placeholder_path(path) {
        return Err(tr("Файл хранится только в облаке: сначала загрузите его на диск").into());
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: {}", path.display(), tr("не является файлом")));
    }
    let sha256 = sha256_hex(path).ok();
    Ok(FileMeta {
        name: crate::fs::display_name(path),
        size: meta.len(),
        sha256,
    })
}

fn sha256_hex(path: &Path) -> std::io::Result<String> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn rgba_to_render_image(mut img: image::RgbaImage) -> Arc<RenderImage> {
    for px in img.pixels_mut() {
        px.0.swap(0, 2); // RGBA -> BGRA straight alpha for GPUI
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(img)]))
}

fn decode_image_rgba(path: &Path) -> Result<(image::RgbaImage, (u32, u32)), String> {
    crate::photo_codecs::register();
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
        let rgba = crate::viewers::svg::picture(path, MAX_IMAGE_SIDE)?;
        let dims = (rgba.width(), rgba.height());
        return Ok((rgba, dims));
    }
    if crate::preview::is_modern_photo_ext(path) || crate::photo_codecs::is_modern_photo_file(path) {
        match crate::preview_client::decode_photo(path, 2048, 0) {
            Ok((w, h, mut px, info)) => {
                let expected = usize::try_from(w)
                    .ok()
                    .and_then(|w| w.checked_mul(h as usize))
                    .and_then(|n| n.checked_mul(4));
                if expected != Some(px.len()) {
                    return Err(tr("файл повреждён или не поддерживается").to_string());
                }
                for p in px.as_chunks_mut::<4>().0 {
                    p.swap(0, 2); // worker BGRA -> RGBA
                }
                let img = image::RgbaImage::from_raw(w, h, px)
                    .ok_or_else(|| tr("файл повреждён или не поддерживается").to_string())?;
                let orig = info
                    .iter()
                    .find_map(|(_, value)| {
                        let (w, h) = value.split_once('×')?;
                        Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                    })
                    .unwrap_or((w, h));
                let rgba = resize_rgba(img, orig);
                return Ok((rgba, orig));
            }
            Err(crate::preview_client::WorkerError::Unavailable) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let (dyn_img, _) = crate::viewers::util::decode_image_path(path)?;
    let orig = (dyn_img.width(), dyn_img.height());
    let resized = resize_dynamic(dyn_img, orig);
    Ok((resized.to_rgba8(), orig))
}

fn resize_dynamic(img: image::DynamicImage, orig: (u32, u32)) -> image::DynamicImage {
    if orig.0 > MAX_IMAGE_SIDE || orig.1 > MAX_IMAGE_SIDE {
        img.resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    }
}

fn resize_rgba(img: image::RgbaImage, orig: (u32, u32)) -> image::RgbaImage {
    if orig.0 > MAX_IMAGE_SIDE || orig.1 > MAX_IMAGE_SIDE {
        image::DynamicImage::ImageRgba8(img)
            .resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, image::imageops::FilterType::Triangle)
            .to_rgba8()
    } else {
        img
    }
}

fn build_pixel_diff(left: &image::RgbaImage, right: &image::RgbaImage) -> (image::RgbaImage, f32) {
    let w = left.width().max(right.width()).max(1);
    let h = left.height().max(right.height()).max(1);
    let mut out = image::RgbaImage::new(w, h);
    let mut diff_count = 0u64;
    let total = u64::from(w) * u64::from(h);
    for y in 0..h {
        for x in 0..w {
            let lp = if x < left.width() && y < left.height() { Some(*left.get_pixel(x, y)) } else { None };
            let rp = if x < right.width() && y < right.height() { Some(*right.get_pixel(x, y)) } else { None };
            let px = match (lp, rp) {
                (Some(a), Some(b)) => {
                    let dr = a[0].abs_diff(b[0]);
                    let dg = a[1].abs_diff(b[1]);
                    let db = a[2].abs_diff(b[2]);
                    let da = a[3].abs_diff(b[3]);
                    let d = dr.max(dg).max(db).max(da);
                    if d <= 2 {
                        let luma = ((u16::from(a[0]) * 30 + u16::from(a[1]) * 59 + u16::from(a[2]) * 11) / 100) as u8;
                        let dim = luma / 3;
                        image::Rgba([dim, dim, dim, 255])
                    } else {
                        diff_count += 1;
                        let intensity = d.saturating_mul(2).max(150);
                        image::Rgba([229, 113u8.min(255u8.saturating_sub(intensity / 3)), 74, 255])
                    }
                }
                _ => {
                    diff_count += 1;
                    image::Rgba([229, 90, 74, 255])
                }
            };
            out.put_pixel(x, y, px);
        }
    }
    let pct = if total == 0 { 0.0 } else { (diff_count as f64 * 100.0 / total as f64) as f32 };
    (out, pct)
}

/// Splits text into lines with their content (`\r` and `\n` stripped) and
/// whether each line ended with a newline. Like `str::lines`, CRLF and LF
/// produce the same content.
fn split_text_lines(text: &str) -> Vec<TextLine> {
    let mut out = Vec::new();
    for raw in text.split_inclusive('\n') {
        if let Some(rest) = raw.strip_suffix('\n') {
            let line = rest.strip_suffix('\r').unwrap_or(rest);
            out.push(TextLine { text: line.to_string(), terminated: true });
        } else {
            out.push(TextLine { text: raw.to_string(), terminated: false });
        }
    }
    out
}

/// Largest input the Myers diff is attempted on; bigger comparisons use the
/// linear-time block diff instead of risking a quadratic hang.
const MYERS_MAX_LINES: usize = 20_000;
/// Largest edit distance the Myers diff may explore before falling back.
const MYERS_MAX_D: usize = 32_000;

/// Fast fallback diff: equal prefix/suffix, one delete/insert block in between.
fn block_edits(old: &[TextLine], new: &[TextLine]) -> Vec<EditOp> {
    let limit = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < limit && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < limit - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut out = Vec::with_capacity(old.len() + new.len());
    for i in 0..prefix {
        out.push(EditOp::Equal(i, i));
    }
    for i in prefix..old.len() - suffix {
        out.push(EditOp::Delete(i));
    }
    for j in prefix..new.len() - suffix {
        out.push(EditOp::Insert(j));
    }
    for k in 0..suffix {
        out.push(EditOp::Equal(old.len() - suffix + k, new.len() - suffix + k));
    }
    out
}

/// Maps a line range of an edit script through Myers' linear-space
/// divide-and-conquer algorithm. Indices are absolute line numbers in `old`
/// and `new`.
fn line_edits(old: &[TextLine], new: &[TextLine]) -> Vec<EditOp> {
    if old.len().max(new.len()) > MYERS_MAX_LINES {
        return block_edits(old, new);
    }
    let max = old.len() + new.len() + 2;
    let mut vf = vec![0usize; 2 * max + 1];
    let mut vb = vec![0usize; 2 * max + 1];
    let mut out = Vec::with_capacity(old.len() + new.len());
    let off = max as isize;
    let mut budget = MYERS_MAX_D;
    if !conquer(
        &mut out,
        old,
        0..old.len(),
        new,
        0..new.len(),
        &mut vf,
        &mut vb,
        off,
        &mut budget,
    ) {
        return block_edits(old, new);
    }
    out
}

fn common_prefix_len(old: &[TextLine], or: Range<usize>, new: &[TextLine], nr: Range<usize>) -> usize {
    let limit = or.len().min(nr.len());
    let mut n = 0;
    while n < limit && old[or.start + n] == new[nr.start + n] {
        n += 1;
    }
    n
}

fn common_suffix_len(old: &[TextLine], or: Range<usize>, new: &[TextLine], nr: Range<usize>) -> usize {
    let limit = or.len().min(nr.len());
    let mut n = 0;
    while n < limit && old[or.end - 1 - n] == new[nr.end - 1 - n] {
        n += 1;
    }
    n
}

fn find_middle_snake(
    old: &[TextLine],
    or: &Range<usize>,
    new: &[TextLine],
    nr: &Range<usize>,
    vf: &mut [usize],
    vb: &mut [usize],
    off: isize,
    budget: &mut usize,
) -> Option<(usize, usize)> {
    let n = or.len();
    let m = nr.len();
    let delta = n as isize - m as isize;
    let odd = delta % 2 != 0;
    vf[(off + 1) as usize] = 0;
    vb[(off + 1) as usize] = 0;
    let full_d_max = (n + m + 1) / 2 + 1;
    let d_max = full_d_max.min(*budget);
    for d in 0..=d_max as isize {
        for k in (-d..=d).rev().step_by(2) {
            let kidx = (off + k) as usize;
            let mut x = if k == -d || (k != d && vf[(off + k - 1) as usize] < vf[(off + k + 1) as usize]) {
                vf[(off + k + 1) as usize]
            } else {
                vf[(off + k - 1) as usize] + 1
            };
            let x0 = x;
            let mut y = (x as isize - k) as usize;
            let y0 = y;
            while x < n && y < m && old[or.start + x] == new[nr.start + y] {
                x += 1;
                y += 1;
            }
            vf[kidx] = x;
            if odd && (k - delta).abs() <= d - 1 && vf[kidx] + vb[(off + (delta - k)) as usize] >= n {
                *budget = budget.saturating_sub(d as usize);
                return Some((x0 + or.start, y0 + nr.start));
            }
        }
        for k in (-d..=d).rev().step_by(2) {
            let kidx = (off + k) as usize;
            let mut x = if k == -d || (k != d && vb[(off + k - 1) as usize] < vb[(off + k + 1) as usize]) {
                vb[(off + k + 1) as usize]
            } else {
                vb[(off + k - 1) as usize] + 1
            };
            let mut y = (x as isize - k) as usize;
            if x < n && y < m {
                while x < n && y < m && old[or.end - 1 - x] == new[nr.end - 1 - y] {
                    x += 1;
                    y += 1;
                }
            }
            vb[kidx] = x;
            if !odd && (k - delta).abs() <= d && vb[kidx] + vf[(off + (delta - k)) as usize] >= n {
                *budget = budget.saturating_sub(d as usize);
                return Some((or.end - x, nr.end - y));
            }
        }
    }
    if d_max < full_d_max {
        return None;
    }
    Some((or.start, nr.start))
}

fn conquer(
    out: &mut Vec<EditOp>,
    old: &[TextLine],
    mut or: Range<usize>,
    new: &[TextLine],
    mut nr: Range<usize>,
    vf: &mut [usize],
    vb: &mut [usize],
    off: isize,
    budget: &mut usize,
) -> bool {
    let prefix = common_prefix_len(old, or.clone(), new, nr.clone());
    for k in 0..prefix {
        out.push(EditOp::Equal(or.start + k, nr.start + k));
    }
    or.start += prefix;
    nr.start += prefix;

    let suffix = common_suffix_len(old, or.clone(), new, nr.clone());
    or.end -= suffix;
    nr.end -= suffix;

    if or.is_empty() && nr.is_empty() {
        // Nothing left between the equal prefix and suffix.
    } else if nr.is_empty() {
        for i in or.clone() {
            out.push(EditOp::Delete(i));
        }
    } else if or.is_empty() {
        for j in nr.clone() {
            out.push(EditOp::Insert(j));
        }
    } else {
        let Some((x, y)) = find_middle_snake(old, &or, new, &nr, vf, vb, off, budget) else {
            return false;
        };
        if (x == or.start && y == nr.start) || (x == or.end && y == nr.end) {
            for i in or.clone() {
                out.push(EditOp::Delete(i));
            }
            for j in nr.clone() {
                out.push(EditOp::Insert(j));
            }
        } else {
            if !conquer(out, old, or.start..x, new, nr.start..y, vf, vb, off, budget) {
                return false;
            }
            if !conquer(out, old, x..or.end, new, y..nr.end, vf, vb, off, budget) {
                return false;
            }
        }
    }

    for k in 0..suffix {
        out.push(EditOp::Equal(or.end + k, nr.end + k));
    }
    true
}

fn patch_lines_from_edits(old: &[TextLine], new: &[TextLine], edits: &[EditOp]) -> (Vec<PatchLine>, Vec<RawHunk>) {
    let mut lines = Vec::with_capacity(old.len() + new.len());
    let mut hunks = Vec::new();
    let (mut left_pos, mut right_pos) = (0usize, 0usize);
    let mut i = 0;
    while i < edits.len() {
        match edits[i] {
            EditOp::Equal(l, r) => {
                lines.push(PatchLine {
                    tag: PatchTag::Equal,
                    left: Some(l),
                    right: Some(r),
                });
                left_pos = l + 1;
                right_pos = r + 1;
                i += 1;
            }
            _ => {
                let (left_start, right_start) = (left_pos, right_pos);
                let (mut dels, mut ins) = (Vec::new(), Vec::new());
                while i < edits.len() {
                    match edits[i] {
                        EditOp::Equal(..) => break,
                        EditOp::Delete(l) => {
                            dels.push(l);
                            left_pos = l + 1;
                        }
                        EditOp::Insert(r) => {
                            ins.push(r);
                            right_pos = r + 1;
                        }
                    }
                    i += 1;
                }
                for &l in &dels {
                    lines.push(PatchLine {
                        tag: PatchTag::Removed,
                        left: Some(l),
                        right: None,
                    });
                }
                for &r in &ins {
                    lines.push(PatchLine {
                        tag: PatchTag::Added,
                        left: None,
                        right: Some(r),
                    });
                }
                let left_block = dels.iter().map(|&l| old[l].text.clone()).collect();
                let right_block = ins.iter().map(|&r| new[r].text.clone()).collect();
                let (side, line) = if !ins.is_empty() {
                    (DiffSide::Modified, right_start + ins.len())
                } else {
                    (DiffSide::Original, left_start + dels.len().max(1))
                };
                hunks.push(RawHunk {
                    left_start,
                    left_count: dels.len(),
                    right_start,
                    right_count: ins.len(),
                    left_block,
                    right_block,
                    side,
                    line,
                });
            }
        }
    }
    (lines, hunks)
}

/// Builds a unified patch with hunks of three context lines and separate
/// metadata for each contiguous changed block (used by the hunk copy action).
fn build_patch(
    left_text: &str,
    right_text: &str,
    left_label: &str,
    right_label: &str,
) -> (String, Vec<RawHunk>, usize, usize) {
    let old = split_text_lines(left_text);
    let new = split_text_lines(right_text);
    let edits = line_edits(&old, &new);
    let (lines, raw_hunks) = patch_lines_from_edits(&old, &new, &edits);
    let added = raw_hunks.iter().map(|h| h.right_count).sum();
    let removed = raw_hunks.iter().map(|h| h.left_count).sum();

    let mut patch = format!("--- a/{left_label}\n+++ b/{right_label}\n");
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].tag == PatchTag::Equal {
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && lines[i].tag != PatchTag::Equal {
            i += 1;
        }
        let end = i;
        let mut hs = start;
        let mut context = 0;
        while hs > 0 && lines[hs - 1].tag == PatchTag::Equal && context < DIFF_CONTEXT_LINES {
            hs -= 1;
            context += 1;
        }
        let mut he = end;
        context = 0;
        while he < lines.len() && lines[he].tag == PatchTag::Equal && context < DIFF_CONTEXT_LINES {
            he += 1;
            context += 1;
        }
        if let Some(last) = ranges.last_mut()
            && hs <= last.1
        {
            last.1 = last.1.max(he);
        } else {
            ranges.push((hs, he));
        }
    }

    let mut cursor = 0usize;
    let (mut old_seen, mut new_seen) = (0usize, 0usize);
    for &(start, end) in &ranges {
        while cursor < start {
            match lines[cursor].tag {
                PatchTag::Added => {}
                PatchTag::Removed => old_seen += 1,
                PatchTag::Equal => {
                    old_seen += 1;
                    new_seen += 1;
                }
            }
            cursor += 1;
        }
        let (old_before, new_before) = (old_seen, new_seen);
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for line in &lines[start..end] {
            match line.tag {
                PatchTag::Added => new_count += 1,
                PatchTag::Removed => old_count += 1,
                PatchTag::Equal => {
                    old_count += 1;
                    new_count += 1;
                }
            }
        }
        let old_start = if old_count == 0 { old_before } else { old_before + 1 };
        let new_start = if new_count == 0 { new_before } else { new_before + 1 };
        patch.push_str(&format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
        for line in &lines[start..end] {
            let (tag, text, terminated) = match line.tag {
                PatchTag::Equal | PatchTag::Removed => {
                    let l = line.left.expect("non-added patch line has a left index");
                    (line.tag, old[l].text.as_str(), old[l].terminated)
                }
                PatchTag::Added => {
                    let r = line.right.expect("added patch line has a right index");
                    (line.tag, new[r].text.as_str(), new[r].terminated)
                }
            };
            patch.push(match tag {
                PatchTag::Equal => ' ',
                PatchTag::Removed => '-',
                PatchTag::Added => '+',
            });
            patch.push_str(text);
            patch.push('\n');
            if !terminated {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
    }
    (patch, raw_hunks, added, removed)
}

/// Replaces characters that would break a unified-diff header line while
/// keeping the file name and extension used for language detection.
fn patch_label(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' | '\0' | '"' => '_',
            other => other,
        })
        .collect();
    if cleaned.is_empty() { fallback.to_string() } else { cleaned }
}

/// Parses the text comparison into diff-component files and hunk metadata.
fn parse_text_diff(
    left_text: &str,
    right_text: &str,
    left_label: &str,
    right_label: &str,
) -> Result<(Vec<DiffFile>, Vec<Hunk>, usize, usize), String> {
    let (patch, raw_hunks, added, removed) = build_patch(left_text, right_text, left_label, right_label);
    if raw_hunks.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0, 0));
    }
    let files = DiffFile::parse_with(&patch, DiffParseOptions::default()).map_err(|e| e.to_string())?;
    let path = files
        .first()
        .map(|file| file.path().clone())
        .unwrap_or_else(|| right_label.to_string().into());
    let hunks = raw_hunks
        .into_iter()
        .map(|raw| Hunk {
            left_start: raw.left_start,
            left_count: raw.left_count,
            right_start: raw.right_start,
            right_count: raw.right_count,
            left_block: raw.left_block,
            right_block: raw.right_block,
            annotation: DiffLinePosition::new(path.clone(), raw.side, raw.line),
        })
        .collect();
    Ok((files, hunks, added, removed))
}

/// Line ending used by the target file (first newline decides).
fn detect_eol(text: &str) -> &'static str {
    match text.find('\n') {
        Some(i) if i > 0 && text.as_bytes()[i - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// Replaces target lines `target_start..target_start + target_count` with
/// `replacement` (lines without endings), keeping the target file's line
/// endings and trailing-newline state. `None` if the range is out of bounds.
fn apply_hunk_to_target(
    target_text: &str,
    target_start: usize,
    target_count: usize,
    replacement: &[&str],
) -> Option<String> {
    let target_lines: Vec<&str> = target_text.lines().collect();
    let end = target_start.checked_add(target_count)?;
    if end > target_lines.len() {
        return None;
    }
    let trailing_newline = target_text.ends_with('\n');
    let eol = detect_eol(target_text);
    let mut new_lines: Vec<&str> =
        Vec::with_capacity(target_lines.len() - target_count + replacement.len());
    new_lines.extend_from_slice(&target_lines[..target_start]);
    new_lines.extend_from_slice(replacement);
    new_lines.extend_from_slice(&target_lines[end..]);
    if new_lines.is_empty() {
        return Some(String::new());
    }
    let mut out = new_lines.join(eol);
    if trailing_newline {
        out.push_str(eol);
    }
    Some(out)
}

/// Applies one hunk by copying the left block into the right file.
fn apply_hunk_left_to_right(left_text: &str, right_text: &str, hunk: &Hunk) -> Option<String> {
    let left_lines: Vec<&str> = left_text.lines().collect();
    let end = hunk.left_start.checked_add(hunk.left_count)?;
    let block = left_lines.get(hunk.left_start..end)?;
    apply_hunk_to_target(right_text, hunk.right_start, hunk.right_count, block)
}

/// Applies one hunk by copying the right block into the left file.
fn apply_hunk_right_to_left(left_text: &str, right_text: &str, hunk: &Hunk) -> Option<String> {
    let right_lines: Vec<&str> = right_text.lines().collect();
    let end = hunk.right_start.checked_add(hunk.right_count)?;
    let block = right_lines.get(hunk.right_start..end)?;
    apply_hunk_to_target(left_text, hunk.left_start, hunk.left_count, block)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn read_text_for_hunk(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| trf("Не удалось прочитать файл {}: {}", &[&path.display(), &crate::i18n::say(&e)]))?;
    if meta.len() > MAX_TEXT_BYTES {
        return Err(trf("{}: файл слишком большой для текстового сравнения", &[&path.display()]));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| trf("Не удалось прочитать файл {}: {}", &[&path.display(), &crate::i18n::say(&e)]))?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(trf("{}: файл больше не является текстом", &[&path.display()]));
    }
    String::from_utf8(bytes).map_err(|_| trf("{}: файл больше не является текстом", &[&path.display()]))
}

/// Creates a sibling backup of `target` (preferring a hard link, falling back
/// to an exclusive `create_new` copy on filesystems without hard links) so the
/// previous version can be sent to Trash after an atomic replace without ever
/// leaving `target` absent on disk. Fails before overwriting `target` if the
/// backup cannot be created.
fn backup_existing(target: &Path, dir: &Path) -> std::io::Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(target) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    for _ in 0..1000 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let backup = dir.join(format!(".folderfox-old-{}-{seq}.tmp", std::process::id()));
        match std::fs::hard_link(target, &backup) {
            Ok(()) => return Ok(Some(backup)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                use std::io::Write as _;
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                let mut dst = match opts.open(&backup) {
                    Ok(f) => f,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                };
                let copy_res = std::fs::File::open(target)
                    .and_then(|mut src| std::io::copy(&mut src, &mut dst))
                    .and_then(|_| dst.flush())
                    .and_then(|()| dst.sync_all());
                drop(dst);
                if let Err(e) = copy_res {
                    let _ = std::fs::remove_file(&backup);
                    return Err(e);
                }
                if let Ok(meta) = std::fs::metadata(target) {
                    let _ = std::fs::set_permissions(&backup, meta.permissions());
                }
                return Ok(Some(backup));
            }
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free backup file"))
}

fn write_text_atomic(target: &Path, text: &str) -> std::io::Result<()> {
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    #[cfg(windows)]
    {
        let backup = backup_existing(target, dir)?;
        if let Err(e) = crate::util::write_bytes_atomic(target, text.as_bytes(), false) {
            if let Some(backup) = backup {
                let _ = std::fs::remove_file(&backup);
            }
            return Err(e);
        }
        if let Some(backup) = backup {
            let _ = crate::ops::trash_paths(std::slice::from_ref(&backup));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::io::Write as _;
        let mut created = None;
        for _ in 0..1000 {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(".folderfox-hunk-{}-{seq}.tmp", std::process::id()));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            match opts.open(&tmp) {
                Ok(f) => {
                    created = Some((f, tmp));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (mut file, tmp) = created
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free temp file"))?;
        let write_res = file
            .write_all(text.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Ok(meta) = std::fs::metadata(target) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        let backup = match backup_existing(target, dir) {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if let Err(e) = std::fs::rename(&tmp, target) {
            let _ = std::fs::remove_file(&tmp);
            if let Some(backup) = backup {
                let _ = std::fs::remove_file(&backup);
            }
            return Err(e);
        }
        if let Some(backup) = backup {
            let _ = crate::ops::trash_paths(std::slice::from_ref(&backup));
        }
        Ok(())
    }
}

/// Expected lines and content hashes of the diff snapshot a hunk was computed
/// from, used to detect files changed before a merge is applied.
#[derive(Clone, Debug)]
struct HunkExpect {
    left_sha256: Option<String>,
    right_sha256: Option<String>,
    left_block: Vec<String>,
    right_block: Vec<String>,
}

fn lines_match(text: &str, start: usize, expected: &[String]) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let Some(end) = start.checked_add(expected.len()) else { return false };
    if end > lines.len() {
        return false;
    }
    lines[start..end].iter().zip(expected).all(|(line, want)| *line == want.as_str())
}

fn copy_hunk_to_file(
    left_path: &Path,
    right_path: &Path,
    hunk: &Hunk,
    direction: HunkDirection,
    expect: &HunkExpect,
) -> Result<(), String> {
    let _activity = crate::ops::acquire_activity();
    let stale = || tr("Файл изменился во время сравнения").to_string();
    let (source_path, target_path) = match direction {
        HunkDirection::LeftToRight => (left_path, right_path),
        HunkDirection::RightToLeft => (right_path, left_path),
    };
    let source_text = read_text_for_hunk(source_path)?;
    let target_text = read_text_for_hunk(target_path)?;
    let (left_text, right_text) = match direction {
        HunkDirection::LeftToRight => (&source_text, &target_text),
        HunkDirection::RightToLeft => (&target_text, &source_text),
    };
    if let Some(want) = &expect.left_sha256
        && sha256_bytes(left_text.as_bytes()) != *want
    {
        return Err(stale());
    }
    if let Some(want) = &expect.right_sha256
        && sha256_bytes(right_text.as_bytes()) != *want
    {
        return Err(stale());
    }
    if !lines_match(left_text, hunk.left_start, &expect.left_block)
        || !lines_match(right_text, hunk.right_start, &expect.right_block)
    {
        return Err(stale());
    }
    let updated = match direction {
        HunkDirection::LeftToRight => apply_hunk_left_to_right(&source_text, &target_text, hunk),
        HunkDirection::RightToLeft => apply_hunk_right_to_left(&target_text, &source_text, hunk),
    }
    .ok_or_else(stale)?;
    write_text_atomic(target_path, &updated).map_err(|e| {
        trf(
            "Не удалось записать файл {}: {}",
            &[&target_path.display(), &crate::i18n::say(&e)],
        )
    })?;
    if let Some(parent) = target_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::ops::note_changed_dirs(vec![parent.to_path_buf()]);
    }
    Ok(())
}

fn try_read_utf8(path: &Path, size: u64) -> Option<String> {
    if size > MAX_TEXT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn run_compare(left_path: &Path, right_path: &Path) -> CompareResult {
    let left = match read_meta(left_path) {
        Ok(m) => m,
        Err(e) => {
            return CompareResult {
                left: FileMeta { name: crate::fs::display_name(left_path), size: 0, sha256: None },
                right: FileMeta { name: crate::fs::display_name(right_path), size: 0, sha256: None },
                identical: false,
                body: CompareBody::Error(e),
            };
        }
    };
    let right = match read_meta(right_path) {
        Ok(m) => m,
        Err(e) => {
            return CompareResult {
                left,
                right: FileMeta { name: crate::fs::display_name(right_path), size: 0, sha256: None },
                identical: false,
                body: CompareBody::Error(e),
            };
        }
    };
    let identical = left.size == right.size
        && left.sha256.is_some()
        && left.sha256 == right.sha256;

    if is_image_ext(left_path) && is_image_ext(right_path)
        && let (Ok((l_rgba, left_dims)), Ok((r_rgba, right_dims))) =
            (decode_image_rgba(left_path), decode_image_rgba(right_path))
    {
        let (diff_rgba, diff_percent) = build_pixel_diff(&l_rgba, &r_rgba);
        return CompareResult {
            left,
            right,
            identical,
            body: CompareBody::Images(ImagePair {
                left_img: rgba_to_render_image(l_rgba),
                right_img: rgba_to_render_image(r_rgba),
                diff_img: rgba_to_render_image(diff_rgba),
                left_dims,
                right_dims,
                diff_percent,
            }),
        };
    }

    if let (Some(lt), Some(rt)) = (try_read_utf8(left_path, left.size), try_read_utf8(right_path, right.size)) {
        let left_label = patch_label(&left.name, "left");
        let right_label = patch_label(&right.name, "right");
        let (files, hunks, added, removed) =
            match parse_text_diff(&lt, &rt, &left_label, &right_label) {
                Ok(found) => found,
                Err(e) => return CompareResult { left, right, identical: false, body: CompareBody::Error(e) },
            };
        return CompareResult {
            left,
            right,
            identical,
            body: CompareBody::Text { files, hunks, added, removed },
        };
    }

    CompareResult { left, right, identical, body: CompareBody::Binary }
}

fn drop_body_images(body: CompareBody, cx: &mut App) {
    if let CompareBody::Images(pair) = body {
        cx.drop_image(pair.left_img, None);
        cx.drop_image(pair.right_img, None);
        cx.drop_image(pair.diff_img, None);
    }
}

impl CompareFilesModal {
    fn new(left_path: PathBuf, right_path: PathBuf, cx: &mut Context<Self>) -> Self {
        let l = left_path.clone();
        let r = right_path.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { run_compare(&l, &r) }).await;
            let _ = this.update(cx, |view, cx| {
                view.apply_compare_result(res, cx);
                cx.notify();
            });
        });
        let highlighter = DiffHighlighter::new(cx.theme().mode.is_dark());
        let hl = highlighter.build();
        let diff_state = cx.new(move |cx| DiffState::new([], cx).with_syntax_highlighter(hl));
        let _diff_sub = cx.observe(&diff_state, |_, _, cx| cx.notify());
        Self {
            left_path,
            right_path,
            left_meta: None,
            right_meta: None,
            identical: false,
            body: CompareBody::Loading,
            only_diffs: false,
            saving: false,
            image_mode: ImageMode::SideBySide,
            curtain_pct: 50,
            closed: false,
            diff_state,
            highlighter,
            _diff_sub,
            _task: Some(task),
        }
    }

    fn apply_compare_result(&mut self, res: CompareResult, cx: &mut Context<Self>) {
        if self.closed {
            drop_body_images(res.body, cx);
            return;
        }
        self.left_meta = Some(res.left);
        self.right_meta = Some(res.right);
        self.identical = res.identical;
        let files = match &res.body {
            CompareBody::Text { files, .. } => files.clone(),
            _ => Vec::new(),
        };
        let dark = cx.theme().mode.is_dark();
        let reinstall = self.highlighter.is_dark() != dark;
        if reinstall {
            self.highlighter = DiffHighlighter::new(dark);
        }
        self.highlighter.reset();
        let hl = reinstall.then(|| self.highlighter.build());
        self.diff_state.update(cx, |state, cx| {
            if let Some(hl) = hl {
                state.set_files(std::iter::empty::<DiffFile>(), cx);
                state.set_syntax_highlighter(hl, cx);
            }
            state.set_files(files, cx);
        });
        let old = std::mem::replace(&mut self.body, res.body);
        drop_body_images(old, cx);
    }

    pub(crate) fn release_images(&mut self, cx: &mut Context<Self>) {
        self.closed = true;
        self.diff_state
            .update(cx, |state, cx| state.set_files(std::iter::empty::<DiffFile>(), cx));
        let old = std::mem::replace(&mut self.body, CompareBody::Closed);
        drop_body_images(old, cx);
    }

    fn copy_hunk(
        &mut self,
        hunk_index: usize,
        direction: HunkDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving || self.closed {
            return;
        }
        let CompareBody::Text { hunks, .. } = &self.body else {
            return;
        };
        if self.identical {
            return;
        }
        let Some(hunk) = hunks.get(hunk_index).cloned() else {
            return;
        };
        let expect = HunkExpect {
            left_sha256: self.left_meta.as_ref().and_then(|m| m.sha256.clone()),
            right_sha256: self.right_meta.as_ref().and_then(|m| m.sha256.clone()),
            left_block: hunk.left_block.clone(),
            right_block: hunk.right_block.clone(),
        };
        let (left, right) = (self.left_path.clone(), self.right_path.clone());
        self.saving = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let left_bg = left.clone();
            let right_bg = right.clone();
            let res = cx
                .background_spawn(async move {
                    copy_hunk_to_file(&left_bg, &right_bg, &hunk, direction, &expect)?;
                    Ok::<CompareResult, String>(run_compare(&left_bg, &right_bg))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match res {
                    Ok(result) => this.apply_compare_result(result, cx),
                    Err(e) => window.push_notification(crate::i18n::say(&e), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn format_delta(a: u64, b: u64) -> String {
    if a == b {
        "0 B".into()
    } else if b > a {
        format!("+{}", crate::fs::format_size(b - a))
    } else {
        format!("-{}", crate::fs::format_size(a - b))
    }
}

impl Render for CompareFilesModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        if self.highlighter.is_dark() != dark {
            self.highlighter = DiffHighlighter::new(dark);
            let hl = self.highlighter.build();
            let state = self.diff_state.clone();
            cx.defer(move |cx| {
                state.update(cx, |state, cx| state.set_syntax_highlighter(hl, cx));
            });
        }
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let success = theme.success;
        let danger = theme.danger;
        let mono = theme.mono_font_family.clone();

        let left_name = self.left_meta.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| crate::fs::display_name(&self.left_path));
        let right_name = self.right_meta.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| crate::fs::display_name(&self.right_path));

        let header = h_flex()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(secondary.opacity(0.35))
            .border_1()
            .border_color(border.opacity(0.6))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(fg).truncate().child(left_name))
                    .when_some(self.left_meta.as_ref(), |d, m| {
                        d.child(div().text_xs().font_family(mono.clone()).text_color(muted).child(crate::fs::format_size(m.size)))
                    }),
            )
            .child(
                div().text_xs().font_weight(FontWeight::MEDIUM).text_color(if self.identical { success } else { muted }).child(
                    if matches!(self.body, CompareBody::Loading) {
                        tr("Сравниваю…").to_string()
                    } else if self.identical {
                        tr("Идентичны").to_string()
                    } else if let (Some(l), Some(r)) = (&self.left_meta, &self.right_meta) {
                        format_delta(l.size, r.size)
                    } else {
                        tr("Различаются").to_string()
                    },
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_end()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(fg).truncate().child(right_name))
                    .when_some(self.right_meta.as_ref(), |d, m| {
                        d.child(div().text_xs().font_family(mono.clone()).text_color(muted).child(crate::fs::format_size(m.size)))
                    }),
            );

        let content: AnyElement = match &self.body {
            CompareBody::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(tr("Загрузка и сравнение файлов…"))
                .into_any_element(),
            CompareBody::Closed => div().into_any_element(),
            CompareBody::Error(err) => div()
                .p_3()
                .child(inline_error_banner(err.clone(), cx))
                .into_any_element(),
            CompareBody::Images(pair) => {
                let left_img = pair.left_img.clone();
                let right_img = pair.right_img.clone();
                let diff_img = pair.diff_img.clone();
                let (lw, lh) = pair.left_dims;
                let (rw, rh) = pair.right_dims;
                let diff_pct = pair.diff_percent;
                let mode = self.image_mode;
                let pct = self.curtain_pct;

                let toolbar = h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("cmp-img-side")
                                    .xsmall()
                                    .selected(mode == ImageMode::SideBySide)
                                    .label(tr("Рядом"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.image_mode = ImageMode::SideBySide;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-img-curtain")
                                    .xsmall()
                                    .selected(mode == ImageMode::Curtain)
                                    .label(tr("Шторка"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.image_mode = ImageMode::Curtain;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-img-diff")
                                    .xsmall()
                                    .selected(mode == ImageMode::Diff)
                                    .label(tr("Разница"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.image_mode = ImageMode::Diff;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono.clone())
                            .text_color(muted)
                            .child(format!("{lw}×{lh} vs {rw}×{rh} · Δ {diff_pct:.2}%")),
                    );

                let stage: AnyElement = match mode {
                    ImageMode::SideBySide => h_flex()
                        .gap_2()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .rounded_md()
                                .bg(secondary.opacity(0.35))
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .child(img(left_img).max_w_full().max_h_full().object_fit(ObjectFit::Contain)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .rounded_md()
                                .bg(secondary.opacity(0.35))
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .child(img(right_img).max_w_full().max_h_full().object_fit(ObjectFit::Contain)),
                        )
                        .into_any_element(),
                    ImageMode::Curtain => {
                        let frac = f32::from(pct) / 100.0;
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_2()
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .bg(secondary.opacity(0.35))
                                    .border_1()
                                    .border_color(border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(img(right_img).size_full().object_fit(ObjectFit::Contain)),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .left_0()
                                            .w(relative(frac))
                                            .overflow_hidden()
                                            .border_r_2()
                                            .border_color(theme.primary)
                                            .child(
                                                div()
                                                    // The clipped wrapper is `frac` of the stage; the
                                                    // reciprocal makes the layer itself stage-wide, so
                                                    // the left picture stays aligned with the right one.
                                                    .w(relative(if frac > 0. { 1. / frac } else { 1. }))
                                                    .h_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(img(left_img).size_full().object_fit(ObjectFit::Contain)),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .children([0u8, 25, 50, 75, 100].into_iter().map(|step| {
                                        Button::new(("cmp-curtain-step", usize::from(step)))
                                            .xsmall()
                                            .selected(pct == step)
                                            .label(format!("{step}%"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.curtain_pct = step;
                                                cx.notify();
                                            }))
                                    })),
                            )
                            .into_any_element()
                    }
                    ImageMode::Diff => div()
                        .flex_1()
                        .min_h_0()
                        .rounded_md()
                        .bg(secondary.opacity(0.35))
                        .border_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(img(diff_img).max_w_full().max_h_full().object_fit(ObjectFit::Contain))
                        .into_any_element(),
                };

                v_flex().size_full().min_h_0().gap_2().child(toolbar).child(stage).into_any_element()
            }
            CompareBody::Text { added, removed, hunks, .. } => {
                let added = *added;
                let removed = *removed;
                let has_changes = !self.diff_state.read(cx).files().is_empty();
                let split = self.diff_state.read(cx).mode() == DiffMode::Split;
                let saving = self.saving;
                let weak = cx.entity().downgrade();
                let toolbar = h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .font_family(mono.clone())
                            .child(div().text_color(success).child(format!("+{added}")))
                            .child(div().text_color(danger).child(format!("-{removed}"))),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("cmp-text-prev")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .label("↑")
                                    .named_tooltip(tr("Предыдущая область"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_state.update(cx, |state, cx| state.previous_change(cx));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-text-next")
                                    .xsmall()
                                    .ghost()
                                    .compact()
                                    .label("↓")
                                    .named_tooltip(tr("Следующая область"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_state.update(cx, |state, cx| state.next_change(cx));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-text-split")
                                    .xsmall()
                                    .ghost()
                                    .selected(split)
                                    .label(tr("Рядом"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_state.update(cx, |state, cx| {
                                            let split = state.mode() == DiffMode::Split;
                                            state.set_mode(
                                                if split { DiffMode::Unified } else { DiffMode::Split },
                                                cx,
                                            );
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cmp-text-only-diffs")
                                    .xsmall()
                                    .selected(self.only_diffs)
                                    .label(tr("Только отличия"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.only_diffs = !this.only_diffs;
                                        let lines = if this.only_diffs {
                                            Some(0)
                                        } else {
                                            Some(DIFF_CONTEXT_LINES)
                                        };
                                        this.diff_state
                                            .update(cx, |state, cx| state.set_context_lines(lines, cx));
                                        cx.notify();
                                    })),
                            ),
                    );

                let body: AnyElement = if has_changes {
                    let marks = hunks
                        .iter()
                        .enumerate()
                        .map(|(i, hunk)| DiffAnnotation::line(("cmp-hunk", i), hunk.annotation.clone()));
                    Diff::new(&self.diff_state)
                        .size_full()
                        .header_visible(false)
                        .annotations(marks)
                        .render_annotation(move |mark, _window, _cx| {
                            let ix = match mark.id() {
                                ElementId::NamedInteger(_, ix) => *ix as usize,
                                _ => usize::MAX,
                            };
                            let weak_right = weak.clone();
                            let weak_left = weak.clone();
                            h_flex()
                                .px_2()
                                .py_1()
                                .gap_1()
                                .items_center()
                                .child(
                                    Button::new(("cmp-hunk-to-right", ix))
                                        .xsmall()
                                        .ghost()
                                        .compact()
                                        .disabled(saving)
                                        .label("→")
                                        .named_tooltip(tr("Скопировать блок слева направо"))
                                        .on_click(move |_, window, cx| {
                                            let _ = weak_right.update(cx, |this, cx| {
                                                this.copy_hunk(ix, HunkDirection::LeftToRight, window, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(("cmp-hunk-to-left", ix))
                                        .xsmall()
                                        .ghost()
                                        .compact()
                                        .disabled(saving)
                                        .label("←")
                                        .named_tooltip(tr("Скопировать блок справа налево"))
                                        .on_click(move |_, window, cx| {
                                            let _ = weak_left.update(cx, |this, cx| {
                                                this.copy_hunk(ix, HunkDirection::RightToLeft, window, cx);
                                            });
                                        }),
                                )
                        })
                        .into_any_element()
                } else {
                    let message = if self.identical { tr("Идентичны") } else { tr("Различаются") };
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(empty_state(
                            if self.identical { Lucide::Files } else { Lucide::FileDiff },
                            message,
                            None,
                            cx,
                        ))
                        .into_any_element()
                };

                v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_2()
                    .child(toolbar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(body),
                    )
                    .into_any_element()
            }
            CompareBody::Binary => {
                let row = |label: &str, left: String, right: String| {
                    h_flex()
                        .gap_3()
                        .py_1()
                        .border_b_1()
                        .border_color(border.opacity(0.5))
                        .text_xs()
                        .child(div().w(crate::ui::s(110.)).text_color(muted).child(label.to_string()))
                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_color(fg).child(left))
                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_color(fg).child(right))
                };
                let (ls, rs) = match (&self.left_meta, &self.right_meta) {
                    (Some(l), Some(r)) => (crate::fs::format_size(l.size), crate::fs::format_size(r.size)),
                    _ => (String::new(), String::new()),
                };
                let (lh, rh) = match (&self.left_meta, &self.right_meta) {
                    (Some(l), Some(r)) => (l.sha256.clone().unwrap_or_default(), r.sha256.clone().unwrap_or_default()),
                    _ => (String::new(), String::new()),
                };
                v_flex()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if self.identical { success } else { danger })
                            .pb_2()
                            .child(if self.identical {
                                tr("Бинарные файлы полностью идентичны (SHA-256 совпадает)")
                            } else {
                                tr("Бинарные файлы различаются")
                            }),
                    )
                    .child(row(tr("Размер"), ls, rs))
                    .child(row("SHA-256", lh, rh))
                    .into_any_element()
            }
        };

        v_flex()
            .size_full()
            .flex_1()
            .min_h_0()
            .gap_3()
            .w_full()
            .child(header)
            .child(div().flex_1().min_h_0().min_w_0().flex().flex_col().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn builds_unified_patch_with_merged_context_and_hunks() {
        let left = "a\nb\nc\n";
        let right = "a\nB\nc\nd\n";
        let (patch, raw, added, removed) = build_patch(left, right, "left.txt", "right.txt");
        assert_eq!((added, removed), (2, 1));
        assert_eq!(
            patch,
            "--- a/left.txt\n+++ b/right.txt\n@@ -1,3 +1,4 @@\n a\n-b\n+B\n c\n+d\n"
        );
        assert_eq!(raw.len(), 2, "two separate changed blocks");
        assert_eq!(
            (raw[0].left_start, raw[0].left_count, raw[0].right_start, raw[0].right_count),
            (1, 1, 1, 1)
        );
        assert_eq!(raw[0].left_block, vec!["b"]);
        assert_eq!(raw[0].right_block, vec!["B"]);
        assert_eq!(
            (raw[1].left_start, raw[1].left_count, raw[1].right_start, raw[1].right_count),
            (3, 0, 3, 1)
        );
        assert_eq!(raw[1].left_block, Vec::<String>::new());
        assert_eq!(raw[1].right_block, vec!["d"]);

        let (files, hunks, added, removed) = parse_text_diff(left, right, "left.txt", "right.txt").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path().to_string(), "right.txt");
        assert_eq!((added, removed), (2, 1));
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].annotation.path().to_string(), "right.txt");
        assert_eq!(hunks[0].annotation.line(), 2);
        assert_eq!(hunks[0].annotation.side(), DiffSide::Modified);
    }

    #[test]
    fn large_diff_uses_real_matches_without_downgrade() {
        let count = 1_500usize;
        let left: String = (0..count).map(|i| format!("line {i}\n")).collect();
        let mut right_lines: Vec<String> = (1..count).map(|i| format!("line {i}\n")).collect();
        right_lines.push("line 0\n".to_string());
        let right = right_lines.concat();
        let (files, hunks, added, removed) = parse_text_diff(&left, &right, "left.txt", "right.txt").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((added, removed), (1, 1));
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].left_block, vec!["line 0"]);
        assert!(hunks[0].right_block.is_empty());
        assert_eq!(hunks[1].right_block, vec!["line 0"]);
        assert!(hunks[1].left_block.is_empty());
    }

    #[test]
    fn unified_patch_marks_missing_final_newline() {
        let (patch, raw, added, removed) = build_patch("alpha\nbeta", "alpha\nBETA\n", "left.txt", "right.txt");
        assert_eq!((added, removed), (1, 1));
        assert!(patch.contains("-beta\n\\ No newline at end of file\n+BETA\n"), "{patch}");
        assert!(!patch.contains("+BETA\n\\ No newline"), "{patch}");
        assert_eq!(raw.len(), 1);

        let (files, hunks, _, _) = parse_text_diff("alpha\nbeta", "alpha\nBETA\n", "left.txt", "right.txt").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].left_block, vec!["beta"]);
        assert_eq!(hunks[0].right_block, vec!["BETA"]);

        let (patch, _, _, _) = build_patch("a\nb", "a\nc", "l.txt", "r.txt");
        assert!(patch.contains("-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n"), "{patch}");
        assert!(parse_text_diff("a\nb", "a\nc", "l.txt", "r.txt").is_ok());
    }

    #[test]
    fn pixel_diff_counts_exact_difference_percentage() {
        let mut a = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        let mut b = a.clone();
        b.put_pixel(0, 0, image::Rgba([250, 20, 30, 255]));
        let (_, pct) = build_pixel_diff(&a, &b);
        assert!((pct - 25.0).abs() < 0.01, "expected 25%, got {pct}");
        a.put_pixel(0, 0, image::Rgba([250, 20, 30, 255]));
        let (_, pct_same) = build_pixel_diff(&a, &b);
        assert_eq!(pct_same, 0.0);
    }

    fn hunks_of(left: &str, right: &str) -> Vec<Hunk> {
        parse_text_diff(left, right, "left.txt", "right.txt").unwrap().1
    }

    #[test]
    fn hunk_metadata_tracks_line_ranges() {
        let hunks = hunks_of("one\ntwo\nthree\nfour\n", "one\nTWO\nthree\nfour\nfive\n");
        assert_eq!(hunks.len(), 2);
        let first = &hunks[0];
        assert_eq!(
            (first.left_start, first.left_count, first.right_start, first.right_count),
            (1, 1, 1, 1)
        );
        let second = &hunks[1];
        assert_eq!(
            (second.left_start, second.left_count, second.right_start, second.right_count),
            (4, 0, 4, 1)
        );
    }

    #[test]
    fn apply_hunk_replaces_both_directions() {
        let left = "alpha\nbeta\ngamma\n";
        let right = "alpha\nBETA\ngamma\n";
        let hunks = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        assert_eq!(apply_hunk_left_to_right(left, right, &hunks[0]).as_deref(), Some(left));
        assert_eq!(apply_hunk_right_to_left(left, right, &hunks[0]).as_deref(), Some(right));
    }

    #[test]
    fn apply_hunk_handles_insert_and_delete() {
        let left = "a\nc\n";
        let right = "a\nb\nc\n";
        let hunks = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        // Left has no "b": copying left to right deletes it, copying right to left inserts it.
        assert_eq!(apply_hunk_left_to_right(left, right, &hunks[0]).as_deref(), Some(left));
        assert_eq!(apply_hunk_right_to_left(left, right, &hunks[0]).as_deref(), Some(right));
    }

    #[test]
    fn apply_hunk_handles_first_and_last_lines() {
        let left = "first\nkeep\nlast\n";
        let right = "FIRST\nkeep\nLAST\n";
        let hunks = hunks_of(left, right);
        assert_eq!(hunks.len(), 2);
        // Hunk at the first line.
        assert_eq!((hunks[0].left_start, hunks[0].right_start), (0, 0));
        let after_first = apply_hunk_left_to_right(left, right, &hunks[0]).unwrap();
        assert_eq!(after_first, "first\nkeep\nLAST\n");
        // Hunk at the last line.
        assert_eq!((hunks[1].left_start, hunks[1].left_count), (2, 1));
        let after_last = apply_hunk_left_to_right(left, right, &hunks[1]).unwrap();
        assert_eq!(after_last, "FIRST\nkeep\nlast\n");
        let last_into_left = apply_hunk_right_to_left(left, right, &hunks[1]).unwrap();
        assert_eq!(last_into_left, "first\nkeep\nLAST\n");
        assert_eq!(
            apply_hunk_to_target("a\nb\n", 3, 0, &["c"]),
            None,
            "out-of-range target start must be rejected"
        );
    }

    #[test]
    fn apply_hunk_preserves_crlf_and_trailing_newline() {
        let left = "new\nkeep\n";
        let right = "old\r\nkeep\r\n";
        let hunks = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        let updated = apply_hunk_left_to_right(left, right, &hunks[0]).unwrap();
        assert_eq!(updated, "new\r\nkeep\r\n");

        let right_no_newline = "old\r\nkeep";
        let updated = apply_hunk_left_to_right(left, right_no_newline, &hunks[0]).unwrap();
        assert_eq!(updated, "new\r\nkeep", "trailing-newline absence must be preserved");

        let crlf_left = "x\r\nold\r\ny\r\n";
        let crlf_right = "x\r\nnew\r\ny\r\n";
        let hunks = hunks_of(crlf_left, crlf_right);
        let updated = apply_hunk_right_to_left(crlf_left, crlf_right, &hunks[0]).unwrap();
        assert_eq!(updated, crlf_right);
        assert!(updated.contains("\r\n"));

        // CRLF files compare by line content; the generated patch stays LF.
        let (patch, _, _, _) = build_patch("a\r\nb\r\n", "a\r\nB\r\n", "left.txt", "right.txt");
        assert!(patch.contains("-b\n+B\n"), "{patch}");
        assert!(!patch.contains('\r'), "patch transport must not carry CR");
    }

    fn expect_for(hunk: &Hunk, left: &str, right: &str) -> HunkExpect {
        HunkExpect {
            left_sha256: Some(sha256_bytes(left.as_bytes())),
            right_sha256: Some(sha256_bytes(right.as_bytes())),
            left_block: hunk.left_block.clone(),
            right_block: hunk.right_block.clone(),
        }
    }

    #[test]
    fn copy_hunk_rejects_file_changed_after_diff() {
        let dir = tempfile::tempdir().unwrap();
        let left_path = dir.path().join("left.txt");
        let right_path = dir.path().join("right.txt");
        let left = "alpha\nbeta\ngamma\n";
        let right = "alpha\nBETA\ngamma\n";
        std::fs::write(&left_path, left).unwrap();
        std::fs::write(&right_path, right).unwrap();
        let hunks = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        let expect = expect_for(&hunks[0], left, right);

        // Target file changes underneath before the merge is applied.
        let changed = "completely\ndifferent\ncontents\n";
        std::fs::write(&right_path, changed).unwrap();
        let err = copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &expect)
            .unwrap_err();
        assert!(err.contains("изменился"), "{err}");
        assert_eq!(std::fs::read_to_string(&right_path).unwrap(), changed);

        // Also reject when only line-order/slice shifted even without hashes.
        std::fs::write(&right_path, right).unwrap();
        let mut no_hashes = expect.clone();
        no_hashes.left_sha256 = None;
        no_hashes.right_sha256 = None;
        std::fs::write(&right_path, "alpha\nCHANGED\ngamma\n").unwrap();
        let err = copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &no_hashes)
            .unwrap_err();
        assert!(err.contains("изменился"), "{err}");
        assert_eq!(std::fs::read_to_string(&right_path).unwrap(), "alpha\nCHANGED\ngamma\n");
    }

    #[test]
    fn huge_diff_falls_back_to_one_block_instead_of_myers() {
        let left: String = (0..5_000).map(|i| format!("a{i}\n")).collect();
        let right: String = (0..5_000).map(|i| format!("b{i}\n")).collect();
        let (files, hunks, added, removed) = parse_text_diff(&left, &right, "left.txt", "right.txt").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((added, removed), (5_000, 5_000));
        assert_eq!(hunks.len(), 1, "unmatched middle becomes one delete/insert block");
        assert_eq!((hunks[0].left_count, hunks[0].right_count), (5_000, 5_000));

        let big_left: String = (0..20_001).map(|i| format!("{i}\n")).collect();
        let big_right: String = (1..20_002).map(|i| format!("{i}\n")).collect();
        let (_, hunks, _, _) = parse_text_diff(&big_left, &big_right, "l.txt", "r.txt").unwrap();
        assert_eq!(hunks.len(), 1);
    }

    #[test]
    fn copy_hunk_writes_target_preserving_crlf_and_missing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let left_path = dir.path().join("left.txt");
        let right_path = dir.path().join("right.txt");

        let left = "alpha\nbeta";
        let right = "alpha\r\nBETA";
        std::fs::write(&left_path, left).unwrap();
        std::fs::write(&right_path, right).unwrap();
        let hunks = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        let expect = expect_for(&hunks[0], left, right);
        copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &expect).unwrap();
        assert_eq!(std::fs::read_to_string(&right_path).unwrap(), "alpha\r\nbeta");

        let right_nl = "alpha\r\nBETA\r\n";
        std::fs::write(&right_path, right_nl).unwrap();
        let hunks = hunks_of(left, right_nl);
        assert_eq!(hunks.len(), 1);
        let expect = expect_for(&hunks[0], left, right_nl);
        copy_hunk_to_file(&left_path, &right_path, &hunks[0], HunkDirection::LeftToRight, &expect).unwrap();
        assert_eq!(std::fs::read_to_string(&right_path).unwrap(), "alpha\r\nbeta\r\n");
    }
}
