//! Pages of the settings window that are mostly switches: general, interface,
//! context menu, archives, developer. A child module of `settings`, which has
//! the frame, the search and the other pages.

use super::*;
use crate::menu::{self, Place};

/// The pages, in the order of the side bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    General,
    Look,
    Layout,
    Menu,
    Archives,
    Preview,
    Search,
    Plugins,
    Programs,
    System,
    Developer,
    Keys,
    About,
}

impl Page {
    pub const ALL: [Page; 13] = [
        Page::General,
        Page::Look,
        Page::Layout,
        Page::Menu,
        Page::Archives,
        Page::Preview,
        Page::Search,
        Page::Plugins,
        Page::Programs,
        Page::System,
        Page::Developer,
        Page::Keys,
        Page::About,
    ];

    /// Pages whose options the search looks through (the keys have their own).
    pub fn searchable(self) -> bool {
        !matches!(self, Page::Keys | Page::About)
    }

    pub fn title(self) -> &'static str {
        match self {
            Page::General => "Общие",
            Page::Look => "Внешний вид",
            Page::Layout => "Интерфейс и модули",
            Page::Menu => "Контекстное меню",
            Page::Archives => "Архивы и конвертация",
            Page::Preview => "Предпросмотр",
            Page::Search => "Поиск и индекс",
            Page::Plugins => "Плагины",
            Page::Programs => "Программы",
            Page::System => "Система и интеграция",
            Page::Developer => "Разработчику",
            Page::Keys => "Горячие клавиши",
            Page::About => "О программе",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Page::General => Icon::new(Lucide::SlidersHorizontal),
            Page::Look => Icon::new(Lucide::Eye),
            Page::Layout => Icon::new(Lucide::LayoutGrid),
            Page::Menu => Icon::new(Lucide::SquareMenu),
            Page::Archives => Icon::new(Lucide::Package),
            Page::Preview => Icon::new(Lucide::ScanEye),
            Page::Search => Icon::new(Lucide::Search),
            Page::Plugins => Icon::new(Lucide::Puzzle),
            Page::Programs => Icon::new(Lucide::Download),
            Page::System => Icon::new(IconName::Settings),
            Page::Developer => Icon::new(Lucide::Code),
            Page::Keys => Icon::new(Lucide::Command),
            Page::About => Icon::new(Lucide::Info),
        }
    }
}

/// A switch of the general settings.
type Switch = fn(&mut General) -> &mut bool;

impl SettingsView {
    /// A row that flips one switch of `General`.
    pub(super) fn switch(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        field: Switch,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = *field(&mut General::get(cx));
        let flip = move |_: &mut Self, cx: &mut Context<Self>| {
            let mut g = General::get(cx);
            let value = field(&mut g);
            *value = !*value;
            set_general(g, cx);
        };
        self.toggle_row(id, on, label, Some(hint).filter(|h| !h.is_empty()), flip, cx)
    }

    /// A caption with a choice of buttons under it.
    pub(super) fn choice(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        options: Vec<(SharedString, bool, General)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut buttons = h_flex().gap_1().flex_wrap();
        for (i, (text, on, next)) in options.into_iter().enumerate() {
            buttons = buttons.child(
                Button::new((id, i))
                    .small()
                    .label(text)
                    .selected(on)
                    .on_click(cx.listener(move |_, _, _, cx| set_general(next.clone(), cx))),
            );
        }
        let row = v_flex()
            .py_1p5()
            .gap_1p5()
            .child(
                v_flex()
                    .child(div().text_sm().child(tr(label)))
                    .when(!hint.is_empty(), |d| d.child(div().text_xs().text_color(muted).child(tr(hint)))),
            )
            .child(buttons)
            .into_any_element();
        self.found_or_here(label, Some(hint), row)
    }

    /// Hands a matching row over to the running search, else returns it.
    pub(super) fn found_or_here(&self, label: &'static str, hint: Option<&'static str>, row: AnyElement) -> AnyElement {
        if self.found.borrow().is_some() && self.query_matches(label, hint) {
            if let Some(found) = self.found.borrow_mut().as_mut() {
                found.push((self.found_tab.get(), row));
            }
            return div().into_any_element();
        }
        row
    }

    /// Links to pages with options that belong to the same subject.
    pub(super) fn related(&self, pages: &[(Page, &'static str)], cx: &mut Context<Self>) -> Div {
        if self.found.borrow().is_some() {
            return div();
        }
        let (muted, link) = (cx.theme().muted_foreground, cx.theme().link);
        let mut list = v_flex().gap_1().child(
            div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(tr("Связанные настройки")),
        );
        for (page, what) in pages.iter().copied() {
            list = list.child(
                h_flex()
                    .id(("related", page as usize))
                    .gap_2()
                    .text_xs()
                    .cursor_pointer()
                    .child(page.icon().xsmall().text_color(muted))
                    .child(div().text_color(link).child(tr(page.title())))
                    .child(div().text_color(muted).child(tr(what)))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_page(page, cx))),
            );
        }
        list.px_1().pt_1()
    }

