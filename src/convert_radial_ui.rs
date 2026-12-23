//! Radial quick-converter overlay (`Ctrl+Alt+Q`), inspired by Atlas's fast
//! format ring: lets the user pick a target format around a central hub with
//! mouse or keyboard (`←`/`→`/`Tab` + `Enter`) while previewing the output
//! filename and any lossy / layer-flattening consequences.

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::convert::{self, Offer};
use crate::i18n::{tr, trf};
use crate::pane::FilePane;
use crate::ui::{CenteredDialog as _, s};

/// Maximum number of format nodes shown on the radial ring.
const MAX_RING_OFFERS: usize = 8;

/// Returns a specific, human-readable consequence hint for converting `src_ext` → `dst_ext`.
pub(crate) fn consequence_hint(src_ext: &str, dst_ext: &str, lossy: bool) -> &'static str {
    let s = src_ext.to_ascii_lowercase();
    let d = dst_ext.to_ascii_lowercase();
    if s == "psd" || s == "psb" {
        return "Слои PSD будут сведены в одно изображение";
    }
    if matches!(d.as_str(), "jpg" | "jpeg" | "bmp") && matches!(s.as_str(), "png" | "webp" | "gif" | "svg" | "ico" | "avif" | "tiff" | "tif") {
        return "Прозрачность не сохранится в этом формате";
    }
    if d == "gif" && convert::is_video(&s) {
        return "Видео будет преобразовано в анимацию без звука";
    }
    if lossy {
        "Сжатие с потерями качества"
    } else {
        "Конвертация без потерь качества"
    }
}

/// Computes `(left_px, top_px)` offsets for slot `idx` of `count` around a center `(cx, cy)` with radius `r`.
pub(crate) fn ring_slot_pos(idx: usize, count: usize, cx: f32, cy: f32, radius: f32) -> (f32, f32) {
    if count == 0 {
        return (cx, cy);
    }
    // Start at top (-90 deg) and step clockwise.
    let angle = -std::f32::consts::FRAC_PI_2 + (idx as f32 / count as f32) * TAU;
    (cx + radius * angle.cos(), cy + radius * angle.sin())
}

pub fn open(files: Vec<PathBuf>, pane: WeakEntity<FilePane>, window: &mut Window, cx: &mut App) {
    if files.is_empty() {
        return;
    }
    let g = crate::settings::General::get(cx);
    let needs_ffmpeg = files.iter().any(|p| convert::wants_ffmpeg(&convert::ext_of(p)));
    let ffmpeg_ok = needs_ffmpeg && convert::ffmpeg_path(&g.convert).is_some();
    let mut offers = convert::offers(&files, ffmpeg_ok);
    if offers.is_empty() {
        window.push_notification(tr("Для выбранных файлов нет доступных форматов конвертации"), cx);
        return;
    }
    offers.truncate(MAX_RING_OFFERS);

    let view = cx.new(|cx| RadialConvertView {
        files,
        offers,
        active: 0,
        pane,
        focus: cx.focus_handle(),
    });
    let focus = view.read(cx).focus.clone();
    let view_enter = view.clone();
    window.open_centered(cx, move |dialog, _, _| {
        let view_ok = view_enter.clone();
        dialog
            .title(tr("Быстрая конвертация"))
            .width(s(656.))
            .on_ok(move |_, window, cx| {
                let _ = view_ok.update(cx, |this, cx| this.run_active(window, cx));
                false
            })
            .child(view.clone())
    });
    window.focus(&focus, cx);
}

struct RadialConvertView {
    files: Vec<PathBuf>,
    offers: Vec<Offer>,
    active: usize,
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
}

