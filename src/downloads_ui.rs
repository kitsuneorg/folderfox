//! The "Загрузки" tab: every download of the plugins with its progress, speed
//! and buttons. A page like the disk analyzer: a path with a scheme of its own.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use folderfox_plugin::Phase;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::download_list::{self as list, Key, Row};
use crate::fs::format_size;
use crate::i18n::{tr, trf};
use crate::pane::{self, FilePane};
use crate::settings::General;

pub const URI: &str = "downloads:///";
/// Rows drawn at first and added by "Показать ещё".
const PAGE: usize = 60;

pub fn is_page(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.trim_end_matches('/') == "downloads:")
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Running,
    Done,
    Failed,
}

impl Filter {
    fn takes(self, phase: Phase) -> bool {
        match self {
            Filter::All => true,
            Filter::Running => !phase.is_over(),
            Filter::Done => phase == Phase::Done,
            Filter::Failed => matches!(phase, Phase::Failed | Phase::Cancelled),
        }
    }
}

/// The SHA-256 of a finished file.
enum Sum {
    Counting,
    Known(String),
    Failed(String),
}

pub struct DownloadsView {
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
    filter: Filter,
    most: usize,
    sums: HashMap<Key, Sum>,
    /// Finished files that are no longer there.
    missing: HashSet<Key>,
    /// Rows with expanded details panel.
    expanded: HashSet<Key>,
    /// Row whose source link was just copied (short visual confirmation).
    copied_link: Option<Key>,
    _copy_flash_task: Option<Task<()>>,
    /// The download that gets a new link, and the field for it.
    relink: Option<(Key, Entity<InputState>)>,
    _watch: Task<()>,
}

