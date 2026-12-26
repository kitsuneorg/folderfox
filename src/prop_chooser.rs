//! Windows Property System column chooser modal (`IPropertyStore`).
//! Lets users select up to 8 dynamic Details columns (duration, artist, album,
//! camera model, dimensions, bit rate, authors, etc.) persisted in `propcols.json`.

use crate::ui::CenteredDialog as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use folderfox_core::propcols::{MAX_PROPERTY_COLUMNS, PropColumn};
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PropColsGlobal {
    pub columns: Vec<PropColumn>,
}
impl Global for PropColsGlobal {}

fn propcols_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("propcols.json"))
}

pub fn init(cx: &mut App) {
    let saved: PropColsGlobal = propcols_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default();
    cx.set_global(saved);
}

fn save(cx: &App) {
    if let Some(g) = cx.try_global::<PropColsGlobal>()
        && let Some(path) = propcols_file()
    {
        let _ = crate::util::write_json_atomic(&path, g, false);
    }
}

pub fn active_columns(cx: &App) -> Vec<PropColumn> {
    cx.try_global::<PropColsGlobal>()
        .map(|g| g.columns.clone())
        .unwrap_or_default()
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| PropChooserModal::new(window, cx));
    window.open_centered(cx, move |dialog, _, _| {
        let title = if cfg!(windows) { tr("Колонки свойств Windows") } else { tr("Колонки свойств") };
        dialog.title(title).w(crate::ui::s(540.)).child(view.clone())
    });
}

struct PropChooserModal {
    filter: Entity<InputState>,
    catalog: Arc<Mutex<Vec<(String, String, bool)>>>,
    _sub: Subscription,
}

impl PropChooserModal {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск свойства…")));
        let mut initial: Vec<(String, String, bool)> = Vec::new();
        #[cfg(windows)]
        {
            for &(canon, label) in folderfox_win::propcols::COMMON_PROPS {
                initial.push((canon.to_string(), label.to_string(), false));
            }
        }
        #[cfg(not(windows))]
        {
            for &(canon, label) in crate::portable_props::PORTABLE_PROPS {
                initial.push((canon.to_string(), label.to_string(), false));
            }
        }
        let g = crate::settings::General::get(cx);
        for p in crate::plugins::column_plugins(&g.plugins) {
            let pname = p.manifest.name.get(&g.language);
            for col in &p.manifest.columns {
                let canon = format!("plugin:{}:{}", p.manifest.id, col.id);
                let label = format!("{} ({pname})", col.title.get(&g.language));
                if !initial.iter().any(|(c, _, _)| c == &canon) {
                    initial.push((canon, label, col.right_align));
                }
            }
        }
        // Keep already-chosen columns (e.g. from a disabled or removed plugin)
        // visible in the chooser so the user can always uncheck and free the slot.
        for col in active_columns(cx) {
            if !initial.iter().any(|(c, _, _)| c == &col.canonical) {
                initial.push((col.canonical, col.label, col.right_align));
            }
        }
        let catalog = Arc::new(Mutex::new(initial));
        #[cfg(windows)]
        {
            let cat = catalog.clone();
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let all = cx
                    .background_executor()
                    .spawn(async move { folderfox_win::propcols::list_viewable_properties() })
                    .await;
                if !all.is_empty() {
                    let mut g = cat.lock().unwrap_or_else(|e| e.into_inner());
                    for p in all {
                        if !g.iter().any(|(c, _, _)| c == &p.canonical) {
                            g.push((p.canonical, p.display_name, false));
                        }
                    }
                }
                let _ = weak.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        let _sub = cx.subscribe(&filter, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        Self { filter, catalog, _sub }
    }
}

impl Render for PropChooserModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, hover_bg) = (theme.muted_foreground, theme.border, theme.list_hover);
        let q = self.filter.read(cx).value().trim().to_lowercase();
        let chosen = active_columns(cx);
        let at_limit = chosen.len() >= MAX_PROPERTY_COLUMNS;
        let items: Vec<(String, String, bool)> = self
            .catalog
            .lock().unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(c, d, _)| q.is_empty() || d.to_lowercase().contains(&q) || c.to_lowercase().contains(&q))
            .take(150)
            .cloned()
            .collect();

        let mut list = v_flex()
            .id("propcols-list")
            .h(crate::ui::s(320.))
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_1();

        for (i, (canon, label, right_align)) in items.into_iter().enumerate() {
            let is_on = chosen.iter().any(|c| c.canonical == canon);
            let disabled = at_limit && !is_on;
            let canon_c = canon.clone();
            let label_c = label.clone();
            list = list.child(
                h_flex()
                    .id(("pc-row", i))
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .gap_2()
                    .items_center()
                    .when(!disabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover_bg)))
                    .when(disabled, |d| d.opacity(0.45))
                    .child(
                        Checkbox::new(("pc-chk", i))
                            .checked(is_on)
                            .disabled(disabled)
                            .accessibility_label(crate::i18n::label(&label).to_string()),
                    )
                    .child(div().flex_1().text_sm().child(crate::i18n::label(&label).to_string()))
                    .child(div().text_xs().text_color(muted).child(canon))
                    .when(!disabled, |d| {
                        d.on_click(cx.listener(move |_, _, _, cx| {
                            let g = cx.default_global::<PropColsGlobal>();
                            if let Some(pos) = g.columns.iter().position(|c| c.canonical == canon_c) {
                                g.columns.remove(pos);
                            } else if g.columns.len() < MAX_PROPERTY_COLUMNS {
                                g.columns.push(PropColumn {
                                    canonical: canon_c.clone(),
                                    label: label_c.clone(),
                                    width: 130.0,
                                    right_align,
                                });
                            }
                            save(cx);
                            cx.refresh_windows();
                            cx.notify();
                        }))
                    }),
            );
        }

        v_flex()
            .gap_3()
            .child(Input::new(&self.filter).small())
            .child(div().text_xs().text_color(muted).child(trf("Выбрано: {} / {}", &[&chosen.len(), &MAX_PROPERTY_COLUMNS])))
            .child(list)
            .child(
                h_flex().justify_end().child(
                    Button::new("pc-close")
                        .small()
                        .label(tr("Готово"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}
