//! Radial quick-converter overlay (`Ctrl+Alt+C`), inspired by Atlas's fast
//! format ring: lets the user pick a target format around a central hub with
//! mouse or keyboard (`←`/`→`/`Tab` + `Enter`) while previewing the output
//! filename and any lossy / layer-flattening consequences.

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::convert::{self, Offer};
use crate::i18n::{tr, trf};
use crate::pane::FilePane;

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
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr("Быстрая конвертация"))
            .width(px(620.))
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

impl Render for RadialConvertView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (src_label, src_ext) = self.source_summary();
        let active_offer = self.offers.get(self.active).cloned();
        let ring_size = 268.0_f32;
        let center = ring_size / 2.0;
        let radius = 98.0_f32;
        let node_w = 78.0_f32;
        let node_h = 34.0_f32;

        let mut ring = div()
            .relative()
            .w(px(ring_size))
            .h(px(ring_size))
            .flex_shrink_0()
            // Subtle outer guide circle
            .child(
                div()
                    .absolute()
                    .left(px(center - radius))
                    .top(px(center - radius))
                    .w(px(radius * 2.0))
                    .h(px(radius * 2.0))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border.opacity(0.45)),
            )
            // Center hub
            .child(
                v_flex()
                    .absolute()
                    .left(px(center - 46.0))
                    .top(px(center - 46.0))
                    .w(px(92.0))
                    .h(px(92.0))
                    .rounded_full()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .px(px(6.))
                    .child(Icon::new(Lucide::RefreshCw).size(px(16.)).text_color(theme.primary))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(src_ext.to_ascii_uppercase()),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme.muted_foreground)
                            .max_w(px(76.))
                            .truncate()
                            .child(src_label),
                    ),
            );

        for (i, offer) in self.offers.iter().enumerate() {
            let (x, y) = ring_slot_pos(i, self.offers.len(), center, center, radius);
            let selected = i == self.active;
            let short = offer.ext.to_ascii_uppercase();
            ring = ring.child(
                div()
                    .id(("radial-slot", i))
                    .absolute()
                    .left(px(x - node_w / 2.0))
                    .top(px(y - node_h / 2.0))
                    .w(px(node_w))
                    .h(px(node_h))
                    .rounded(px(17.))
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

        let details = if let Some(ref offer) = active_offer {
            let hint = consequence_hint(&src_ext, offer.ext, offer.lossy);
            let out_name = self.preview_output_name(offer);
            let dest_dir = self.dest_folder_label();
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(10.))
                .p(px(14.))
                .rounded(px(10.))
                .bg(theme.secondary.opacity(0.45))
                .border_1()
                .border_color(theme.border)
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(tr("Формат")),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(offer.label.clone()),
                        ),
                )
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(tr("Результат")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .truncate()
                                .child(out_name),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(trf("Папка: {}", &[&dest_dir])),
                        ),
                )
                .child(
                    div()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(if offer.lossy || src_ext == "psd" {
                            theme.warning.opacity(0.14)
                        } else {
                            theme.primary.opacity(0.10)
                        })
                        .text_size(px(11.))
                        .text_color(theme.foreground)
                        .child(tr(hint)),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .pt(px(4.))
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
                )
        } else {
            v_flex()
        };

        v_flex()
            .id("radial-convert-root")
            .track_focus(&self.focus)
            .gap(px(10.))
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
            .child(
                h_flex()
                    .items_center()
                    .gap(px(16.))
                    .child(ring)
                    .child(details),
            )
            .child(
                div()
                    .text_size(px(11.))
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
