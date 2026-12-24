//! The command bar over the files, the View popover and the operations center.

use super::*;
use crate::pane::{Group, ViewMode};
use crate::settings::{General, set_general};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::switch::Switch;

/// Finished operations kept in the operations center.
const KEEP_FINISHED: usize = 50;
/// The window counts as ultrawide from this shape and width (logical px) on.
const WIDE_RATIO: f32 = 2.0;
const WIDE_MIN: f32 = 1600.;

type PaneFn = fn(&mut FilePane, &mut Window, &mut Context<FilePane>);
type WorkspaceFn = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

fn is_wide(size: Size<Pixels>) -> bool {
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    h > 0. && w >= WIDE_MIN && w / h >= WIDE_RATIO
}

fn change_general(f: impl FnOnce(&mut General), cx: &mut App) {
    let mut g = General::get(cx);
    f(&mut g);
    set_general(g, cx);
}

/// Forgets finished operations, the oldest first, until `keep` are left.
fn clear_finished(keep: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut jobs = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let mut extra = jobs.iter().filter(|j| j.finished.load(Relaxed)).count().saturating_sub(keep);
    jobs.retain(|j| {
        let forget = extra > 0 && j.finished.load(Relaxed);
        extra -= usize::from(forget);
        !forget
    });
}

/// Forgets finished operations that need not be shown any more: in the
/// operations center only those over the limit, in the panel after a moment.
/// Returns `(an operation is running, number of operations, state fingerprint)`.
pub(super) fn tidy_jobs(center: bool) -> (bool, usize, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if center {
        clear_finished(KEEP_FINISHED);
    }
    let mut jobs = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if !center {
        jobs.retain(|j| {
            let ok = j.error.lock().unwrap_or_else(|e| e.into_inner()).is_none()
                && j.warnings.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
            let expired = j
                .finished_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(4));
            !(j.finished.load(Relaxed) && ok && expired)
        });
    }
    let running = jobs.iter().any(|j| !j.finished.load(Relaxed));
    let mut fp = jobs.len() as u64;
    for j in jobs.iter() {
        let fin = j.finished.load(Relaxed) as u64;
        let err = j.error.lock().unwrap_or_else(|e| e.into_inner()).is_some() as u64;
        fp = fp.wrapping_mul(31).wrapping_add(j.id.wrapping_mul(4) | (fin << 1) | err);
    }
    (running, jobs.len(), fp)
}

impl Workspace {
    /// An icon button that runs `f` on the active pane.
    fn pane_button(&self, id: &'static str, icon: Lucide, tip: String, on: bool, f: PaneFn) -> Button {
        let pane = self.pane().clone();
        Button::new(id).ghost().small().icon(icon).named_tooltip(tip).disabled(!on).on_click(move |_, window, cx| {
            pane.update(cx, |p, cx| {
                p.focus(window, cx);
                f(p, window, cx);
            })
        })
    }

