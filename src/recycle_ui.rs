//! In-app Recycle Bin browser: inspect deleted items, restore to original
//! location, and empty the Recycle Bin without leaving FolderFox.

use crate::ui::CenteredDialog as _;
use std::sync::{Arc, Mutex};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::fs;
use crate::i18n::{tr, trf};

#[derive(Clone)]
struct BinRow {
    name: String,
    original_dir: String,
    size: u64,
    #[cfg(windows)]
    raw: folderfox_win::recycle::BinItem,
    #[cfg(target_os = "linux")]
    raw: crate::linux_ext::TrashItem,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(RecycleModal::new);
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(tr("Корзина")).w(crate::ui::s(700.)).child(view.clone())
    });
}

struct RecycleModal {
    items: Arc<Mutex<Vec<BinRow>>>,
    status: Arc<Mutex<String>>,
    /// A restore or an empty-trash job is running: the buttons wait.
    busy: bool,
}

impl RecycleModal {
    fn new(cx: &mut Context<Self>) -> Self {
        let items = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(Mutex::new(tr("Загрузка корзины…").to_string()));
        let m = Self { items, status, busy: false };
        m.reload(cx);
        m
    }

    fn reload(&self, cx: &mut Context<Self>) {
        let items_box = self.items.clone();
        let status_box = self.status.clone();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let (rows, msg) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(windows)]
                    {
                        let sum = folderfox_win::recycle::summary();
                        match folderfox_win::recycle::list_items() {
                            Ok(list) => {
                                let rows: Vec<BinRow> = list
                                    .into_iter()
                                    .map(|raw| BinRow {
                                        name: raw.name.clone(),
                                        original_dir: raw.original_dir.clone(),
                                        size: raw.size,
                                        raw,
                                    })
                                    .collect();
                                let msg = trf(
                                    "Элементов: {} · общий размер: {}",
                                    &[&sum.items, &fs::format_size(sum.bytes)],
                                );
                                (rows, msg)
                            }
                            Err(e) => (Vec::new(), e),
                        }
                    }
                    #[cfg(target_os = "linux")]
                    {
                        match crate::linux_ext::list_trash() {
                            Ok((list, sum)) => {
                                let rows: Vec<BinRow> = list
                                    .into_iter()
                                    .map(|raw| BinRow {
                                        name: raw.name.clone(),
                                        original_dir: raw.original_dir.clone(),
                                        size: raw.size,
                                        raw,
                                    })
                                    .collect();
                                let msg = trf(
                                    "Элементов: {} · общий размер: {}",
                                    &[&sum.items, &fs::format_size(sum.bytes)],
                                );
                                (rows, msg)
                            }
                            Err(e) => (Vec::new(), e),
                        }
                    }
                    #[cfg(all(not(windows), not(target_os = "linux")))]
                    {
                        (Vec::new(), tr("Корзина пуста.").to_string())
                    }
                })
                .await;
            *items_box.lock().unwrap() = rows;
            *status_box.lock().unwrap() = msg;
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

impl Render for RecycleModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let rows = self.items.lock().unwrap().clone();
        let status = self.status.lock().unwrap().clone();
        let busy = self.busy;

        let mut list = v_flex()
            .id("bin-list")
            .h(crate::ui::s(340.))
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_1();

        if rows.is_empty() {
            list = list.child(div().text_sm().text_color(muted).child(tr("Корзина пуста.")));
        } else {
            for (i, row) in rows.into_iter().take(300).enumerate() {
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().w(crate::ui::s(190.)).truncate().text_sm().child(row.name.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(row.original_dir.clone()),
                        )
                        .child(div().w(crate::ui::s(72.)).text_xs().text_color(muted).text_right().child(fs::format_size(row.size)))
                        .child({
                            #[cfg(any(windows, target_os = "linux"))]
                            let raw = row.raw.clone();
                            Button::new(("bin-restore", i))
                                .small()
                                .label(tr("Восстановить"))
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    #[cfg(any(windows, target_os = "linux"))]
                                    {
                                        let raw = raw.clone();
                                        // Off the UI thread: a cross-device restore copies (as a job).
                                        this.busy = true;
                                        cx.notify();
                                        cx.spawn_in(window, async move |this, cx| {
                                            let res = cx
                                                .background_spawn(async move {
                                                    #[cfg(windows)]
                                                    {
                                                        folderfox_win::recycle::restore_item(&raw)
                                                    }
                                                    #[cfg(target_os = "linux")]
                                                    {
                                                        crate::linux_ext::restore_trash_item(&raw)
                                                    }
                                                })
                                                .await;
                                            let _ = this.update_in(cx, |this, window, cx| {
                                                this.busy = false;
                                                match res {
                                                    Ok(()) => window.push_notification(tr("Восстановлено"), cx),
                                                    Err(e) => window.push_notification(e, cx),
                                                }
                                                this.reload(cx);
                                            });
                                        })
                                        .detach();
                                    }
                                    #[cfg(all(not(windows), not(target_os = "linux")))]
                                    let _ = (this, window, cx);
                                }))
                        }),
                );
            }
        }

        v_flex()
            .gap_3()
            .child(div().text_xs().text_color(muted).child(status))
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("bin-empty")
                            .small()
                            .label(tr("Очистить корзину"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                #[cfg(any(windows, target_os = "linux"))]
                                {
                                    // A job of the progress panel: counts, deletes per item, can be cancelled.
                                    let rx = crate::ops::empty_trash_job();
                                    this.busy = true;
                                    *this.status.lock().unwrap() =
                                        tr("Корзина очищается, ход — в панели задач").to_string();
                                    cx.notify();
                                    cx.spawn_in(window, async move |this, cx| {
                                        let res = rx.await;
                                        let _ = this.update_in(cx, |this, window, cx| {
                                            this.busy = false;
                                            match res {
                                                Ok(Ok(())) => window.push_notification(tr("Корзина очищена"), cx),
                                                Ok(Err(e)) => window.push_notification(e, cx),
                                                Err(_) => {}
                                            }
                                            // Never leave rows of deleted items on screen.
                                            this.reload(cx);
                                        });
                                    })
                                    .detach();
                                }
                                #[cfg(all(not(windows), not(target_os = "linux")))]
                                let _ = (this, window, cx);
                            })),
                    )
                    .child(
                        Button::new("bin-close")
                            .small()
                            .primary()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}
