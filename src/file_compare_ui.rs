//! Two-file comparison modal: visual image comparison (side-by-side, split
//! curtain slider, pixel diff), line-by-line text diff, and binary SHA-256 /
//! metadata comparison.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};

const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DIFF_LINES: usize = 4_000;
const MAX_IMAGE_SIDE: u32 = 1_200;

#[derive(Clone, Debug)]
struct FileMeta {
    name: String,
    size: u64,
    sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffTag {
    Equal,
    Added,
    Removed,
}

#[derive(Clone, Debug)]
struct DiffLine {
    tag: DiffTag,
    left_no: Option<usize>,
    right_no: Option<usize>,
    text: String,
}

/// One contiguous block of non-equal diff lines. `start_idx..end_idx` are
/// indices into the diff line list; the `left_*`/`right_*` pairs are 0-based
/// line ranges in the left and right files.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    start_idx: usize,
    end_idx: usize,
    left_start: usize,
    left_count: usize,
    right_start: usize,
    right_count: usize,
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
        lines: Vec<DiffLine>,
        added: usize,
        removed: usize,
        truncated: bool,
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
    visible_lines: Vec<usize>,
    hunks: Vec<Hunk>,
    saving: bool,
    image_mode: ImageMode,
    curtain_pct: u8,
    scroll: UniformListScrollHandle,
    closed: bool,
    _task: Option<Task<()>>,
}

