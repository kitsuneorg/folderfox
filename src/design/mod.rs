//! FolderFox Design System foundation (`FEN-020.2`).
//!
//! Single source of truth for semantic design tokens (Carbon default + presets)
//! and the bridge into `gpui_kit::component::Theme`.

#[cfg(feature = "dev")]
pub mod gallery;
pub mod resolve;
pub mod style;
pub mod theme_bridge;
pub mod tokens;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::s;

/// Shared modal header: icon badge, semibold title and optional muted subtitle
/// with a hairline bottom border.
pub fn modal_header(
    icon: Lucide,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let badge = div()
        .size(s(30.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .child(Icon::new(icon).size_4().text_color(theme.primary));
    h_flex()
        .w_full()
        .px_4()
        .py_3()
        .gap_3()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(badge)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(title.into()),
                )
                .when_some(subtitle, |d, subtitle| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(subtitle),
                    )
                }),
        )
}

/// Consistent danger-tinted alert banner for inline errors inside modals.
pub fn inline_error_banner(message: impl Into<SharedString>, cx: &App) -> Div {
    let danger = cx.theme().danger;
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(danger.opacity(0.45))
        .bg(danger.opacity(0.10))
        .child(Icon::new(Lucide::TriangleAlert).size_4().flex_shrink_0().text_color(danger))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(danger)
                .child(message.into()),
        )
}

/// Centered empty-state block for empty lists, comparison results and
/// connection sets.
pub fn empty_state(
    icon: Lucide,
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    v_flex()
        .w_full()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .py_8()
        .child(
            div()
                .size(s(40.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(theme.secondary.opacity(0.6))
                .child(Icon::new(icon).size_5().text_color(theme.muted_foreground)),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .text_center()
                .child(title.into()),
        )
        .when_some(hint, |d, hint| {
            d.child(
                div()
                    .max_w(s(360.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .text_center()
                    .child(hint),
            )
        })
}

/// Consistent top-bordered footer bar for modals and dialogs.
pub fn modal_footer(cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .w_full()
        .px_4()
        .py_2p5()
        .border_t_1()
        .border_color(theme.border)
        .items_center()
        .justify_between()
        .gap_2()
}