    pub(super) fn render_command_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _part = crate::perf::part("commands");
        let pane = self.pane().read(cx);
        let (trash, home) = (pane.in_trash(), fs::is_home(&pane.path) && !pane.is_search());
        let (any, empty) = (pane.selection_count() > 0, pane.is_empty());
        let folder = !home && !trash && !pane.is_search();
        let ui = General::get(cx).ui;
        let toolbar_items = self.render_toolbar_items(folder, cx);
        // Words next to the icons only where they fit.
        let words = f32::from(window.viewport_size().width) / crate::ui::scale() >= 1000.;
        let border = cx.theme().border;
        let sep = move || div().w(px(1.)).h(crate::ui::s(16.)).mx_1().flex_shrink_0().bg(border);
        let tip = |text: &'static str, action: &str, cx: &App| {
            let key = keymap::shortcut(action, cx);
            if key.is_empty() { text.to_string() } else { format!("{text}  {key}") }
        };
        let bar = h_flex()
            .id("command-bar")
            .debug_selector(|| "command-bar".into())
            .h(crate::ui::s(36.))
            .flex_shrink_0()
            .w_full()
            .px_2()
            .gap_0p5()
            .items_center()
            .border_b_1()
            .border_color(border);
        let bar = if trash {
            let button = |id: &'static str, icon: Lucide, text: &'static str, on: bool, f: PaneFn| {
                self.pane_button(id, icon, text.into(), on, f).when(words, |b| b.label(text))
            };
            bar.child(button("cb-restore", Lucide::Undo2, tr("Восстановить"), any, |p, w, cx| p.trash_restore(false, w, cx)))
                .child(button("cb-restore-all", Lucide::RotateCcw, tr("Восстановить всё"), !empty, |p, w, cx| {
                    p.trash_restore(true, w, cx)
                }))
                .child(sep())
                .child(button("cb-delete", Lucide::Trash, tr("Удалить навсегда"), any, |p, w, cx| {
                    p.on_delete_permanently(&pane::DeletePermanently, w, cx)
                }))
                .child(button("cb-empty", Lucide::PackageOpen, tr("Очистить корзину"), !empty, |p, w, cx| {
                    p.trash_empty(w, cx)
                }))
        } else {
            bar.child(self.render_new_menu(folder, words, ui.feat_new_file))
                .child(sep())
                .child(self.pane_button("cb-cut", Lucide::Scissors, tip(tr("Вырезать"), "CutFiles", cx), any, |p, w, cx| {
                    p.on_cut(&pane::CutFiles, w, cx)
                }))
                .child(self.pane_button("cb-copy", Lucide::Copy, tip(tr("Копировать"), "CopyFiles", cx), any, |p, w, cx| {
                    p.on_copy(&pane::CopyFiles, w, cx)
                }))
                .child(self.pane_button(
                    "cb-paste",
                    Lucide::ClipboardPaste,
                    tip(tr("Вставить"), "PasteFiles", cx),
                    folder,
                    |p, w, cx| p.on_paste(&pane::PasteFiles, w, cx),
                ))
                .child(self.pane_button(
                    "cb-rename",
                    Lucide::Pencil,
                    tip(tr("Переименовать"), "Rename", cx),
                    any,
                    |p, w, cx| p.on_rename(&pane::Rename, w, cx),
                ))
                .child(self.render_share_menu(any, &ui, cx))
                .child(self.pane_button("cb-delete", Lucide::Trash, tip(tr("Удалить"), "DeleteToTrash", cx), any, |p, w, cx| {
                    p.on_delete(&pane::DeleteToTrash, w, cx)
                }))
        };
        bar.child(sep())
            .child(self.render_sort_menu(!home, words, cx))
            .child(self.render_view_popover(words, cx))
            .child(sep())
            .child(self.render_more_menu(cx))
            .child(div().flex_1())
            .child(toolbar_items)
    }

    /// Configurable action buttons of the toolbar, in the order of
    /// `General.ui.toolbar.items`. Navigation, the address bar and search stay
    /// anchored in the main toolbar and are skipped here.
    fn render_toolbar_items(&self, folder: bool, cx: &mut Context<Self>) -> Div {
        use folderfox_core::toolbar::ToolbarItem;

        let ui = General::get(cx).ui;
        let dual = self.tabs[self.active].right.is_some();
        let previewing = self.preview.is_some();
        let border = cx.theme().border;
        let tip = |text: &'static str, action: &str, cx: &App| {
            let key = keymap::shortcut(action, cx);
            if key.is_empty() { text.to_string() } else { format!("{text}  {key}") }
        };
        let mut row = h_flex().gap_0p5().items_center().flex_shrink_0();
        let mut has_item = false;
        let mut pending_sep = false;
        for (ix, item) in ui.toolbar.items.iter().enumerate() {
            if matches!(item, ToolbarItem::Separator) {
                if has_item {
                    pending_sep = true;
                }
                continue;
            }
            let visible = match item {
                ToolbarItem::NavButtons | ToolbarItem::AddressBar | ToolbarItem::SearchBox | ToolbarItem::Separator => false,
                ToolbarItem::DiskUsage => ui.feat_disk_usage,
                ToolbarItem::Shelf => ui.feat_shelf,
                ToolbarItem::Duplicates => ui.feat_dupes,
                ToolbarItem::Terminal => ui.feat_terminal,
                ToolbarItem::LocalSend => ui.feat_localsend,
                _ => true,
            };
            if !visible {
                continue;
            }
            if pending_sep {
                row = row.child(div().w(px(1.)).h(crate::ui::s(16.)).mx_1().flex_shrink_0().bg(border));
                pending_sep = false;
            }
            has_item = true;
            match item {
                ToolbarItem::NavButtons | ToolbarItem::AddressBar | ToolbarItem::SearchBox | ToolbarItem::Separator => {}
                ToolbarItem::NewFolder => {
                    row = row.child(
                        Button::new(("toolbar-new-folder", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::FolderPlus)
                            .named_tooltip(tip(tr("Новая папка"), "NewFolder", cx))
                            .disabled(!folder)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let pane = this.pane().clone();
                                pane.update(cx, |p, cx| p.on_new_folder(&pane::NewFolder, window, cx));
                            })),
                    );
                }
                ToolbarItem::DualPane => {
                    row = row.child(
                        Button::new(("toolbar-dual", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Columns2)
                            .selected(dual)
                            .named_tooltip(tip(tr("Две панели"), "ToggleDual", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_toggle_dual(&ToggleDual, window, cx))),
                    );
                }
                ToolbarItem::Preview => {
                    row = row.child(
                        Button::new(("toolbar-preview", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Eye)
                            .selected(previewing)
                            .named_tooltip(tip(tr("Предпросмотр"), "TogglePreview", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_toggle_preview(&TogglePreview, window, cx))),
                    );
                }
                ToolbarItem::DiskUsage if ui.feat_disk_usage => {
                    row = row.child(
                        Button::new(("toolbar-disk-usage", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::ChartPie)
                            .named_tooltip(tip(tr("Анализ диска"), "OpenDiskUsage", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_open_disk_usage(&OpenDiskUsage, window, cx))),
                    );
                }
                ToolbarItem::Shelf if ui.feat_shelf => {
                    row = row.child(
                        Button::new(("toolbar-shelf", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Layers)
                            .named_tooltip(tip(tr("Полка"), "OpenShelf", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_open_shelf(&OpenShelf, window, cx))),
                    );
                }
                ToolbarItem::Duplicates if ui.feat_dupes => {
                    row = row.child(
                        Button::new(("toolbar-duplicates", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Files)
                            .named_tooltip(tip(tr("Поиск дубликатов"), "FindDuplicates", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_find_duplicates(&FindDuplicates, window, cx))),
                    );
                }
                ToolbarItem::Terminal if ui.feat_terminal => {
                    row = row.child(
                        Button::new(("toolbar-terminal", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Terminal)
                            .named_tooltip(tip(tr("Терминал"), "OpenTerminal", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_open_terminal(&OpenTerminal, window, cx))),
                    );
                }
                ToolbarItem::OpenEditor => {
                    row = row.child(
                        Button::new(("toolbar-editor", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Code)
                            .named_tooltip(tr("Открыть в редакторе"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let command = General::get(cx).editor;
                                if command.trim().is_empty() {
                                    window.push_notification(tr("Редактор не задан"), cx);
                                    return;
                                }
                                let (path, selected) = {
                                    let p = this.pane().read(cx);
                                    (p.path.clone(), p.selected_paths())
                                };
                                cx.spawn_in(window, async move |_, cx| {
                                    let result = cx
                                        .background_spawn(async move {
                                            let targets = if selected.is_empty() {
                                                match fs::local_folder(&path) {
                                                    Some(folder) => vec![folder],
                                                    None => {
                                                        return Err(tr(
                                                            "Команда запускается только в папках на этом компьютере",
                                                        )
                                                        .to_string());
                                                    }
                                                }
                                            } else {
                                                selected
                                            };
                                            crate::devtools::open_editor(&command, &targets)
                                        })
                                        .await;
                                    if let Err(e) = result {
                                        let _ = cx.update(|window, cx| {
                                            window.push_notification(crate::i18n::say(&e), cx)
                                        });
                                    }
                                })
                                .detach();
                            })),
                    );
                }
                ToolbarItem::LocalSend if ui.feat_localsend => {
                    row = row.child(
                        Button::new(("toolbar-localsend", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Send)
                            .named_tooltip(tr("LocalSend (LAN)"))
                            .on_click(cx.listener(|this, _, window, cx| this.on_open_localsend(&OpenLocalSend, window, cx))),
                    );
                }
                ToolbarItem::Settings => {
                    row = row.child(
                        Button::new(("toolbar-settings", ix))
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .named_tooltip(tip(tr("Настройки"), "OpenSettings", cx))
                            .on_click(cx.listener(|this, _, window, cx| this.on_open_settings(&OpenSettings, window, cx))),
                    );
                }
                ToolbarItem::Custom(btn) => {
                    let btn = btn.clone();
                    let label: SharedString = if btn.label.trim().is_empty() {
                        tr("Своя кнопка").into()
                    } else {
                        btn.label.clone().into()
                    };
                    let tooltip = if btn.command.trim().is_empty() {
                        tr("Своя кнопка").to_string()
                    } else {
                        format!("{} — {}", label, btn.command)
                    };
                    row = row.child(
                        Button::new(("toolbar-custom", ix))
                            .ghost()
                            .small()
                            .icon(Lucide::Terminal)
                            .label(label)
                            .named_tooltip(tooltip)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let (path, selected) = {
                                    let p = this.pane().read(cx);
                                    (p.path.clone(), p.selected_paths())
                                };
                                let program = btn.command.trim().to_string();
                                if program.is_empty() {
                                    window.push_notification(tr("Укажите команду"), cx);
                                    return;
                                }
                                let btn_args = btn.args.clone();
                                cx.spawn_in(window, async move |_, cx| {
                                    let result = cx
                                        .background_spawn(async move {
                                            let Some(folder) = fs::local_folder(&path) else {
                                                return Err(tr(
                                                    "Команда запускается только в папках на этом компьютере",
                                                )
                                                .to_string());
                                            };
                                            let args = folderfox_core::toolbar::ToolbarLayout::expand_button_args(
                                                &btn_args,
                                                &folder,
                                                &selected,
                                            );
                                            let mut cmd = std::process::Command::new(&program);
                                            cmd.args(&args).current_dir(&folder);
                                            let mut child = cmd.spawn().map_err(|e| {
                                                trf(
                                                    "Не удалось запустить «{}»: {}",
                                                    &[&program, &crate::i18n::say(&e)],
                                                )
                                            })?;
                                            std::thread::spawn(move || {
                                                let _ = child.wait();
                                            });
                                            Ok::<(), String>(())
                                        })
                                        .await;
                                    if let Err(e) = result {
                                        let _ = cx.update(|window, cx| window.push_notification(e, cx));
                                    }
                                })
                                .detach();
                            })),
                    );
                }
                _ => {}
            }
        }
        row
    }

    fn render_new_menu(&self, on: bool, words: bool, files: bool) -> impl IntoElement {
        let pane = self.pane().clone();
        Button::new("cb-new")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .when(words, |b| b.label(tr("Создать")))
            .tooltip(tr("Новая папка или файл"))
            .disabled(!on)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let p = pane.clone();
                let mut menu = menu.min_w(crate::ui::s(220.)).item(
                    PopupMenuItem::new(tr("Папка"))
                        .icon(Lucide::FolderPlus)
                        .on_click(move |_, window, cx| p.update(cx, |p, cx| p.on_new_folder(&pane::NewFolder, window, cx))),
                );
                if !files {
                    return menu;
                }
                let item = |label: SharedString, icon: Lucide, kind: crate::new_file::Kind| {
                    let p = pane.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let kind = kind.clone();
                        p.update(cx, |p, cx| p.new_file(kind, window, cx))
                    })
                };
                menu = menu.separator();
                for (i, (label, name, _)) in crate::new_file::BUILTIN.iter().enumerate() {
                    let text = name.ends_with(".txt") || name.ends_with(".md");
                    let icon = if text { Lucide::FileText } else { Lucide::File };
                    menu = menu.item(item(tr(label).into(), icon, crate::new_file::Kind::Builtin(i)));
                }
                let templates = crate::new_file::templates();
                if !templates.is_empty() {
                    menu = menu.separator();
                }
                for t in templates {
                    let label = crate::new_file::template_label(&t).into();
                    menu = menu.item(item(label, Lucide::File, crate::new_file::Kind::Template(t)));
                }
                menu
            })
    }

    fn render_share_menu(&self, on: bool, ui: &crate::settings::UiConfig, cx: &App) -> impl IntoElement {
        let pane = self.pane().clone();
        let focus = pane.read(cx).focus_handle();
        let (localsend, shelf) = (ui.feat_localsend, ui.feat_shelf);
        Button::new("cb-share")
            .ghost()
            .small()
            .icon(Lucide::Share2)
            .named_tooltip(tr("Поделиться"))
            .disabled(!on)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let mut menu = menu.action_context(focus.clone()).min_w(crate::ui::s(240.));
                if cfg!(windows) {
                    let p = pane.clone();
                    menu = menu.item(PopupMenuItem::new(tr("Окно «Поделиться» Windows")).icon(Lucide::Share2).on_click(
                        move |_, window, cx| {
                            let files = p.read(cx).selected_paths();
                            if let Err(e) = ops::share(&files) {
                                window.push_notification(crate::i18n::say(&e), cx);
                            }
                        },
                    ));
                }
                if localsend {
                    menu = menu.menu_with_icon(tr("LocalSend (LAN)"), Lucide::Send, Box::new(OpenLocalSend));
                }
                menu = menu.menu_with_icon(tr("Копировать путь"), Lucide::Link, Box::new(pane::CopyPath));
                if shelf {
                    menu = menu.menu_with_icon(tr("Добавить на полку"), Lucide::Layers, Box::new(pane::AddToShelf));
                }
                menu
            })
    }

    fn render_sort_menu(&self, on: bool, words: bool, cx: &App) -> impl IntoElement {
        let pane = self.pane().clone();
        let p = pane.read(cx);
        let ((col, desc), group, trash) = (p.shown_sort(), p.group(), p.in_trash());
        Button::new("cb-sort")
            .ghost()
            .small()
            .icon(Lucide::ArrowUpDown)
            .when(words, |b| b.label(tr("Сортировка")))
            .tooltip(tr("Порядок и группы"))
            .disabled(!on)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                let mut menu = menu.min_w(crate::ui::s(220.));
                for (c, name) in pane::COLUMNS.iter().enumerate() {
                    let p = pane.clone();
                    let name = match c {
                        pane::COL_MODIFIED if trash => tr("Удалён"),
                        pane::COL_TYPE if trash => tr("Откуда"),
                        _ => tr(name),
                    };
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .checked(c == col)
                            .on_click(move |_, _, cx| p.update(cx, |p, cx| p.sort_as(c, desc, cx))),
                    );
                }
                menu = menu.separator();
                for (label, down) in [(tr("По возрастанию"), false), (tr("По убыванию"), true)] {
                    let p = pane.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(desc == down)
                            .on_click(move |_, _, cx| p.update(cx, |p, cx| p.sort_as(col, down, cx))),
                    );
                }
                let pane = pane.clone();
                let icon = Some(Lucide::Layers.into());
                menu.separator().submenu_with_icon(icon, tr("Группы"), window, cx, move |mut sub, _, _| {
                    for g in Group::ALL {
                        let p = pane.clone();
                        sub = sub.item(PopupMenuItem::new(g.label()).checked(g == group).on_click(move |_, _, cx| {
                            p.update(cx, |p, cx| p.update_view(cx, |_, cur| *cur = g))
                        }));
                    }
                    sub
                })
            })
    }

    /// The View button: the kinds of view as tiles, the size and the
    /// switches that belong to the layout.
    fn render_view_popover(&self, words: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = cx.entity();
        Popover::new("view-popover")
            .default_open(debug_opens("view"))
            .anchor(Anchor::TopLeft)
            .trigger(
                Button::new("cb-view")
                    .ghost()
                    .small()
                    .icon(view_icon(self.pane().read(cx).view_mode()))
                    .when(words, |b| b.label(tr("Вид")))
                    .tooltip(tr("Вид, размер и панели"))
                    .dropdown_caret(true),
            )
            .content(move |_, _, cx| ws.update(cx, |this, cx| this.view_options(cx).into_any_element()))
    }

    fn view_options(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted, hover, active, primary, border) = (
            theme.foreground,
            theme.muted_foreground,
            theme.list_hover,
            theme.list_active,
            theme.primary,
            theme.border,
        );
        let g = General::get(cx);
        let pane = self.pane().read(cx);
        let (mode, zoom) = (pane.view_mode(), pane.zoom());
        let tile = |i: usize, m: ViewMode| {
            let on = m == mode;
            v_flex()
                .id(("view-tile", i))
                .flex_1()
                .min_w_0()
                .py_2()
                .px_1()
                .gap_1()
                .items_center()
                .rounded_md()
                .border_1()
                .cursor_pointer()
                .text_xs()
                .when(on, |d| d.bg(active).border_color(primary.opacity(0.45)).text_color(fg).font_weight(FontWeight::MEDIUM))
                .when(!on, |d| d.border_color(transparent_black()).text_color(muted).hover(move |s| s.bg(hover)))
                .child(Icon::new(view_icon(m)).size_4().when(on, |i| i.text_color(primary)))
                .child(div().truncate().child(m.label()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pane().clone().update(cx, |p, cx| p.set_view_mode(m, cx));
                    cx.notify();
                }))
        };
        let row_top = h_flex()
            .w_full()
            .gap_1()
            .child(tile(0, ViewMode::Details))
            .child(tile(1, ViewMode::List))
            .child(tile(2, ViewMode::Cards));
        let row_bottom = h_flex()
            .w_full()
            .gap_1()
            .child(tile(3, ViewMode::Grid))
            .child(tile(4, ViewMode::Columns))
            .child(tile(5, ViewMode::Timeline));
        let tiles = v_flex().w_full().gap_1().child(row_top).child(row_bottom);
        let max = crate::pane::ZOOM_MAX;
        let ws = cx.entity().downgrade();
        let size = h_flex()
            .gap_2()
            .px_1()
            .items_center()
            .child(div().flex_1().text_sm().child(tr("Размер значков")))
            .child(crate::ui::slider(
                "view-size",
                zoom / max,
                crate::ui::s(150.),
                Rc::new(move |frac, _, cx| {
                    let level = crate::pane::snap_zoom(frac * max);
                    let _ = ws.update(cx, |this, cx| {
                        this.pane().clone().update(cx, |p, cx| p.set_zoom(level, cx));
                        cx.notify();
                    });
                }),
                None,
                cx,
            ))
            .child(
                div()
                    .min_w(crate::ui::s(56.))
                    .flex_shrink_0()
                    .text_right()
                    .text_xs()
                    .text_color(muted)
                    .child(trf("{} пикс.", &[&crate::pane::zoom_px(zoom)])),
            );
        let line = || div().h(px(1.)).w_full().bg(border);
        let row = |id: &'static str, label: &'static str, on: bool| {
            let text = h_flex()
                .id(ElementId::Name(SharedString::from(format!("row-{id}"))))
                .px_1()
                .h(crate::ui::s(28.))
                .rounded_sm()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(div().flex_1().text_sm().child(label));
            (text, Switch::new(id).small().checked(on))
        };
        let setting = |id: &'static str, label: &'static str, on: bool, f: fn(&mut General)| {
            let (text, switch) = row(id, label, on);
            text.on_click(move |_, _, cx| change_general(f, cx)).child(switch)
        };
        let (dual_row, dual) = row("vo-dual", tr("Две панели"), self.tabs[self.active].right.is_some());
        let (preview_row, preview) = row("vo-preview", tr("Предпросмотр"), self.preview.is_some());
        v_flex()
            .w(crate::ui::s(350.))
            .gap_2()
            .child(tiles)
            .child(size)
            .child(line())
            .child(
                v_flex()
                    .child(setting("vo-hidden", tr("Скрытые файлы"), g.show_hidden, |g| g.show_hidden = !g.show_hidden))
                    .child(setting("vo-ext", tr("Расширения имён файлов"), g.show_extensions, |g| {
                        g.show_extensions = !g.show_extensions
                    }))
                    .child(setting("vo-sizes", tr("Размеры папок"), g.folder_sizes, |g| g.folder_sizes = !g.folder_sizes))
                    .child(setting("vo-adaptive", tr("Сетка для папок с фото и видео"), g.adaptive_view, |g| {
                        g.adaptive_view = !g.adaptive_view
                    })),
            )
            .child(line())
            .child(
                v_flex()
                    .child(
                        dual_row
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_toggle_dual(&ToggleDual, window, cx);
                            }))
                            .child(dual),
                    )
                    .child(
                        preview_row
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_toggle_preview(&TogglePreview, window, cx);
                            }))
                            .child(preview),
                    )
                    .child(setting("vo-shelf", tr("Полка"), g.ui.feat_shelf, |g| g.ui.feat_shelf = !g.ui.feat_shelf)),
            )
    }

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = cx.entity().downgrade();
        let dual = self.tabs[self.active].right.is_some();
        let (per_pane, filters) = (self.per_pane, self.show_filters);
        let (previewing, bottom) = (self.preview.is_some(), self.preview_bottom);
        let focus = self.pane().read(cx).focus_handle();
        Button::new("cb-more").ghost().small().icon(Lucide::Ellipsis).named_tooltip(tr("Ещё")).dropdown_menu_with_anchor(
            Anchor::TopLeft,
            move |menu, _, cx| {
                let ui = General::get(cx).ui;
                let item = |label: &'static str, icon: Lucide, f: WorkspaceFn| {
                    let ws = ws.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| f(this, window, cx));
                    })
                };
                let mut menu = menu
                    .action_context(focus.clone())
                    .min_w(crate::ui::s(270.))
                    .menu_with_icon(tr("Отменить"), Lucide::Undo2, Box::new(Undo))
                    .menu_with_icon(tr("Повторить"), Lucide::Redo2, Box::new(Redo))
                    .menu_with_icon(tr("Выделить всё"), Lucide::SquareCheck, Box::new(pane::SelectAll))
                    .menu_with_icon(tr("Инвертировать выделение"), Lucide::ArrowLeftRight, Box::new(pane::InvertSelection))
                    .menu_with_icon(tr("Выделить с тем же расширением"), Lucide::Files, Box::new(pane::SelectSameExt))
                    .separator()
                    .item(
                        item(tr("Фильтры и группы"), Lucide::SlidersHorizontal, |this, _, cx| {
                            this.show_filters = !this.show_filters;
                            cx.notify();
                        })
                        .checked(filters),
                    );
                if dual {
                    menu = menu
                        .menu_with_icon(tr("Поменять панели местами"), Lucide::ArrowLeftRight, Box::new(SwapPanes))
                        .menu_with_icon(tr("Открыть эту папку в другой панели"), Lucide::Columns2, Box::new(SyncOtherPane))
                        .item(item(tr("Сравнить панели"), Lucide::ArrowLeftRight, |this, w, cx| {
                            this.on_compare(&ComparePanes, w, cx)
                        }))
                        .item(
                            item(tr("Свои вкладки у каждой панели"), Lucide::Columns2, |this, w, cx| {
                                let on = !this.per_pane;
                                this.set_per_pane(on, w, cx);
                            })
                            .checked(per_pane),
                        );
                }
                if previewing {
                    menu = menu.item(
                        item(tr("Предпросмотр снизу"), Lucide::Eye, |this, _, cx| {
                            this.preview_bottom = !this.preview_bottom;
                            this.schedule_save(cx);
                            cx.notify();
                        })
                        .checked(bottom),
                    );
                }
                if ui.feat_terminal {
                    menu = menu.menu_with_icon(tr("Терминал здесь"), Lucide::Terminal, Box::new(OpenTerminal));
                }
                menu.separator()
                    .menu_with_icon(tr("Палитра команд"), Lucide::Command, Box::new(OpenPalette))
                    .menu_with_icon(tr("Свойства"), Lucide::Info, Box::new(pane::ShowProperties))
            },
        )
    }

    // ---- operations ---------------------------------------------------------

    /// The operations button with the progress of the running ones on it.
    pub(super) fn render_ops_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use std::sync::atomic::Ordering::Relaxed;
        let jobs: Vec<std::sync::Arc<ops::Job>> = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let running: Vec<_> = jobs.iter().filter(|j| !j.finished.load(Relaxed)).collect();
        let failed = jobs.iter().any(|j| j.error.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        let share = running.iter().map(|j| job_share(j)).sum::<f32>() / running.len().max(1) as f32;
        let danger = cx.theme().danger;
        let icon = Icon::new(Lucide::ListChecks).when(failed, |i| i.text_color(danger));
        let ws = cx.entity().downgrade();
        Popover::new("ops-popover")
            .default_open(debug_opens("ops"))
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("tb-ops")
                    .ghost()
                    .small()
                    .icon(icon)
                    .when(!running.is_empty(), |b| b.label(format!("{}%", (share * 100.) as u32)))
                    .named_tooltip(tr("Файловые операции")),
            )
            .content(move |_, _, cx| ops_center(ws.clone(), cx))
    }

    /// The downloads of the plugins in the status bar; a click lists them.
    pub(super) fn render_downloads_chip(ws: WeakEntity<Workspace>, cx: &App) -> Option<AnyElement> {
        if !General::get(cx).ui.show_downloads {
            return None;
        }
        let now = crate::downloads::running()?;
        let (primary, track) = (cx.theme().primary, cx.theme().border);
        let share = now.share;
        let tab = General::get(cx).ui.downloads_tab;
        let chip = Button::new("status-downloads")
            .outline()
            .xsmall()
            .icon(Icon::new(Lucide::Download).text_color(primary))
            .tooltip(if tab { tr("Открыть вкладку «Загрузки»") } else { tr("Загрузки") })
            .child(now.label())
            .when_some(share, |b, share| {
                b.child(
                    div()
                        .w(crate::ui::s(60.))
                        .h(crate::ui::s(4.))
                        .rounded_full()
                        .bg(track)
                        .child(div().h_full().rounded_full().bg(primary).w(relative(share))),
                )
            });
        Some(if tab {
            chip.on_click(move |_, window, cx| {
                let _ = ws.update(cx, |this, cx| this.on_open_downloads(&OpenDownloads, window, cx));
            })
            .into_any_element()
        } else {
            Popover::new("downloads-popover")
                .anchor(Anchor::BottomRight)
                .trigger(chip)
                .content(move |_, _, cx| ops_center(ws.clone(), cx))
                .into_any_element()
        })
    }

    // ---- ultrawide windows --------------------------------------------------

    /// Opens the preview (and a second pane, when asked for) once the window
    /// becomes ultrawide; closes the preview it opened when that ends.
    pub(super) fn sync_wide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::picker::active() {
            return;
        }
        let (want_preview, want_dual) =
            cx.try_global::<General>().map_or((false, false), |g| (g.wide_preview, g.wide_dual));
        let wide = is_wide(window.viewport_size()) || debug_opens("wide");
        let now = (wide, want_preview, want_dual);
        let before = std::mem::replace(&mut self.wide, now);
        if before == now {
            return;
        }
        // Switched on in the settings: forget that it was closed by hand.
        if before.0 && want_preview && !before.1 {
            self.wide_preview_off = false;
        }
        let show = now.0 && want_preview && !self.wide_preview_off;
        if show && self.preview.is_none() {
            self.flip_preview(window, cx);
            self.wide_preview_open = true;
        } else if !show && std::mem::take(&mut self.wide_preview_open) && self.preview.is_some() {
            self.flip_preview(window, cx);
        }
        if now.0 && want_dual && !(before.0 && before.2) {
            self.open_wide_dual(window, cx);
        }
    }

    /// The second pane of the active tab, when the settings ask for it.
    pub(super) fn open_wide_dual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wide.0 && self.wide.2 && !self.per_pane && self.tabs[self.active].right.is_none() {
            self.on_toggle_dual(&ToggleDual, window, cx);
        }
    }
}