pub fn open(left: PathBuf, right: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| CompareFilesModal::new(left, right, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(880., 660., 560., 400.), move |dialog, _, _| {
        let view_close = view.clone();
        dialog
            .title(tr("Сравнение файлов"))
            .child(view.clone())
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
    let (dyn_img, _) = crate::viewers::util::decode_image_path(path)?;
    let orig = (dyn_img.width(), dyn_img.height());
    let resized = if orig.0 > MAX_IMAGE_SIDE || orig.1 > MAX_IMAGE_SIDE {
        dyn_img.resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, image::imageops::FilterType::Triangle)
    } else {
        dyn_img
    };
    Ok((resized.to_rgba8(), orig))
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

/// Computes a bounded line diff between `a` and `b` using an LCS DP on the
/// trimmed middle window (common prefix/suffix stripped first for O(1) fast path).
fn diff_lines(a: &[&str], b: &[&str]) -> (Vec<DiffLine>, usize, usize) {
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut out = Vec::with_capacity(a.len().max(b.len()));
    for i in 0..prefix {
        out.push(DiffLine {
            tag: DiffTag::Equal,
            left_no: Some(i + 1),
            right_no: Some(i + 1),
            text: a[i].to_string(),
        });
    }

    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];
    let mut added = 0usize;
    let mut removed = 0usize;

    // Fallback to simple block diff when the differing middle exceeds DP budget.
    if mid_a.len().saturating_mul(mid_b.len()) > 2_000_000 {
        for (i, line) in mid_a.iter().enumerate() {
            removed += 1;
            out.push(DiffLine {
                tag: DiffTag::Removed,
                left_no: Some(prefix + i + 1),
                right_no: None,
                text: (*line).to_string(),
            });
        }
        for (j, line) in mid_b.iter().enumerate() {
            added += 1;
            out.push(DiffLine {
                tag: DiffTag::Added,
                left_no: None,
                right_no: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
        }
    } else {
        let m = mid_a.len();
        let n = mid_b.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let idx = |i: usize, j: usize| i * (n + 1) + j;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[idx(i, j)] = if mid_a[i] == mid_b[j] {
                    dp[idx(i + 1, j + 1)] + 1
                } else {
                    dp[idx(i + 1, j)].max(dp[idx(i, j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if mid_a[i] == mid_b[j] {
                out.push(DiffLine {
                    tag: DiffTag::Equal,
                    left_no: Some(prefix + i + 1),
                    right_no: Some(prefix + j + 1),
                    text: mid_a[i].to_string(),
                });
                i += 1;
                j += 1;
            } else if dp[idx(i + 1, j)] >= dp[idx(i, j + 1)] {
                removed += 1;
                out.push(DiffLine {
                    tag: DiffTag::Removed,
                    left_no: Some(prefix + i + 1),
                    right_no: None,
                    text: mid_a[i].to_string(),
                });
                i += 1;
            } else {
                added += 1;
                out.push(DiffLine {
                    tag: DiffTag::Added,
                    left_no: None,
                    right_no: Some(prefix + j + 1),
                    text: mid_b[j].to_string(),
                });
                j += 1;
            }
        }
        while i < m {
            removed += 1;
            out.push(DiffLine {
                tag: DiffTag::Removed,
                left_no: Some(prefix + i + 1),
                right_no: None,
                text: mid_a[i].to_string(),
            });
            i += 1;
        }
        while j < n {
            added += 1;
            out.push(DiffLine {
                tag: DiffTag::Added,
                left_no: None,
                right_no: Some(prefix + j + 1),
                text: mid_b[j].to_string(),
            });
            j += 1;
        }
    }

    for k in 0..suffix {
        let li = a.len() - suffix + k;
        let ri = b.len() - suffix + k;
        out.push(DiffLine {
            tag: DiffTag::Equal,
            left_no: Some(li + 1),
            right_no: Some(ri + 1),
            text: a[li].to_string(),
        });
    }
    (out, added, removed)
}

/// Groups contiguous non-equal lines into hunks with 0-based line ranges for
/// both files.
fn group_hunks(lines: &[DiffLine]) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    let (mut left_pos, mut right_pos) = (0usize, 0usize);
    let mut i = 0usize;
    while i < lines.len() {
        match lines[i].tag {
            DiffTag::Equal => {
                left_pos += 1;
                right_pos += 1;
                i += 1;
            }
            DiffTag::Removed | DiffTag::Added => {
                let start_idx = i;
                let (left_start, right_start) = (left_pos, right_pos);
                let (mut left_count, mut right_count) = (0usize, 0usize);
                while i < lines.len() && lines[i].tag != DiffTag::Equal {
                    match lines[i].tag {
                        DiffTag::Removed => {
                            left_pos += 1;
                            left_count += 1;
                        }
                        DiffTag::Added => {
                            right_pos += 1;
                            right_count += 1;
                        }
                        DiffTag::Equal => unreachable!(),
                    }
                    i += 1;
                }
                hunks.push(Hunk {
                    start_idx,
                    end_idx: i,
                    left_start,
                    left_count,
                    right_start,
                    right_count,
                });
            }
        }
    }
    hunks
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

fn write_text_atomic(target: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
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
    // Keep the previous version as a safe backup while the new file is renamed
    // into place, then move that backup to Trash. If Trash is unavailable the
    // hidden backup stays next to the file instead of being lost.
    let backup = (0..1000)
        .map(|_| {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            dir.join(format!(".folderfox-old-{}-{seq}.tmp", std::process::id()))
        })
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free backup file"))?;
    if let Err(e) = std::fs::rename(target, &backup) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::rename(&backup, target);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = crate::ops::trash_paths(std::slice::from_ref(&backup));
    Ok(())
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

fn hunk_blocks(lines: &[DiffLine], hunk: &Hunk) -> Option<(Vec<String>, Vec<String>)> {
    let block = lines.get(hunk.start_idx..hunk.end_idx)?;
    let mut left = Vec::with_capacity(hunk.left_count);
    let mut right = Vec::with_capacity(hunk.right_count);
    for line in block {
        match line.tag {
            DiffTag::Removed => left.push(line.text.clone()),
            DiffTag::Added => right.push(line.text.clone()),
            DiffTag::Equal => return None,
        }
    }
    (left.len() == hunk.left_count && right.len() == hunk.right_count).then_some((left, right))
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
        let mut l_lines: Vec<&str> = lt.lines().collect();
        let mut r_lines: Vec<&str> = rt.lines().collect();
        let truncated = l_lines.len() > MAX_DIFF_LINES || r_lines.len() > MAX_DIFF_LINES;
        l_lines.truncate(MAX_DIFF_LINES);
        r_lines.truncate(MAX_DIFF_LINES);
        let (lines, added, removed) = diff_lines(&l_lines, &r_lines);
        return CompareResult {
            left,
            right,
            identical,
            body: CompareBody::Text { lines, added, removed, truncated },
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
        Self {
            left_path,
            right_path,
            left_meta: None,
            right_meta: None,
            identical: false,
            body: CompareBody::Loading,
            only_diffs: false,
            visible_lines: Vec::new(),
            hunks: Vec::new(),
            saving: false,
            image_mode: ImageMode::SideBySide,
            curtain_pct: 50,
            scroll: UniformListScrollHandle::new(),
            closed: false,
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
        let old = std::mem::replace(&mut self.body, res.body);
        drop_body_images(old, cx);
        self.rebuild_visible_lines();
    }

    fn release_images(&mut self, cx: &mut Context<Self>) {
        self.closed = true;
        let old = std::mem::replace(&mut self.body, CompareBody::Closed);
        drop_body_images(old, cx);
    }

    fn rebuild_visible_lines(&mut self) {
        if let CompareBody::Text { lines, .. } = &self.body {
            self.visible_lines = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| !self.only_diffs || l.tag != DiffTag::Equal)
                .map(|(i, _)| i)
                .collect();
            self.hunks = group_hunks(lines);
        } else {
            self.visible_lines.clear();
            self.hunks.clear();
        }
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
        let CompareBody::Text { lines, truncated, .. } = &self.body else {
            return;
        };
        if *truncated || self.identical {
            return;
        }
        let Some(hunk) = self.hunks.get(hunk_index).cloned() else {
            return;
        };
        let Some((left_block, right_block)) = hunk_blocks(lines, &hunk) else {
            return;
        };
        let expect = HunkExpect {
            left_sha256: self.left_meta.as_ref().and_then(|m| m.sha256.clone()),
            right_sha256: self.right_meta.as_ref().and_then(|m| m.sha256.clone()),
            left_block,
            right_block,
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

    fn render_text_rows(
        &mut self,
        range: std::ops::Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let success = theme.success;
        let danger = theme.danger;
        let mono = theme.mono_font_family.clone();
        let (truncated, saving, not_identical) = (
            matches!(&self.body, CompareBody::Text { truncated: true, .. }),
            self.saving,
            !self.identical,
        );
        let show_actions = !truncated && not_identical;
        let CompareBody::Text { lines, .. } = &self.body else {
            return Vec::new();
        };
        range
            .filter_map(|vis_ix| {
                let line_ix = *self.visible_lines.get(vis_ix)?;
                let line = lines.get(line_ix)?;
                let (prefix, bg, color) = match line.tag {
                    DiffTag::Added => ("+", Some(success.opacity(0.14)), success),
                    DiffTag::Removed => ("-", Some(danger.opacity(0.14)), danger),
                    DiffTag::Equal => (" ", None, fg),
                };
                let lno = line.left_no.map_or_else(String::new, |n| n.to_string());
                let rno = line.right_no.map_or_else(String::new, |n| n.to_string());
                let hunk_idx = self
                    .hunks
                    .binary_search_by_key(&line_ix, |h| h.start_idx)
                    .ok()
                    .filter(|_| show_actions);
                Some(
                    h_flex()
                        .w_full()
                        .h(crate::ui::s(20.))
                        .px_2()
                        .gap_2()
                        .font_family(mono.clone())
                        .text_xs()
                        .when_some(bg, |d, c| d.bg(c))
                        .child(div().w(crate::ui::s(38.)).text_right().text_color(muted).child(lno))
                        .child(div().w(crate::ui::s(38.)).text_right().text_color(muted).child(rno))
                        .child(div().w(crate::ui::s(12.)).text_color(color).child(prefix))
                        .when(show_actions, |d| {
                            d.child(
                                div().w(crate::ui::s(46.)).flex_shrink_0().when_some(hunk_idx, |d, idx| {
                                    d.child(
                                        h_flex()
                                            .gap_0p5()
                                            .items_center()
                                            .child(
                                                Button::new(("cmp-hunk-to-right", line_ix))
                                                    .xsmall()
                                                    .ghost()
                                                    .compact()
                                                    .disabled(saving)
                                                    .label("→")
                                                    .named_tooltip(tr("Скопировать блок слева направо"))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.copy_hunk(idx, HunkDirection::LeftToRight, window, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new(("cmp-hunk-to-left", line_ix))
                                                    .xsmall()
                                                    .ghost()
                                                    .compact()
                                                    .disabled(saving)
                                                    .label("←")
                                                    .named_tooltip(tr("Скопировать блок справа налево"))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.copy_hunk(idx, HunkDirection::RightToLeft, window, cx);
                                                    })),
                                            ),
                                    )
                                }),
                            )
                        })
                        .child(div().flex_1().min_w_0().truncate().text_color(fg).child(line.text.clone()))
                        .into_any_element(),
                )
            })
            .collect()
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
            .p_2()
            .rounded_md()
            .bg(secondary.opacity(0.45))
            .border_1()
            .border_color(border)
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
                .p_4()
                .text_sm()
                .text_color(danger)
                .child(err.clone())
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
            CompareBody::Text { added, removed, truncated, .. } => {
                let added = *added;
                let removed = *removed;
                let truncated = *truncated;
                let count = self.visible_lines.len();
                let toolbar = h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .font_family(mono.clone())
                            .child(div().text_color(success).child(format!("+{added}")))
                            .child(div().text_color(danger).child(format!("-{removed}")))
                            .when(truncated, |d| d.child(div().text_color(muted).child(tr("(показаны первые 4000 строк)")))),
                    )
                    .child(
                        Button::new("cmp-text-only-diffs")
                            .xsmall()
                            .selected(self.only_diffs)
                            .label(tr("Только отличия"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.only_diffs = !this.only_diffs;
                                this.rebuild_visible_lines();
                                cx.notify();
                            })),
                    );

                let list = uniform_list(
                    "file-compare-lines",
                    count,
                    cx.processor(Self::render_text_rows),
                )
                .size_full()
                .w_full()
                .track_scroll(&self.scroll);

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
                            .child(list),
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
            .min_h_0()
            .gap_3()
            .w_full()
            .child(header)
            .child(div().flex_1().min_h_0().min_w_0().flex().flex_col().child(content))
            .child(
                h_flex()
                    .justify_end()
                    .child(
                        Button::new("cmp-files-close")
                            .label(tr("Закрыть"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.release_images(cx);
                                window.close_dialog(cx);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn text_diff_detects_added_and_removed_lines() {
        let a = ["alpha", "beta", "gamma"];
        let b = ["alpha", "BETA", "gamma", "delta"];
        let (lines, added, removed) = diff_lines(&a, &b);
        assert_eq!(added, 2);
        assert_eq!(removed, 1);
        assert_eq!(lines.iter().filter(|l| l.tag == DiffTag::Equal).count(), 2);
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

    fn hunks_of(left: &str, right: &str) -> (Vec<DiffLine>, Vec<Hunk>) {
        let l: Vec<&str> = left.lines().collect();
        let r: Vec<&str> = right.lines().collect();
        let (lines, _, _) = diff_lines(&l, &r);
        let hunks = group_hunks(&lines);
        (lines, hunks)
    }

    #[test]
    fn group_hunks_tracks_line_ranges() {
        let a = ["one", "two", "three", "four"];
        let b = ["one", "TWO", "three", "four", "five"];
        let (lines, added, removed) = diff_lines(&a, &b);
        assert_eq!((added, removed), (2, 1));
        let hunks = group_hunks(&lines);
        assert_eq!(hunks.len(), 2);

        let first = &hunks[0];
        assert_eq!(
            (first.left_start, first.left_count, first.right_start, first.right_count),
            (1, 1, 1, 1)
        );
        assert!(lines[first.start_idx..first.end_idx].iter().all(|l| l.tag != DiffTag::Equal));

        let second = &hunks[1];
        assert_eq!(
            (second.left_start, second.left_count, second.right_start, second.right_count),
            (4, 0, 4, 1)
        );
        assert_eq!(second.end_idx, lines.len());
        for hunk in &hunks {
            assert!(hunk.start_idx < hunk.end_idx);
            assert!(lines[hunk.start_idx].tag != DiffTag::Equal);
            assert!(lines[hunk.end_idx - 1].tag != DiffTag::Equal);
        }
    }

    #[test]
    fn apply_hunk_replaces_both_directions() {
        let left = "alpha\nbeta\ngamma\n";
        let right = "alpha\nBETA\ngamma\n";
        let (_, hunks) = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        assert_eq!(apply_hunk_left_to_right(left, right, &hunks[0]).as_deref(), Some(left));
        assert_eq!(apply_hunk_right_to_left(left, right, &hunks[0]).as_deref(), Some(right));
    }

    #[test]
    fn apply_hunk_handles_insert_and_delete() {
        let left = "a\nc\n";
        let right = "a\nb\nc\n";
        let (_, hunks) = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        // Left has no "b": copying left to right deletes it, copying right to left inserts it.
        assert_eq!(apply_hunk_left_to_right(left, right, &hunks[0]).as_deref(), Some(left));
        assert_eq!(apply_hunk_right_to_left(left, right, &hunks[0]).as_deref(), Some(right));
    }

    #[test]
    fn apply_hunk_handles_first_and_last_lines() {
        let left = "first\nkeep\nlast\n";
        let right = "FIRST\nkeep\nLAST\n";
        let (lines, hunks) = hunks_of(left, right);
        assert_eq!(hunks.len(), 2);
        // Hunk at the first line.
        assert_eq!((hunks[0].left_start, hunks[0].right_start), (0, 0));
        let after_first = apply_hunk_left_to_right(left, right, &hunks[0]).unwrap();
        assert_eq!(after_first, "first\nkeep\nLAST\n");
        // Hunk at the last line.
        assert_eq!((hunks[1].left_start, hunks[1].left_count), (2, 1));
        assert_eq!(hunks[1].end_idx, lines.len());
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
        let (_, hunks) = hunks_of(left, right);
        assert_eq!(hunks.len(), 1);
        let updated = apply_hunk_left_to_right(left, right, &hunks[0]).unwrap();
        assert_eq!(updated, "new\r\nkeep\r\n");

        let right_no_newline = "old\r\nkeep";
        let updated = apply_hunk_left_to_right(left, right_no_newline, &hunks[0]).unwrap();
        assert_eq!(updated, "new\r\nkeep", "trailing-newline absence must be preserved");

        let crlf_left = "x\r\nold\r\ny\r\n";
        let crlf_right = "x\r\nnew\r\ny\r\n";
        let (_, hunks) = hunks_of(crlf_left, crlf_right);
        let updated = apply_hunk_right_to_left(crlf_left, crlf_right, &hunks[0]).unwrap();
        assert_eq!(updated, crlf_right);
        assert!(updated.contains("\r\n"));
    }

    fn expect_for(lines: &[DiffLine], hunk: &Hunk, left: &str, right: &str) -> HunkExpect {
        let (left_block, right_block) = hunk_blocks(lines, hunk).unwrap();
        HunkExpect {
            left_sha256: Some(sha256_bytes(left.as_bytes())),
            right_sha256: Some(sha256_bytes(right.as_bytes())),
            left_block,
            right_block,
        }
    }

    #[test]
    fn copy_hunk_rejects_file_changed_after_diff() {
        let dir = std::env::temp_dir().join(format!("folderfox-hunk-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let left_path = dir.join("left.txt");
        let right_path = dir.join("right.txt");
        let left = "alpha\nbeta\ngamma\n";
        let right = "alpha\nBETA\ngamma\n";
        std::fs::write(&left_path, left).unwrap();
        std::fs::write(&right_path, right).unwrap();
        let (lines, _, _) = diff_lines(&["alpha", "beta", "gamma"], &["alpha", "BETA", "gamma"]);
        let hunks = group_hunks(&lines);
        assert_eq!(hunks.len(), 1);
        let expect = expect_for(&lines, &hunks[0], left, right);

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

        let _ = std::fs::remove_dir_all(&dir);
    }
}
