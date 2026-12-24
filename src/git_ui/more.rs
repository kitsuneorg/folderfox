//! The rest of the Git window: history with its graph, line authors, stashes,
//! tags, worktrees, and what is left of an unfinished merge.

use super::*;
use crate::git_data::{BlameLine, Commit, Field, Graph, PAGE, Pending, Query, Row, Side, Stash, Tag, Worktree};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::input::InputEvent;
use std::ops::Range;
use std::rc::Rc;

/// Lanes drawn; a graph wider than this is cut on the right.
const LANES: usize = 14;

type Action = Rc<dyn Fn(&mut GitModal, &mut Context<GitModal>)>;

/// The history as far as it was read.
#[derive(Default)]
struct Log {
    query: Query,
    commits: Vec<(Commit, Row)>,
    graph: Graph,
    /// Older commits are left to read.
    more: bool,
    loading: bool,
    loaded: bool,
    /// Counts the questions, so a late answer to an old one is dropped.
    asked: u64,
    running: git_data::Running,
    error: Option<String>,
}

/// What the tabs besides the changes show.
#[derive(Default)]
pub(super) struct Lists {
    pub stashes: Vec<Stash>,
    pub tags: Vec<Tag>,
    pub trees: Vec<Worktree>,
    pub pending: Option<Pending>,
    pub conflicts: Vec<String>,
}

impl Lists {
    pub fn read(root: &Path) -> Self {
        Self {
            stashes: git_data::stashes(root),
            tags: git_data::tags(root),
            trees: git_data::worktrees(root),
            pending: git_data::pending(root),
            conflicts: git_data::conflicts(root),
        }
    }
}

pub(super) struct More {
    pub lists: Lists,
    log: Log,
    /// The commit picked in the history, and its whole message.
    picked: Option<(Commit, String)>,
    pub blame: Option<(String, Vec<BlameLine>)>,
    /// A question before something is thrown away.
    confirm: Option<(String, Action)>,
    search: Entity<InputState>,
    name: Entity<InputState>,
    /// The next commit replaces the last one.
    pub amend: bool,
    /// Height left for the lists and the changes under them.
    pub room: f32,
    /// The message of the last commit, put into the field when amending.
    pub old_message: Option<String>,
    /// The search field still shows words that no longer count.
    old_search: bool,
    _subs: Vec<Subscription>,
}

impl More {
    pub fn new(window: &mut Window, cx: &mut Context<GitModal>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти в истории…")));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Имя ветки или тега…")));
        let sub = cx.subscribe(&search, |this: &mut GitModal, input, ev: &InputEvent, cx| {
            let text = input.read(cx).value().trim().to_string();
            let go = match ev {
                InputEvent::PressEnter { .. } => true,
                InputEvent::Change => text.is_empty() && !this.more.log.query.text.is_empty(),
                _ => false,
            };
            if go {
                this.more.log.query.text = text;
                this.load_log(true, cx);
            }
        });
        Self {
            lists: Lists::default(),
            log: Log::default(),
            picked: None,
            blame: None,
            confirm: None,
            search,
            name,
            amend: false,
            room: 400.,
            old_message: None,
            old_search: false,
            _subs: vec![sub],
        }
    }

    pub fn history_file(&self) -> Option<String> {
        self.log.query.file.clone()
    }

    pub fn sync_search(&mut self, window: &mut Window, cx: &mut Context<GitModal>) {
        if std::mem::take(&mut self.old_search) {
            self.search.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        self.running.stop();
    }
}

fn when(time: i64) -> String {
    let at = u64::try_from(time).ok().and_then(|s| std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(s)));
    crate::fs::format_time(at)
}

fn lane_color(lane: usize) -> Hsla {
    const COLORS: [u32; 7] = [0x58a6ff, 0x3fb950, 0xf0883e, 0xbc8cff, 0xf778ba, 0xd29922, 0x39c5cf];
    rgb(COLORS[lane % COLORS.len()]).into()
}