/// Development aid: FOLDERFOX_DEBUG_OPEN=view|ops starts with that popover
/// open, `wide` treats any window as ultrawide.
fn debug_opens(what: &str) -> bool {
    cfg!(debug_assertions) && std::env::var("FOLDERFOX_DEBUG_OPEN").is_ok_and(|v| v == what)
}

fn view_icon(mode: ViewMode) -> Lucide {
    match mode {
        ViewMode::Details => Lucide::Table2,
        ViewMode::List => Lucide::List,
        ViewMode::Cards => Lucide::LayoutList,
        ViewMode::Grid => Lucide::LayoutGrid,
        ViewMode::Columns => Lucide::Columns3,
        ViewMode::Timeline => Lucide::Images,
    }
}

/// The running file operations together: how much is done (0..=100), and
/// whether all of them are paused. None: nothing runs.
#[cfg(windows)]
fn jobs_progress(window: u64) -> Option<(u8, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    let jobs = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner());
    // Each window shows its own jobs (one of unknown origin shows everywhere).
    let running: Vec<_> = jobs
        .iter()
        .filter(|j| !j.finished.load(Relaxed) && j.kind != ops::JobKind::Plugin && (j.window == 0 || j.window == window))
        .collect();
    if running.is_empty() {
        return None;
    }
    let (done, total) = running.iter().fold((0u64, 0u64), |(d, t), j| (d + j.done_bytes.load(Relaxed), t + j.total_bytes.load(Relaxed)));
    let share = if total > 0 { (done.min(total) * 100 / total) as u8 } else { 0 };
    Some((share, running.iter().all(|j| j.paused.load(Relaxed))))
}

