//! Internal Dev Component Gallery (`--features dev`, `FEN-020.3`).
//!
//! Displays semantic Carbon tokens, live WCAG AA contrast ratios, button/badge
//! states, and typography hierarchy for DPI and theme verification.

use crate::ui::CenteredDialog as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use super::tokens::{DesignTokens, RADIUS, SPACING, contrast_ratio};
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
        let c = DesignTokens::CARBON;

        let swatches: [(&str, u32, Option<u32>); 11] = [
            ("canvas", c.canvas, Some(c.text)),
            ("surface", c.surface, Some(c.text)),
            ("raised", c.raised, Some(c.text)),
            ("border", c.border, None),
            ("text", c.text, Some(c.canvas)),
            ("muted", c.muted, Some(c.canvas)),
            ("accent", c.accent, Some(c.on_accent)),
            ("selection", c.selection, Some(c.text)),
            ("danger", c.danger, Some(c.canvas)),
            ("success", c.success, Some(c.canvas)),
            ("warning", c.warning, Some(c.canvas)),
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
                            .px(crate::ui::s(SPACING[1]))
                            .py(crate::ui::s(SPACING[0]))
                            .rounded(crate::ui::s(RADIUS[0]))
                            .border_1()
                            .border_color(border)
                            .child(div().w(crate::ui::s(14.)).h(crate::ui::s(14.)).rounded(crate::ui::s(RADIUS[0])).bg(themes::color(rgb)))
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