    pub(super) fn open_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.tab = page;
        self.capture = None;
        if page == Page::Programs
            && let Some(view) = &self.programs_page
        {
            view.update(cx, |v, cx| v.look(cx));
        }
        if page == Page::Developer && self.dev_tools.is_none() {
            self.dev_tools = Some(Default::default());
            cx.spawn(async move |this, cx| {
                let tools = cx
                    .background_spawn(async { (crate::devtools::editors(), crate::devtools::terminals()) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.dev_tools = Some(tools);
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn render_general_section(&mut self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);

        let mut languages = Vec::new();
        for (code, name) in
            crate::i18n::LANGUAGES.iter().map(|(c, n)| (c.to_string(), n.to_string())).chain(self.langs.iter().cloned())
        {
            languages.push((name.into(), general.language == code, General { language: code, ..general.clone() }));
        }
        let muted = cx.theme().muted_foreground;
        let lang_body = v_flex()
            .gap_2()
            .child(self.choice("language", "Язык интерфейса", "", languages, cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("i18n-template").small().label(tr("Экспорт шаблона перевода")).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.i18n_note = Some(
                                match crate::i18n::export_template() {
                                    Ok(p) => trf("Сохранено: {}", &[&p.display()]),
                                    Err(e) => trf("Не удалось сохранить: {}", &[&crate::i18n::say(&e)]),
                                }
                                .into(),
                            );
                            cx.notify();
                        }),
                    ))
                    .child(Button::new("i18n-folder").small().ghost().label(tr("Открыть папку языков")).on_click(
                        cx.listener(|this, _, window, cx| this.open_folder(crate::i18n::dir(), window, cx)),
                    )),
            )
            .when_some(self.i18n_note.clone(), |d, n| d.child(div().text_xs().text_color(muted).child(n)));

        let date_groups_on = self.layouts_auto_group;

        let list_body = v_flex()
            .child(self.switch(
                "show-extensions",
                "Расширения имён файлов",
                "Без них «фото.jpg» показывается как «фото»; тип виден в своей колонке.",
                |g| &mut g.show_extensions,
                cx,
            ))
            .child(self.switch(
                "cut-names-in-middle",
                "Сокращать длинные имена посередине",
                "«План…ездки.md» вместо «План поездк…»: видны конец имени и расширение.",
                |g| &mut g.cut_names_in_middle,
                cx,
            ))
            .child(self.switch(
                "empty-hints",
                "Подсказки в пустом списке",
                "Почему список пуст и что сделать: создать папку, сбросить фильтр, показать скрытые, повторить.",
                |g| &mut g.empty_hints,
                cx,
            ))
            .child(self.switch(
                "show-parent-row",
                "Показывать строку «..» (вверх)",
                "Строка «..» в начале списка открывает родительскую папку двойным щелчком или Enter; её нельзя выделить или удалить.",
                |g| &mut g.show_parent_row,
                cx,
            ))
            .child(self.switch(
                "show-hidden",
                "Показывать скрытые файлы (Ctrl+H)",
                if cfg!(windows) {
                    "Файлы и папки с атрибутом Windows «Скрытый» (и с точкой в начале имени, если они скрыты)."
                } else {
                    "Файлы и папки, имя которых начинается с точки (например, .gitignore, .env)."
                },
                |g| &mut g.show_hidden,
                cx,
            ))
            .when(cfg!(windows), |d| {
                d.child(self.switch(
                    "show-system",
                    "Показывать системные файлы Windows",
                    "Файлы вроде desktop.ini видны вместе со скрытыми, только если включить этот пункт.",
                    |g| &mut g.show_system,
                    cx,
                ))
                .child(self.switch(
                    "localized-names",
                    "Имена папок как в Windows",
                    "«Загрузки» вместо Downloads: имя берётся из desktop.ini, сама папка не меняется.",
                    |g| &mut g.localized_names,
                    cx,
                ))
            })
            .child(self.switch(
                "show-link-targets",
                "Показывать цель ссылок",
                "После имени ссылки пишется, куда она ведёт.",
                |g| &mut g.show_link_targets,
                cx,
            ))
            .child(self.switch(
                "folder-sizes",
                "Размеры папок в списке",
                "Считаются в фоне и запоминаются, дальше обновляются только изменившиеся папки. На сетевых дисках сами не считаются: там размеры включает Ctrl+Shift+S.",
                |g| &mut g.folder_sizes,
                cx,
            ))
            .child(self.switch(
                "compact-columns",
                "Колонки таблицы рядом с именем",
                "На широком окне дата, тип и размер стоят сразу после имени. Края колонок можно тянуть мышью, двойной щелчок по краю возвращает обычную ширину, а перетаскивание заголовка меняет порядок.",
                |g| &mut g.columns.compact,
                cx,
            ))
            .child(self.toggle_row(
                "date-groups",
                date_groups_on,
                "Группировать «Загрузки» по дате",
                Some("Разделы «Сегодня», «Вчера», «На прошлой неделе». Выключение убирает группировку по дате во всех папках."),
                move |this, cx| {
                    let next = !this.layouts_auto_group;
                    this.layouts_auto_group = next;
                    crate::pane::set_date_grouping_async(next, cx);
                },
                cx,
            ))
            .child(self.switch(
                "adaptive-view",
                "Сетка для папок с фото и видео",
                "Папка, где больше двух третей файлов — снимки или видео, открывается сеткой, остальные — как обычно.",
                |g| &mut g.adaptive_view,
                cx,
            ));

        let mouse_body = v_flex()
            .child(self.switch(
                "ui-hover-cards",
                "Всплывающие карточки файлов у курсора",
                "При наведении показывает тип, размер, дату изменения/создания и расположение.",
                |g| &mut g.ui.hover_cards,
                cx,
            ))
            .child(self.switch(
                "ui-drag-action-hint",
                "Подсказка действия при перетаскивании",
                "Показывает под курсором «Переместить» или «Копировать» и папку назначения.",
                |g| &mut g.ui.drag_action_hint,
                cx,
            ))
            .child(self.switch("mouse-gestures", "Жесты мыши (правая кнопка)", "", |g| &mut g.mouse_gestures, cx))
            .child(
                div()
                    .pl(crate::ui::s(28.))
                    .pb_1p5()
                    .text_xs()
                    .text_color(muted)
                    .child(crate::gesture::describe()),
            )
            .child(self.switch(
                "list-scrollbar",
                "Полоса прокрутки в списке файлов",
                "У правого края списка; без неё остаются колесо и клавиши.",
                |g| &mut g.list_scrollbar,
                cx,
            ))
            .child(self.switch(
                "middle-autoscroll",
                "Автопрокрутка средней кнопкой мыши",
                "Нажмите колесо и ведите мышь: список едет тем быстрее, чем дальше курсор.",
                |g| &mut g.middle_autoscroll,
                cx,
            ))
            .child(self.switch(
                "smooth-zoom",
                "Плавный масштаб файлов",
                "Ctrl+колесо меняет размер понемногу, а не ступенями.",
                |g| &mut g.smooth_zoom,
                cx,
            ));

        let targets = [("tab", "в новой вкладке"), ("window", "в новом окне")]
            .into_iter()
            .map(|(key, label)| {
                let next = General { folder_target: key.into(), ..general.clone() };
                (tr(label).into(), general.folder_target == key, next)
            })
            .collect();
        let open_body = v_flex()
            .child(self.choice(
                "folder-target",
                "Папки из других программ открывать",
                "Когда браузер, мессенджер или Проводник передаёт папку уже запущенному FolderFox.",
                targets,
                cx,
            ))
            .when(cfg!(target_os = "linux"), |d| {
                d.child(self.switch(
                    "clipboard-uri-list",
                    "Вставлять скопированные файлы как файлы",
                    "Как в Thunar: скопированные в буфер обмена файлы мессенджеры, браузер и другие программы вставят как файлы, а текстовые поля — как путь. Выключите, если какая-то программа вставляет file:// вместо пути.",
                    |g| &mut g.clipboard_files,
                    cx,
                ))
            });

        v_flex()
            .gap_4()
            .child(self.settings_card("Язык / Language", lang_body, cx))
            .child(self.settings_card("Список файлов", list_body, cx))
            .child(self.settings_card("Мышь и прокрутка", mouse_body, cx))
            .child(self.settings_card("Обмен с другими программами", open_body, cx))
            .child(self.related(
                &[
                    (Page::Look, "анимации, плавная прокрутка, масштаб"),
                    (Page::Layout, "панели, широкие окна, модули"),
                    (Page::System, "файловый менеджер по умолчанию"),
                ],
                cx,
            ))
    }

    /// The sets of panels and modules: a click shows what the set turns on
    /// and hides, applied only on "Apply"; the set before can be brought back.
    fn render_presets(&mut self, general: &General, cx: &mut Context<Self>) -> AnyElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let ui = general.ui.clone();
        let sets = [
            ("Минимальный", UiConfig::minimal()),
            ("Стандартный", UiConfig::standard()),
            ("Всё включено", UiConfig::all()),
        ];
        let mut buttons = h_flex().gap_1().flex_wrap();
        for (i, (label, set)) in sets.iter().enumerate() {
            let applied = apply_preset(&ui, set);
            let (on, off) = ui_changes(&ui, &applied);
            let tip = if on.is_empty() && off.is_empty() {
                tr("Уже активен").to_string()
            } else {
                let fmt_names = |names: &[&'static str]| names.iter().map(|n| tr(n)).collect::<Vec<_>>().join(", ");
                let mut parts = Vec::new();
                if !on.is_empty() {
                    parts.push(trf("Появится: {}", &[&fmt_names(&on)]));
                }
                if !off.is_empty() {
                    parts.push(trf("Скроется: {}", &[&fmt_names(&off)]));
                }
                parts.join(" · ")
            };
            buttons = buttons.child(
                Button::new(("ui-preset", i))
                    .small()
                    .label(tr(label))
                    .tooltip(tip)
                    .selected(applied == ui || self.preset_pick == Some(i))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.preset_pick = Some(i);
                        cx.notify();
                    })),
            );
        }
        let preview = self.preset_pick.and_then(|i| sets.get(i)).map(|(_, set)| {
            // Preview and Apply share one result: the preset's switches over
            // the current set, the rest (disk view, notes...) as it is.
            let applied = apply_preset(&ui, set);
            let (on, off) = ui_changes(&ui, &applied);
            let list = |names: &[&'static str]| names.iter().map(|n| tr(n)).collect::<Vec<_>>().join(", ");
            let next = General { ui: applied, ..general.clone() };
            let before = ui.clone();
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .text_xs()
                .when(on.is_empty() && off.is_empty(), |d| d.child(tr("Ничего не изменится.")))
                .when(!on.is_empty(), |d| d.child(trf("Появится: {}", &[&list(&on)])))
                .when(!off.is_empty(), |d| d.child(trf("Скроется: {}", &[&list(&off)])))
                .child(div().text_color(muted).child(tr(
                    "Скрытое остаётся доступным: горячие клавиши и Палитра команд (Ctrl+K) работают, каждый модуль можно вернуть переключателем ниже.",
                )))
                .child(
                    h_flex()
                        .gap_1()
                        .child(Button::new("ui-preset-apply").small().primary().label(tr("Применить")).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.preset_undo = Some((before.clone(), next.ui.clone()));
                                this.preset_pick = None;
                                set_general(next.clone(), cx);
                                cx.notify();
                            },
                        )))
                        .child(Button::new("ui-preset-cancel").small().ghost().label(tr("Отмена")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.preset_pick = None;
                                cx.notify();
                            },
                        ))),
                )
        });
        // Only while the applied set is still in force: after a switch by
        // hand, bringing the old set back would drop that change.
        let undo = self.preset_undo.clone().filter(|(_, applied)| *applied == ui && self.preset_pick.is_none()).map(|(old, _)| {
            let next = General { ui: old, ..general.clone() };
            Button::new("ui-preset-undo").small().ghost().label(tr("Вернуть прежний набор")).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.preset_undo = None;
                    set_general(next.clone(), cx);
                    cx.notify();
                },
            ))
        });
        let label = "Набор панелей и модулей";
        let hint = "Скрывайте любые панели, кнопки и модули — горячие клавиши и Палитра команд (Ctrl+K) продолжают работать.";
        let row = v_flex()
            .py_1p5()
            .gap_1p5()
            .child(
                v_flex()
                    .child(div().text_sm().child(tr(label)))
                    .child(div().text_xs().text_color(muted).child(tr(hint))),
            )
            .child(buttons.children(undo))
            .children(preview)
            .into_any_element();
        self.found_or_here(label, Some(hint), row)
    }

    /// Order, visibility and custom commands of the toolbar action buttons.
    fn render_toolbar_body(&self, general: &General, cx: &mut Context<Self>) -> Div {
        use crate::ui::ButtonA11y as _;
        use folderfox_core::toolbar::ToolbarItem;

        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let layout = general.ui.toolbar.clone();
        let mut rows = v_flex().gap_1();
        let count = layout.items.len();
        for (ix, item) in layout.items.iter().enumerate() {
            let anchored = toolbar_item_anchored(item);
            let name = toolbar_item_label(item);
            let custom_detail = match item {
                ToolbarItem::Custom(btn) => {
                    let mut parts = vec![btn.command.clone()];
                    parts.extend(btn.args.iter().cloned());
                    Some(parts.join(" "))
                }
                _ => None,
            };
            let mut controls = h_flex().gap_1().items_center().flex_shrink_0();
            let up = Button::new(("toolbar-item-up", ix))
                .xsmall()
                .ghost()
                .label("↑")
                .named_tooltip(tr("Вверх"));
            controls = controls.child(if ix > 0 {
                up.on_click(cx.listener(move |_, _, _, cx| {
                    let mut g = General::get(cx);
                    if g.ui.toolbar.move_item(ix, ix - 1) {
                        set_general(g, cx);
                    }
                }))
            } else {
                up.disabled(true)
            });
            let down = Button::new(("toolbar-item-down", ix))
                .xsmall()
                .ghost()
                .label("↓")
                .named_tooltip(tr("Вниз"));
            controls = controls.child(if ix + 1 < count {
                down.on_click(cx.listener(move |_, _, _, cx| {
                    let mut g = General::get(cx);
                    if g.ui.toolbar.move_item(ix, ix + 1) {
                        set_general(g, cx);
                    }
                }))
            } else {
                down.disabled(true)
            });
            if anchored {
                controls = controls.child(div().px_1().text_xs().text_color(muted).child(tr("Закреплено")));
            } else {
                controls = controls.child(
                    Button::new(("toolbar-item-remove", ix))
                        .xsmall()
                        .ghost()
                        .label("×")
                        .named_tooltip(tr("Убрать"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut g = General::get(cx);
                            g.ui.toolbar.remove_at(ix);
                            set_general(g, cx);
                        })),
                );
            }
            rows = rows.child(
                h_flex()
                    .id(("toolbar-item-row", ix))
                    .gap_2()
                    .py_0p5()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().child(name))
                            .when_some(custom_detail, |d, detail| {
                                d.child(div().truncate().text_xs().text_color(muted).child(detail))
                            }),
                    )
                    .child(controls),
            );
        }

        let builtins = [
            ToolbarItem::NewFolder,
            ToolbarItem::DualPane,
            ToolbarItem::Preview,
            ToolbarItem::DiskUsage,
            ToolbarItem::Shelf,
            ToolbarItem::Duplicates,
            ToolbarItem::Terminal,
            ToolbarItem::OpenEditor,
            ToolbarItem::LocalSend,
            ToolbarItem::Settings,
            ToolbarItem::Separator,
        ];
        let mut chips = h_flex().gap_1().flex_wrap();
        let mut has_chips = false;
        for (i, item) in builtins.into_iter().enumerate() {
            if layout.items.contains(&item) {
                continue;
            }
            has_chips = true;
            let label = toolbar_item_label(&item);
            chips = chips.child(
                Button::new(("toolbar-add-chip", i))
                    .xsmall()
                    .label(label)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let mut g = General::get(cx);
                        g.ui.toolbar.toggle_item(item.clone());
                        set_general(g, cx);
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(tr(
                "Порядок и видимость кнопок панели. Навигация, адресная строка и поиск закреплены в основной панели.",
            )))
            .child(rows)
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(
                        Button::new("toolbar-add-custom")
                            .small()
                            .label(tr("Добавить свою кнопку…"))
                            .on_click(cx.listener(|_, _, window, cx| open_custom_button_form(window, cx))),
                    )
                    .child(
                        Button::new("toolbar-reset")
                            .small()
                            .label(tr("Сбросить"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                let mut g = General::get(cx);
                                g.ui.toolbar.reset();
                                set_general(g, cx);
                            })),
                    ),
            )
            .when(has_chips, |d| {
                d.child(
                    v_flex()
                        .gap_1()
                        .pt_1()
                        .border_t_1()
                        .border_color(border)
                        .child(div().text_xs().text_color(muted).child(tr("Доступные кнопки")))
                        .child(chips),
                )
            })
    }

    pub(super) fn render_interface_section(&mut self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        let ui = general.ui.clone();

        let presets_body = v_flex().child(self.render_presets(&general, cx));

        let styles = [("browser", "Как в браузере"), ("pills", "Капсулы"), ("vertical", "Вертикальные")]
            .into_iter()
            .map(|(key, label)| {
                let mut next = general.clone();
                next.ui.tab_style = key.into();
                (tr(label).into(), ui.tab_style == key, next)
            })
            .collect();
        let panels_body = v_flex()
            .child(self.choice("tab-style", "Вид вкладок", "", styles, cx))
            .child(self.switch(
                "ui-sidebar",
                "Боковая панель (Места / Дерево)",
                "Быстрый доступ, диски, сеть и дерево папок слева.",
                |g| &mut g.ui.show_sidebar,
                cx,
            ))
            .child(self.switch(
                "ui-sb-hover",
                "Свёрнутая панель раскрывается при наведении",
                "Свёрнутая панель — полоса значков мест; при наведении полная панель выезжает поверх файлов. Булавка в панели закрепляет её. Выключено — свёрнутая панель показывает инструменты.",
                |g| &mut g.ui.sidebar_hover,
                cx,
            ))
            .child(self.switch(
                "ui-sb-tools",
                "Панель инструментов внизу боковой панели",
                "Значки включённых модулей: полка, Git, анализ диска и другие.",
                |g| &mut g.ui.show_sidebar_tools,
                cx,
            ))
            .child(self.switch(
                "ui-command-bar",
                "Панель команд над файлами",
                "Создать, вырезать, сортировка, вид и остальное одной строкой. Выключено — заголовок папки и прежние кнопки.",
                |g| &mut g.ui.command_bar,
                cx,
            ))
            .child(self.switch(
                "ui-ops-button",
                "Файловые операции по кнопке",
                "Ход копирования — за кнопкой на панели адреса. Выключено — строка под файлами.",
                |g| &mut g.ui.ops_button,
                cx,
            ))
            .child(self.switch(
                "fields-open",
                "Поля фильтра и поиска всегда раскрыты",
                "Выключено — на панели значки; поле раскрывается по клику, Ctrl+F или Ctrl+E и сворачивается, когда пустое.",
                |g| &mut g.fields_open,
                cx,
            ))
            .child(self.switch(
                "ui-statusbar",
                "Строка состояния снизу",
                "Число объектов, выделение и масштаб файлов.",
                |g| &mut g.ui.show_status_bar,
                cx,
            ))
            .child(self.switch(
                "ui-downloads",
                "Ход загрузок в строке состояния",
                "Имя, процент и скорость загрузок плагинов; в Windows ещё и полоса на кнопке панели задач. Нажатие открывает список.",
                |g| &mut g.ui.show_downloads,
                cx,
            ))
            .child(self.switch(
                "ui-downloads-tab",
                "Вкладка «Загрузки»",
                "Все загрузки плагинов с ходом, скоростью и историей. Выключена: история не пополняется.",
                |g| &mut g.ui.downloads_tab,
                cx,
            ))
            .child(self.switch(
                "ui-download-notes",
                "Уведомления о загрузках",
                "Когда загрузка началась, завершилась или не удалась. Если окно FolderFox не активно, уведомление покажет система.",
                |g| &mut g.ui.download_notes,
                cx,
            ));

        let view_body = v_flex()
            .child(self.switch(
                "ui-zebra-rows",
                "Чередование фона строк",
                "Лёгкая заливка каждой второй строки в таблице и списке — легче следить за строкой на широком экране.",
                |g| &mut g.ui.zebra_rows,
                cx,
            ))
            .child(self.switch(
                "ui-grid-hide-labels",
                "Скрывать подписи под плитками",
                "В сетке и фото: остаются только значки и миниатюры, имя файла видно в подсказке при наведении.",
                |g| &mut g.ui.grid_hide_labels,
                cx,
            ));

        let home_body = v_flex()
            .child(self.switch(
                "home-quick-access",
                "Быстрый доступ",
                "Места и папки в левой колонке стартовой страницы.",
                |g| &mut g.ui.home_quick_access,
                cx,
            ))
            .child(self.switch(
                "home-pinned",
                "Закреплённые",
                "Закреплённые папки (Ctrl+D).",
                |g| &mut g.ui.home_pinned,
                cx,
            ))
            .child(self.switch(
                "home-clouds",
                "Облака и сеть",
                "Подключённые облака и сетевые папки.",
                |g| &mut g.ui.home_clouds,
                cx,
            ))
            .child(self.switch(
                "home-recent",
                "Недавние папки",
                "Последние открытые папки.",
                |g| &mut g.ui.home_recent,
                cx,
            ))
            .child(self.switch(
                "home-storage",
                "Хранилище",
                "Диски, объём и свободное место.",
                |g| &mut g.ui.home_storage,
                cx,
            ));

        let wide_body = v_flex()
            .child(self.switch(
                "wide-preview",
                "Предпросмотр на сверхшироком окне",
                "На окне 21:9 и шире панель справа открывается сама. Закрытая вручную, она не возвращается.",
                |g| &mut g.wide_preview,
                cx,
            ))
            .child(self.switch(
                "wide-dual",
                "Вторая панель на сверхшироком окне",
                "Открывает рядом вторую папку, как Ctrl+\\.",
                |g| &mut g.wide_dual,
                cx,
            ));

        let tools_body = v_flex()
            .child(self.switch(
                "feat-quicklook",
                "Быстрый просмотр",
                "Пробел открывает файл в отдельном окне без запуска программы.",
                |g| &mut g.ui.feat_quicklook,
                cx,
            ))
            .child(self.switch(
                "feat-diskusage",
                "Анализ диска",
                "Карта того, что занимает место, с подсказками по очистке.",
                |g| &mut g.ui.feat_disk_usage,
                cx,
            ))
            .child(self.switch(
                "feat-dupes",
                "Поиск дубликатов",
                "Находит одинаковые файлы по содержимому.",
                |g| &mut g.ui.feat_dupes,
                cx,
            ))
            .child(self.switch(
                "feat-tags",
                "Цветные теги",
                "Метки на файлах и отбор по ним; переезжают вместе с файлом.",
                |g| &mut g.ui.feat_tags,
                cx,
            ))
            .child(self.switch(
                "feat-shelf",
                "Полка (накопитель файлов)",
                "Соберите файлы из разных папок и перенесите одним действием.",
                |g| &mut g.ui.feat_shelf,
                cx,
            ))
            .child(self.switch(
                "feat-organizer",
                "Автоорганизатор папки",
                "Раскладывает файлы по папкам по вашим правилам, с показом до применения.",
                |g| &mut g.ui.feat_organizer,
                cx,
            ))
            .child(self.switch(
                "feat-propcols",
                "Колонки свойств",
                "Длительность, размеры снимка, автор и другие свойства в таблице.",
                |g| &mut g.ui.feat_propcols,
                cx,
            ))
            .child(self.switch(
                "feat-speedtest",
                "Тест скорости",
                "Скорость чтения и записи диска или сетевой папки.",
                |g| &mut g.ui.feat_speedtest,
                cx,
            ));
        let places_body = v_flex()
            .child(self.switch(
                "feat-recycle",
                "Корзина в боковой панели",
                "Открывается как обычная папка.",
                |g| &mut g.ui.feat_recycle,
                cx,
            ))
            .when(cfg!(windows), |d| {
                d.child(self.switch(
                    "feat-wsl",
                    "Дистрибутивы WSL в боковой панели",
                    "Файлы установленных Linux рядом с дисками.",
                    |g| &mut g.ui.feat_wsl,
                    cx,
                ))
            })
            .child(self.switch(
                "feat-clouds",
                "Облака",
                "WebDAV, Nextcloud, Immich, Cloudreve и SFTP как обычные папки.",
                |g| &mut g.ui.feat_clouds,
                cx,
            ))
            .child(self.switch(
                "feat-ftp",
                "FTP (небезопасно)",
                "Пароль и файлы по обычному FTP идут по сети открыто. Включайте для старых серверов в своей сети.",
                |g| &mut g.ui.feat_ftp,
                cx,
            ))
            .child(self.switch(
                "feat-timeline",
                "Фото из Immich открывать лентой по дням",
                "Выключено — альбомы и библиотека открываются списком или сеткой.",
                |g| &mut g.ui.feat_timeline,
                cx,
            ))
            .child(self.switch(
                "feat-localsend",
                "LocalSend",
                "Обмен файлами с телефоном и компьютерами в одной сети. Пока включено, FolderFox принимает подключения.",
                |g| &mut g.ui.feat_localsend,
                cx,
            ));

        let toolbar_body = self.render_toolbar_body(&general, cx);
        v_flex()
            .gap_4()
            .child(self.settings_card("Пресеты интерфейса", presets_body, cx))
            .child(self.settings_card("Панели и элементы окна", panels_body, cx))
            .child(self.settings_card("Вид списка и плитки", view_body, cx))
            .child(self.settings_card("Стартовая страница (Главная)", home_body, cx))
            .child(self.settings_card("Панель инструментов", toolbar_body, cx))
            .child(self.settings_card("Сверхширокие окна", wide_body, cx))
            .child(self.settings_card("Инструменты", tools_body, cx))
            .child(self.settings_card("Места и сеть", places_body, cx))
            .child(self.related(
                &[
                    (Page::Menu, "какие команды видны по правой кнопке"),
                    (Page::Developer, "Git, терминал, редактор"),
                    (Page::Keys, "клавиши для скрытых кнопок"),
                ],
                cx,
            ))
    }

    pub(super) fn render_menu_section(&mut self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;
        let which = cfg!(windows).then(|| {
            let options = [(true, "Меню FolderFox"), (false, "Системное Windows")]
                .into_iter()
                .map(|(own, label)| {
                    let next = General { own_context_menu: own, ..general.clone() };
                    (tr(label).into(), general.own_context_menu == own, next)
                })
                .collect();
            let body = v_flex().child(self.choice(
                "ctx-menu",
                "Меню по правой кнопке",
                "Меню FolderFox открывается сразу. Системное — с пунктами других программ; при нём всё ниже не действует. Shift+правая кнопка всегда открывает системное.",
                options,
                cx,
            ));
            self.settings_card("Какое меню показывать", body, cx)
        });

        let col_w = crate::ui::s(68.);
        let border = cx.theme().border;
        let primary = cx.theme().primary;
        let table_head = h_flex()
            .pb_1()
            .mb_1()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(div().flex_1().min_w_0())
            .child(
                h_flex()
                    .flex_shrink_0()
                    .child(div().w(col_w).text_center().child(tr("В меню")))
                    .child(div().w(col_w).text_center().child(tr("В «Ещё»")))
                    .child(div().w(col_w).text_center().child(tr("Скрыть"))),
            );
        let mut rows = v_flex().child(table_head);
        let own = menu::ROWS.iter().filter(|r| !r.3 || cfg!(windows)).map(|r| (SharedString::from(r.0), r.1, None));
        let plugins = crate::plugins_ui::menu_actions(&general);
        let plugins = plugins.into_iter().map(|a| (SharedString::from(a.row()), "Плагины", Some(a.label)));
        for (id, label, shown) in own.chain(plugins) {
            let now = menu::place(&general, &id);
            let mut radios = h_flex().flex_shrink_0().items_center();
            for (i, to) in Place::ALL.into_iter().enumerate() {
                let checked = now == to;
                let id = id.clone();
                let tip = match to {
                    Place::Menu => tr("В меню"),
                    Place::More => tr("В «Ещё»"),
                    Place::Hidden => tr("Скрыть"),
                };
                radios = radios.child(
                    div()
                        .id((id.clone(), i))
                        .w(col_w)
                        .h(crate::ui::s(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .rounded_sm()
                        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
                        .child(
                            div()
                                .size(crate::ui::s(14.))
                                .rounded_full()
                                .border_1()
                                .border_color(if checked { primary } else { border })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(checked, |d| {
                                    d.child(div().size(crate::ui::s(6.)).rounded_full().bg(primary))
                                }),
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let mut g = General::get(cx);
                            menu::set_place(&mut g, &id, to);
                            set_general(g, cx);
                        })),
                );
            }
            let name = div().flex_1().min_w_0().text_sm().when(now == Place::Hidden, |d| d.text_color(muted));
            let row = h_flex()
                .py_0p5()
                .gap_3()
                .items_center()
                .child(name.child(shown.unwrap_or_else(|| tr(label).into())))
                .child(radios)
                .into_any_element();
            rows = rows.child(self.found_or_here(label, None, row));
        }
        let changed = !general.menu_rows.is_empty()
            || menu::ROWS.iter().any(|r| menu::place(&general, r.0) != menu::default_place(r.0));
        let rows_body = v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(tr(
                "Редкие команды можно убрать в подменю «Ещё» в конце меню или скрыть совсем. Пункт виден, только когда подходит к выделенному и его модуль включён.",
            )))
            .child(rows)
            .when(changed, |d| {
                d.child(h_flex().child(Button::new("menu-reset").small().label(tr("Вернуть как было")).on_click(
                    cx.listener(|_, _, _, cx| {
                        let mut g = General::get(cx);
                        for row in menu::ROWS {
                            menu::set_place(&mut g, row.0, menu::default_place(row.0));
                        }
                        g.menu_rows.clear();
                        set_general(g, cx);
                    }),
                )))
            });
        let with_body = v_flex().child(self.switch(
            "feat-open-with",
            "Программы для типа файла в «Открыть с помощью»",
            "Выключено — остаются найденные редакторы и выбор программы.",
            |g| &mut g.ui.feat_open_with,
            cx,
        ))
        .child(self.switch(
            "menu-ahead",
            "Готовить меню заранее",
            "Программы для типа файла и их значки узнаются, пока указатель стоит на файле, и меню открывается сразу.",
            |g| &mut g.menu_ahead,
            cx,
        ));
        let (enabled_actions, total_actions) = crate::custom_actions_ui::action_counts();
        let actions_note = if total_actions == 0 {
            tr("Пока нет пользовательских действий").to_string()
        } else {
            trf("Включено действий: {} из {}", &[&enabled_actions, &total_actions])
        };
        let actions_body = v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(tr(
                "Свои команды для выбранных файлов и папок: появляются в контекстном меню, подставляют путь, папку или имя и могут ограничиваться расширениями.",
            )))
            .child(div().text_xs().text_color(muted).child(actions_note))
            .child(
                h_flex().gap_2().child(
                    Button::new("menu-custom-actions")
                        .small()
                        .label(tr("Открыть пользовательские действия…"))
                        .on_click(cx.listener(|_, _, window, cx| {
                            crate::custom_actions_ui::open(None, window, cx);
                        })),
                ),
            );
        v_flex()
            .gap_4()
            .children(which)
            .child(self.settings_card("Команды меню", rows_body, cx))
            .child(self.settings_card("Пользовательские действия", actions_body, cx))
            .child(self.settings_card("Открыть с помощью", with_body, cx))
            .child(self.related(
                &[
                    (Page::Developer, "редактор для пункта «Открыть в редакторе»"),
                    (Page::Layout, "модули, которые добавляют пункты"),
                    (Page::System, "FolderFox в меню Проводника"),
                ],
                cx,
            ))
    }

    pub(super) fn render_archives_section(&mut self, cx: &mut Context<Self>) -> Div {
        use crate::fs::archive::Level;
        let general = General::get(cx);
        let formats = crate::archive_dialog::formats()
            .into_iter()
            .map(|ext| {
                let mut next = general.clone();
                next.archives.format = ext.into();
                (ext.trim_start_matches('.').to_string().into(), general.archives.format == ext, next)
            })
            .collect();
        let levels = Level::ALL
            .into_iter()
            .map(|level| {
                let mut next = general.clone();
                next.archives.level = level;
                (tr(level.label()).into(), general.archives.level == level, next)
            })
            .collect();
        let pack_body = v_flex()
            .child(self.choice(
                "arc-format",
                "Формат нового архива",
                "Предлагается в окне «Создать архив»; там же запоминается последний выбор.",
                formats,
                cx,
            ))
            .child(self.choice(
                "arc-level",
                "Сжатие",
                "Сильное сжатие медленнее. Фото, видео и музыка почти не сжимаются.",
                levels,
                cx,
            ));
        let unpack_body = v_flex()
            .child(self.switch(
                "arc-tidy",
                "Складывать россыпь файлов в папку",
                "«Распаковать сюда» создаёт папку, если в архиве на верхнем уровне больше одного объекта.",
                |g| &mut g.archives.tidy,
                cx,
            ))
            .child(self.switch(
                "arc-open",
                "Открывать распакованную папку",
                "После распаковки вкладка переходит в новую папку.",
                |g| &mut g.archives.open_after,
                cx,
            ))
            .child(self.switch(
                "arc-trash",
                "Убирать архив в корзину после распаковки",
                "Только если всё распаковалось без ошибок.",
                |g| &mut g.archives.trash_after,
                cx,
            ));
        let convert_body = self.render_convert_body(cx);
        v_flex()
            .gap_4()
            .child(self.settings_card("Создание архивов", pack_body, cx))
            .child(self.settings_card("Распаковка", unpack_body, cx))
            .child(self.settings_card("Конвертация", convert_body, cx))
            .child(self.related(
                &[
                    (Page::Menu, "пункты «Распаковать», «Создать архив», «Конвертировать»"),
                    (Page::Preview, "просмотр архивов без распаковки"),
                ],
                cx,
            ))
    }

    pub(super) fn render_plugins_section(&mut self, cx: &mut Context<Self>) -> Div {
        let body = v_flex().child(self.switch(
            "plugins-on",
            "Использовать плагины",
            "Плагины — отдельные программы с дополнительными возможностями. Они ставятся только по вашему нажатию, запускаются, когда нужны, и удаляются целиком. Ставятся только плагины с подписью FolderFox, и подпись проверяется перед каждым запуском.",
            |g| &mut g.plugins.on,
            cx,
        )).child(self.switch(
            "plugins-auto-update",
            "Обновлять плагины сами",
            "Плагины выходят чаще, чем FolderFox. Раз в день FolderFox смотрит, есть ли их новые версии, и ставит, когда плагин ничем не занят. Подпись проверяется у каждой версии.",
            |g| &mut g.plugins.auto_update,
            cx,
        ));
        let out = v_flex().gap_4().child(self.settings_card("Плагины", body, cx));
        if self.found.borrow().is_some() {
            return out;
        }
        let page = self.plugins_page.get_or_insert_with(|| cx.new(|_| crate::plugins_ui::Page::new())).clone();
        out.child(page).child(self.related(
            &[(Page::Menu, "место пунктов плагинов в меню"), (Page::Programs, "программы, которые скачивает загрузчик")],
            cx,
        ))
    }

    pub(super) fn render_programs_section(&mut self, cx: &mut Context<Self>) -> Div {
        // The search shows a link to the page instead of its rows.
        if self.found.borrow().is_some() {
            let row = h_flex()
                .id("found-programs")
                .text_sm()
                .cursor_pointer()
                .text_color(cx.theme().link)
                .child(tr("Скачать ffmpeg, mpv, fzf"))
                .on_click(cx.listener(|this, _, _, cx| this.open_page(Page::Programs, cx)))
                .into_any_element();
            return v_flex().child(self.found_or_here("Скачать ffmpeg, mpv, fzf", Some("внешние программы"), row));
        }
        let page =
            self.programs_page.get_or_insert_with(|| cx.new(crate::programs_ui::Page::new)).clone();
        v_flex().gap_4().child(page).child(self.related(
            &[
                (Page::Preview, "видеоплеер"),
                (Page::Archives, "конвертация через ffmpeg"),
                (Page::Plugins, "загрузчик"),
            ],
            cx,
        ))
    }

    /// Buttons for the programs found, the first one for "none".
    fn tool_buttons(
        &self,
        id: &'static str,
        none: &'static str,
        tools: Vec<crate::devtools::Tool>,
        current: &str,
        set: fn(&mut Self, String, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Div {
        let none = crate::devtools::Tool { name: tr(none).into(), command: String::new() };
        let mut row = h_flex().gap_1().flex_wrap();
        for (i, tool) in std::iter::once(none).chain(tools).enumerate() {
            let (on, command) = (current.trim() == tool.command, tool.command);
            row = row.child(
                Button::new((id, i))
                    .small()
                    .label(tool.name)
                    .selected(on)
                    .on_click(cx.listener(move |this, _, window, cx| set(this, command.clone(), window, cx))),
            );
        }
        row
    }

    pub(super) fn render_developer_section(&mut self, cx: &mut Context<Self>) -> Div {
        let general = General::get(cx);
        let muted = cx.theme().muted_foreground;
        let (editors, terminals) = self.dev_tools.clone().unwrap_or_default();

        let set_editor = |this: &mut Self, command: String, window: &mut Window, cx: &mut Context<Self>| {
            this.editor_input.update(cx, |i, cx| i.set_value(command.clone(), window, cx));
            set_general(General { editor: command, ..General::get(cx) }, cx);
        };
        let editor_body = v_flex()
            .gap_2()
            .child(self.tool_buttons("editor-pick", "Нет", editors, &general.editor, set_editor, cx))
            .child(Input::new(&self.editor_input).small())
            .child(div().text_xs().text_color(muted).child(tr(
                "Добавляет в контекстное меню файлов и папок пункт «Открыть в …». {path} заменяется выделенными файлами, без него они добавляются в конец.",
            )));

        let set_terminal = |this: &mut Self, command: String, window: &mut Window, cx: &mut Context<Self>| {
            let shown = if command.starts_with("preset:") { String::new() } else { command.clone() };
            this.terminal_input.update(cx, |i, cx| i.set_value(shown, window, cx));
            // After the field's own change, which would clear a preset.
            cx.defer(move |cx| set_general(General { terminal: command, ..General::get(cx) }, cx));
        };
        let terminal_body = v_flex()
            .gap_2()
            .child(self.switch(
                "feat-terminal",
                "Терминал",
                "Кнопка и пункт меню «Терминал здесь».",
                |g| &mut g.ui.feat_terminal,
                cx,
            ))
            .child(self.tool_buttons("terminal-pick", "Автоматически", terminals, &general.terminal, set_terminal, cx))
            .child(Input::new(&self.terminal_input).small())
            .child(div().text_xs().text_color(muted).child(tr(
                "Команда запуска; {dir} заменяется папкой, без {dir} папка добавляется в конец.",
            )));

        let git_body = v_flex()
            .child(self.switch(
                "feat-git",
                "Git-репозиторий",
                "Состояние файлов в списке, панель с изменениями, коммитами и ветками.",
                |g| &mut g.ui.feat_git,
                cx,
            ))
            .child(self.switch(
                "feat-git-ask",
                "Спрашивать пароль для приватных репозиториев",
                "Имя, пароль или токен, пароль ключа SSH и доверие новому серверу. FolderFox ответы не сохраняет.",
                |g| &mut g.ui.feat_git_ask,
                cx,
            ))
            .child(self.switch(
                "ui-status-git",
                "Индикатор ветки Git в строке состояния",
                "Нажатие открывает панель Git.",
                |g| &mut g.ui.show_status_git,
                cx,
            ));
        let debug_body = v_flex().child(self.switch(
            "show-perf",
            "Показывать панель производительности (FPS, кадр, ОЗУ)",
            "В строке состояния; пригодится, если что-то тормозит.",
            |g| &mut g.show_perf,
            cx,
        ));
        v_flex()
            .gap_4()
            .child(self.settings_card("Редактор кода", editor_body, cx))
            .child(self.settings_card("Терминал", terminal_body, cx))
            .child(self.settings_card("Git", git_body, cx))
            .child(self.settings_card("Отладка", debug_body, cx))
            .child(self.related(
                &[(Page::Menu, "место пунктов в меню"), (Page::About, "отчёт о проблеме"), (Page::Programs, "скачать ffmpeg, mpv и другие")],
                cx,
            ))
    }
}

fn toolbar_item_anchored(item: &folderfox_core::toolbar::ToolbarItem) -> bool {
    use folderfox_core::toolbar::ToolbarItem;
    matches!(item, ToolbarItem::NavButtons | ToolbarItem::AddressBar | ToolbarItem::SearchBox)
}

fn toolbar_item_label(item: &folderfox_core::toolbar::ToolbarItem) -> SharedString {
    use folderfox_core::toolbar::ToolbarItem;
    match item {
        ToolbarItem::NavButtons => tr("Навигация").into(),
        ToolbarItem::AddressBar => tr("Адресная строка").into(),
        ToolbarItem::SearchBox => tr("Поиск").into(),
        ToolbarItem::NewFolder => tr("Новая папка").into(),
        ToolbarItem::DualPane => tr("Две панели").into(),
        ToolbarItem::Preview => tr("Предпросмотр").into(),
        ToolbarItem::DiskUsage => tr("Анализ диска").into(),
        ToolbarItem::Shelf => tr("Полка").into(),
        ToolbarItem::Duplicates => tr("Поиск дубликатов").into(),
        ToolbarItem::Terminal => tr("Терминал").into(),
        ToolbarItem::OpenEditor => tr("Открыть в редакторе").into(),
        ToolbarItem::LocalSend => tr("LocalSend (LAN)").into(),
        ToolbarItem::Settings => tr("Настройки").into(),
        ToolbarItem::Separator => tr("Разделитель").into(),
        ToolbarItem::Custom(btn) => {
            if btn.label.trim().is_empty() {
                tr("Своя кнопка").into()
            } else {
                SharedString::from(btn.label.clone())
            }
        }
    }
}

fn next_custom_button_id(layout: &folderfox_core::toolbar::ToolbarLayout) -> String {
    use folderfox_core::toolbar::ToolbarItem;
    let mut n = 1;
    loop {
        let id = format!("custom-{n}");
        let taken = layout.items.iter().any(|item| matches!(item, ToolbarItem::Custom(btn) if btn.id == id));
        if !taken {
            return id;
        }
        n += 1;
    }
}

struct CustomButtonForm {
    label: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl CustomButtonForm {
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use folderfox_core::toolbar::{CustomButton, ToolbarItem};

        let label = self.label.read(cx).value().trim().to_string();
        if label.is_empty() {
            gpui_kit::component::WindowExt::push_notification(window, tr("Укажите название кнопки"), cx);
            return;
        }
        let command = self.command.read(cx).value().trim().to_string();
        if command.is_empty() {
            gpui_kit::component::WindowExt::push_notification(window, tr("Укажите команду"), cx);
            return;
        }
        let args_text = self.args.read(cx).value().trim().to_string();
        let args = if args_text.is_empty() {
            Vec::new()
        } else {
            match crate::custom_actions_ui::split_command_line(&args_text) {
                Ok(args) => args,
                Err(e) => {
                    gpui_kit::component::WindowExt::push_notification(window, e, cx);
                    return;
                }
            }
        };
        let mut g = General::get(cx);
        let id = next_custom_button_id(&g.ui.toolbar);
        g.ui.toolbar.items.push(ToolbarItem::Custom(CustomButton {
            id,
            label,
            icon: "terminal".into(),
            command,
            args,
        }));
        set_general(g, cx);
        gpui_kit::component::WindowExt::close_dialog(window, cx);
    }
}

impl Render for CustomButtonForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(tr("Название кнопки")))
                    .child(Input::new(&self.label).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(tr("Команда (напр. ffmpeg)")))
                    .child(Input::new(&self.command).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(tr("Аргументы (необязательно)")))
                    .child(Input::new(&self.args).small()),
            )
            .child(div().text_xs().text_color(muted).child(tr(
                "Аргументы разделяются пробелами; {folder} — текущая папка, {file} — первый выбранный файл, {files} — все выбранные файлы, {name} — имя первого.",
            )))
    }
}

