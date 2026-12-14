//! Internal Dev Component Gallery (`--features dev`, `FEN-020.3`).
//!
//! Displays semantic Carbon tokens, live WCAG AA contrast ratios, button/badge
//! states, and typography hierarchy for DPI and theme verification.

use crate::ui::CenteredDialog as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use super::tokens::contrast_ratio;
use crate::i18n::tr;
use crate::themes;

pub struct DesignGalleryModal;

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| DesignGalleryModal);
    window.open_centered(cx, move |dialog, _, _| {
        dialog
            .title(tr("Галерея компонентов FolderFox"))
            .w(crate::ui::s(680.))
            .child(view.clone())
    });
}

impl Render for DesignGalleryModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let u = crate::themes::rgb_u32;
        let (canvas, surface, raised, brd, text, mut_c, accent, on_acc, sel, danger, success, warning) = (
            u(theme.background),
            u(theme.sidebar),
            u(theme.secondary),
            u(theme.border),
            u(theme.foreground),
            u(theme.muted_foreground),
            u(theme.primary),
            u(theme.primary_foreground),
            u(theme.list_active),
            u(theme.danger),
            u(theme.success),
            u(theme.warning),
        );

        let swatches: [(&str, u32, Option<u32>); 11] = [
            ("canvas", canvas, Some(text)),
            ("surface", surface, Some(text)),
            ("raised", raised, Some(text)),
            ("border", brd, None),
            ("text", text, Some(canvas)),
            ("muted", mut_c, Some(canvas)),
            ("accent", accent, Some(on_acc)),
            ("selection", sel, Some(text)),
            ("danger", danger, Some(canvas)),
            ("success", success, Some(canvas)),
            ("warning", warning, Some(canvas)),
        ];

        v_flex()
            .gap_3()
            .p_2()
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr("Цвета Carbon и контраст WCAG AA")))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(swatches.into_iter().map(|(name, rgb, pair)| {
                        let ratio = pair.map(|p| format!("{:.1}:1", contrast_ratio(rgb, p)));
                        h_flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(border)
                            .child(div().w(crate::ui::s(14.)).h(crate::ui::s(14.)).rounded_sm().bg(themes::color(rgb)))
                            .child(div().text_xs().child(format!("{name} #{rgb:06X}")))
                            .children(ratio.map(|r| div().text_xs().text_color(muted).child(r)))
                    })),
            )
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr("Состояния кнопок")))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Button::new("gal-primary").primary().small().label(tr("Обычная")))
                    .child(Button::new("gal-ghost").ghost().small().label(tr("Без фона")))
                    .child(Button::new("gal-danger").danger().small().label(tr("Опасная")))
                    .child(Button::new("gal-disabled").small().disabled(true).label(tr("Недоступная"))),
            )
    }
}
