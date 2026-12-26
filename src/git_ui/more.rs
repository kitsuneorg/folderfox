//! The rest of the Git window: history with its graph, line authors, stashes,
//! tags, worktrees, and what is left of an unfinished merge.

use super::*;
use crate::git_data::{
    BlameLine, Commit, Field, Graph, PAGE, Pending, Query, Row, Side, Stash, Tag, TreeEntry, Worktree,
};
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

/// State of the read-only Git Time Machine tab: history scrubber, historical
/// folder listing and preview of a file as of the selected commit.
#[derive(Default)]
struct TimeMachine {
    tm_commits: Vec<Commit>,
    tm_commits_loaded: bool,
    tm_commits_loading: bool,
    tm_commits_error: Option<String>,
    tm_index: usize,
    tm_dir: String,
    tm_dir_init: bool,
    tm_entries: Vec<TreeEntry>,
    tm_entries_truncated: bool,
    tm_loading: bool,
    tm_error: Option<String>,
    tm_selected_file: Option<String>,
    tm_mode_diff: bool,
    tm_preview_text: Option<String>,
    tm_preview_truncated: bool,
    tm_preview_loading: bool,
    tm_preview_error: Option<String>,
    tm_pending_commit: Option<Commit>,
    tm_commits_asked: u64,
    tm_entries_asked: u64,
    tm_preview_asked: u64,
}

impl TimeMachine {
    /// Drops any selected file and invalidates an in-flight preview read.
    fn clear_preview(&mut self) {
        self.tm_preview_asked += 1;
        self.tm_selected_file = None;
        self.tm_preview_text = None;
        self.tm_preview_truncated = false;
        self.tm_preview_loading = false;
        self.tm_preview_error = None;
    }

    /// Places the scrubber on a commit requested from the History tab.
    fn apply_pending_commit(&mut self) {
        let Some(commit) = self.tm_pending_commit.take() else { return };
        if let Some(pos) = self.tm_commits.iter().position(|c| c.hash == commit.hash) {
            self.tm_index = pos;
        } else if !commit.hash.is_empty() {
            // Picked from an older page than the recent commits loaded here.
            self.tm_commits.push(commit);
            self.tm_index = self.tm_commits.len() - 1;
        }
    }
}

