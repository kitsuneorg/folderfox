//! Settings -> "Программы": the optional programs FolderFox uses, what is
//! missing, and how to get it: a checked download (`deps`), a package of the
//! distribution or the site of the program.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::about::Tool;
use crate::deps::{self, Dep};
use crate::i18n::{tr, trf};
use crate::settings::General;

pub struct Page {
    tools: Option<Vec<Tool>>,
    /// Programs being downloaded or removed.
    busy: Vec<&'static str>,
    note: Option<(bool, SharedString)>,
}

impl Page {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let page = Self { tools: None, busy: Vec::new(), note: None };
        page.look(cx);
        page
    }

    /// Looks the programs up again, off the UI thread.
    pub fn look(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let tools = cx
                .background_spawn(async {
                    deps::warm();
                    crate::about::detect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.tools = Some(tools);
                cx.notify();
            });
        })
        .detach();
    }

    fn work(
        &mut self,
        id: &'static str,
        done: SharedString,
        job: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.contains(&id) {
            return;
        }
        self.busy.push(id);
        self.note = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { job() }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy.retain(|b| *b != id);
                this.note = Some(match result {
                    Ok(()) => (true, done),
                    Err(e) => (false, crate::i18n::say(&e).to_string().into()),
                });
                this.look(cx);
                cx.refresh_windows();
            });
        })
        .detach();
        cx.notify();
    }

    fn get(&mut self, dep: &'static Dep, cx: &mut Context<Self>) {
        let mirror = General::get(cx).update_mirror;
        let done = trf("{} скачан и готов к работе", &[&dep.name]).into();
        self.work(dep.id, done, move || deps::install(dep, &mirror), cx);
    }

    fn missing(&self) -> impl Iterator<Item = &'static Dep> + '_ {
        let tools = self.tools.iter().flatten();
        tools.filter(|t| !t.found).filter_map(|t| t.dep).filter(|d| !self.busy.contains(&d.id))
    }

    fn row(&self, tool: &Tool, cx: &mut Context<Self>) -> Div {
        let (muted, good) = (cx.theme().muted_foreground, cx.theme().success);
        let busy = tool.dep.is_some_and(|d| self.busy.contains(&d.id));
        let ours = tool.dep.and_then(|d| Some((d, tool.ours.clone()?)));
        let state = match (&ours, tool.found) {
            _ if busy => tr("скачивается…").to_string(),
            (Some((_, version)), _) => trf("скачан, {}", &[version]),
            (None, true) => tr("найдено").to_string(),
            (None, false) => tr("не найдено").to_string(),
        };
        let mut buttons = h_flex().gap_1().flex_shrink_0();
        let name = |what: &str| SharedString::from(format!("program-{what}-{}", tool.name));
        match (tool.dep, &ours) {
            (Some(dep), Some((_, version))) => {
                if version != dep.version {
                    buttons = buttons.child(
                        Button::new(name("update"))
                            .xsmall()
                            .label(tr("Обновить"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.get(dep, cx))),
                    );
                }
                let remove = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                    this.work(dep.id, trf("{} удалён", &[&dep.name]).into(), move || deps::remove(dep), cx)
                });
                buttons = buttons.child(
                    Button::new(name("remove")).xsmall().ghost().label(tr("Удалить")).disabled(busy).on_click(remove),
                );
            }
            (Some(dep), None) if !tool.found => {
                let size = crate::fs::format_size(dep.size);
                buttons = buttons.child(
                    Button::new(name("get"))
                        .xsmall()
                        .label(trf("Скачать, {}", &[&size]))
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.get(dep, cx))),
                );
            }
            _ => {}
        }
        if let Some(site) = tool.site.filter(|_| !tool.found) {
            buttons = buttons.child(Button::new(name("site")).xsmall().ghost().label(tr("Открыть сайт")).on_click(
                move |_, _, _| {
                    let _ = crate::ops::open(std::path::Path::new(site));
                },
            ));
        }
        h_flex()
            .gap_3()
            .py_1()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tool.name))
                    .child(div().text_xs().text_color(muted).child(tr(tool.purpose))),
            )
            .child(div().text_xs().text_color(if tool.found { good } else { muted }).child(state))
            .child(buttons)
    }
}

fn card(title: &'static str, cx: &App) -> Div {
    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded_lg()
        .bg(crate::glass::panel(cx))
        .border_1()
        .border_color(cx.theme().border)
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr(title)))
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let small = |text: SharedString| div().text_xs().text_color(muted).child(text);
        let mut list = card("Внешние программы", cx)
            .child(small(tr("Необязательны: без них отключается только то, для чего они нужны.").into()));
        let Some(tools) = self.tools.take() else {
            return v_flex().child(list.child(small(tr("Загрузка…").into())));
        };
        list = list.child(v_flex().children(tools.iter().map(|t| self.row(t, cx)).collect::<Vec<_>>()));
        // Those without a download here: packages of the distribution.
        let absent: Vec<&str> = tools.iter().filter(|t| !t.found && t.dep.is_none()).map(|t| t.name).collect();
        let command = (!cfg!(windows)).then(|| deps::packages(&absent)).flatten();
        self.tools = Some(tools);
        let missing: Vec<&'static Dep> = self.missing().collect();
        if missing.len() > 1 {
            let size = crate::fs::format_size(missing.iter().map(|d| d.size).sum());
            list = list.child(h_flex().child(
                Button::new("programs-all").small().primary().label(trf("Скачать всё недостающее, {}", &[&size])).on_click(
                    cx.listener(|this, _, _, cx| {
                        for dep in this.missing().collect::<Vec<_>>() {
                            this.get(dep, cx);
                        }
                    }),
                ),
            ));
        }
        list = list.children(
            self.note
                .clone()
                .map(|(good, text)| div().text_sm().text_color(if good { muted } else { danger }).child(text)),
        );
        list = list.child(small(tr("Скачиваются официальные сборки с GitHub в папку FolderFox, без прав администратора. Версия и контрольная сумма каждой записаны в самой программе: подменённый файл не установится. Ход виден в списке операций.").into()));
        let mut out = v_flex().gap_4().child(list);
        if let Some(command) = command {
            let copy = command.clone();
            out = out.child(
                card("Пакеты системы", cx)
                    .child(small(tr("Остальное ставится из пакетов вашей системы. Выполните в терминале:").into()))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().min_w_0().text_sm().font_family(cx.theme().mono_font_family.clone()).child(command))
                            .child(Button::new("programs-copy").small().label(tr("Копировать")).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            })),
                    ),
            );
        }
        // What plugins fetch for themselves.
        let g = General::get(cx);
        let tools = crate::plugins_ui::actions(&g, folderfox_plugin::Place::Settings, &[]);
        out.when_some(tools.into_iter().find(|a| a.plugin == "downloader" && a.action.id == "update"), |out, action| {
            out.child(
                card("Программы загрузчика", cx)
                    .child(small(tr("yt-dlp, gallery-dl и Deno плагин «Загрузчик» скачивает сам, когда они впервые нужны. Новые версии первых двух он ищет раз в два дня. Можно сделать это сейчас.").into()))
                    .child(h_flex().child(Button::new("programs-plugin").small().label(action.label.clone()).on_click(
                        move |_, window, cx| crate::plugins_ui::run(action.clone(), None, Vec::new(), window, cx),
                    ))),
            )
        })
    }
}