impl Focusable for RadialConvertView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RadialConvertView {
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.offers.is_empty() {
            return;
        }
        let n = self.offers.len() as isize;
        self.active = ((self.active as isize + delta).rem_euclid(n)) as usize;
        cx.notify();
    }

    fn run_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(offer) = self.offers.get(self.active).cloned() else { return };
        let files = self.files.clone();
        let pane = self.pane.clone();
        window.close_dialog(cx);
        let _ = pane.update(cx, |p, cx| p.convert_files(files, offer, window, cx));
    }

    fn open_advanced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files = self.files.clone();
        let pane = self.pane.clone();
        window.close_dialog(cx);
        window.defer(cx, move |w, cx| crate::convert_ui::open(files, pane, w, cx));
    }

    fn preview_output_name(&self, offer: &Offer) -> String {
        if self.files.len() == 1 {
            let src = &self.files[0];
            let stem = src
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into());
            format!("{stem}.{}", offer.ext)
        } else {
            trf("{} файлов → *.{}", &[&self.files.len(), &offer.ext])
        }
    }

    fn source_summary(&self) -> (String, String) {
        let first_ext = self
            .files
            .first()
            .map(|p| convert::ext_of(p))
            .unwrap_or_default();
        let label = if self.files.len() == 1 {
            self.files[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            trf("{} файлов", &[&self.files.len()])
        };
        (label, first_ext)
    }

    fn dest_folder_label(&self) -> String {
        self.files
            .first()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name().or_else(|| Some(p.as_os_str())))
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| Path::new(".").display().to_string())
    }
}

// Keep the full ring only when the details, both actions and the hint fit.
fn compact_layout(width: f32, height: f32) -> bool {
    width < 688. || height < 416.
}

