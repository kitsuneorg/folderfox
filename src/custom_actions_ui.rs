//! Custom Actions modal (`FEN-031.6`): user-defined external actions backed by
//! `folderfox_core::custom_actions::CustomAction` with typed arguments and zero
//! shell interpolation.

use crate::ui::CenteredDialog as _;
use std::path::PathBuf;

use folderfox_core::custom_actions::{ActionScope, ArgTemplate, CustomAction};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ActionsStore {
    actions: Vec<CustomAction>,
}

fn store_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("custom_actions.json"))
}

fn load_store() -> ActionsStore {
    store_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default()
}

fn save_store(s: &ActionsStore) {
    if let Some(f) = store_file() {
        let _ = crate::util::write_json_atomic(&f, s, false);
    }
}

pub struct CustomActionsModal {
    selected: Option<PathBuf>,
    store: ActionsStore,
    label_in: Entity<InputState>,
    program_in: Entity<InputState>,
    status: String,
}

pub fn open(selected: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| CustomActionsModal::new(selected, window, cx));
    window.open_centered(cx, move |dialog, _, _| {
        dialog
            .title(tr("Пользовательские действия"))
            .w(crate::ui::s(620.))
            .child(view.clone())
    });
}

impl CustomActionsModal {
    fn new(selected: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            selected,
            store: load_store(),
            label_in: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название действия"))),
            program_in: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Программа (например, code)"))),
            status: String::new(),
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = self.label_in.read(cx).value().trim().to_string();
        let program = self.program_in.read(cx).value().trim().to_string();
        if label.is_empty() || program.is_empty() {
            return;
        }
        self.store.actions.push(CustomAction {
            id: format!("act-{}", self.store.actions.len() + 1),
            label,
            program,
            args: vec![ArgTemplate::SelectedPath],
            scope: ActionScope::Any,
            confirm_before_run: false,
        });
        save_store(&self.store);
        self.label_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.program_in.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    fn run(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(act) = self.store.actions.get(idx).cloned() else { return };
        let Some(target) = self.selected.as_deref() else {
            self.status = tr("Нет выбранного файла").into();
            cx.notify();
            return;
        };
        match act.resolve_argv(target) {
            Ok((prog, argv)) => match std::process::Command::new(&prog).args(&argv).spawn() {
                Ok(_) => self.status = trf("Запущено: {}", &[&prog]),
                Err(e) => self.status = crate::i18n::say(&e),
            },
            Err(e) => self.status = crate::i18n::say(&e),
        }
        cx.notify();
    }

    fn remove(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.store.actions.len() {
            self.store.actions.remove(idx);
            save_store(&self.store);
            cx.notify();
        }
    }
}

impl Render for CustomActionsModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_2()
            .p_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.label_in).small()))
                    .child(div().flex_1().child(Input::new(&self.program_in).small()))
                    .child(
                        Button::new("ca-add")
                            .primary()
                            .small()
                            .label(tr("Добавить"))
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .children(self.store.actions.iter().enumerate().map(|(i, act)| {
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new(("ca-run", i))
                                    .ghost()
                                    .small()
                                    .label(format!("{} ({})", act.label, act.program))
                                    .on_click(cx.listener(move |this, _, _, cx| this.run(i, cx))),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new(("ca-del", i))
                                    .ghost()
                                    .xsmall()
                                    .label("×")
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove(i, cx))),
                            )
                    })),
            )
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_xs().text_color(muted).child(self.status.clone()))
            })
    }
}