impl DownloadsView {
    pub fn new(pane: WeakEntity<FilePane>, focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let watch = cx.spawn(async move |this, cx| {
            let mut seen = list::revision();
            for turn in 0u64.. {
                // Off the UI thread: a file may be on a drive that does not answer.
                if turn % 8 == 0 {
                    let missing = cx.background_spawn(async { missing_files() }).await;
                    let set = this.update(cx, |this, cx| {
                        if this.missing != missing {
                            this.missing = missing;
                            cx.notify();
                        }
                    });
                    if set.is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(Duration::from_millis(400)).await;
                let now = list::revision();
                if std::mem::replace(&mut seen, now) != now && this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
                // Closed while nothing changes.
                if this.upgrade().is_none() {
                    break;
                }
            }
        });
        Self {
            pane,
            focus,
            filter: Filter::All,
            most: PAGE,
            sums: HashMap::new(),
            missing: HashSet::new(),
            expanded: HashSet::new(),
            copied_link: None,
            _copy_flash_task: None,
            relink: None,
            _watch: watch,
        }
    }

    fn copy_link(&mut self, key: Key, link: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(link));
        self.copied_link = Some(key.clone());
        self._copy_flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_link.as_ref() == Some(&key) {
                    this.copied_link = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn with_pane(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FilePane, &mut Window, &mut Context<FilePane>) + 'static,
    ) {
        // The pane calls this view back: after the current update.
        let pane = self.pane.clone();
        window.defer(cx, move |window, cx| {
            let _ = pane.update(cx, |p, cx| f(p, window, cx));
        });
    }

    fn open_file(&self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !file.exists() {
            window.push_notification(tr("Файла там больше нет"), cx);
        } else if file.is_dir() {
            self.with_pane(window, cx, move |p, window, cx| p.navigate(file, window, cx));
        } else {
            self.with_pane(window, cx, move |p, window, cx| p.open_with_system(file, window, cx));
        }
    }

    fn show(&self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        let dest = row.dest.clone();
        match row.file.as_ref().and_then(|f| Some((f.parent()?.to_path_buf(), f.file_name()?.to_string_lossy().into_owned()))) {
            Some((dir, name)) if dir.is_dir() => {
                self.with_pane(window, cx, move |p, window, cx| p.navigate_to_item(dir, name, window, cx))
            }
            _ if dest.is_dir() => self.with_pane(window, cx, move |p, window, cx| p.navigate(dest, window, cx)),
            _ => window.push_notification(tr("Папки больше нет"), cx),
        }
    }

    fn again(&mut self, key: Key, link: String, window: &mut Window, cx: &mut Context<Self>) {
        self.sums.remove(&key);
        cx.spawn_in(window, async move |_, cx| {
            let result = cx.background_spawn(async move { list::again(&key, &link) }).await;
            if let Err(e) = result {
                let _ = cx.update(|window, cx| window.push_notification(e, cx));
            }
        })
        .detach();
    }

    fn ask_link(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
        let copied = if is_web(copied.trim()) { copied.trim().to_string() } else { String::new() };
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Новая ссылка на тот же файл")).default_value(copied)
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        self.relink = Some((key, input));
        cx.notify();
    }

    fn take_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, input)) = &self.relink else { return };
        let link = input.read(cx).value().trim().to_string();
        if !is_web(&link) {
            window.push_notification(tr("Это не ссылка"), cx);
            return;
        }
        let key = key.clone();
        self.relink = None;
        self.again(key, link, window, cx);
        cx.notify();
    }

    fn count_sum(&mut self, key: Key, file: PathBuf, cx: &mut Context<Self>) {
        if matches!(self.sums.get(&key), Some(Sum::Counting)) {
            return;
        }
        self.sums.insert(key.clone(), Sum::Counting);
        cx.spawn(async move |this, cx| {
            let sum = cx.background_spawn(async move { crate::hash::sha256_file(&file, &AtomicBool::new(false)) }).await;
            let _ = this.update(cx, |this, cx| {
                let sum = match sum {
                    Ok(s) => Sum::Known(s.iter().map(|b| format!("{b:02x}")).collect()),
                    Err(e) => Sum::Failed(e),
                };
                this.sums.insert(key, sum);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_bar(&self, rows: &[Arc<Row>], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = |f: Filter| rows.iter().filter(|r| f.takes(r.phase)).count();
        let chip = |id: &'static str, label: &'static str, f: Filter, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .small()
                .selected(self.filter == f)
                .label(format!("{}  {}", tr(label), count(f)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    (this.filter, this.most) = (f, PAGE);
                    cx.notify();
                }))
        };
        let chips = [
            chip("dl-all", "Все загрузки", Filter::All, cx),
            chip("dl-running", "Идут", Filter::Running, cx),
            chip("dl-done", "Готовые", Filter::Done, cx),
            chip("dl-failed", "Неудачные", Filter::Failed, cx),
        ];
        let rate: u64 = rows.iter().map(|r| r.rate).sum();
        let jobs: Vec<_> = rows.iter().filter_map(|r| Some((r.phase, r.job.clone()?))).collect();
        // Those still going decide what the button does.
        let going = jobs.iter().any(|(p, _)| *p != Phase::Paused);
        let any = !jobs.is_empty();
        let add = link_action(cx);
        h_flex()
            .w_full()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(chips)
            .child(div().flex_1())
            .when(rate > 0, |d| {
                let muted = cx.theme().muted_foreground;
                d.child(div().px_2().text_sm().text_color(muted).child(trf("{}/с", &[&format_size(rate)])))
            })
            .when(any, |d| {
                let (icon, label) =
                    if going { (IconName::Pause, tr("Приостановить все")) } else { (IconName::Play, tr("Продолжить все")) };
                d.child(Button::new("dl-hold").ghost().small().icon(icon).tooltip(label).on_click(move |_, _, _| {
                    jobs.iter().for_each(|(_, j)| j.set_paused(going));
                }))
            })
            .when(count(Filter::All) > count(Filter::Running), |d| {
                d.child(
                    Button::new("dl-clear")
                        .ghost()
                        .small()
                        .label(tr("Убрать завершённые"))
                        .tooltip(tr("Файлы останутся на месте"))
                        .on_click(|_, _, _| list::clear()),
                )
            })
            .when_some(add, |d, offered| {
                d.child(
                    Button::new("dl-add")
                        .primary()
                        .small()
                        .icon(Lucide::Link)
                        .label(tr("Скачать по ссылке"))
                        .on_click(move |_, window, cx| {
                            crate::plugins_ui::run(offered.clone(), dirs::download_dir(), Vec::new(), window, cx)
                        }),
                )
            })
    }

    fn render_row(&self, row: &Arc<Row>, copied: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger, primary, success, border) =
            (theme.muted_foreground, theme.danger, theme.primary, theme.success, theme.border);
        let key = row.key();
        let eid = |what: &str| ElementId::Name(format!("dl-{what}-{}-{}", key.0, key.1).into());
        let (icon, color) = match row.phase {
            Phase::Done => (Icon::new(Lucide::CircleCheck), success),
            Phase::Failed => (Icon::new(Lucide::CircleAlert), danger),
            Phase::Cancelled => (Icon::new(IconName::Close), muted),
            Phase::Paused => (Icon::new(IconName::Pause), muted),
            Phase::Queued | Phase::Unknown => (Icon::new(Lucide::Clock), muted),
            Phase::Running => (Icon::new(Lucide::Download), primary),
        };
        let live = !row.phase.is_over();
        let gone = row.phase == Phase::Done && self.missing.contains(&key);
        let is_expanded = self.expanded.contains(&key);
        let link_copied = self.copied_link.as_ref() == Some(&key);
        let toggle_key = key.clone();
        let text = if row.phase == Phase::Failed { row.error.clone() } else { status(row, gone) };
        let relink = self.relink.as_ref().filter(|(k, _)| *k == key).map(|(_, i)| i.clone());
        let sum = self.sums.get(&key).map(|s| match s {
            Sum::Counting => (tr("Считаю SHA-256…").to_string(), muted),
            Sum::Failed(e) => (e.clone(), danger),
            Sum::Known(s) => {
                // Copied from the site: the answer the user wants.
                if copied == s {
                    (trf("SHA-256 совпадает с буфером обмена: {}", &[s]), success)
                } else if copied.len() == 64 && copied.bytes().all(|b| b.is_ascii_hexdigit()) {
                    (trf("SHA-256 НЕ совпадает с буфером обмена: {}", &[s]), danger)
                } else {
                    (format!("SHA-256: {s}"), muted)
                }
            }
        });
        v_flex()
            .id(eid("row"))
            .w_full()
            .gap_1()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(border.opacity(0.6))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .id(eid("toggle"))
                            .flex_1()
                            .min_w_0()
                            .gap_3()
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.expanded.remove(&toggle_key) {
                                    this.expanded.insert(toggle_key.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                Icon::new(if is_expanded { Lucide::ChevronDown } else { Lucide::ChevronRight })
                                    .size_3p5()
                                    .flex_shrink_0()
                                    .text_color(muted),
                            )
                            .child(icon.size_5().flex_shrink_0().text_color(color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(div().text_sm().truncate().child(row.title.clone()))
                                            .when(link_copied, |d| {
                                                d.child(
                                                    h_flex()
                                                        .gap_1()
                                                        .items_center()
                                                        .flex_shrink_0()
                                                        .text_xs()
                                                        .text_color(success)
                                                        .child(Icon::new(IconName::Check).size_3())
                                                        .child(tr("Скопировано")),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .text_color(if row.phase == Phase::Failed { danger } else { muted })
                                            .child(text),
                                    ),
                            ),
                    )
                    .when(row.phase == Phase::Running && row.speeds.iter().any(|s| *s > 0), |d| {
                        d.child(graph(&row.speeds, primary))
                    })
                    .child(self.render_buttons(row, gone, cx)),
            )
            .when(live, |d| d.child(progress(row, &key, primary, border)))
            .when(is_expanded, |d| d.child(self.render_details(row, gone, cx)))
            .when_some(sum, |d, (text, color)| d.child(div().text_xs().text_color(color).child(text)))
            .when_some(relink, |d, input| {
                d.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&input).small()))
                        .child(Button::new(eid("link-ok")).primary().small().label(tr("Продолжить")).on_click(
                            cx.listener(|this, _, window, cx| this.take_link(window, cx)),
                        ))
                        .child(Button::new(eid("link-no")).ghost().small().label(tr("Отмена")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.relink = None;
                                cx.notify();
                            },
                        ))),
                )
            })
            .into_any_element()
    }

    fn render_details(&self, row: &Arc<Row>, gone: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, fg, danger, primary, border) =
            (theme.muted_foreground, theme.foreground, theme.danger, theme.primary, theme.border);
        let surface = theme.secondary.opacity(0.45);
        let key = row.key();
        let phase_label = match row.phase {
            Phase::Running => tr("Загружается"),
            Phase::Paused => tr("На паузе"),
            Phase::Queued => tr("В очереди"),
            Phase::Done if gone => tr("файл удалён или перемещён"),
            Phase::Done => tr("Завершено"),
            Phase::Failed => tr("Ошибка"),
            Phase::Cancelled => tr("Отменено"),
            Phase::Unknown => tr("Неизвестно"),
        };
        let progress_line = match (row.done, row.total) {
            (0, 0) => String::new(),
            (done, 0) => format_size(done),
            (done, total) => {
                let pct = ((done as f64 / total as f64) * 100.).min(100.);
                format!("{} / {} ({pct:.1}%)", format_size(done), format_size(total))
            }
        };
        let speed_line = {
            let mut parts = Vec::new();
            if row.rate > 0 {
                parts.push(trf("{}/с", &[&format_size(row.rate)]));
            }
            if let Some(peak) = row.speeds.iter().copied().max().filter(|&p| p > 0) {
                parts.push(trf("пик {}/с", &[&format_size(peak)]));
            }
            if row.rate > 0 && row.total > row.done {
                let secs = (row.total - row.done) / row.rate;
                parts.push(trf("осталось {}", &[&format_eta(secs)]));
            }
            if row.links > 0 {
                parts.push(trf("соединений: {}", &[&row.links]));
            }
            parts.join(" · ")
        };
        let dest_path = row
            .file
            .as_ref()
            .filter(|f| !f.as_os_str().is_empty())
            .unwrap_or(&row.dest)
            .display()
            .to_string();
        let ended = if row.phase.is_over() && row.ended > 0 {
            crate::fs::format_time(Some(UNIX_EPOCH + Duration::from_secs(row.ended)))
        } else {
            String::new()
        };
        let chunks_info = (row.map.len() > 1).then(|| chunk_summary(&row.map));
        let field = |label: &'static str, value: String, value_color: Hsla| {
            h_flex()
                .w_full()
                .gap_3()
                .items_start()
                .child(div().w(crate::ui::s(108.)).flex_shrink_0().text_xs().text_color(muted).child(tr(label)))
                .child(div().flex_1().min_w_0().text_xs().text_color(value_color).child(value))
        };

        v_flex()
            .w_full()
            .mt_1()
            .px_3()
            .py_2()
            .gap_1p5()
            .rounded_md()
            .bg(surface)
            .border_1()
            .border_color(border.opacity(0.6))
            .child(field(
                "Статус",
                if row.note.is_empty() {
                    phase_label.to_string()
                } else {
                    format!("{phase_label} · {}", row.note)
                },
                if row.phase == Phase::Failed { danger } else { fg },
            ))
            .when(!row.error.is_empty(), |d| d.child(field("Ошибка", row.error.clone(), danger)))
            .when(!progress_line.is_empty(), |d| d.child(field("Прогресс", progress_line, fg)))
            .when(!speed_line.is_empty(), |d| d.child(field("Скорость", speed_line, fg)))
            .when_some(chunks_info, |d, (total_chunks, done_chunks)| {
                d.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(field("Чанки", trf("{} (готово {})", &[&total_chunks, &done_chunks]), fg))
                        .child(
                            h_flex()
                                .w_full()
                                .h(crate::ui::s(8.))
                                .gap_px()
                                .rounded_sm()
                                .overflow_hidden()
                                .children(row.map.iter().map(|p| {
                                    div()
                                        .flex_1()
                                        .h_full()
                                        .bg(border)
                                        .child(div().h_full().bg(primary).w(relative(f32::from(*p) / 100.)))
                                })),
                        ),
                )
            })
            .when(!row.link.is_empty(), |d| {
                let link = row.link.clone();
                let copy_key = key.clone();
                let copied = self.copied_link.as_ref() == Some(&key);
                let copy_id = ElementId::Name(format!("dl-copy-link-{}-{}", key.0, key.1).into());
                d.child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(div().w(crate::ui::s(108.)).flex_shrink_0().text_xs().text_color(muted).child(tr("Источник")))
                        .child(div().flex_1().min_w_0().text_xs().truncate().text_color(fg).child(row.link.clone()))
                        .child(
                            Button::new(copy_id)
                                .ghost()
                                .xsmall()
                                .icon(if copied { IconName::Check } else { IconName::Copy })
                                .tooltip(if copied { tr("Скопировано") } else { tr("Скопировать ссылку") })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy_link(copy_key.clone(), link.clone(), cx);
                                })),
                        ),
                )
            })
            .when(!dest_path.is_empty(), |d| d.child(field("Путь", dest_path, fg)))
            .when(!row.plugin.is_empty(), |d| {
                let meta = if ended.is_empty() { row.plugin.clone() } else { format!("{} · {ended}", row.plugin) };
                d.child(field("Плагин", meta, muted))
            })
            .into_any_element()
    }

    fn render_buttons(&self, row: &Arc<Row>, gone: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let key = row.key();
        let button = |what: &str, icon: Icon, hint: &'static str| {
            Button::new(ElementId::Name(format!("dl-{what}-{}-{}", key.0, key.1).into()))
                .ghost()
                .small()
                .icon(icon)
                .tooltip(tr(hint))
        };
        let mut out = h_flex().gap_0p5().flex_shrink_0();
        if let Some(job) = row.job.clone() {
            let paused = row.phase == Phase::Paused;
            let (hold, stop) = (job.clone(), job);
            let (icon, hint) = if paused { (IconName::Play, "Продолжить") } else { (IconName::Pause, "Приостановить") };
            out = out
                .child(button("hold", Icon::new(icon), hint).on_click(move |_, _, _| hold.set_paused(!paused)))
                .child(
                    button("stop", Icon::new(IconName::Close), "Отменить загрузку")
                        .on_click(move |_, _, _| stop.request_cancel()),
                );
        }
        let can = !row.again.is_empty();
        if row.phase.is_over() && row.phase != Phase::Done && can {
            let (k1, k2) = (key.clone(), key.clone());
            out = out
                .child(
                    button("again", Icon::new(Lucide::RefreshCw), "Попробовать ещё раз")
                        .on_click(cx.listener(move |this, _, window, cx| this.again(k1.clone(), String::new(), window, cx))),
                )
                .when(is_web(&row.link), |d| {
                    d.child(
                        button("relink", Icon::new(Lucide::Link), "Вставить новую ссылку и продолжить с того же места")
                            .on_click(cx.listener(move |this, _, window, cx| this.ask_link(k2.clone(), window, cx))),
                    )
                });
        }
        if let Some(file) = row.file.clone().filter(|_| row.phase == Phase::Done) {
            out = out.child(
                button("open", Icon::new(Lucide::ExternalLink), "Открыть")
                    .disabled(gone)
                    .on_click(cx.listener(move |this, _, window, cx| this.open_file(file.clone(), window, cx))),
            );
        }
        if row.streamable
            && row.phase == Phase::Running
            && let Some(file) = stream_video_path(row)
            && can_stream_video_download(&file, row.done, row.phase)
        {
            let open = file.clone();
            out = out.child(
                button("stream", Icon::new(Lucide::Play), "Смотреть")
                    .label(tr("Смотреть"))
                    .on_click(move |_, window, cx| crate::ops::open_reporting(open.clone(), window, cx)),
            );
        }
        let shown = row.clone();
        out = out.child(
            button("folder", Icon::new(Lucide::Folder), "Показать в папке")
                .on_click(cx.listener(move |this, _, window, cx| this.show(&shown, window, cx))),
        );
        let (view, row) = (cx.entity().downgrade(), row.clone());
        out.child(button("more", Icon::new(Lucide::Ellipsis), "Ещё").dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |mut menu, _, _| {
                if !row.link.is_empty() {
                    let (view, key, link) = (view.clone(), row.key(), row.link.clone());
                    menu = menu.item(PopupMenuItem::new(tr("Скопировать ссылку")).icon(Lucide::Copy).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| v.copy_link(key.clone(), link.clone(), cx));
                        },
                    ));
                }
                if let Some(file) = row.file.clone().filter(|f| row.phase == Phase::Done && f.is_file()) {
                    let (view, key) = (view.clone(), row.key());
                    menu = menu.item(PopupMenuItem::new(tr("Посчитать SHA-256")).icon(Lucide::ShieldCheck).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| v.count_sum(key.clone(), file.clone(), cx));
                        },
                    ));
                }
                if row.phase == Phase::Done && !row.again.is_empty() {
                    let (view, key) = (view.clone(), row.key());
                    menu = menu.item(PopupMenuItem::new(tr("Скачать ещё раз")).icon(Lucide::RefreshCw).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |v, cx| v.again(key.clone(), String::new(), window, cx));
                        },
                    ));
                }
                if row.phase.is_over() {
                    let key = row.key();
                    menu = menu.item(
                        PopupMenuItem::new(tr("Убрать из списка"))
                            .icon(IconName::Close)
                            .on_click(move |_, _, _| list::remove(&key)),
                    );
                }
                menu
            },
        ))
    }
}

