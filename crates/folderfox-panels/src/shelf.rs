//! The Shelf: collect files and folders from any directories, then copy or move
//! them all into the active folder in one click.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use folderfox_core::shelf::Shelf;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::{fs, ops};

pub const PREVIEW_LEN: usize = 3;

#[derive(Default)]
struct ShelfGlobal {
    shelf: Shelf,
    paths: Arc<[PathBuf]>,
    folders: [bool; PREVIEW_LEN],
}
impl Global for ShelfGlobal {}

pub fn init(cx: &mut App) {
    cx.set_global(ShelfGlobal::default());
}

pub fn add_items(paths: Vec<PathBuf>, cx: &mut App) -> usize {
    let added = cx.default_global::<ShelfGlobal>().shelf.add_many(paths);
    if added > 0 {
        changed(cx);
    }
    added
}

pub fn count(cx: &App) -> usize {
    cx.try_global::<ShelfGlobal>().map_or(0, |s| s.shelf.len())
}

pub fn snapshot(cx: &App) -> (Arc<[PathBuf]>, [bool; PREVIEW_LEN]) {
    let state = cx.global::<ShelfGlobal>();
    (state.paths.clone(), state.folders)
}

// Share the drag payload across frames and keep filesystem probes off the UI thread.
fn changed(cx: &mut App) {
    let state = cx.default_global::<ShelfGlobal>();
    state.paths = Arc::from(state.shelf.items());
    state.folders = [false; PREVIEW_LEN];
    let paths = state.paths.clone();
    cx.refresh_windows();
    if paths.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let preview = paths.iter().take(PREVIEW_LEN).cloned().collect::<Vec<_>>();
        let folders = cx.background_spawn(async move {
            std::array::from_fn(|i| preview.get(i).is_some_and(|p| p.is_dir()))
        }).await;
        let _ = cx.update(|cx| {
            let state = cx.default_global::<ShelfGlobal>();
            if Arc::ptr_eq(&paths, &state.paths) {
                state.folders = folders;
                cx.refresh_windows();
            }
        });
    }).detach();
}

pub fn clear(cx: &mut App) {
    cx.default_global::<ShelfGlobal>().shelf.clear();
    changed(cx);
}

pub fn remove_items(paths: &[PathBuf], cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let shelf = &mut cx.default_global::<ShelfGlobal>().shelf;
    let before = shelf.len();
    shelf.remove_many(paths);
    if shelf.len() != before {
        changed(cx);
    }
}

pub fn transfer_items(op: ops::FileOp, paths: Vec<PathBuf>, target: PathBuf, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let rx = ops::run(op, paths.clone(), Some(target));
    if op == ops::FileOp::Move {
        cx.spawn(async move |cx| {
            if matches!(rx.await, Ok(Ok(()))) {
                let _ = cx.update(|cx| {
                    // Preserve items added while the move was running.
                    let shelf = &mut cx.default_global::<ShelfGlobal>().shelf;
                    shelf.remove_many(&paths);
                    changed(cx);
                });
            }
        }).detach();
    }
}

pub fn transfer(op: ops::FileOp, target: PathBuf, cx: &mut App) {
    let (paths, _) = snapshot(cx);
    transfer_items(op, paths.to_vec(), target, cx);
}

pub struct ShelfModal {
    target_dir: PathBuf,
    selected: HashSet<PathBuf>,
    keep_open: bool,
}

impl ShelfModal {
    pub fn new(target_dir: PathBuf) -> Self {
        Self {
            target_dir,
            selected: HashSet::new(),
            keep_open: false,
        }
    }

    pub fn set_target_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.target_dir != dir {
            self.target_dir = dir;
            cx.notify();
        }
    }

    pub fn is_keep_open(&self) -> bool {
        self.keep_open
    }

    pub fn toggle_selection(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        if !self.selected.remove(path) {
            self.selected.insert(path.clone());
        }
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let (items, _) = snapshot(cx);
        self.selected = items.iter().cloned().collect();
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selected.is_empty() {
            self.selected.clear();
            cx.notify();
        }
    }
}

pub fn open(target_dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| ShelfModal::new(target_dir));
    window.open_resizable_centered(cx, ResizableSpec::design(560., 480., 420., 320.), move |dialog, _, _| {
        dialog.title(tr("Полка (накопитель файлов)")).child(view.clone())
    });
}