/// What the taskbar button of a window shows: file operations first, then
/// downloads. Pure, for the window's look four times a second.
#[cfg(windows)]
fn taskbar_state(jobs: Option<(u8, bool)>, downloads: Option<Option<f32>>) -> folderfox_win::taskbar_progress::ProgressState {
    use folderfox_win::taskbar_progress::ProgressState;
    match (jobs, downloads) {
        (Some((p, true)), _) => ProgressState::Paused { done: u64::from(p.max(1)), total: 100 },
        (Some((p, false)), _) => ProgressState::Normal { done: u64::from(p.max(1)), total: 100 },
        (None, Some(Some(s))) => ProgressState::Normal { done: ((s * 100.) as u64).max(1), total: 100 },
        (None, Some(None)) => ProgressState::Indeterminate,
        (None, None) => ProgressState::None,
    }
}

/// Draws the file operations and downloads on the taskbar button of
/// `window` (its own, not whichever is in front) when `shown`, what is there
/// now, is no longer right.
#[cfg(windows)]
pub(super) fn downloads_on_taskbar(
    shown: &mut Option<folderfox_win::taskbar_progress::ProgressState>,
    window: &Window,
    cx: &App,
) {
    use folderfox_win::taskbar_progress::set_progress;
    let on = General::get(cx).ui.show_downloads;
    let downloads = crate::downloads::running().filter(|_| on).map(|r| r.share);
    let state = taskbar_state(jobs_progress(window.window_handle().window_id().as_u64()), downloads);
    if std::mem::replace(shown, Some(state)) == Some(state) {
        return;
    }
    if let Some(hwnd) = crate::look::hwnd(window) {
        set_progress(hwnd.0 as isize, state);
    }
}

