//! Theme Studio modal (`FEN-031.5`): live semantic token editor, WCAG AA
//! contrast check, versioned `ThemeFileV1` export, Apply, and Reset to Carbon.

use crate::ui::CenteredDialog as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, Theme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::design::theme_bridge::apply_tokens;
use crate::design::tokens::{DesignTokens, THEME_SCHEMA_VERSION, ThemeFileV1, contrast_ratio};
use crate::i18n::{tr, trf};
use crate::themes;

pub struct ThemeStudioModal {
    name_in: Entity<InputState>,
    canvas_in: Entity<InputState>,
    surface_in: Entity<InputState>,
    text_in: Entity<InputState>,
    accent_in: Entity<InputState>,
    status: String,
    _subs: Vec<Subscription>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ThemeStudioModal::new(window, cx));
    window.open_centered(cx, move |dialog, _, _| {
        dialog
            .title(tr("Студия тем FolderFox"))
            .w(crate::ui::s(560.))
            .child(view.clone())
    });
}

impl ThemeStudioModal {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let c = DesignTokens::CARBON;
        let mk = |val: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut st = InputState::new(window, cx);
                st.set_value(val, window, cx);
                st
            })
        };
        let name_in = mk("Carbon Custom".into(), window, cx);
        let canvas_in = mk(format!("#{:06X}", c.canvas), window, cx);
        let surface_in = mk(format!("#{:06X}", c.surface), window, cx);
        let text_in = mk(format!("#{:06X}", c.text), window, cx);
        let accent_in = mk(format!("#{:06X}", c.accent), window, cx);
        let _subs = [&name_in, &canvas_in, &surface_in, &text_in, &accent_in]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        Self { name_in, canvas_in, surface_in, text_in, accent_in, status: String::new(), _subs }
    }

    fn build_file(&self, cx: &App) -> ThemeFileV1 {
        let c = DesignTokens::CARBON;
        ThemeFileV1 {
            schema_version: THEME_SCHEMA_VERSION,
            name: self.name_in.read(cx).value().trim().to_string(),
            dark: true,
            canvas: self.canvas_in.read(cx).value().trim().to_string(),
            surface: self.surface_in.read(cx).value().trim().to_string(),
            raised: format!("#{:06X}", c.raised),
            border: format!("#{:06X}", c.border),
            text: self.text_in.read(cx).value().trim().to_string(),
            muted: format!("#{:06X}", c.muted),
            accent: self.accent_in.read(cx).value().trim().to_string(),
            selection: format!("#{:06X}", c.selection),
            danger: format!("#{:06X}", c.danger),
        }
    }

    fn parse_current(&self, cx: &App) -> Result<(String, DesignTokens), String> {
        let file = self.build_file(cx);
        let raw = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
        ThemeFileV1::parse_json(&raw)
    }

    fn on_apply(&mut self, cx: &mut Context<Self>) {
        match self.parse_current(cx) {
            Ok((name, tokens)) => {
                apply_tokens(Theme::global_mut(cx), &tokens);
                cx.refresh_windows();
                self.status = trf("Тема «{}» применена", &[&name]);
            }
            Err(e) => self.status = crate::i18n::say(&e),
        }
        cx.notify();
    }

    fn on_export(&mut self, cx: &mut Context<Self>) {
        match self.parse_current(cx) {
            Ok((name, _)) => {
                let file = self.build_file(cx);
                let json = serde_json::to_string_pretty(&file).unwrap_or_default();
                if let Some(dir) = crate::util::config_dir().map(|d| d.join("themes")) {
                    let safe: String = name
                        .chars()
                        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                        .collect();
                    let path = dir.join(format!("{}.json", if safe.is_empty() { "custom" } else { &safe }));
                    match crate::util::write_bytes_atomic(&path, json.as_bytes(), false) {
                        Ok(()) => {
                            let _ = themes::scan_user();
                            self.status = trf("Сохранено: {}", &[&path.display()]);
                        }
                        Err(e) => self.status = crate::i18n::say(&e),
                    }
                }
            }
            Err(e) => self.status = crate::i18n::say(&e),
        }
        cx.notify();
    }

    fn on_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = DesignTokens::CARBON;
        self.canvas_in.update(cx, |i, cx| i.set_value(format!("#{:06X}", c.canvas), window, cx));
        self.surface_in.update(cx, |i, cx| i.set_value(format!("#{:06X}", c.surface), window, cx));
        self.text_in.update(cx, |i, cx| i.set_value(format!("#{:06X}", c.text), window, cx));
        self.accent_in.update(cx, |i, cx| i.set_value(format!("#{:06X}", c.accent), window, cx));
        apply_tokens(Theme::global_mut(cx), &c);
        cx.refresh_windows();
        self.status = tr("Сброшено к Carbon").into();
        cx.notify();
    }
}

impl Render for ThemeStudioModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let parsed = self.parse_current(cx);
        let contrast_line = match &parsed {
            Ok((_, t)) => format!(
                "WCAG AA: text/canvas {:.1}:1 · text/surface {:.1}:1",
                contrast_ratio(t.text, t.canvas),
                contrast_ratio(t.text, t.surface)
            ),
            Err(e) => trf("Ошибка: {}", &[&crate::i18n::say(e)]),
        };

        let row = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .items_center()
                .gap_2()
                .child(div().w(crate::ui::s(110.)).text_xs().text_color(muted).child(label))
                .child(div().flex_1().child(Input::new(input).small()))
        };

        v_flex()
            .gap_2()
            .p_2()
            .child(row("Name", &self.name_in))
            .child(row("Canvas", &self.canvas_in))
            .child(row("Surface", &self.surface_in))
            .child(row("Text", &self.text_in))
            .child(row("Accent", &self.accent_in))
            .child(div().text_xs().text_color(muted).child(contrast_line))
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_xs().child(self.status.clone()))
            })
            .child(
                h_flex()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("ts-apply")
                            .primary()
                            .small()
                            .label(tr("Применить"))
                            .on_click(cx.listener(|this, _, _, cx| this.on_apply(cx))),
                    )
                    .child(
                        Button::new("ts-export")
                            .small()
                            .label(tr("Экспорт JSON"))
                            .on_click(cx.listener(|this, _, _, cx| this.on_export(cx))),
                    )
                    .child(
                        Button::new("ts-reset")
                            .ghost()
                            .small()
                            .label(tr("Сбросить"))
                            .on_click(cx.listener(|this, _, window, cx| this.on_reset(window, cx))),
                    ),
            )
    }
}