/// The lines and the dot of one commit.
fn graph_cell(row: Row, lanes: usize, height: Pixels) -> impl IntoElement {
    let step = crate::ui::s(12.);
    let width = step * (lanes.clamp(1, LANES) as f32);
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let x = |lane: usize| bounds.left() + step * (lane as f32 + 0.5);
        let (top, mid, bottom) = (bounds.top(), bounds.center().y, bounds.bottom());
        let mut line = |from: Point<Pixels>, to: Point<Pixels>, color: usize| {
            let mut path = PathBuilder::stroke(crate::ui::s(1.5));
            path.move_to(from);
            if from.x == to.x {
                path.line_to(to);
            } else {
                // Leaves the lane upright, arrives at an angle.
                path.curve_to(to, point(from.x, to.y));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, lane_color(color));
            }
        };
        for l in row.above.iter().filter(|l| l.from.max(l.to) < LANES) {
            line(point(x(l.from), top), point(x(l.to), mid), l.color);
        }
        for l in row.below.iter().filter(|l| l.from.max(l.to) < LANES) {
            line(point(x(l.to), bottom), point(x(l.from), mid), l.color);
        }
        if row.lane < LANES {
            let r = crate::ui::s(4.);
            let dot = Bounds::new(point(x(row.lane) - r, mid - r), size(r * 2., r * 2.));
            window.paint_quad(fill(dot, lane_color(row.lane)).corner_radii(r));
        }
    })
    .w(width)
    .h(height)
    .flex_shrink_0()
}