/// Bytes a second of a job, over the last seconds of its work: a look at
/// most every half second, smoothed; `idle` (paused, queued, done) keeps
/// the last speed and does not count the time.
fn job_speed(job: &ops::Job, done: u64, idle: bool) -> f64 {
    let now = std::time::Instant::now();
    let mut rate = job.rate.lock().unwrap_or_else(|e| e.into_inner());
    let Some((at, bytes, speed)) = *rate else {
        *rate = Some((now, done, 0.));
        return 0.;
    };
    if idle {
        *rate = Some((now, done, speed));
        return speed;
    }
    let secs = now.duration_since(at).as_secs_f64();
    if secs < 0.5 {
        return speed;
    }
    let fresh = done.saturating_sub(bytes) as f64 / secs;
    let speed = if speed == 0. { fresh } else { speed * 0.7 + fresh * 0.3 };
    *rate = Some((now, done, speed));
    speed
}

/// How much of a job is done, 0..1.
fn job_share(job: &ops::Job) -> f32 {
    use std::sync::atomic::Ordering::Relaxed;
    let (done, total) = (job.done_bytes.load(Relaxed), job.total_bytes.load(Relaxed));
    let (fd, ft) = (job.done_files.load(Relaxed), job.total_files.load(Relaxed));
    if total > 0 {
        (done as f32 / total as f32).min(1.)
    } else if ft > 0 {
        (fd as f32 / ft as f32).min(1.)
    } else if job.finished.load(Relaxed) {
        1.
    } else {
        0.
    }
}