fn open_custom_button_form(window: &mut Window, cx: &mut App) {
    use crate::ui::CenteredDialog as _;
    use gpui_kit::component::WindowExt as _;

    let form = cx.new(|cx| {
        let label = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название кнопки")));
        let command = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Команда (напр. ffmpeg)")));
        let args = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Аргументы (необязательно)")));
        let mut subs = Vec::new();
        for input in [&label, &command, &args] {
            subs.push(cx.subscribe_in(input, window, |this: &mut CustomButtonForm, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.commit(window, cx);
                }
            }));
        }
        CustomButtonForm { label, command, args, _subs: subs }
    });
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false) {
            form.read(cx).label.focus_handle(cx).focus(window, cx);
        }
        let ok = form.clone();
        dialog.title(tr("Своя кнопка панели инструментов")).w(crate::ui::s(480.)).child(form.clone()).footer(
            h_flex()
                .w_full()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("tb-custom-cancel")
                        .small()
                        .label(tr("Отмена"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("tb-custom-add")
                        .small()
                        .primary()
                        .label(tr("Добавить"))
                        .on_click(move |_, window, cx| ok.update(cx, |f, cx| f.commit(window, cx))),
                ),
        )
    });
}

/// What a set of panels and modules turns on and hides compared to `now`,
/// as names a person knows.
/// `now` with the switches a preset governs taken from `set`; every other
/// field keeps the user's value.
fn apply_preset(now: &UiConfig, set: &UiConfig) -> UiConfig {
    let (Ok(serde_json::Value::Object(mut a)), Ok(serde_json::Value::Object(b))) =
        (serde_json::to_value(now), serde_json::to_value(set))
    else {
        return now.clone();
    };
    for (key, _) in PRESET_NAMES {
        if let Some(v) = b.get(*key) {
            a.insert((*key).to_string(), v.clone());
        }
    }
    serde_json::from_value(serde_json::Value::Object(a)).unwrap_or_else(|_| now.clone())
}

