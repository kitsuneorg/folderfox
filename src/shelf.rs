//! The Shelf: collect files and folders from any directories, then copy or move
//! them all into the active folder in one click.

use crate::ui::CenteredDialog as _;
use std::path::PathBuf;

use folderfox_core::shelf::Shelf;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::{fs, ops};

#[derive(Default)]
pub struct ShelfGlobal(pub Shelf);
impl Global for ShelfGlobal {}

pub fn init(cx: &mut App) {
    cx.set_global(ShelfGlobal::default());
}

pub fn add_items(paths: Vec<PathBuf>, cx: &mut App) -> usize {
    let added = cx.default_global::<ShelfGlobal>().0.add_many(paths);
    cx.refresh_windows();
    added
}

pub fn count(cx: &App) -> usize {
    cx.try_global::<ShelfGlobal>().map_or(0, |s| s.0.len())
}

pub struct ShelfModal {
    target_dir: PathBuf,
}

pub fn open(target_dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| ShelfModal { target_dir });
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(tr("Полка (накопитель файлов)")).w(crate::ui::s(560.)).child(view.clone())
    });
}

impl Render for ShelfModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let items: Vec<PathBuf> = cx
            .try_global::<ShelfGlobal>()
            .map(|s| s.0.items().to_vec())
            .unwrap_or_default();

        let mut list = v_flex()
            .id("shelf-list")
            .max_h(crate::ui::s(320.))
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
                                    cx.default_global::<ShelfGlobal>().0.remove(&rem);
                                    cx.notify();
                                },
                            )),
                        ),
                );
            }
        }

        let target = self.target_dir.clone();
        let has_items = !items.is_empty();
        let copy_items = items.clone();
        let move_items = items;
        let target_copy = target.clone();
        let target_move = target;

        v_flex()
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
                                cx.default_global::<ShelfGlobal>().0.clear();
                                cx.refresh_windows();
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
                                            drop(ops::run(ops::FileOp::Copy, copy_items.clone(), Some(target_copy.clone())));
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
                                            let moved_snapshot = move_items.clone();
                                            let rx = ops::run(ops::FileOp::Move, move_items.clone(), Some(target_move.clone()));
                                            cx.spawn(async move |cx| {
                                                if matches!(rx.await, Ok(Ok(()))) {
                                                    let _ = cx.update(|cx| {
                                                        // Remove only items that were in this move snapshot.
                                                        let shelf = &mut cx.default_global::<ShelfGlobal>().0;
                                                        for p in &moved_snapshot {
                                                            shelf.remove(p);
                                                        }
                                                        cx.refresh_windows();
                                                    });
                                                }
                                            })
                                            .detach();
                                            window.close_dialog(cx);
                                        }
                                    }),
                            ),
                    ),
            )
    }
}
