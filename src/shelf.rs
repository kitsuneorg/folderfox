//! The Shelf: collect files and folders from any directories, then copy or move
//! them all into the active folder in one click.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::path::PathBuf;
use std::sync::Arc;

use folderfox_core::shelf::Shelf;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::{fs, ops};

pub(crate) const PREVIEW_LEN: usize = 3;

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

pub(crate) fn snapshot(cx: &App) -> (Arc<[PathBuf]>, [bool; PREVIEW_LEN]) {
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

pub(crate) fn clear(cx: &mut App) {
    cx.default_global::<ShelfGlobal>().shelf.clear();
    changed(cx);
}

pub(crate) fn transfer(op: ops::FileOp, target: PathBuf, cx: &mut App) {
    let (paths, _) = snapshot(cx);
    if paths.is_empty() {
        return;
    }
    let rx = ops::run(op, paths.to_vec(), Some(target));
    if op == ops::FileOp::Move {
        cx.spawn(async move |cx| {
            if matches!(rx.await, Ok(Ok(()))) {
                let _ = cx.update(|cx| {
                    // Preserve items added while the move was running.
                    let shelf = &mut cx.default_global::<ShelfGlobal>().shelf;
                    for p in paths.iter() {
                        shelf.remove(p);
                    }
                    changed(cx);
                });
            }
        }).detach();
    }
}

pub struct ShelfModal {
    target_dir: PathBuf,
}

pub fn open(target_dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| ShelfModal { target_dir });
    window.open_resizable_centered(cx, ResizableSpec::design(560., 480., 420., 320.), move |dialog, _, _| {
        dialog.title(tr("Полка (накопитель файлов)")).child(view.clone())
    });
}

impl Render for ShelfModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let (items, _) = snapshot(cx);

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
                let rem = p.clone();
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().truncate().text_sm().child(fs::display_name(p)))
                        .child(
                            div()
                                .max_w(crate::ui::s(220.))
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(p.parent().map(|d| d.display().to_string()).unwrap_or_default()),
                        )
                        .child(
                            crate::ui::icon_close_btn(("shelf-rm", i), tr("Убрать с полки")).on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.default_global::<ShelfGlobal>().shelf.remove(&rem);
                                    changed(cx);
                                    cx.notify();
                                },
                            )),
                        ),
                );
            }
        }

        let has_items = !items.is_empty();
        let target_copy = self.target_dir.clone();
        let target_move = self.target_dir.clone();

        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(div().text_xs().text_color(muted).child(trf(
                "Текущая папка назначения: {}",
                &[&self.target_dir.display()],
            )))
            .child(list)
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        Button::new("shelf-clear")
                            .small()
                            .disabled(!has_items)
                            .label(tr("Очистить"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                clear(cx);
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
                                    .on_click(move |_, window, cx| {
                                        if has_items {
                                            transfer(ops::FileOp::Copy, target_copy.clone(), cx);
                                            window.close_dialog(cx);
                                        }
                                    }),
                            )
                            .child(
                                Button::new("shelf-move-here")
                                    .small()
                                    .disabled(!has_items)
                                    .label(tr("Переместить сюда"))
                                    .on_click(move |_, window, cx| {
                                        if has_items {
                                            transfer(ops::FileOp::Move, target_move.clone(), cx);
                                            window.close_dialog(cx);
                                        }
                                    }),
                            ),
                    ),
            )
    }
}