fn ui_changes(now: &UiConfig, next: &UiConfig) -> (Vec<&'static str>, Vec<&'static str>) {
    let (Ok(serde_json::Value::Object(a)), Ok(serde_json::Value::Object(b))) =
        (serde_json::to_value(now), serde_json::to_value(next))
    else {
        return (Vec::new(), Vec::new());
    };
    let (mut on, mut off) = (Vec::new(), Vec::new());
    for (key, name) in PRESET_NAMES {
        match (a.get(*key).and_then(|v| v.as_bool()), b.get(*key).and_then(|v| v.as_bool())) {
            (Some(false), Some(true)) => on.push(*name),
            (Some(true), Some(false)) => off.push(*name),
            _ => {}
        }
    }
    (on, off)
}

/// The switches a module set governs, with their names in the preview.
const PRESET_NAMES: &[(&str, &str)] = &[
    ("show_sidebar", "боковая панель"),
    ("show_sidebar_tools", "инструменты внизу боковой панели"),
    ("command_bar", "панель команд"),
    ("ops_button", "кнопка файловых операций"),
    ("show_status_bar", "строка состояния"),
    ("show_status_git", "Git в строке состояния"),
    ("show_downloads", "загрузки"),
    ("hover_cards", "карточки при наведении"),
    ("feat_git", "Git"),
    ("feat_disk_usage", "анализ диска"),
    ("feat_shelf", "полка"),
    ("feat_tags", "метки"),
    ("feat_organizer", "сортировщик"),
    ("feat_clouds", "облака"),
    ("feat_localsend", "LocalSend"),
    ("feat_ftp", "FTP"),
    ("feat_dupes", "поиск дубликатов"),
    ("feat_speedtest", "тест скорости"),
    ("feat_terminal", "терминал"),
    ("feat_propcols", "колонки свойств"),
    ("feat_recycle", "корзина в боковой панели"),
    ("feat_quicklook", "быстрый просмотр"),
    ("feat_wsl", "WSL"),
    ("feat_convert", "конвертация"),
    ("feat_new_file", "новые файлы по шаблону"),
    ("feat_open_location", "открыть расположение"),
    ("feat_open_with", "открыть с помощью"),
    ("feat_timeline", "лента по датам"),
    ("feat_run_as_admin", "запуск от администратора"),
    ("feat_pin_start", "закрепить в Пуске"),
];