impl Render for ShelfModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, accent) = (theme.muted_foreground, theme.border, theme.accent);
        let (items, _) = snapshot(cx);
        let selected_count = items.iter().filter(|p| self.selected.contains(p.as_path())).count();
        let has_items = !items.is_empty();
        let has_selection = selected_count > 0;
        let all_selected = has_items && selected_count == items.len();

        let mut list = v_flex()
            .id("shelf-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_1();

        if items.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(tr("Полка пуста. Добавляйте сюда файлы из любых папок, чтобы скопировать или переместить их разом.")),
            );
        } else {
            for (i, p) in items.iter().enumerate() {
                let checked = self.selected.contains(p.as_path());
                let toggle_path = p.clone();
                let rem = p.clone();
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .rounded_sm()
                        .px_1()
                        .py_0p5()
                        .when(checked, |d| d.bg(accent))
                        .child(
                            h_flex()
                                .id(("shelf-row", i))
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .cursor_pointer()
                                // Checkbox is visual-only; the row handles the single toggle click.
                                .child(Checkbox::new(("shelf-chk", i)).checked(checked))
                                .child(div().flex_1().min_w_0().truncate().text_sm().child(fs::display_name(p)))
                                .child(
                                    div()
                                        .max_w(crate::ui::s(220.))
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(p.parent().map(|d| d.display().to_string()).unwrap_or_default()),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_selection(&toggle_path, cx);
                                })),
                        )
                        .child(
                            crate::ui::icon_close_btn(("shelf-rm", i), tr("Убрать с полки")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.selected.remove(&rem);
                                    cx.default_global::<ShelfGlobal>().shelf.remove(&rem);
                                    changed(cx);
                                    cx.notify();
                                },
                            )),
                        ),
                );
            }
        }

        let remove_label = if has_selection {
            trf("Убрать ({})", &[&selected_count])
        } else {
            tr("Очистить").to_string()
        };

        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(div().text_xs().text_color(muted).child(trf(
                "Текущая папка назначения: {}",
                &[&self.target_dir.display()],
            )))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("shelf-select-all")
                                    .small()
                                    .disabled(!has_items || all_selected)
                                    .label(tr("Выбрать все"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.select_all(cx);
                                    })),
                            )
                            .child(
                                Button::new("shelf-clear-selection")
                                    .small()
                                    .disabled(!has_selection)
                                    .label(tr("Снять выбор"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_selection(cx);
                                    })),
                            )
                            .when(has_selection, |d| {
                                d.child(div().text_xs().text_color(muted).child(trf(
                                    "Выбрано: {} / {}",
                                    &[&selected_count, &items.len()],
                                )))
                            }),
                    )
                    .child(
                        h_flex()
                            .id("shelf-keep-open-row")
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .child(Checkbox::new("shelf-keep-open").checked(self.keep_open))
                            .child(div().text_xs().text_color(muted).child(tr("Не закрывать")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.keep_open = !this.keep_open;
                                cx.notify();
                            })),
                    ),
            )
            .child(list)
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        Button::new("shelf-clear")
                            .small()
                            .disabled(!has_items)
                            .label(remove_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let had_selection = !this.selected.is_empty();
                                let shelf = &mut cx.default_global::<ShelfGlobal>().shelf;
                                shelf.prune_selection(&mut this.selected);
                                if had_selection && this.selected.is_empty() {
                                    cx.notify();
                                    return;
                                }
                                if this.selected.is_empty() {
                                    shelf.clear();
                                } else {
                                    shelf.remove_subset_or_all(&this.selected);
                                    this.selected.clear();
                                }
                                changed(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("shelf-copy-here")
                                    .small()
                                    .primary()
                                    .disabled(!has_items)
                                    .label(tr("Копировать сюда"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let had_selection = !this.selected.is_empty();
                                        let targets = {
                                            let shelf = &cx.default_global::<ShelfGlobal>().shelf;
                                            shelf.prune_selection(&mut this.selected);
                                            if had_selection && this.selected.is_empty() {
                                                return;
                                            }
                                            shelf.subset_or_all(&this.selected)
                                        };
                                        if !targets.is_empty() {
                                            transfer_items(ops::FileOp::Copy, targets, this.target_dir.clone(), cx);
                                            if !this.keep_open {
                                                window.close_dialog(cx);
                                            }
                                        }
                                    })),
                            )
                            .child(
                                Button::new("shelf-move-here")
                                    .small()
                                    .disabled(!has_items)
                                    .label(tr("Переместить сюда"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let had_selection = !this.selected.is_empty();
                                        let targets = {
                                            let shelf = &cx.default_global::<ShelfGlobal>().shelf;
                                            shelf.prune_selection(&mut this.selected);
                                            if had_selection && this.selected.is_empty() {
                                                return;
                                            }
                                            shelf.subset_or_all(&this.selected)
                                        };
                                        if !targets.is_empty() {
                                            transfer_items(ops::FileOp::Move, targets, this.target_dir.clone(), cx);
                                            if !this.keep_open {
                                                window.close_dialog(cx);
                                            }
                                        }
                                    })),
                            ),
                    ),
            )
    }
}