pub(super) struct More {
    pub lists: Lists,
    log: Log,
    /// The commit picked in the history, and its whole message.
    picked: Option<(Commit, String)>,
    pub blame: Option<(String, Vec<BlameLine>)>,
    /// Read-only historical folder browser state.
    tm: TimeMachine,
    /// A question before something is thrown away.
    confirm: Option<(String, Action)>,
    search: Entity<InputState>,
    name: Entity<InputState>,
    /// The next commit replaces the last one.
    pub amend: bool,
    /// Height left for the lists and the changes under them.
    pub room: f32,
    /// Current responsive layout tier, updated from measured panel width on render.
    pub layout: LayoutMode,
    /// Inner content width in window px (panel width minus horizontal padding).
    pub inner_w: f32,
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
            tm: TimeMachine::default(),
            confirm: None,
            search,
            name,
            amend: false,
            room: 400.,
            layout: LayoutMode::Wide,
            inner_w: 900.,
            old_message: None,
            old_search: false,
            _subs: vec![sub],
        }
    }

    pub fn history_file(&self) -> Option<String> {
        self.log.query.file.clone()
    }

    pub fn has_confirm(&self) -> bool {
        self.confirm.is_some()
    }

    pub fn clear_picked(&mut self) {
        self.picked = None;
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

/// The pane's folder as a repo-relative forward-slash path ("" at the root).
fn tm_initial_dir(root: &Path, dir: &Path) -> String {
    let Ok(rel) = dir.strip_prefix(root) else { return String::new() };
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn lane_color(lane: usize) -> Hsla {
    const COLORS: [u32; 7] = [0x58a6ff, 0x3fb950, 0xf0883e, 0xbc8cff, 0xf778ba, 0xd29922, 0x39c5cf];
    rgb(COLORS[lane % COLORS.len()]).into()
}

/// The lines and the dot of one commit.
fn graph_cell(row: Row, lanes: usize, max_lanes: usize, height: Pixels) -> impl IntoElement {
    let step = crate::ui::s(12.);
    let cap = max_lanes.clamp(1, LANES);
    let width = step * (lanes.clamp(1, cap) as f32);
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
        for l in row.above.iter().filter(|l| l.from.max(l.to) < cap) {
            line(point(x(l.from), top), point(x(l.to), mid), l.color);
        }
        for l in row.below.iter().filter(|l| l.from.max(l.to) < cap) {
            line(point(x(l.to), bottom), point(x(l.from), mid), l.color);
        }
        if row.lane < cap {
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
        if self.more.tm.tm_commits_loaded
            || self.more.tm.tm_commits_loading
            || self.more.tm.tm_commits_error.is_some()
        {
            if self.tab == Tab::TimeMachine {
                self.load_tm_commits(true, cx);
            } else {
                self.more.tm.tm_commits_loaded = false;
                self.more.tm.tm_commits_loading = false;
                self.more.tm.tm_commits_error = None;
                self.more.tm.tm_commits_asked += 1;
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

    /// Opens the read-only Time Machine, optionally positioned at a commit.
    pub(super) fn open_time_machine(&mut self, at: Option<Commit>, cx: &mut Context<Self>) {
        self.tab = Tab::TimeMachine;
        self.hide();
        let root = self.work_dir();
        let base = self.dir.clone();
        {
            let tm = &mut self.more.tm;
            if !tm.tm_dir_init {
                tm.tm_dir = tm_initial_dir(&root, &base);
                tm.tm_dir_init = true;
            }
            tm.tm_pending_commit = at;
            if tm.tm_commits_loaded {
                tm.apply_pending_commit();
                tm.tm_index = tm.tm_index.min(tm.tm_commits.len().saturating_sub(1));
                tm.clear_preview();
            }
        }
        if self.more.tm.tm_commits_loaded {
            self.tm_reload_entries(cx);
        } else if !self.more.tm.tm_commits_loading {
            self.load_tm_commits(false, cx);
        }
        cx.notify();
    }

    fn load_tm_commits(&mut self, force: bool, cx: &mut Context<Self>) {
        if !force && self.more.tm.tm_commits_loading {
            return;
        }
        let root = self.work_dir();
        let asked;
        {
            let tm = &mut self.more.tm;
            tm.tm_commits_loading = true;
            tm.tm_commits_error = None;
            tm.tm_commits_asked += 1;
            asked = tm.tm_commits_asked;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { git_data::log(&root, 50) }).await;
            let _ = this.update(cx, |this, cx| {
                let ok = {
                    let tm = &mut this.more.tm;
                    if tm.tm_commits_asked != asked {
                        return;
                    }
                    tm.tm_commits_loading = false;
                    match res {
                        Ok(commits) => {
                            tm.tm_commits = commits;
                            tm.tm_commits_loaded = true;
                            tm.tm_commits_error = None;
                            tm.apply_pending_commit();
                            tm.tm_index = tm.tm_index.min(tm.tm_commits.len().saturating_sub(1));
                            tm.clear_preview();
                            true
                        }
                        Err(e) => {
                            tm.tm_commits_error = Some(e);
                            false
                        }
                    }
                };
                if ok {
                    this.tm_reload_entries(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tm_retry_commits(&mut self, cx: &mut Context<Self>) {
        self.more.tm.tm_commits_error = None;
        self.load_tm_commits(true, cx);
        cx.notify();
    }

    fn tm_reload_entries(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = self.more.tm.tm_commits.get(self.more.tm.tm_index).map(|c| c.hash.clone()) else {
            cx.notify();
            return;
        };
        let dir = self.more.tm.tm_dir.clone();
        let root = self.work_dir();
        let asked;
        {
            let tm = &mut self.more.tm;
            tm.tm_entries_asked += 1;
            asked = tm.tm_entries_asked;
            tm.tm_loading = true;
            tm.tm_error = None;
            tm.tm_entries.clear();
            tm.tm_entries_truncated = false;
            tm.clear_preview();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { git_data::list_tree(&root, &commit, &dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let tm = &mut this.more.tm;
                if tm.tm_entries_asked != asked {
                    return;
                }
                tm.tm_loading = false;
                match res {
                    Ok((entries, cut)) => {
                        tm.tm_entries = entries;
                        tm.tm_entries_truncated = cut;
                        tm.tm_error = None;
                    }
                    Err(e) => {
                        tm.tm_entries.clear();
                        tm.tm_entries_truncated = false;
                        tm.tm_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tm_step_commit(&mut self, delta: i32, cx: &mut Context<Self>) {
        let len = self.more.tm.tm_commits.len();
        if len == 0 {
            return;
        }
        let next = (self.more.tm.tm_index as i64 + i64::from(delta)).clamp(0, len as i64 - 1) as usize;
        if next == self.more.tm.tm_index {
            return;
        }
        self.more.tm.tm_index = next;
        self.tm_reload_entries(cx);
    }

    fn tm_navigate_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        if self.more.tm.tm_dir == dir {
            return;
        }
        self.more.tm.tm_dir = dir;
        self.tm_reload_entries(cx);
    }

    fn tm_parent_dir(&mut self, cx: &mut Context<Self>) {
        let dir = self.more.tm.tm_dir.clone();
        if dir.is_empty() {
            return;
        }
        let parent = dir.rsplit_once('/').map_or("", |(p, _)| p).to_string();
        self.tm_navigate_dir(parent, cx);
    }

    fn tm_select_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(commit) = self.more.tm.tm_commits.get(self.more.tm.tm_index).map(|c| c.hash.clone()) else {
            return;
        };
        self.more.tm.tm_selected_file = Some(path.clone());
        self.tm_load_preview(commit, path, cx);
        cx.notify();
    }

    fn tm_load_preview(&mut self, commit: String, rel_path: String, cx: &mut Context<Self>) {
        let root = self.work_dir();
        let mode_diff = self.more.tm.tm_mode_diff;
        let asked;
        {
            let tm = &mut self.more.tm;
            tm.tm_preview_asked += 1;
            asked = tm.tm_preview_asked;
            tm.tm_preview_loading = true;
            tm.tm_preview_text = None;
            tm.tm_preview_truncated = false;
            tm.tm_preview_error = None;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if mode_diff {
                        git_data::diff_file_with_working_tree(&root, &commit, &rel_path)
                    } else {
                        let (bytes, cut) = git_data::show_file_at(&root, &commit, &rel_path, 256 * 1024)?;
                        let binary = bytes[..bytes.len().min(8192)].contains(&0);
                        let text = if binary {
                            tr("(бинарный файл)").to_string()
                        } else {
                            String::from_utf8_lossy(&bytes).into_owned()
                        };
                        Ok((text, cut && !binary))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let tm = &mut this.more.tm;
                if tm.tm_preview_asked != asked {
                    return;
                }
                tm.tm_preview_loading = false;
                match res {
                    Ok((text, cut)) => {
                        tm.tm_preview_text = Some(text);
                        tm.tm_preview_truncated = cut;
                        tm.tm_preview_error = None;
                    }
                    Err(e) => {
                        tm.tm_preview_text = None;
                        tm.tm_preview_truncated = false;
                        tm.tm_preview_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tm_set_mode(&mut self, diff: bool, cx: &mut Context<Self>) {
        if self.more.tm.tm_mode_diff == diff {
            return;
        }
        self.more.tm.tm_mode_diff = diff;
        if let (Some(commit), Some(file)) = (
            self.more.tm.tm_commits.get(self.more.tm.tm_index).map(|c| c.hash.clone()),
            self.more.tm.tm_selected_file.clone(),
        ) {
            self.tm_load_preview(commit, file, cx);
        } else {
            cx.notify();
        }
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
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(danger)
                .items_center()
                .child(div().flex_1().min_w(crate::ui::s(160.)).text_sm().child(question))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .items_center()
                        .child(Button::new("git-ask-no").small().label(tr("Отмена")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.more.confirm = None;
                                cx.notify();
                            },
                        )))
                        .child(Button::new("git-ask-yes").small().danger().label(tr("Подтвердить")).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.more.confirm = None;
                                action(this, cx);
                            },
                        ))),
                )
                .into_any_element(),
        )
    }

    /// An unfinished merge or the like, and the files still in conflict.
    pub(super) fn render_pending(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lists = &self.more.lists;
        if lists.pending.is_none() && lists.conflicts.is_empty() {
            return None;
        }
        let narrow = self.more.layout == LayoutMode::Narrow;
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
            let btn_open = Button::new(("git-cf-open", i))
                .xsmall()
                .primary()
                .label(tr("Разобрать"))
                .on_click(cx.listener(move |this, _, _, cx| this.open_conflict(open.clone(), cx)));
            let btn_ours = Button::new(("git-cf-ours", i))
                .xsmall()
                .label(tr("Взять текущую"))
                .tooltip(ours)
                .on_click(cx.listener(take(Side::Ours)));
            let btn_theirs = Button::new(("git-cf-theirs", i))
                .xsmall()
                .label(tr("Взять входящую"))
                .tooltip(theirs)
                .on_click(cx.listener(take(Side::Theirs)));
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(div().w_full().min_w_0().truncate().text_xs().child(path.clone()))
                    .child(h_flex().w_full().flex_wrap().gap_1().items_center().child(btn_open).child(btn_ours).child(btn_theirs))
            } else {
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(path.clone()))
                    .child(btn_open)
                    .child(btn_ours)
                    .child(btn_theirs)
            };
            rows.push(row);
        }
        let mut head = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(div().flex_1().min_w(crate::ui::s(160.)).text_sm().font_weight(FontWeight::SEMIBOLD).child(name));
        if let Some(pending) = lists.pending {
            head = head.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .items_center()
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
                    ))),
            );
        }
        Some(
            v_flex()
                .w_full()
                .min_w_0()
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
        let layout = self.more.layout;
        let has_diff = self.diff.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let log = &self.more.log;
        let (lanes, partial) = (log.graph.width, log.query.partial());
        let picked = self.more.picked.as_ref().map(|(c, _)| c.hash.as_str());
        // With the diff open or a tight column, the subject gets its own line
        // and hash/refs/author/date move to a compact muted line below it.
        let two_line = has_diff || layout != LayoutMode::Wide;
        let height = if two_line { crate::ui::s(40.) } else { crate::ui::s(24.) };
        let (max_lanes, max_refs, ref_max_w, show_author, author_max_w) = match layout {
            LayoutMode::Narrow => (6, 1, 84., false, 0.),
            LayoutMode::Medium => (10, 2, 110., true, 100.),
            LayoutMode::Wide if has_diff => (10, 2, 96., true, 90.),
            LayoutMode::Wide => (LANES, 4, 160., true, 140.),
        };
        range
            .filter_map(|i| {
                let (commit, row) = log.commits.get(i)?;
                let chosen = commit.clone();
                let refs = commit.refs.iter().take(max_refs).map(|name| {
                    div()
                        .flex_shrink_0()
                        .max_w(crate::ui::s(ref_max_w))
                        .truncate()
                        .px_1()
                        .rounded_sm()
                        .bg(secondary)
                        .text_color(muted)
                        .child(name.clone())
                });
                let content = if two_line {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .when(!partial, |d| d.child(graph_cell(row.clone(), lanes, max_lanes, height)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().w_full().min_w_0().truncate().child(commit.subject.clone()))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1p5()
                                        .items_center()
                                        .text_color(muted)
                                        .child(div().flex_shrink_0().child(commit.short().to_string()))
                                        .children(refs)
                                        .when(show_author, |d| {
                                            d.child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(commit.author.clone()),
                                            )
                                        })
                                        .child(div().flex_shrink_0().child(when(commit.time))),
                                ),
                        )
                } else {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .when(!partial, |d| d.child(graph_cell(row.clone(), lanes, max_lanes, height)))
                        .child(div().flex_shrink_0().text_color(muted).child(commit.short().to_string()))
                        .children(refs)
                        .child(div().flex_1().min_w_0().truncate().child(commit.subject.clone()))
                        .when(show_author, |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .max_w(crate::ui::s(author_max_w))
                                    .truncate()
                                    .text_color(muted)
                                    .child(commit.author.clone()),
                            )
                        })
                        .child(div().flex_shrink_0().text_color(muted).child(when(commit.time)))
                };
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
                        .child(content)
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn picked_height_est(&self, layout: LayoutMode) -> f32 {
        let Some((_, message)) = &self.more.picked else {
            return 0.;
        };
        let has_body = message.split_once('\n').is_some_and(|(_, rest)| !rest.trim().is_empty());
        let actions_h = match layout {
            LayoutMode::Wide => 42.,
            LayoutMode::Medium => 48.,
            LayoutMode::Narrow => 74.,
        };
        let body_h = if has_body { 74. } else { 0. };
        crate::ui::sf(actions_h + body_h)
    }

    pub(super) fn render_history(&self, diff: Option<&DiffView>, cx: &mut Context<Self>) -> AnyElement {
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let layout = self.more.layout;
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
        let chips = h_flex()
            .gap_1()
            .items_center()
            .when(layout == LayoutMode::Wide, |d| d.flex_shrink_0())
            .when(layout != LayoutMode::Wide, |d| d.w_full().min_w_0().flex_wrap())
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
        let bar = if layout == LayoutMode::Wide {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(div().flex_1().min_w(crate::ui::s(180.)).child(Input::new(&self.more.search).small().cleanable(true)))
                .child(chips)
        } else {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(div().w_full().min_w(crate::ui::s(180.)).child(Input::new(&self.more.search).small().cleanable(true)))
                .child(chips)
        };
        let count = log.commits.len();
        let empty = match &log.error {
            Some(e) => e.lines().next().unwrap_or_default().to_string(),
            None if log.loading => tr("Загрузка…").to_string(),
            None => tr("Ничего не найдено").to_string(),
        };
        let file_h = if file.is_some() { crate::ui::sf(34.) } else { 0. };
        let bar_h = match layout {
            LayoutMode::Wide => crate::ui::sf(36.),
            LayoutMode::Medium => crate::ui::sf(68.),
            LayoutMode::Narrow => crate::ui::sf(76.),
        };
        let avail_h = (self.more.room - file_h - bar_h).max(crate::ui::sf(160.));
        let picked_est = self.picked_height_est(layout);
        let make_list = |height: f32, cx: &mut Context<Self>| {
            div()
                .h(px(height))
                .border_1()
                .border_color(border)
                .rounded_md()
                .overflow_hidden()
                .map(|d| {
                    if count == 0 {
                        d.child(div().p_3().text_xs().text_color(muted).child(empty.clone()))
                    } else {
                        d.child(uniform_list("git-log", count, cx.processor(Self::log_rows)).size_full())
                    }
                })
        };
        let main_area: AnyElement = if let Some(view) = diff {
            match layout {
                LayoutMode::Wide => {
                    let list_w = (self.more.inner_w * 0.42).clamp(crate::ui::sf(300.), crate::ui::sf(500.));
                    let right_h = avail_h.max(picked_est + crate::ui::sf(150.));
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_start()
                        .child(make_list(avail_h, cx).w(px(list_w)).flex_shrink_0())
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .h(px(right_h))
                                .gap_1p5()
                                .children(self.render_picked(cx))
                                .child(self.render_diff_panel_fill(view, crate::ui::sf(140.), cx)),
                        )
                        .into_any_element()
                }
                LayoutMode::Medium => {
                    let usable = (avail_h - crate::ui::sf(8.)).max(crate::ui::sf(240.));
                    let list_h = (usable * 0.40).max(crate::ui::sf(110.));
                    let bottom_h = (usable - list_h).max(picked_est + crate::ui::sf(140.));
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(make_list(list_h, cx).w_full())
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .h(px(bottom_h))
                                .gap_1p5()
                                .children(self.render_picked(cx))
                                .child(self.render_diff_panel_fill(view, crate::ui::sf(130.), cx)),
                        )
                        .into_any_element()
                }
                LayoutMode::Narrow => {
                    let detail_h = avail_h.max(crate::ui::sf(32.) + picked_est + crate::ui::sf(160.));
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .h(px(detail_h))
                        .gap_1p5()
                        .child(self.render_diff_back_bar(cx))
                        .children(self.render_picked(cx))
                        .child(self.render_diff_panel_fill(view, crate::ui::sf(150.), cx))
                        .into_any_element()
                }
            }
        } else {
            let list_h = (avail_h - picked_est).max(crate::ui::sf(120.));
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(make_list(list_h, cx).w_full())
                .children(self.render_picked(cx))
                .into_any_element()
        };
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .when_some(file, |d, file| {
                d.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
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

    pub(super) fn render_time_machine(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, hover, secondary, selected, primary, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.list_hover,
            theme.secondary,
            theme.list_active,
            theme.primary,
            theme.danger,
        );
        let narrow = self.more.layout == LayoutMode::Narrow;
        let mono = theme.mono_font_family.clone();
        let tm = &self.more.tm;
        let readonly_badge = h_flex()
            .gap_1()
            .items_center()
            .px_2()
            .py_0p5()
            .rounded_md()
            .bg(secondary)
            .border_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(Icon::new(Lucide::Clock).size_3())
            .child(tr("Только чтение · без git checkout"));

        if tm.tm_commits.is_empty() {
            let mut empty = v_flex().w_full().min_w_0().gap_2().child(readonly_badge);
            if tm.tm_commits_loading {
                empty = empty.child(div().text_xs().text_color(muted).child(tr("Загрузка истории…")));
            } else if let Some(err) = &tm.tm_commits_error {
                empty = empty.child(div().text_xs().text_color(danger).child(err.clone())).child(
                    Button::new("git-tm-retry")
                        .small()
                        .label(tr("Повторить"))
                        .on_click(cx.listener(|this, _, _, cx| this.tm_retry_commits(cx))),
                );
            } else if tm.tm_commits_loaded {
                empty = empty.child(div().text_xs().text_color(muted).child(tr("В репозитории пока нет коммитов")));
            } else {
                empty = empty.child(div().text_xs().text_color(muted).child(tr("Загрузка…")));
            }
            return empty.into_any_element();
        }

        let index = tm.tm_index.min(tm.tm_commits.len() - 1);
        let commit = &tm.tm_commits[index];
        let (short, subject, time) = (commit.short().to_string(), commit.subject.clone(), when(commit.time));
        let newer = index > 0;
        let older = index + 1 < tm.tm_commits.len();
        let scrubber = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(readonly_badge)
            .child(
                Button::new("git-tm-newer")
                    .xsmall()
                    .disabled(!newer)
                    .label(tr("← Новее"))
                    .on_click(cx.listener(|this, _, _, cx| this.tm_step_commit(-1, cx))),
            )
            .child(
                Button::new("git-tm-older")
                    .xsmall()
                    .disabled(!older)
                    .label(tr("Старее →"))
                    .on_click(cx.listener(|this, _, _, cx| this.tm_step_commit(1, cx))),
            );
        let commit_pill = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(secondary)
            .border_1()
            .border_color(border)
            .text_xs()
            .child(div().flex_shrink_0().font_family(mono.clone()).text_color(primary).child(short))
            .child(div().flex_1().min_w_0().truncate().child(subject))
            .child(div().flex_shrink_0().text_color(muted).child(time));

        let up_enabled = !tm.tm_dir.is_empty();
        let dir_label = if tm.tm_dir.is_empty() {
            tr("Корень репозитория").to_string()
        } else {
            format!("/{}", tm.tm_dir)
        };
        let dir_bar = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(
                Button::new("git-tm-up")
                    .xsmall()
                    .disabled(!up_enabled)
                    .label(tr("↑ Вверх"))
                    .on_click(cx.listener(|this, _, _, cx| this.tm_parent_dir(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono.clone())
                    .text_xs()
                    .text_color(muted)
                    .child(dir_label),
            );

        let mut rows = Vec::new();
        for (i, entry) in tm.tm_entries.iter().enumerate() {
            let is_dir = entry.is_dir;
            let is_submodule = entry.is_submodule;
            let is_selected = !is_dir && !is_submodule && tm.tm_selected_file.as_deref() == Some(entry.path.as_str());
            let path = entry.path.clone();
            let icon = if is_dir {
                Lucide::Folder
            } else if is_submodule {
                Lucide::FolderGit2
            } else {
                Lucide::File
            };
            let size = if is_dir {
                String::new()
            } else if is_submodule {
                tr("подмодуль").to_string()
            } else {
                entry.size.map(crate::fs::format_size).unwrap_or_default()
            };
            rows.push(
                h_flex()
                    .id(("git-tm-entry", i))
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .when(!is_submodule, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
                    .when(is_submodule, |d| d.opacity(0.65))
                    .when(is_selected, |d| d.bg(selected))
                    .child(Icon::new(icon).size_3().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(entry.name.clone()))
                    .when(!size.is_empty(), |d| d.child(div().flex_shrink_0().text_color(muted).child(size.clone())))
                    .when(!is_submodule, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            if is_dir {
                                this.tm_navigate_dir(path.clone(), cx);
                            } else {
                                this.tm_select_file(path.clone(), cx);
                            }
                        }))
                    }),
            );
        }

        let content_h = (self.more.room - crate::ui::sf(if narrow { 190. } else { 150. })).max(crate::ui::sf(160.));
        let list_h = if narrow { (content_h * 0.42).max(crate::ui::sf(120.)) } else { content_h };
        let preview_h = if narrow { (content_h - list_h).max(crate::ui::sf(120.)) } else { content_h };
        let list_body: AnyElement = if tm.tm_loading {
            div().p_2().text_xs().text_color(muted).child(tr("Загрузка папки…")).into_any_element()
        } else if let Some(err) = &tm.tm_error {
            div().p_2().text_xs().text_color(danger).child(err.clone()).into_any_element()
        } else if tm.tm_entries.is_empty() {
            div().p_2().text_xs().text_color(muted).child(tr("Папка пуста в этом коммите")).into_any_element()
        } else {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_0p5()
                .when(tm.tm_entries_truncated, |d| {
                    d.child(div().px_2().py_0p5().text_xs().text_color(muted).child(tr("Список папки обрезан по лимиту.")))
                })
                .children(rows)
                .into_any_element()
        };
        let list_box = v_flex()
            .id("git-tm-list")
            .w_full()
            .min_w_0()
            .h(px(list_h))
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_1()
            .child(list_body);

        let preview_header: AnyElement = if let Some(file) = &tm.tm_selected_file {
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w(crate::ui::s(120.))
                        .truncate()
                        .font_family(mono.clone())
                        .text_xs()
                        .child(file.clone()),
                )
                .child(
                    Button::new("git-tm-content")
                        .xsmall()
                        .selected(!tm.tm_mode_diff)
                        .label(tr("Содержимое"))
                        .on_click(cx.listener(|this, _, _, cx| this.tm_set_mode(false, cx))),
                )
                .child(
                    Button::new("git-tm-diff")
                        .xsmall()
                        .selected(tm.tm_mode_diff)
                        .label(tr("Отличия от текущего"))
                        .on_click(cx.listener(|this, _, _, cx| this.tm_set_mode(true, cx))),
                )
                .into_any_element()
        } else {
            div()
                .w_full()
                .text_xs()
                .text_color(muted)
                .child(tr("Выберите файл слева, чтобы посмотреть его версию в этом коммите"))
                .into_any_element()
        };
        let preview_body: AnyElement = if tm.tm_selected_file.is_none() {
            div().into_any_element()
        } else if tm.tm_preview_loading {
            div().text_xs().text_color(muted).child(tr("Загрузка…")).into_any_element()
        } else if let Some(err) = &tm.tm_preview_error {
            div().text_xs().text_color(danger).child(err.clone()).into_any_element()
        } else {
            let raw = tm.tm_preview_text.clone().unwrap_or_default();
            let shown = if tm.tm_mode_diff && raw.trim().is_empty() {
                tr("(нет отличий от текущего файла)").to_string()
            } else if !tm.tm_mode_diff && raw.is_empty() {
                tr("(пустой файл)").to_string()
            } else {
                raw
            };
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .when(tm.tm_preview_truncated, |d| {
                    let note = if tm.tm_mode_diff {
                        tr("Показано начало отличий (обрезано по лимиту).")
                    } else {
                        tr("Показано начало файла (256 КБ).")
                    };
                    d.child(div().text_xs().text_color(muted).child(note))
                })
                .child(div().font_family(mono.clone()).text_xs().child(shown))
                .into_any_element()
        };
        let preview_box = v_flex()
            .flex_1()
            .min_w_0()
            .h(px(preview_h))
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_1()
            .child(preview_header)
            .child(
                div()
                    .id("git-tm-preview")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(preview_body),
            );

        let content: AnyElement = if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(list_box)
                .child(preview_box)
                .into_any_element()
        } else {
            let list_w = (self.more.inner_w * 0.38).clamp(crate::ui::sf(240.), crate::ui::sf(420.));
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_start()
                .child(div().w(px(list_w)).flex_shrink_0().child(list_box))
                .child(preview_box)
                .into_any_element()
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(scrubber)
            .child(commit_pill)
            .child(dir_bar)
            .child(content)
            .into_any_element()
    }

    /// The picked commit and what can be done with it.
    fn render_picked(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (commit, message) = self.more.picked.clone()?;
        let muted = cx.theme().muted_foreground;
        let narrow = self.more.layout == LayoutMode::Narrow;
        let body = message.split_once('\n').map(|(_, rest)| rest.trim().to_string()).unwrap_or_default();
        // Of a merge, the changes against the branch it was made in.
        let parent = if commit.parents.len() > 1 { vec!["-m".to_string(), "1".to_string()] } else { Vec::new() };
        let run = |first: &[&str]| {
            let mut args: Vec<String> = first.iter().map(|s| s.to_string()).collect();
            args.extend(parent.iter().cloned());
            args.push(commit.hash.clone());
            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| this.act_git(args.clone(), cx)
        };
        let (copied, branch_at, tag_at, tm_at) =
            (commit.hash.clone(), commit.hash.clone(), commit.hash.clone(), commit.clone());
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .gap_1()
                .when(!body.is_empty(), |d| {
                    d.child(
                        div()
                            .id("git-message")
                            .max_h(crate::ui::s(70.))
                            .overflow_y_scroll()
                            .text_xs()
                            .text_color(muted)
                            .child(body),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap_1()
                        .items_center()
                        .child(Button::new("git-copy").xsmall().label(tr("Копировать хеш")).on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                        }))
                        .child(
                            Button::new("git-picked-tm")
                                .xsmall()
                                .icon(Lucide::Clock)
                                .label(tr("Машина времени"))
                                .tooltip(tr("Посмотреть файлы на момент этого коммита (только чтение)"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_time_machine(Some(tm_at.clone()), cx);
                                })),
                        )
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
                        .child(
                            div()
                                .flex_1()
                                .min_w(crate::ui::s(if narrow { 120. } else { 140. }))
                                .child(Input::new(&self.more.name).small()),
                        )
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
        let (hash_w, who_w, line_w) = match self.more.layout {
            LayoutMode::Wide => (62., 210., 40.),
            LayoutMode::Medium => (56., 140., 36.),
            LayoutMode::Narrow => (52., 95., 32.),
        };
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
                        .child(div().w(crate::ui::s(hash_w)).flex_shrink_0().text_color(primary).child(short))
                        .child(div().w(crate::ui::s(who_w)).flex_shrink_0().truncate().text_color(muted).child(who))
                        .child(div().w(crate::ui::s(line_w)).flex_shrink_0().text_right().text_color(muted).child((i + 1).to_string()))
                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).child(line.text.replace('\t', "    ")))
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn render_blame(&self, diff: Option<&DiffView>, cx: &mut Context<Self>) -> AnyElement {
        let Some((path, lines)) = &self.more.blame else { return div().into_any_element() };
        let border = cx.theme().border;
        let layout = self.more.layout;
        let (count, file) = (lines.len(), path.clone());
        let avail_h = (self.more.room - crate::ui::sf(34.)).max(crate::ui::sf(160.));
        let blame_list = |h: f32, cx: &mut Context<Self>| {
            div().w_full().h(px(h)).border_1().border_color(border).rounded_md().overflow_hidden().when(count > 0, |d| {
                d.child(uniform_list("git-blame", count, cx.processor(Self::blame_rows)).size_full())
            })
        };
        let content: AnyElement = match diff {
            Some(view) if layout == LayoutMode::Narrow => v_flex()
                .w_full()
                .min_w_0()
                .h(px(avail_h))
                .gap_1p5()
                .child(self.render_diff_back_bar(cx))
                .child(self.render_diff_panel_fill(view, crate::ui::sf(150.), cx))
                .into_any_element(),
            Some(view) => {
                let usable = (avail_h - crate::ui::sf(8.)).max(crate::ui::sf(220.));
                let list_h = (usable * 0.44).max(crate::ui::sf(100.));
                let diff_h = (usable - list_h).max(crate::ui::sf(120.));
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(blame_list(list_h, cx))
                    .child(self.render_diff_panel_sized(view, diff_h, cx))
                    .into_any_element()
            }
            None => blame_list(avail_h, cx).into_any_element(),
        };
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(trf("Авторы строк: {}", &[path])))
                    .child(Button::new("git-blame-log").xsmall().label(tr("История файла")).on_click(cx.listener(
                        move |this, _, _, cx| this.show_history(Some(file.clone()), cx),
                    ))),
            )
            .child(content)
            .into_any_element()
    }

    fn list_box(&self, id: &'static str, height: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        v_flex()
            .id(id)
            .h(px(height.max(crate::ui::sf(100.))))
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
            .w_full()
            .min_w_0()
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
        let layout = self.more.layout;
        let narrow = layout == LayoutMode::Narrow;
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
            let btn_show = Button::new(("git-sh", i)).xsmall().label(tr("Показать")).on_click(cx.listener(
                move |this, _, _, cx| {
                    let stash = show.clone();
                    this.show(move |root| DiffView::new(stash.subject.clone(), git_data::stash_patch(root, &stash)), cx)
                },
            ));
            let btn_apply = Button::new(("git-sa", i))
                .xsmall()
                .label(tr("Применить"))
                .tooltip(tr("Вернуть изменения и оставить запись (git stash apply)"))
                .on_click(cx.listener(run("apply")));
            let btn_pop = Button::new(("git-sp", i))
                .xsmall()
                .label(tr("Вернуть изменения"))
                .tooltip(tr("Вернуть изменения и убрать запись (git stash pop)"))
                .on_click(cx.listener(run("pop")));
            let btn_drop = Button::new(("git-sd", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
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
            ));
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .py_0p5()
                    .child(self.line(stash.subject.clone(), when(stash.time), cx))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_1()
                            .items_center()
                            .child(btn_show)
                            .child(btn_apply)
                            .child(btn_pop)
                            .child(btn_drop),
                    )
            } else {
                self.line(stash.subject.clone(), when(stash.time), cx)
                    .child(btn_show)
                    .child(btn_apply)
                    .child(btn_pop)
                    .child(btn_drop)
            };
            rows.push(row);
        }
        let room = self.more.room;
        match diff {
            Some(view) if layout == LayoutMode::Wide => {
                let list_w = (self.more.inner_w * 0.42).clamp(crate::ui::sf(300.), crate::ui::sf(460.));
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_start()
                    .child(
                        self.list_box("git-stashes", room, cx)
                            .w(px(list_w))
                            .flex_shrink_0()
                            .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                            .children(rows),
                    )
                    .child(div().flex_1().min_w_0().child(self.render_diff_panel_sized(view, room, cx)))
                    .into_any_element()
            }
            Some(view) if layout == LayoutMode::Medium => {
                let usable = (room - crate::ui::sf(8.)).max(crate::ui::sf(220.));
                let list_h = (usable * 0.42).max(crate::ui::sf(100.));
                let diff_h = (usable - list_h).max(crate::ui::sf(120.));
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        self.list_box("git-stashes", list_h, cx)
                            .w_full()
                            .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                            .children(rows),
                    )
                    .child(self.render_diff_panel_sized(view, diff_h, cx))
                    .into_any_element()
            }
            Some(view) => v_flex()
                .w_full()
                .min_w_0()
                .h(px(room))
                .gap_1p5()
                .child(self.render_diff_back_bar(cx))
                .child(self.render_diff_panel_fill(view, crate::ui::sf(150.), cx))
                .into_any_element(),
            None => self
                .list_box("git-stashes", room, cx)
                .w_full()
                .when(stashes.is_empty(), |d| d.child(self.nothing(tr("Ничего не отложено"), cx)))
                .children(rows)
                .into_any_element(),
        }
    }

    pub(super) fn render_tags(&self, cx: &mut Context<Self>) -> AnyElement {
        let narrow = self.more.layout == LayoutMode::Narrow;
        let tags = &self.more.lists.tags;
        let mut rows = Vec::new();
        for (i, tag) in tags.iter().enumerate() {
            let (show, name) = (tag.clone(), tag.name.clone());
            let short = tag.hash.get(..8).unwrap_or_default();
            let btn_show = Button::new(("git-tg", i)).xsmall().label(tr("Показать коммит")).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.show_history(None, cx);
                    let commit = Commit { hash: show.hash.clone(), subject: show.name.clone(), ..Default::default() };
                    this.pick(commit, cx);
                },
            ));
            let btn_del = Button::new(("git-td", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                move |this, _, _, cx| {
                    let name = name.clone();
                    this.ask_first(
                        trf("Удалить тег «{}» на этом компьютере?", &[&name]),
                        move |this, cx| this.act_git(vec!["tag".into(), "-d".into(), name.clone()], cx),
                        cx,
                    )
                },
            ));
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .py_0p5()
                    .child(self.line(tag.name.clone(), format!("{short} · {}", when(tag.time)), cx))
                    .child(h_flex().w_full().flex_wrap().gap_1().items_center().child(btn_show).child(btn_del))
            } else {
                self.line(tag.name.clone(), format!("{short} · {}", when(tag.time)), cx).child(btn_show).child(btn_del)
            };
            rows.push(row);
        }
        let create_btn = Button::new("git-tag-new").small().primary().flex_shrink_0().label(tr("Создать тег")).on_click(
            cx.listener(|this, _, _, cx| {
                if let Some(name) = this.new_name(cx) {
                    this.act_git(vec!["tag".into(), name], cx);
                }
            }),
        );
        let top_bar = if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(div().w_full().min_w_0().child(Input::new(&self.more.name).small()))
                .child(h_flex().w_full().child(create_btn))
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().flex_1().min_w(crate::ui::s(160.)).child(Input::new(&self.more.name).small()))
                .child(create_btn)
        };
        let list_h = (self.more.room - if narrow { crate::ui::sf(74.) } else { crate::ui::sf(40.) }).max(crate::ui::sf(120.));
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(top_bar)
            .child(
                self.list_box("git-tags", list_h, cx)
                    .w_full()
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
        let narrow = self.more.layout == LayoutMode::Narrow;
        let mut rows = Vec::new();
        for (i, tree) in self.more.lists.trees.iter().enumerate() {
            let (open, gone) = (tree.path.clone(), tree.path.to_string_lossy().into_owned());
            let branch = if tree.branch.is_empty() { tr("без ветки").to_string() } else { tree.branch.clone() };
            let btn_open = Button::new(("git-wo", i))
                .xsmall()
                .label(tr("Открыть"))
                .on_click(move |_, _, cx| crate::workspace::open_window(vec![open.clone()], cx));
            let btn_del = (!tree.main && !tree.locked).then(|| {
                Button::new(("git-wd", i)).xsmall().ghost().label("×").tooltip(tr("Удалить")).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let path = gone.clone();
                        this.ask_first(
                            trf("Удалить рабочую копию {}? Папку с несохранёнными изменениями Git не удалит.", &[&path]),
                            move |this, cx| this.act_git(vec!["worktree".into(), "remove".into(), "--".into(), path.clone()], cx),
                            cx,
                        )
                    },
                ))
            });
            let row = if narrow {
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .py_0p5()
                    .child(self.line(tree.path.to_string_lossy().into_owned(), branch, cx))
                    .child(h_flex().w_full().flex_wrap().gap_1().items_center().child(btn_open).children(btn_del))
            } else {
                self.line(tree.path.to_string_lossy().into_owned(), branch, cx).child(btn_open).children(btn_del)
            };
            rows.push(row);
        }
        let create_btn = Button::new("git-tree-new")
            .small()
            .primary()
            .flex_shrink_0()
            .label(tr("Создать рабочую копию"))
            .tooltip(tr("Папка рядом с репозиторием, в которой открыта другая ветка"))
            .on_click(cx.listener(|this, _, _, cx| this.add_worktree(cx)));
        let top_bar = if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(div().w_full().min_w_0().child(Input::new(&self.more.name).small()))
                .child(h_flex().w_full().child(create_btn))
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().flex_1().min_w(crate::ui::s(160.)).child(Input::new(&self.more.name).small()))
                .child(create_btn)
        };
        let list_h = (self.more.room - if narrow { crate::ui::sf(74.) } else { crate::ui::sf(40.) }).max(crate::ui::sf(120.));
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(top_bar)
            .child(self.list_box("git-trees", list_h, cx).w_full().children(rows))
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