impl GitModal {
    /// Runs something that changes the repository, then reads everything again.
    pub(super) fn act(
        &mut self,
        label: String,
        work: impl FnOnce(&Path) -> Result<String, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.more.confirm = None;
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let root = self.work_dir();
        *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (label, false);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx.background_executor().spawn(async move { work(&root) }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy.store(false, Ordering::SeqCst);
                let (text, bad) = match done {
                    Ok(text) if text.trim().is_empty() => (tr("Готово.").to_string(), false),
                    Ok(text) => (text, false),
                    Err(e) => (e, true),
                };
                let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().to_string();
                *this.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, bad);
                *this.output.lock().unwrap_or_else(|e| e.into_inner()) = text;
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn act_git(&mut self, args: Vec<String>, cx: &mut Context<Self>) {
        let label = format!("git {}…", args.join(" "));
        self.act(label, move |root| git_data::text(root, &args.iter().map(String::as_str).collect::<Vec<_>>()), cx);
    }

    pub(super) fn ask_first(&mut self, question: String, action: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        self.more.confirm = Some((question, Rc::new(action)));
        cx.notify();
    }

    /// Takes what `refresh` read; the history follows when it was open.
    pub(super) fn set_lists(&mut self, lists: Lists, cx: &mut Context<Self>) {
        self.more.lists = lists;
        // Resolved, here or elsewhere.
        let open = self.diff.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(view) = open.filter(|v| v.conflict.is_some())
            && view.path.as_ref().is_none_or(|p| !self.more.lists.conflicts.contains(p))
        {
            self.hide();
        }
        if self.more.log.loaded {
            if self.tab == Tab::History {
                self.load_log(true, cx);
            } else {
                self.more.log.loaded = false;
            }
        }
    }

    pub(super) fn show_history(&mut self, file: Option<String>, cx: &mut Context<Self>) {
        self.tab = Tab::History;
        if !self.more.log.loaded || self.more.log.query.file != file {
            let log = &mut self.more.log;
            if log.query.file != file {
                // Words searched for in another list do not go on counting.
                log.query = Query { file, all: log.query.all, ..Default::default() };
                log.commits.clear();
                self.more.old_search = true;
                self.more.picked = None;
                self.hide();
            }
            self.load_log(true, cx);
        }
        cx.notify();
    }

    fn load_log(&mut self, anew: bool, cx: &mut Context<Self>) {
        let log = &mut self.more.log;
        if !anew && (log.loading || !log.more) {
            return;
        }
        log.asked += 1;
        (log.loading, log.loaded) = (true, true);
        let (asked, query, skip) = (log.asked, log.query.clone(), if anew { 0 } else { log.commits.len() });
        // Nobody waits for the search before this one.
        log.running.stop();
        let running = git_data::Running::default();
        log.running = running.clone();
        let root = self.work_dir();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { git_data::history(&root, &query, skip, &running) }).await;
            let _ = this.update(cx, |this, cx| {
                let log = &mut this.more.log;
                if log.asked != asked {
                    return;
                }
                log.loading = false;
                if anew {
                    log.commits.clear();
                    log.graph = Graph::default();
                }
                match found {
                    Ok(page) => {
                        log.error = None;
                        log.more = page.len() == PAGE;
                        for commit in page {
                            let row = log.graph.add(&commit);
                            log.commits.push((commit, row));
                        }
                    }
                    Err(e) => {
                        log.more = false;
                        log.error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick(&mut self, commit: Commit, cx: &mut Context<Self>) {
        let (hash, file) = (commit.hash.clone(), self.more.log.query.file.clone());
        let title = format!("{} · {}", commit.short(), commit.subject);
        self.more.picked = Some((commit, String::new()));
        let (root, asked) = (self.work_dir(), hash.clone());
        cx.spawn(async move |this, cx| {
            let wanted = asked.clone();
            let work = async move { (git_data::message(&root, &wanted), git_data::parents(&root, &wanted)) };
            let (text, parents) = cx.background_executor().spawn(work).await;
            let _ = this.update(cx, |this, cx| {
                if let Some((commit, message)) = &mut this.more.picked
                    && commit.hash == asked
                {
                    *message = text.unwrap_or_default();
                    // Not known for a commit picked by a tag or a line.
                    commit.parents = parents;
                    cx.notify();
                }
            });
        })
        .detach();
        self.show(move |root| DiffView::new(title, git_data::commit_patch(root, &hash, file.as_deref())), cx);
    }

    pub(super) fn show_blame(&mut self, path: String, cx: &mut Context<Self>) {
        self.tab = Tab::Blame;
        self.more.blame = Some((path.clone(), Vec::new()));
        let root = self.work_dir();
        cx.spawn(async move |this, cx| {
            let file = path.clone();
            let lines = cx.background_executor().spawn(async move { git_data::blame(&root, &file) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.more.blame.as_ref().is_none_or(|(now, _)| *now != path) {
                    return;
                }
                match lines {
                    Ok(lines) => this.more.blame = Some((path, lines)),
                    Err(e) => {
                        let first = e.lines().next().unwrap_or(tr("Ошибка")).to_string();
                        *this.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, true);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The typed name, checked for a branch or a tag; says so when it is wrong.
    fn new_name(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let name = self.more.name.read(cx).value().trim().to_string();
        if crate::gitcmd::branch_name_precheck(&name) {
            return Some(name);
        }
        *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (tr("Введите имя без пробелов.").into(), true);
        cx.notify();
        None
    }

    fn open_conflict(&mut self, path: String, cx: &mut Context<Self>) {
        // The other tabs have no room for it.
        self.tab = Tab::Changes;
        self.show(
            move |root| {
                let text = match git_data::conflict_text(root, &path) {
                    Ok(text) => text,
                    Err(e) => return DiffView::note(path, e),
                };
                match DiffFile::parse_conflicts(path.clone(), &text) {
                    Ok(file) => DiffView {
                        files: vec![file],
                        note: None,
                        path: Some(path.clone()),
                        conflict: Some(text),
                        ..DiffView::note(path, String::new())
                    },
                    Err(e) => DiffView::note(path, e.to_string()),
                }
            },
            cx,
        );
    }

    pub(super) fn save_conflict(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.diff.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let (Some(path), Some(before)) = (view.path.clone(), view.conflict.clone()) else { return };
        let Some(text) = self.diff_state.read(cx).resolved_text(&path) else { return };
        if self.busy.load(Ordering::SeqCst) {
            let wait = tr("Дождитесь, пока закончится текущая операция.").to_string();
            *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (wait, true);
            cx.notify();
            return;
        }
        // `set_lists` closes the file once it is resolved.
        self.act(
            trf("Сохраняю {}…", &[&path]),
            move |root| git_data::save_resolved(root, &path, &before, &text).map(|_| trf("Конфликт разрешён: {}", &[&path])),
            cx,
        );
    }

    /// The question before something is thrown away.
    pub(super) fn render_confirm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (question, action) = self.more.confirm.clone()?;
        let danger = cx.theme().danger;
        Some(
            h_flex()
                .gap_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(danger)
                .items_center()
                .child(div().flex_1().min_w_0().text_sm().child(question))
                .child(Button::new("git-ask-no").small().label(tr("Отмена")).on_click(cx.listener(|this, _, _, cx| {
                    this.more.confirm = None;
                    cx.notify();
                })))
                .child(Button::new("git-ask-yes").small().danger().label(tr("Подтвердить")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.more.confirm = None;
                        action(this, cx);
                    },
                )))
                .into_any_element(),
        )
    }

    /// An unfinished merge or the like, and the files still in conflict.
    pub(super) fn render_pending(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lists = &self.more.lists;
        if lists.pending.is_none() && lists.conflicts.is_empty() {
            return None;
        }
        let (warning, muted) = (cx.theme().warning, cx.theme().muted_foreground);
        let name = match lists.pending {
            Some(Pending::Merge) => tr("Слияние не закончено"),
            Some(Pending::Rebase) => tr("Перенос коммитов (rebase) не закончен"),
            Some(Pending::CherryPick) => tr("Перенос коммита не закончен"),
            Some(Pending::Revert) => tr("Отмена коммита не закончена"),
            None => tr("Есть конфликты"),
        };
        let clear = lists.conflicts.is_empty();
        // In a rebase git calls the branch the commits are moved onto current.
        let (ours, theirs) = if lists.pending == Some(Pending::Rebase) {
            (tr("Весь файл из ветки, на которую переносятся коммиты"), tr("Весь файл из переносимого коммита"))
        } else {
            (tr("Весь файл из текущей ветки"), tr("Весь файл с другой стороны"))
        };
        let mut rows = Vec::new();
        for (i, path) in lists.conflicts.iter().enumerate() {
            let open = path.clone();
            let take = |side: Side| {
                let path = path.clone();
                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                    let path = path.clone();
                    this.act(path.clone(), move |root| git_data::take_side(root, &path, side).map(|_| String::new()), cx);
                }
            };
            rows.push(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(path.clone()))
                    .child(Button::new(("git-cf-open", i)).xsmall().primary().label(tr("Разобрать")).on_click(cx.listener(
                        move |this, _, _, cx| this.open_conflict(open.clone(), cx),
                    )))
                    .child(
                        Button::new(("git-cf-ours", i))
                            .xsmall()
                            .label(tr("Взять текущую"))
                            .tooltip(ours)
                            .on_click(cx.listener(take(Side::Ours))),
                    )
                    .child(
                        Button::new(("git-cf-theirs", i))
                            .xsmall()
                            .label(tr("Взять входящую"))
                            .tooltip(theirs)
                            .on_click(cx.listener(take(Side::Theirs))),
                    ),
            );
        }
        let mut head = h_flex()
            .gap_2()
            .items_center()
            .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child(name));
        if let Some(pending) = lists.pending {
            head = head
                .child(
                    Button::new("git-pending-go")
                        .xsmall()
                        .primary()
                        .disabled(!clear)
                        .label(tr("Закончить"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.act(tr("Заканчиваю…").into(), move |root| pending.go_on(root), cx)
                        })),
                )
                .child(Button::new("git-pending-stop").xsmall().label(tr("Прервать")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.ask_first(
                            tr("Прервать и вернуть всё, как было до начала?").into(),
                            move |this, cx| this.act(tr("Прерываю…").into(), move |root| pending.abort(root), cx),
                            cx,
                        )
                    },
                )));
        }
        Some(
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(warning)
                .child(head)
                .when(clear, |d| d.child(div().text_xs().text_color(muted).child(tr("Конфликтов не осталось, можно закончить."))))
                .child(
                    v_flex()
                        .id("git-conflicts")
                        .max_h(crate::ui::s(130.))
                        .overflow_y_scroll()
                        .gap_1()
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn log_rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if range.end + 60 >= self.more.log.commits.len() {
            self.load_log(false, cx);
        }
        let theme = cx.theme();
        let (muted, hover, secondary, selected) =
            (theme.muted_foreground, theme.list_hover, theme.secondary, theme.list_active);
        let log = &self.more.log;
        let (lanes, partial) = (log.graph.width, log.query.partial());
        let picked = self.more.picked.as_ref().map(|(c, _)| c.hash.as_str());
        let height = crate::ui::s(24.);
        range
            .filter_map(|i| {
                let (commit, row) = log.commits.get(i)?;
                let chosen = commit.clone();
                Some(
                    h_flex()
                        .id(("git-log", i))
                        .h(height)
                        .w_full()
                        .px_1()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .when(picked == Some(commit.hash.as_str()), |d| d.bg(selected))
                        .on_click(cx.listener(move |this, _, _, cx| this.pick(chosen.clone(), cx)))
                        .when(!partial, |d| d.child(graph_cell(row.clone(), lanes, height)))
                        .child(div().flex_shrink_0().text_color(muted).child(commit.short().to_string()))
                        .children(commit.refs.iter().take(4).map(|name| {
                            div()
                                .flex_shrink_0()
                                .max_w(crate::ui::s(160.))
                                .truncate()
                                .px_1()
                                .rounded_sm()
                                .bg(secondary)
                                .text_color(muted)
                                .child(name.clone())
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(commit.subject.clone()))
                        .child(
                            div().flex_shrink_0().max_w(crate::ui::s(140.)).truncate().text_color(muted).child(commit.author.clone()),
                        )
                        .child(div().flex_shrink_0().text_color(muted).child(when(commit.time)))
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn render_history(&self, diff: Option<&DiffView>, cx: &mut Context<Self>) -> AnyElement {
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let log = &self.more.log;
        let field = |id: &'static str, label: &'static str, field: Field, cx: &mut Context<Self>| {
            Button::new(id).xsmall().ghost().selected(log.query.field == field).label(label).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.more.log.query.field = field;
                    let text = this.more.search.read(cx).value().trim().to_string();
                    if !text.is_empty() {
                        this.more.log.query.text = text;
                        this.load_log(true, cx);
                    }
                    cx.notify();
                },
            ))
        };
        let file = log.query.file.clone();
        let bar = h_flex()
            .gap_1()
            .items_center()
            .child(div().flex_1().min_w_0().child(Input::new(&self.more.search).small().cleanable(true)))
            .child(field("git-in-text", tr("Сообщение"), Field::Message, cx))
            .child(field("git-in-author", tr("Автор"), Field::Author, cx))
            .when(file.is_none(), |d| d.child(field("git-in-file", tr("Файл"), Field::File, cx)))
            .child(field("git-in-change", tr("Изменения"), Field::Change, cx))
            .when(file.is_none(), |d| {
                d.child(Button::new("git-all").xsmall().selected(log.query.all).label(tr("Все ветки")).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.more.log.query.all = !this.more.log.query.all;
                        this.load_log(true, cx);
                    },
                )))
            });
        let count = log.commits.len();
        let empty = match &log.error {
            Some(e) => e.lines().next().unwrap_or_default().to_string(),
            None if log.loading => tr("Загрузка…").to_string(),
            None => tr("Ничего не найдено").to_string(),
        };
        let height = px(self.more.room);
        let list = div()
            .h(height)
            .when(diff.is_some(), |d| d.w(relative(0.44)).flex_shrink_0())
            .when(diff.is_none(), |d| d.w_full())
            .border_1()
            .border_color(border)
            .rounded_md()
            .overflow_hidden()
            .map(|d| {
                if count == 0 {
                    d.child(div().p_3().text_xs().text_color(muted).child(empty))
                } else {
                    d.child(uniform_list("git-log", count, cx.processor(Self::log_rows)).size_full())
                }
            });
        let main_area: AnyElement = if let Some(view) = diff {
            let right_diff_h = (self.more.room - 84.).max(180.);
            h_flex()
                .w_full()
                .gap_2()
                .items_start()
                .child(list)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .children(self.render_picked(cx))
                        .child(self.render_diff_panel_sized(view, right_diff_h, cx)),
                )
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_2()
                .child(list)
                .children(self.render_picked(cx))
                .into_any_element()
        };
        v_flex()
            .gap_2()
            .when_some(file, |d, file| {
                d.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().truncate().text_sm().child(trf("История файла {}", &[&file])))
                        .child(Button::new("git-all-files").xsmall().label(tr("Вся история")).on_click(cx.listener(
                            |this, _, _, cx| this.show_history(None, cx),
                        ))),
                )
            })
            .child(bar)
            .child(main_area)
            .into_any_element()
    }

    /// The picked commit and what can be done with it.
    fn render_picked(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (commit, message) = self.more.picked.clone()?;
        let muted = cx.theme().muted_foreground;
        let body = message.split_once('\n').map(|(_, rest)| rest.trim().to_string()).unwrap_or_default();
        // Of a merge, the changes against the branch it was made in.
        let parent = if commit.parents.len() > 1 { vec!["-m".to_string(), "1".to_string()] } else { Vec::new() };
        let run = |first: &[&str]| {
            let mut args: Vec<String> = first.iter().map(|s| s.to_string()).collect();
            args.extend(parent.iter().cloned());
            args.push(commit.hash.clone());
            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| this.act_git(args.clone(), cx)
        };
        let (copied, branch_at, tag_at) = (commit.hash.clone(), commit.hash.clone(), commit.hash.clone());
        Some(
            v_flex()
                .gap_1()
                .when(!body.is_empty(), |d| {
                    d.child(
                        div().id("git-message").max_h(crate::ui::s(70.)).overflow_y_scroll().text_xs().text_color(muted).child(body),
                    )
                })
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .items_center()
                        .child(Button::new("git-copy").xsmall().label(tr("Копировать хеш")).on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                        }))
                        .child(
                            Button::new("git-revert")
                                .xsmall()
                                .label(tr("Отменить коммит"))
                                .tooltip(tr("Новый коммит, который убирает эти изменения (git revert)"))
                                .on_click(cx.listener(run(&["revert", "--no-edit"]))),
                        )
                        .child(
                            Button::new("git-cherry")
                                .xsmall()
                                .label(tr("Перенести в текущую ветку"))
                                .tooltip("git cherry-pick")
                                .on_click(cx.listener(run(&["cherry-pick"]))),
                        )
                        .child(div().flex_1().min_w(crate::ui::s(140.)).child(Input::new(&self.more.name).small()))
                        .child(Button::new("git-branch-at").xsmall().label(tr("Создать ветку")).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(name) = this.new_name(cx) {
                                    this.act_git(vec!["branch".into(), name, branch_at.clone()], cx);
                                }
                            },
                        )))
                        .child(Button::new("git-tag-at").xsmall().label(tr("Создать тег")).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(name) = this.new_name(cx) {
                                    this.act_git(vec!["tag".into(), name, tag_at.clone()], cx);
                                }
                            },
                        ))),
                )
                .into_any_element(),
        )
    }

    fn blame_rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (muted, hover, primary) = (theme.muted_foreground, theme.list_hover, theme.primary);
        let mono = theme.mono_font_family.clone();
        let Some((_, lines)) = &self.more.blame else { return Vec::new() };
        range
            .filter_map(|i| {
                let line = lines.get(i)?;
                // The same commit is named once for the lines that follow.
                let first = i == 0 || lines[i - 1].hash != line.hash;
                let who = match (first, line.fresh) {
                    (false, _) => String::new(),
                    (true, true) => tr("ещё не в коммите").to_string(),
                    (true, false) => format!("{} · {}", line.author, when(line.time)),
                };
                let commit = Commit {
                    hash: line.hash.clone(),
                    author: line.author.clone(),
                    time: line.time,
                    subject: line.subject.clone(),
                    ..Default::default()
                };
                let short = if first && !line.fresh { commit.short().to_string() } else { String::new() };
                Some(
                    h_flex()
                        .id(("git-blame", i))
                        .h(crate::ui::s(19.))
                        .w_full()
                        .px_1()
                        .gap_2()
                        .text_xs()
                        .hover(move |s| s.bg(hover))
                        .when(!line.fresh, |d| {
                            d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.pick(commit.clone(), cx)))
                        })
                        .child(div().w(crate::ui::s(62.)).flex_shrink_0().text_color(primary).child(short))
                        .child(div().w(crate::ui::s(210.)).flex_shrink_0().truncate().text_color(muted).child(who))
                        .child(div().w(crate::ui::s(40.)).flex_shrink_0().text_right().text_color(muted).child((i + 1).to_string()))
                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).child(line.text.replace('\t', "    ")))
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn render_blame(&self, diff: Option<&DiffView>, cx: &mut Context<Self>) -> AnyElement {
        let Some((path, lines)) = &self.more.blame else { return div().into_any_element() };
        let border = cx.theme().border;
        let (count, file) = (lines.len(), path.clone());
        let height = px(if diff.is_some() { self.more.room * 0.45 } else { self.more.room });
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(trf("Авторы строк: {}", &[path])))
                    .child(Button::new("git-blame-log").xsmall().label(tr("История файла")).on_click(cx.listener(
                        move |this, _, _, cx| this.show_history(Some(file.clone()), cx),
                    ))),
            )
            .child(
                div().h(height).border_1().border_color(border).rounded_md().overflow_hidden().when(count > 0, |d| {
                    d.child(uniform_list("git-blame", count, cx.processor(Self::blame_rows)).size_full())
                }),
            )
            .when_some(diff, |d, view| d.child(self.render_diff_panel(view, cx)))
            .into_any_element()
    }

    fn list_box(&self, id: &'static str, diff: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        v_flex()
            .id(id)
            .h(px(if diff { self.more.room * 0.4 } else { self.more.room }))
            .overflow_y_scroll()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .p_2()
            .gap_1()
    }

    fn line(&self, text: String, detail: String, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .gap_1()
            .items_center()
            .text_xs()
            .child(div().flex_1().min_w_0().truncate().child(text))
            .child(div().flex_shrink_0().text_color(muted).child(detail))
    }

    fn nothing(&self, text: &'static str, cx: &mut Context<Self>) -> Div {
        div().p_2().text_xs().text_color(cx.theme().muted_foreground).child(text)
    }

    pub(super) fn render_stashes(&self, diff: Option<&DiffView>, cx: &mut Context<Self>) -> AnyElement {
        let stashes = &self.more.lists.stashes;
        let mut rows = Vec::new();
        for (i, stash) in stashes.iter().enumerate() {
            let (show, gone) = (stash.clone(), stash.clone());
            let run = |what: &'static str| {
                let stash = stash.clone();
                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                    let stash = stash.clone();
                    this.act(format!("git stash {what}…"), move |root| git_data::stash_do(root, what, &stash), cx);
                }
            };
            let row = self
                .line(stash.subject.clone(), when(stash.time), cx)
                .child(Button::new(("git-sh", i)).xsmall().label(tr("Показать")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let stash = show.clone();
                        this.show(move |root| DiffView::new(stash.subject.clone(), git_data::stash_patch(root, &stash)), cx)
                    },
                )))
                .child(
                    Button::new(("git-sa", i))
                        .xsmall()
                        .label(tr("Применить"))
                        .tooltip(tr("Вернуть изменения и оставить запись (git stash apply)"))
                        .on_click(cx.listener(run("apply"))),
                )
                .child(
                    Button::new(("git-sp", i))
                        .xsmall()
                        .label(tr("Вернуть изменения"))
                        .tooltip(tr("Вернуть изменения и убрать запись (git stash pop)"))
                        .on_click(cx.listener(run("pop"))),
                )
                .child(Button::new(("git-sd", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let stash = gone.clone();
                        this.ask_first(
                            trf("Удалить отложенное «{}»? Вернуть его будет нельзя.", &[&stash.subject]),
                            move |this, cx| {
                                let stash = stash.clone();
                                this.act("git stash drop…".into(), move |root| git_data::stash_do(root, "drop", &stash), cx)
                            },
                            cx,
                        )
                    },
                )));
            rows.push(row);
        }
        v_flex()
            .gap_2()
            .child(
                self.list_box("git-stashes", diff.is_some(), cx)
                    .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                    .children(rows),
            )
            .when_some(diff, |d, view| d.child(self.render_diff_panel(view, cx)))
            .into_any_element()
    }

    pub(super) fn render_tags(&self, cx: &mut Context<Self>) -> AnyElement {
        let tags = &self.more.lists.tags;
        let mut rows = Vec::new();
        for (i, tag) in tags.iter().enumerate() {
            let (show, name) = (tag.clone(), tag.name.clone());
            let short = tag.hash.get(..8).unwrap_or_default();
            let row = self
                .line(tag.name.clone(), format!("{short} · {}", when(tag.time)), cx)
                .child(Button::new(("git-tg", i)).xsmall().label(tr("Показать коммит")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.show_history(None, cx);
                        let commit = Commit { hash: show.hash.clone(), subject: show.name.clone(), ..Default::default() };
                        this.pick(commit, cx);
                    },
                )))
                .child(Button::new(("git-td", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let name = name.clone();
                        this.ask_first(
                            trf("Удалить тег «{}» на этом компьютере?", &[&name]),
                            move |this, cx| this.act_git(vec!["tag".into(), "-d".into(), name.clone()], cx),
                            cx,
                        )
                    },
                )));
            rows.push(row);
        }
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.more.name).small()))
                    .child(Button::new("git-tag-new").small().primary().label(tr("Создать тег")).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(name) = this.new_name(cx) {
                                this.act_git(vec!["tag".into(), name], cx);
                            }
                        },
                    ))),
            )
            .child(
                self.list_box("git-tags", false, cx)
                    .when(tags.is_empty(), |d| d.child(self.nothing(tr("Тегов нет"), cx)))
                    .children(rows),
            )
            .into_any_element()
    }

    /// A new worktree beside the repository, on the branch named.
    fn add_worktree(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.new_name(cx) else { return };
        let work = move |root: &Path| {
            let known = git_data::bytes(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok();
            let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let path = root.with_file_name(format!("{folder}-{}", name.replace(['/', '\\', ':'], "-")));
            let path = path.to_string_lossy();
            let tail: [&str; 3] = if known { ["--", &path, &name] } else { ["-b", &name, &path] };
            git_data::text(root, &[&["worktree", "add"], &tail[..]].concat())
        };
        self.act("git worktree add…".into(), work, cx);
    }

    pub(super) fn render_trees(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = Vec::new();
        for (i, tree) in self.more.lists.trees.iter().enumerate() {
            let (open, gone) = (tree.path.clone(), tree.path.to_string_lossy().into_owned());
            let branch = if tree.branch.is_empty() { tr("без ветки").to_string() } else { tree.branch.clone() };
            let mut row = self.line(tree.path.to_string_lossy().into_owned(), branch, cx).child(
                Button::new(("git-wo", i))
                    .xsmall()
                    .label(tr("Открыть"))
                    .on_click(move |_, _, cx| crate::workspace::open_window(vec![open.clone()], cx)),
            );
            if !tree.main && !tree.locked {
                row = row.child(Button::new(("git-wd", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let path = gone.clone();
                        this.ask_first(
                            trf("Удалить рабочую копию {}? Папку с несохранёнными изменениями Git не удалит.", &[&path]),
                            move |this, cx| this.act_git(vec!["worktree".into(), "remove".into(), "--".into(), path.clone()], cx),
                            cx,
                        )
                    }),
                ));
            }
            rows.push(row);
        }
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.more.name).small()))
                    .child(
                        Button::new("git-tree-new")
                            .small()
                            .primary()
                            .label(tr("Создать рабочую копию"))
                            .tooltip(tr("Папка рядом с репозиторием, в которой открыта другая ветка"))
                            .on_click(cx.listener(|this, _, _, cx| this.add_worktree(cx))),
                    ),
            )
            .child(self.list_box("git-trees", false, cx).children(rows))
            .into_any_element()
    }

    #[cfg(debug_assertions)]
    pub(super) fn debug_show(&mut self, tab: &str, step: usize, cx: &mut Context<Self>) {
        let (tab, file) = tab.split_once(':').unwrap_or((tab, ""));
        match (tab, step) {
            ("changes", 1) => {
                let first = self.summary.lock().ok().and_then(|s| s.as_ref()?.unstaged.first().cloned());
                if let Some(file) = first {
                    self.show_file_diff(file.path, false, file.untracked, cx);
                }
            }
            ("split", 0) => self.diff_state.update(cx, |state, cx| state.set_mode(DiffMode::Split, cx)),
            ("split", 1) => self.debug_show("changes", 1, cx),
            ("history", 0) => {
                self.more.log.query.all = true;
                self.show_history((!file.is_empty()).then(|| file.to_string()), cx);
            }
            ("history", 1) => {
                if let Some((commit, _)) = self.more.log.commits.get(1).or(self.more.log.commits.first()).cloned() {
                    self.pick(commit, cx);
                }
            }
            ("stashes", 0) => self.tab = Tab::Stashes,
            ("stashes", 1) => {
                if let Some(stash) = self.more.lists.stashes.first().cloned() {
                    self.show(move |root| DiffView::new(stash.subject.clone(), git_data::stash_patch(root, &stash)), cx);
                }
            }
            ("tags", 0) => self.tab = Tab::Tags,
            ("trees", 0) => self.tab = Tab::Trees,
            ("blame", 0) => self.show_blame(file.to_string(), cx),
            ("conflict", 1) => {
                if let Some(path) = self.more.lists.conflicts.first().cloned() {
                    self.open_conflict(path, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }
}