impl Render for RadialConvertView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let scale = crate::ui::scale();
        let compact = compact_layout(f32::from(viewport.width) / scale, f32::from(viewport.height) / scale);
        let theme = cx.theme();
        let (src_label, src_ext) = self.source_summary();
        let active_offer = self.offers.get(self.active);
        let ring_size = 280.0_f32;
        let center = ring_size / 2.0;
        let radius = 104.0_f32;
        let node_w = 68.0_f32;
        let node_h = 34.0_f32;

        let mut formats = if compact {
            h_flex().flex_wrap().gap_1().items_center().child(
                div()
                    .max_w(s(128.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(src_label),
            )
        } else {
            div()
                .relative()
                .w(s(ring_size))
                .h(s(ring_size))
                .flex_shrink_0()
                // Subtle outer guide circle
                .child(
                    div()
                        .absolute()
                        .left(s(center - radius))
                        .top(s(center - radius))
                        .w(s(radius * 2.0))
                        .h(s(radius * 2.0))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border.opacity(0.45)),
                )
                // Center hub
                .child(
                    v_flex()
                        .absolute()
                        .left(s(center - 46.0))
                        .top(s(center - 46.0))
                        .w(s(92.0))
                        .h(s(92.0))
                        .rounded_full()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .items_center()
                        .justify_center()
                        .gap(s(2.))
                        .px(s(6.))
                        .child(Icon::new(Lucide::RefreshCw).size(s(16.)).text_color(theme.primary))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(src_ext.to_ascii_uppercase()),
                        )
                        .child(
                            div()
                                .text_size(s(11.))
                                .text_color(theme.muted_foreground)
                                .max_w(s(76.))
                                .truncate()
                                .child(src_label),
                        ),
                )
        };

        for (i, offer) in self.offers.iter().enumerate() {
            let (x, y) = ring_slot_pos(i, self.offers.len(), center, center, radius);
            let selected = i == self.active;
            let short = offer.ext.to_ascii_uppercase();
            formats = formats.child(
                div()
                    .id(("radial-slot", i))
                    .flex_shrink_0()
                    .when(compact, |slot| slot.px_2().h(s(26.)).rounded_md())
                    .when(!compact, |slot| {
                        slot.absolute()
                            .left(s(x - node_w / 2.0))
                            .top(s(y - node_h / 2.0))
                            .w(s(node_w))
                            .h(s(node_h))
                            .rounded_full()
                    })
                    .border_1()
                    .border_color(if selected { theme.primary } else { theme.border })
                    .bg(if selected { theme.primary } else { theme.background })
                    .text_color(if selected { theme.primary_foreground } else { theme.foreground })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered && this.active != i {
                            this.active = i;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.active = i;
                        this.run_active(window, cx);
                    }))
                    .child(short),
            );
        }

        let mut body = if compact { v_flex().gap_2() } else { h_flex().items_center().gap_4() };
        body = body.child(formats);
        if let Some(offer) = active_offer {
            let hint = consequence_hint(&src_ext, offer.ext, offer.lossy);
            let folder = trf("Папка: {}", &[&self.dest_folder_label()]);
            let details = v_flex()
                .min_w_0()
                .when(!compact, |d| {
                    d.flex_1()
                        .gap_2()
                        .p_3()
                        .rounded_lg()
                        .bg(theme.secondary.opacity(0.45))
                        .border_1()
                        .border_color(theme.border)
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(offer.label.clone()))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(tr("Результат")))
                })
                .when(compact, |d| d.gap_1())
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(self.preview_output_name(offer)),
                )
                .child(div().text_xs().text_color(theme.muted_foreground).truncate().child(folder))
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(if offer.lossy || matches!(src_ext.as_str(), "psd" | "psb") {
                            theme.warning.opacity(0.14)
                        } else {
                            theme.primary.opacity(0.10)
                        })
                        .text_xs()
                        .child(tr(hint)),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .pt_1()
                        .child(
                            Button::new("radial-go")
                                .primary()
                                .small()
                                .label(tr("Конвертировать"))
                                .on_click(cx.listener(|this, _, w, cx| this.run_active(w, cx))),
                        )
                        .child(
                            Button::new("radial-adv")
                                .ghost()
                                .small()
                                .label(tr("Параметры…"))
                                .on_click(cx.listener(|this, _, w, cx| this.open_advanced(w, cx))),
                        ),
                );
            body = body.child(details);
        }

        v_flex()
            .id("radial-convert-root")
            .track_focus(&self.focus)
            .gap(s(10.))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "right" | "down" | "tab" => {
                        this.step(if ev.keystroke.modifiers.shift { -1 } else { 1 }, cx);
                        cx.stop_propagation();
                    }
                    "left" | "up" => {
                        this.step(-1, cx);
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.run_active(window, cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        window.close_dialog(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(body)
            .child(
                div()
                    .text_size(s(11.))
                    .text_color(theme.muted_foreground)
                    .child(tr("← / → — выбор формата · Enter — конвертировать · Esc — закрыть")),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn small_windows_use_wrapping_format_choices() {
        for scale in [1., 1.25, 1.5] {
            assert!(!compact_layout(1120. / scale, 700. / scale));
        }
        assert!(compact_layout(1120. / 2., 700. / 2.));
        assert!(compact_layout(860. / 1.5, 600. / 1.5));
        assert!(compact_layout(1280., 360.));
        assert!(compact_layout(560., 900.));
    }

    #[test]
    fn consequence_hints_cover_psd_alpha_and_lossy() {
        assert!(consequence_hint("psd", "png", false).contains("PSD"));
        assert!(consequence_hint("png", "jpg", true).contains("Прозрачность"));
        assert!(consequence_hint("mp4", "gif", true).contains("без звука"));
        assert!(consequence_hint("wav", "flac", false).contains("без потерь"));
    }

    #[test]
    fn ring_positions_start_at_top_and_distribute_evenly() {
        let (x0, y0) = ring_slot_pos(0, 4, 100.0, 100.0, 50.0);
        assert!((x0 - 100.0).abs() < 0.01 && (y0 - 50.0).abs() < 0.01);
        let (x1, y1) = ring_slot_pos(1, 4, 100.0, 100.0, 50.0);
        assert!((x1 - 150.0).abs() < 0.01 && (y1 - 100.0).abs() < 0.01);
    }
}