/// Minimum downloaded bytes before an active video torrent can be played.
const STREAM_MIN_BYTES: u64 = 4 * 1024 * 1024;
/// Video containers that can be watched while downloading.
const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "webm", "mov", "avi", "m4v", "ts"];

fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTS.iter().any(|ext| e.eq_ignore_ascii_case(ext)))
}

/// Whether an active download can be watched right now: it is a local video,
/// still running, and at least 4 MiB are already on disk.
fn can_stream_video_download(path: &Path, done: u64, phase: Phase) -> bool {
    phase == Phase::Running
        && done >= STREAM_MIN_BYTES
        && is_video_path(path)
        && path.is_absolute()
        && !crate::fs::is_network(path)
        && crate::location::Location::parse(path).is_on_disk()
}

/// Returns the active downloadable video file reported by the downloader plugin.
/// Pure and zero-I/O: safe to call from `render()`.
fn stream_video_path(row: &Row) -> Option<PathBuf> {
    if row.phase != Phase::Running || !row.streamable {
        return None;
    }
    row.file.as_ref().filter(|f| is_video_path(f)).cloned()
}

fn is_web(text: &str) -> bool {
    let has = |p: &str| text.get(..p.len()).is_some_and(|t| t.eq_ignore_ascii_case(p));
    (has("http://") || has("https://")) && !text.contains(char::is_whitespace)
}

