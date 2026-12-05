//! Smart Collections modal (`FEN-031.4`): saved dynamic filter queries
//! persisted in `<config>/FolderFox/collections.json`, evaluated over the active
//! folder without moving files.

use crate::ui::CenteredDialog as _;
use std::path::PathBuf;

use folderfox_core::smart_collections::{CollectionItem, SmartCollection};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::{tr, trf};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct CollectionStore {
    items: Vec<SmartCollection>,
}

fn store_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("collections.json"))
}

fn load_store() -> CollectionStore {
    store_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default()
}

fn save_store(s: &CollectionStore) {
    if let Some(f) = store_file() {
        let _ = crate::util::write_json_atomic(&f, s, false);
    }
}

pub struct SmartCollectionsModal {
    dir: PathBuf,
    store: CollectionStore,
    name_in: Entity<InputState>,
    ext_in: Entity<InputState>,
    results: Vec<String>,
    active_name: String,
}

pub fn open(dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| SmartCollectionsModal::new(dir, window, cx));
    window.open_centered(cx, move |dialog, _, _| {
        dialog
            .title(tr("Умные коллекции"))
            .w(crate::ui::s(620.))
            .child(view.clone())
    });
}

impl SmartCollectionsModal {
    fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            dir,
            store: load_store(),
            name_in: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название коллекции"))),
            ext_in: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Расширения (png, pdf, rs)"))),
            results: Vec::new(),
            active_name: String::new(),
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_in.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        let exts: Vec<String> = self
            .ext_in
            .read(cx)
            .value()
            .split([',', ';', ' '])
            .map(|s| s.trim().trim_start_matches('.').to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        self.store.items.push(SmartCollection {
            id: format!("col-{}", self.store.items.len() + 1),
            name,
            name_contains: None,
            extensions: exts,
            min_size: None,
            max_size: None,
            required_tags: Vec::new(),
            stale: false,
        });
        save_store(&self.store);
        self.name_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.ext_in.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    fn evaluate(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(col) = self.store.items.get(idx).cloned() else { return };
        self.active_name = col.name.clone();
        self.results.clear();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let Ok(meta) = e.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let fname = e.file_name().to_string_lossy().into_owned();
                let lower = fname.to_lowercase();
                let ext = lower.rsplit_once('.').map(|(_, x)| x).unwrap_or("");
                let item = CollectionItem {
                    name_lower: &lower,
                    ext_lower: ext,
                    size: meta.len(),
                    tags: &[],
                };
                if col.matches(&item) {
                    self.results.push(fname);
                }
            }
        }
        cx.notify();
    }

    fn remove(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.store.items.len() {
            self.store.items.remove(idx);
            save_store(&self.store);
            cx.notify();
        }
    }
}

impl Render for SmartCollectionsModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        v_flex()
            .gap_2()
            .p_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.name_in).small()))
                    .child(div().flex_1().child(Input::new(&self.ext_in).small()))
                    .child(
                        Button::new("sc-add")
                            .primary()
                            .small()
                            .label(tr("Добавить"))
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .children(self.store.items.iter().enumerate().map(|(i, col)| {
                        let exts = col.extensions.join(", ");
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new(("sc-run", i))
                                    .ghost()
                                    .small()
                                    .label(format!("{} [{}]", col.name, exts))
                                    .on_click(cx.listener(move |this, _, _, cx| this.evaluate(i, cx))),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new(("sc-del", i))
                                    .ghost()
                                    .xsmall()
                                    .label("×")
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove(i, cx))),
                            )
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(trf("Найдено в папке: {}", &[&self.results.len()])),
            )
            .child(
                v_flex()
                    .id("sc-results")
                    .max_h(crate::ui::s(220.))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_2()
                    .gap_1()
                    .children(self.results.iter().take(200).map(|name| {
                        div().text_xs().child(name.clone())
                    })),
            )
    }
}