#[cfg(test)]
mod preset_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn preset_changes_name_what_moves() {
        let (on, off) = ui_changes(&UiConfig::minimal(), &UiConfig::all());
        assert!(off.is_empty() && !on.is_empty());
        let (on, off) = ui_changes(&UiConfig::all(), &UiConfig::minimal());
        assert!(on.is_empty() && !off.is_empty());
        assert_eq!(ui_changes(&UiConfig::standard(), &UiConfig::standard()), (Vec::new(), Vec::new()));
    }
}

#[cfg(test)]
mod review_803187e {
    use super::*;
    use core::prelude::v1::test;

    /// A preset governs module switches only: the user's own choices
    /// elsewhere survive Apply, and the preview lists exactly what Apply does.
    #[test]
    fn preset_keeps_user_preferences() {
        let mut custom = UiConfig::all();
        custom.disk_rings = true;
        custom.download_notes = false;
        let applied = apply_preset(&custom, &UiConfig::all());
        assert!(applied.disk_rings && !applied.download_notes);
        assert_eq!(ui_changes(&custom, &applied), (Vec::new(), Vec::new()));
        let minimal = apply_preset(&custom, &UiConfig::minimal());
        assert!(minimal.disk_rings && !minimal.download_notes);
        let (_, off) = ui_changes(&custom, &minimal);
        assert!(!off.is_empty());
    }
}