/// The action of a plugin that asks for links, when there is one.
fn link_action(cx: &App) -> Option<crate::plugins_ui::Offered> {
    let offered = crate::plugins_ui::actions(&General::get(cx), folderfox_plugin::Place::Background, &[]);
    offered.into_iter().find(|o| o.action.form.iter().any(|f| f.links))
}

/// Whether the tab has a button of its own: something downloads or has.
pub fn offered(cx: &App) -> bool {
    General::get(cx).ui.downloads_tab && (link_action(cx).is_some() || !list::is_empty())
}

fn missing_files() -> HashSet<Key> {
    let gone = |r: &Arc<Row>| r.phase == Phase::Done && r.file.as_ref().is_some_and(|f| !f.exists());
    list::all().iter().filter(|r| gone(r)).map(|r| r.key()).collect()
}

/// The line under the name.
fn status(row: &Row, gone: bool) -> String {
    let size = match (row.done, row.total) {
        (0, 0) => String::new(),
        (done, 0) => format_size(done),
        (_, total) if row.phase == Phase::Done => format_size(total),
        (done, total) => trf("{} из {}", &[&format_size(done), &format_size(total)]),
    };
    let percent = row.share().filter(|_| !row.phase.is_over()).map(|s| format!("{}%", (s * 100.) as u32));
    let links = if row.links > 1 { trf("соединений: {}", &[&row.links]) } else { String::new() };
    let state = match row.phase {
        Phase::Running if row.total == 0 => tr("Загрузка…"),
        Phase::Queued => tr("в очереди загрузок"),
        Phase::Paused => tr("пауза"),
        Phase::Cancelled => tr("отменено"),
        Phase::Done if gone => tr("файл удалён или перемещён"),
        _ => "",
    };
    let when = if row.phase.is_over() && row.ended > 0 {
        crate::fs::format_time(Some(UNIX_EPOCH + Duration::from_secs(row.ended)))
    } else {
        String::new()
    };
    let parts = [percent.unwrap_or_default(), size, row.note.clone(), links, state.to_string(), when];
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// The bar; with the parts of the file when they are known, or an activity
/// indicator while running with an unknown total size.
fn progress(row: &Row, key: &Key, color: Hsla, track: Hsla) -> impl IntoElement {
    let bar = h_flex().w_full().h(crate::ui::s(5.)).gap_px().rounded_full().overflow_hidden();
    if row.map.len() > 1 {
        bar.children(row.map.iter().map(|p| {
            div().flex_1().h_full().bg(track).child(div().h_full().bg(color).w(relative(f32::from(*p) / 100.)))
        }))
        .into_any_element()
    } else if row.phase == Phase::Running && row.total == 0 {
        let id = ElementId::Name(format!("dl-indet-{}-{}", key.0, key.1).into());
        bar.relative()
            .bg(track)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(relative(0.28))
                    .rounded_full()
                    .bg(color.opacity(0.85))
                    .with_animation(
                        id,
                        Animation::new(Duration::from_millis(1200)).repeat().with_easing(ease_in_out),
                        |d, t| {
                            // With reduced motion GPUI jumps straight to t = 1.0: show a calm static bar.
                            if t >= 1.0 {
                                d.left(relative(0.)).w(relative(0.32)).opacity(0.65)
                            } else {
                                d.left(relative(t * 1.28 - 0.28))
                            }
                        },
                    ),
            )
            .into_any_element()
    } else {
        bar.bg(track)
            .child(div().h_full().rounded_full().bg(color).w(relative(row.share().unwrap_or(0.))))
            .into_any_element()
    }
}

