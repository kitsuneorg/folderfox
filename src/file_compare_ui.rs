//! Two-file comparison modal: visual image comparison (side-by-side, split
//! curtain slider, pixel diff), line-by-line text diff, and binary SHA-256 /
//! metadata comparison.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::ui::{CenteredDialog as _, ResizableSpec};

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
                if view.closed {
                    drop_body_images(res.body, cx);
                    return;
                }
                view.left_meta = Some(res.left);
                view.right_meta = Some(res.right);
                view.identical = res.identical;
                let old = std::mem::replace(&mut view.body, res.body);
                drop_body_images(old, cx);
                view.rebuild_visible_lines();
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
            image_mode: ImageMode::SideBySide,
            curtain_pct: 50,
            scroll: UniformListScrollHandle::new(),
            closed: false,
            _task: Some(task),
        }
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
        } else {
            self.visible_lines.clear();
        }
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
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let theme = cx.theme();
                        let fg = theme.foreground;
                        let muted = theme.muted_foreground;
                        let success = theme.success;
                        let danger = theme.danger;
                        let mono = theme.mono_font_family.clone();
                        let CompareBody::Text { lines, .. } = &this.body else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|vis_ix| {
                                let line_ix = *this.visible_lines.get(vis_ix)?;
                                let line = lines.get(line_ix)?;
                                let (prefix, bg, color) = match line.tag {
                                    DiffTag::Added => ("+", Some(success.opacity(0.14)), success),
                                    DiffTag::Removed => ("-", Some(danger.opacity(0.14)), danger),
                                    DiffTag::Equal => (" ", None, fg),
                                };
                                let lno = line.left_no.map_or_else(String::new, |n| n.to_string());
                                let rno = line.right_no.map_or_else(String::new, |n| n.to_string());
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
                                        .child(div().flex_1().min_w_0().truncate().text_color(fg).child(line.text.clone()))
                                        .into_any_element(),
                                )
                            })
                            .collect()
                    }),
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
}