/// The list in the popover of the operations button.
fn ops_center(ws: WeakEntity<Workspace>, cx: &mut App) -> AnyElement {
    use std::sync::atomic::Ordering::Relaxed;
    let mut jobs: Vec<std::sync::Arc<ops::Job>> = ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // Running ones first, then the newest.
    jobs.reverse();
    jobs.sort_by_key(|j| j.finished.load(Relaxed));
    let any_finished = jobs.iter().any(|j| j.finished.load(Relaxed));
    let show_downloads = crate::downloads_ui::offered(cx);
    let muted = cx.theme().muted_foreground;
    let rows: Vec<AnyElement> = jobs.iter().map(|job| job_row(job, true, cx)).collect();
    v_flex()
        .w(crate::ui::s(400.))
        .gap_3()
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().text_sm().font_weight(FontWeight::MEDIUM).child(tr("Файловые операции")))
                .when(show_downloads, |d| {
                    let ws = ws.clone();
                    d.child(
                        Button::new("ops-open-downloads")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::Download)
                            .label(tr("Загрузки"))
                            .on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.on_open_downloads(&OpenDownloads, window, cx));
                            }),
                    )
                })
                .when(any_finished, |d| {
                    d.child(Button::new("ops-clear").ghost().xsmall().label(tr("Убрать завершённые")).on_click(
                        |_, window, _| {
                            clear_finished(0);
                            window.refresh();
                        },
                    ))
                }),
        )
        .map(|d| {
            if rows.is_empty() {
                d.child(div().py_4().text_sm().text_color(muted).text_center().child(tr("Сейчас ничего не выполняется")))
            } else {
                d.child(v_flex().id("ops-list").max_h(crate::ui::s(420.)).overflow_y_scroll().gap_3().pr_2().children(rows))
            }
        })
        .into_any_element()
}