/// Speed of the last minute.
fn graph(speeds: &[u64], color: Hsla) -> impl IntoElement + use<> {
    let top = speeds.iter().copied().max().unwrap_or(0).max(1) as f32;
    h_flex()
        .flex_shrink_0()
        .w(crate::ui::s(120.))
        .h(crate::ui::s(26.))
        .items_end()
        .justify_end()
        .children(
            speeds
                .iter()
                .map(|s| div().w(crate::ui::s(2.)).h(relative((*s as f32 / top).max(0.04))).bg(color.opacity(0.55)))
                .collect::<Vec<_>>(),
        )
}

impl Render for DownloadsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = list::all();
        let muted = cx.theme().muted_foreground;
        // For the sums only: what the site shows is usually copied.
        let copied = if self.sums.values().any(|s| matches!(s, Sum::Known(_))) {
            cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default().trim().to_lowercase()
        } else {
            String::new()
        };
        let fitting: Vec<&Arc<Row>> = rows.iter().filter(|r| self.filter.takes(r.phase)).collect();
        let more = fitting.len().saturating_sub(self.most);
        let drawn: Vec<AnyElement> = fitting.iter().take(self.most).map(|r| self.render_row(r, &copied, cx)).collect();
        let body = if drawn.is_empty() {
            let no_plugin = rows.is_empty() && link_action(cx).is_none();
            let text = if !rows.is_empty() {
                tr("Здесь пусто")
            } else if !no_plugin {
                tr("Загрузок пока нет. Скачайте что-нибудь по ссылке или из браузера.")
            } else {
                tr("Загрузок пока нет. Установите загрузчик: Настройки → Плагины.")
            };
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(muted)
                .child(Icon::new(Lucide::Download).size_8())
                .child(div().text_sm().child(text))
                .when(no_plugin, |d| {
                    d.child(
                        Button::new("dl-open-plugins")
                            .small()
                            .icon(Lucide::Puzzle)
                            .label(tr("Плагины"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::workspace::OpenSettings), cx);
                            }),
                    )
                })
                .into_any_element()
        } else {
            v_flex()
                .id("dl-rows")
                .size_full()
                .overflow_y_scroll()
                .children(drawn)
                .when(more > 0, |d| {
                    d.child(
                        h_flex().justify_center().py_2().child(
                            Button::new("dl-more")
                                .ghost()
                                .small()
                                .label(trf("Показать ещё: {}", &[&more.min(PAGE)]))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.most += PAGE;
                                    cx.notify();
                                })),
                        ),
                    )
                })
                .into_any_element()
        };
        v_flex()
            .id("downloads-view")
            .size_full()
            .overflow_hidden()
            .bg(crate::glass::canvas(cx))
            .track_focus(&self.focus)
            .key_context(pane::CONTEXT)
            .on_action(cx.listener(|this, _: &pane::GoBack, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_back(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoForward, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_forward(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::ClearSelection, _, cx| {
                this.relink = None;
                cx.notify();
            }))
            .child(self.render_bar(&rows, cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn chunk_summary(map: &[u8]) -> (usize, usize) {
    (map.len(), map.iter().filter(|&&p| p >= 100).count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn the_page_and_its_links() {
        assert!(is_page(Path::new(URI)) && is_page(Path::new("downloads:")) && !is_page(Path::new("/downloads")));
        assert!(is_web("https://a/b") && is_web("HTTP://a") && !is_web("magnet:?xt=1") && !is_web("https://a b"));
    }

    #[test]
    fn the_line_says_what_matters() {
        let mut row = Row { done: 50, total: 200, links: 4, note: "5 MB/s".into(), phase: Phase::Running, ..Row::default() };
        let line = status(&row, false);
        assert!(line.starts_with("25% · ") && line.contains("5 MB/s") && line.contains('4'), "{line}");
        (row.phase, row.links, row.note) = (Phase::Done, 0, String::new());
        assert_eq!(status(&row, false), format_size(200));
    }

    #[test]
    fn stream_button_needs_active_local_video_with_bytes() {
        let temp = std::env::temp_dir();
        let video = temp.join("movie.mp4");
        let zip = temp.join("movie.zip");
        let threshold = 4 * 1024 * 1024;
        assert!(can_stream_video_download(&video, threshold, Phase::Running));
        assert!(!can_stream_video_download(&video, threshold - 1, Phase::Running));
        assert!(!can_stream_video_download(&video, threshold, Phase::Paused));
        assert!(!can_stream_video_download(&video, threshold, Phase::Done));
        assert!(!can_stream_video_download(&zip, threshold, Phase::Running));
        assert!(!can_stream_video_download(Path::new("downloads:///movie.mp4"), threshold, Phase::Running));
        assert!(!can_stream_video_download(Path::new("movie.mp4"), threshold, Phase::Running));
        #[cfg(windows)]
        assert!(!can_stream_video_download(Path::new(r"\\server\share\movie.mp4"), threshold, Phase::Running));
        assert!(is_video_path(Path::new("Show/EP1.MKV")) && !is_video_path(Path::new("a.mp3")));
    }

    #[test]
    fn stream_path_requires_explicit_streamable_flag() {
        let file = std::env::temp_dir().join("movie.mp4");
        let row = Row {
            file: Some(file.clone()),
            phase: Phase::Running,
            done: 8 * 1024 * 1024,
            ..Row::default()
        };
        assert_eq!(stream_video_path(&row), None);
        let row = Row { streamable: true, ..row };
        assert_eq!(stream_video_path(&row), Some(file));
        let done = Row { phase: Phase::Done, ..row };
        assert_eq!(stream_video_path(&done), None);
    }

    #[test]
    fn details_helpers_format_eta_and_chunks() {
        assert_eq!(format_eta(42), "42s");
        assert_eq!(format_eta(125), "2m 05s");
        assert_eq!(format_eta(3665), "1h 01m");
        assert_eq!(chunk_summary(&[100, 50, 100, 0]), (4, 2));
    }
}