/// One operation: what it does, its progress and its buttons. `wrap`: the
/// text may take several lines.
pub(super) fn job_row(job: &std::sync::Arc<ops::Job>, wrap: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (border, muted, primary, danger) = (theme.border, theme.muted_foreground, theme.primary, theme.danger);
    use std::sync::atomic::Ordering::Relaxed;
    let (done, total) = (job.done_bytes.load(Relaxed), job.total_bytes.load(Relaxed));
    let (fd, ft) = (job.done_files.load(Relaxed), job.total_files.load(Relaxed));
    let finished = job.finished.load(Relaxed);
    let speed = job_speed(job, done, job.paused.load(Relaxed) || job.queued.load(Relaxed) || finished);
    let eta = if speed > 0. && total > done { ((total - done) as f64 / speed) as u64 } else { 0 };
    let error = job.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let warnings = job.warnings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let paused = job.paused.load(Relaxed);
    let queued = job.queued.load(Relaxed);
    let title = job.title.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let verb = match (job.kind, job.op) {
        (ops::JobKind::Plugin, _) => title.as_str(),
        (ops::JobKind::Extract, _) => tr("Распаковка"),
        (ops::JobKind::Pack, _) => tr("Архивация"),
        (ops::JobKind::EmptyTrash, _) => tr("Очистка корзины"),
        (ops::JobKind::Restore, _) => tr("Восстановление"),
        (ops::JobKind::Rotate, _) => tr("Поворот"),
        (ops::JobKind::Convert, _) => tr("Конвертация"),
        (ops::JobKind::Delete, ops::FileOp::Recycle) => tr("Перенос в корзину"),
        (_, ops::FileOp::Move) => tr("Перемещение"),
        (_, ops::FileOp::Recycle | ops::FileOp::DeletePermanently) => tr("Удаление"),
        _ => tr("Копирование"),
    };
    let cancelled = job.cancel.load(Relaxed);
    // A cancel is not an error: the job's message for it is "cancelled".
    let error = error.filter(|e| !(cancelled && e.trim() == tr("отменено")));
    let verifying = job.verifying.load(Relaxed);
    let (checked, to_check) = (job.verified.load(Relaxed), job.verify_total.load(Relaxed));
    let asking = job.asking.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let current = job.current.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let place = match job.kind {
        ops::JobKind::Plugin if finished => current.clone(),
        _ => fs::display_name(&job.dest),
    };
    let text = match (&error, finished, queued) {
        // A sign as well as the colour: readable without colours (icon rendered alongside).
        (Some(e), _, _) => format!("{verb} → {}: {e}", place),
        (None, true, _) if cancelled && done > 0 => trf(
            "{} → {}: отменено, сделано {} из {}",
            &[&verb, &place, &fs::format_size(done), &fs::format_size(total)],
        ),
        // No bytes counted says nothing: a same-disk move renames without
        // copying, so files may have moved before the cancel.
        (None, true, _) if cancelled => trf("{} → {}: отменено", &[&verb, &place]),
        (None, false, _) if asking => trf("{} → {}: ждёт решения о конфликте", &[&verb, &place]),
        (None, false, _) if verifying => trf(
            "{} → {} · проверка копии · {} из {}{}",
            &[&verb, &place, &fs::format_size(checked), &fs::format_size(to_check), &if paused { tr(" · пауза") } else { "" }],
        ),
        (None, true, _) => {
            let mut done = match warnings.first() {
                Some(first) => trf(
                    "{} → {}: готово, предупреждений: {}. {}",
                    &[&verb, &place, &warnings.len(), &crate::i18n::say(first)],
                ),
                None => trf("{} → {}: готово", &[&verb, &place]),
            };
            if let Some(took) = job.elapsed_text() {
                done.push_str(" · ");
                done.push_str(&trf("Завершено за {}", &[&took]));
            }
            done
        }
        (None, false, true) if job.kind == ops::JobKind::Plugin => trf("{}: в очереди", &[&verb]),
        (None, false, false) if job.kind == ops::JobKind::Plugin => {
            let size = match (done, total) {
                (0, 0) => String::new(),
                (_, 0) => fs::format_size(done),
                _ => trf("{} из {}", &[&fs::format_size(done), &fs::format_size(total)]),
            };
            let pause = if paused { tr(" · пауза").trim_start_matches(" · ") } else { "" };
            [verb, &size, &current, pause].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ")
        }
        (None, false, true) => trf("{} → {}: в очереди диска…", &[&verb, &fs::display_name(&job.dest)]),
        (None, false, false) if matches!(job.kind, ops::JobKind::Delete | ops::JobKind::EmptyTrash | ops::JobKind::Rotate | ops::JobKind::Convert) => trf(
            "{} · {}/{} · {}{}",
            &[&verb, &fd, &ft, &current, &if paused { tr(" · пауза") } else { "" }],
        ),
        (None, false, false) if job.kind != ops::JobKind::Transfer => trf(
            "{} → {} · {}/{} · {} из {} · {}{}",
            &[
                &verb,
                &fs::display_name(&job.dest),
                &fd,
                &ft,
                &fs::format_size(done),
                &fs::format_size(total),
                &current,
                &if paused { tr(" · пауза") } else { "" },
            ],
        ),
        (None, false, false) => trf("{} → {} · {}/{} · {} из {} · {}/с · ~{}:{}{}", &[&verb, &fs::display_name(&job.dest), &fd, &ft, &fs::format_size(done), &fs::format_size(total), &(fs::format_size(speed as u64)), &(eta / 60), &format!("{:02}", eta % 60), &if paused { tr(" · пауза") } else { "" }]),
    };
    // A cancelled job shows what it really did (no full bar); the copy
    // check its own share.
    let frac = if verifying && to_check > 0 {
        (checked as f32 / to_check as f32).min(1.)
    } else if finished && cancelled {
        if total > 0 { (done as f32 / total as f32).min(1.) } else { 0. }
    } else {
        job_share(job)
    };
    let neutral = finished && cancelled && error.is_none();
    let (j1, j2, j3) = (job.clone(), job.clone(), job.clone());
    h_flex()
        .gap_2()
        .text_xs()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .map(|d| {
                    let color = if error.is_some() { danger } else { muted };
                    // A running one keeps two lines, its name and its numbers:
                    // wrapped, the row grew and shrank with the speed.
                    match text.split_once(" · ").filter(|_| wrap && error.is_none() && !finished) {
                        Some((head, tail)) => d
                            .child(div().truncate().text_color(color).child(head.to_string()))
                            .child(div().truncate().text_color(color).child(tail.to_string())),
                        None if error.is_some() => d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_color(color)
                                .child(Icon::new(Lucide::TriangleAlert).size_3p5().flex_shrink_0().text_color(danger))
                                .child(div().flex_1().min_w_0().when(!wrap, |d| d.truncate()).child(text)),
                        ),
                        None => d.child(div().when(!wrap, |d| d.truncate()).text_color(color).child(text)),
                    }
                })
                .child(
                    div().h(crate::ui::s(3.)).w_full().rounded_full().bg(border).child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(if error.is_some() { danger } else if neutral || verifying { muted } else { primary })
                            .w(relative(frac)),
                    ),
                ),
        )
        .when(!finished, |d| {
            d.child(
                Button::new(("job-pause", job.id as usize))
                    .xsmall()
                    .ghost()
                    .icon(if paused { IconName::Play } else { IconName::Pause })
                    .named_tooltip(if paused { tr("Продолжить") } else { tr("Пауза") })
                    .on_click(move |_, _, _| {
                        let p = j1.paused.load(Relaxed);
                        j1.set_paused(!p);
                    }),
            )
            .child(
                Button::new(("job-cancel", job.id as usize))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .named_tooltip(tr("Отмена"))
                    .on_click(move |_, _, _| j2.request_cancel()),
            )
        })
        .when(finished, |d| {
            d.child(
                Button::new(("job-close", job.id as usize))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .named_tooltip(tr("Закрыть"))
                    .on_click(move |_, _, _| {
                        ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).retain(|j| j.id != j3.id)
                    }),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::is_wide;
    use gpui_kit::{px, size};

    #[test]
    fn ultrawide_is_about_shape_and_width() {
        let wide = |w: f32, h: f32| is_wide(size(px(w), px(h)));
        assert!(wide(3440., 1392.) && wide(2560., 1032.));
        assert!(!wide(1920., 1032.) && !wide(2560., 1392.));
        assert!(!wide(1200., 500.) && !wide(0., 0.));
    }
}
