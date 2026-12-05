//! Built-in Git UI: status/staging, inline colored diff, commit, history log,
//! branch management, stash, fetch/pull/push, and `git init`.

use crate::ui::CenteredDialog as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub status: char,
    pub path: String,
    pub untracked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitEntry {
    pub hash: String,
    pub author: String,
    pub when: String,
    pub refs: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchEntry {
    pub name: String,
    pub current: bool,
    pub upstream: String,
}

#[derive(Clone, Debug, Default)]
pub struct RepoSummary {
    pub root: PathBuf,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub dirty: usize,
    pub staged: Vec<FileChange>,
    pub unstaged: Vec<FileChange>,
    pub commits: Vec<CommitEntry>,
    pub branches: Vec<BranchEntry>,
    pub remotes: Vec<String>,
    pub stash_count: usize,
    pub remote_url: Option<String>,
}

/// Converts a Git remote (`https://...`, `git@host:owner/repo.git`, `ssh://...`)
/// into a clean browser URL with credentials stripped. Returns `None` for local paths.
pub(crate) fn normalize_remote_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let clean_path = |p: &str| {
        let p = p.trim_start_matches('/').trim_end_matches('/');
        p.strip_suffix(".git").unwrap_or(p).to_string()
    };
    if let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        let scheme = if s.starts_with("http://") { "http" } else { "https" };
        let (host_auth, path) = rest.split_once('/')?;
        let host = host_auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(host_auth);
        let path = clean_path(path);
        if host.is_empty() || path.is_empty() {
            return None;
        }
        return Some(format!("{scheme}://{host}/{path}"));
    }
    if let Some(rest) = s.strip_prefix("ssh://").or_else(|| s.strip_prefix("git://")) {
        let (host_auth, path) = rest.split_once('/')?;
        let host_port = host_auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(host_auth);
        // Strip non-HTTP SSH port (e.g. `gitlab.com:2222` -> `gitlab.com`).
        let host = host_port.split(':').next().unwrap_or(host_port);
        let path = clean_path(path);
        if host.is_empty() || path.is_empty() {
            return None;
        }
        return Some(format!("https://{host}/{path}"));
    }
    // SCP-like SSH syntax: `git@github.com:owner/repo.git`
    if let Some((left, right)) = s.split_once(':')
        && !left.contains('/')
        && !left.contains('\\')
        && left.len() > 1
    {
        let host = left.rsplit_once('@').map(|(_, h)| h).unwrap_or(left);
        let path = clean_path(right);
        if host.contains('.') && !path.is_empty() {
            return Some(format!("https://{host}/{path}"));
        }
    }
    None
}

fn remote_host_label(url: &str) -> &'static str {
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.contains("github.com") {
        "GitHub"
    } else if host.contains("gitlab") {
        "GitLab"
    } else if host.contains("bitbucket") {
        "Bitbucket"
    } else if host.contains("codeberg") {
        "Codeberg"
    } else if host.contains("gitea") || host.contains("forgejo") {
        "Gitea"
    } else {
        tr("Репозиторий")
    }
}

#[derive(Clone, Debug)]
struct DiffView {
    title: String,
    lines: Vec<String>,
    truncated: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Changes,
    History,
    Branches,
    Output,
}

fn git_run(dir: &Path, args: &[&str], read_only: bool) -> Result<String, String> {
    // A repo whose own config can run programs (filters, sshCommand, includes)
    // gets no git at all, even from the panel, until the user trusts it.
    if !crate::gitcmd::auto_query_allowed(dir) {
        return Err(tr("Репозиторий не доверенный: его настройки могут запускать программы. Нажмите «Доверять этому репозиторию».").to_string());
    }
    let mut cmd = crate::gitcmd::git(dir);
    if read_only {
        cmd.arg("--no-optional-locks");
    }
    cmd.args(args);
    let out = cmd.output().map_err(|e| format!("git не найден: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(if stdout.trim().is_empty() { stderr } else { stdout })
    } else {
        Err(if stderr.trim().is_empty() { stdout } else { stderr })
    }
}

fn git_read_bytes(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    if !crate::gitcmd::auto_query_allowed(dir) {
        return None;
    }
    let mut cmd = crate::gitcmd::git(dir);
    cmd.arg("--no-optional-locks").args(args);
    cmd.output().ok().filter(|o| o.status.success()).map(|o| o.stdout)
}

/// Parses `git status --porcelain=v1 -z -uall` output into (staged, unstaged).
pub(crate) fn parse_porcelain_z(bytes: &[u8]) -> (Vec<FileChange>, Vec<FileChange>) {
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut fields = bytes.split(|b| *b == 0);
    while let Some(rec) = fields.next() {
        if rec.len() < 4 {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        let path = String::from_utf8_lossy(&rec[3..]).into_owned();
        if matches!(x, 'R' | 'C') {
            fields.next(); // consume original path
        }
        if x == '?' && y == '?' {
            unstaged.push(FileChange { status: '?', path, untracked: true });
            continue;
        }
        if x == '!' && y == '!' {
            continue;
        }
        if x != ' ' && x != '?' {
            staged.push(FileChange { status: x, path: path.clone(), untracked: false });
        }
        if y != ' ' {
            unstaged.push(FileChange { status: y, path, untracked: false });
        }
    }
    (staged, unstaged)
}

/// Parses `git log --format=%h%x1f%an%x1f%ar%x1f%D%x1f%s` output.
pub(crate) fn parse_log(text: &str) -> Vec<CommitEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            let hash = parts.next()?.trim().to_string();
            if hash.is_empty() {
                return None;
            }
            let author = parts.next().unwrap_or_default().trim().to_string();
            let when = parts.next().unwrap_or_default().trim().to_string();
            let refs = parts.next().unwrap_or_default().trim().to_string();
            let subject = parts.next().unwrap_or_default().trim().to_string();
            Some(CommitEntry { hash, author, when, refs, subject })
        })
        .collect()
}

/// Reads full repository state for `dir` (`None` if not inside a Git repo).
pub fn inspect_repo(dir: &Path) -> Option<RepoSummary> {
    if !dir.ancestors().any(|a| a.join(".git").exists()) {
        return None;
    }
    let root = git_run(dir, &["rev-parse", "--show-toplevel"], true)
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|| dir.to_path_buf());
    let branch = git_run(&root, &["rev-parse", "--abbrev-ref", "HEAD"], true)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HEAD".into());

    let mut ahead = 0u32;
    let mut behind = 0u32;
    if let Ok(ab) = git_run(&root, &["rev-list", "--left-right", "--count", "@{u}...HEAD"], true) {
        let mut parts = ab.split_whitespace();
        behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    }

    let (staged, unstaged) = git_read_bytes(&root, &["status", "--porcelain=v1", "-z", "-uall"])
        .map(|b| parse_porcelain_z(&b))
        .unwrap_or_default();
    let dirty = staged.len() + unstaged.len();

    let commits = git_run(
        &root,
        &["log", "-n", "40", "--no-ext-diff", "--no-textconv", "--format=%h%x1f%an%x1f%ar%x1f%D%x1f%s"],
        true,
    )
    .map(|s| parse_log(&s))
    .unwrap_or_default();

    let branches = git_run(
        &root,
        &["branch", "--format=%(HEAD)%09%(refname:short)%09%(upstream:short)"],
        true,
    )
    .map(|s| {
        s.lines()
            .filter_map(|l| {
                let mut p = l.split('\t');
                let head = p.next()?.trim() == "*";
                let name = p.next()?.trim().to_string();
                if name.is_empty() {
                    return None;
                }
                let upstream = p.next().unwrap_or_default().trim().to_string();
                Some(BranchEntry { name, current: head, upstream })
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    let remotes = git_run(&root, &["branch", "-r", "--format=%(refname:short)"], true)
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.ends_with("/HEAD"))
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let stash_count = git_run(&root, &["stash", "list"], true)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);

    let remote_url = git_run(&root, &["remote", "get-url", "origin"], true)
        .ok()
        .or_else(|| {
            let first = git_run(&root, &["remote"], true)
                .ok()
                .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))?;
            git_run(&root, &["remote", "get-url", &first], true).ok()
        })
        .and_then(|raw| normalize_remote_url(&raw));

    Some(RepoSummary {
        root,
        branch,
        ahead,
        behind,
        dirty,
        staged,
        unstaged,
        commits,
        branches,
        remotes,
        stash_count,
        remote_url,
    })
}

const MAX_DIFF_LINES: usize = 350;

fn build_diff_view(title: String, raw: String) -> DiffView {
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;
    for (i, line) in raw.lines().enumerate() {
        if i >= MAX_DIFF_LINES {
            truncated = true;
            break;
        }
        lines.push(line.to_string());
    }
    if lines.is_empty() {
        lines.push(tr("(нет текстовых различий)").into());
    }
    DiffView { title, lines, truncated }
}

fn load_file_diff(root: &Path, path: &str, staged: bool, untracked: bool) -> DiffView {
    let label = if staged {
        format!("{path} (staged)")
    } else if untracked {
        format!("{path} (новый)")
    } else {
        path.to_string()
    };
    if untracked {
        let full = root.join(path);
        let raw = match std::fs::read(&full) {
            Ok(bytes) => {
                let sample = &bytes[..bytes.len().min(32 * 1024)];
                if sample.contains(&0) {
                    tr("(бинарный файл)").to_string()
                } else {
                    String::from_utf8_lossy(sample)
                        .lines()
                        .map(|l| format!("+{l}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            Err(e) => format!("Ошибка чтения: {e}"),
        };
        return build_diff_view(label, raw);
    }
    let args: Vec<&str> = if staged {
        vec!["diff", "--cached", "--no-color", "--no-ext-diff", "--no-textconv", "--", path]
    } else {
        vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--", path]
    };
    let raw = git_run(root, &args, true).unwrap_or_else(|e| e);
    build_diff_view(label, raw)
}

fn load_commit_diff(root: &Path, hash: &str) -> DiffView {
    let raw = git_run(root, &["show", "--stat", "--patch", "--no-color", "--no-ext-diff", "--no-textconv", hash], true)
        .unwrap_or_else(|e| e);
    build_diff_view(format!("Commit {hash}"), raw)
}

pub fn open(dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| GitModal::new(dir, window, cx));
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(tr("Git-репозиторий")).w(crate::ui::s(760.)).child(view.clone())
    });
}

struct GitModal {
    dir: PathBuf,
    tab: Tab,
    summary: Arc<Mutex<Option<RepoSummary>>>,
    diff: Arc<Mutex<Option<DiffView>>>,
    output: Arc<Mutex<String>>,
    status_line: Arc<Mutex<(String, bool)>>,
    busy: Arc<AtomicBool>,
    commit_input: Entity<InputState>,
    branch_input: Entity<InputState>,
}

impl GitModal {
    fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let summary = Arc::new(Mutex::new(None));
        let diff = Arc::new(Mutex::new(None));
        let output = Arc::new(Mutex::new(String::new()));
        let status_line = Arc::new(Mutex::new((String::new(), false)));
        let busy = Arc::new(AtomicBool::new(false));
        let commit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Сообщение коммита…")));
        let branch_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Имя новой ветки…")));
        let m = Self {
            dir,
            tab: Tab::Changes,
            summary,
            diff,
            output,
            status_line,
            busy,
            commit_input,
            branch_input,
        };
        m.refresh(cx);
        m
    }

    fn work_dir(&self) -> PathBuf {
        self.summary
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.root.clone())
            .unwrap_or_else(|| self.dir.clone())
    }

    fn refresh(&self, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let sum = self.summary.clone();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let info = cx
                .background_executor()
                .spawn(async move { inspect_repo(&dir) })
                .await;
            *sum.lock().unwrap() = info;
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn run_owned(&self, args: Vec<String>, read_only: bool, cx: &mut Context<Self>) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let dir = self.work_dir();
        let out_box = self.output.clone();
        let status_line = self.status_line.clone();
        let busy = self.busy.clone();
        let sum = self.summary.clone();
        let weak = cx.entity().downgrade();
        let preview = format!("git {}…", args.join(" "));
        *status_line.lock().unwrap() = (preview.clone(), false);
        *out_box.lock().unwrap() = preview;
        cx.notify();

        cx.spawn(async move |_, cx| {
            let (res, info) = cx
                .background_executor()
                .spawn(async move {
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    let r = git_run(&dir, &refs, read_only);
                    let i = inspect_repo(&dir);
                    (r, i)
                })
                .await;
            match res {
                Ok(s) => {
                    let full = if s.trim().is_empty() { tr("Готово.").to_string() } else { s };
                    let first = full.lines().next().unwrap_or("Готово.").to_string();
                    *out_box.lock().unwrap() = full;
                    *status_line.lock().unwrap() = (first, false);
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or("Ошибка").to_string();
                    *out_box.lock().unwrap() = format!("Ошибка:\n{e}");
                    *status_line.lock().unwrap() = (first, true);
                }
            }
            *sum.lock().unwrap() = info;
            busy.store(false, Ordering::SeqCst);
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn run_git(&self, args: &[&str], read_only: bool, cx: &mut Context<Self>) {
        self.run_owned(args.iter().map(|s| (*s).to_string()).collect(), read_only, cx);
    }

    fn commit(&self, stage_all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.commit_input.read(cx).value().trim().to_string();
        if msg.is_empty() {
            *self.status_line.lock().unwrap() = (tr("Введите сообщение коммита.").into(), true);
            cx.notify();
            return;
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let dir = self.work_dir();
        let out_box = self.output.clone();
        let status_line = self.status_line.clone();
        let busy = self.busy.clone();
        let sum = self.summary.clone();
        let diff_box = self.diff.clone();
        let input = self.commit_input.clone();
        let weak = cx.entity().downgrade();
        *status_line.lock().unwrap() = (tr("Выполняется коммит…").into(), false);
        cx.notify();

        cx.spawn_in(window, async move |_, cx| {
            let (res, info) = cx
                .background_executor()
                .spawn(async move {
                    if stage_all
                        && let Err(e) = git_run(&dir, &["add", "-A"], false)
                    {
                        return (Err(e), inspect_repo(&dir));
                    }
                    let r = git_run(&dir, &["commit", "-m", &msg], false);
                    let i = inspect_repo(&dir);
                    (r, i)
                })
                .await;
            let ok = res.is_ok();
            match res {
                Ok(s) => {
                    let first = s.lines().next().unwrap_or("Коммит создан.").to_string();
                    *out_box.lock().unwrap() = s;
                    *status_line.lock().unwrap() = (first, false);
                    *diff_box.lock().unwrap() = None;
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or("Ошибка коммита").to_string();
                    *out_box.lock().unwrap() = format!("Ошибка:\n{e}");
                    *status_line.lock().unwrap() = (first, true);
                }
            }
            *sum.lock().unwrap() = info;
            busy.store(false, Ordering::SeqCst);
            let _ = cx.update(|window, cx| {
                if ok {
                    input.update(cx, |inp, cx| inp.set_value("", window, cx));
                }
                let _ = weak.update(cx, |_, cx| cx.notify());
            });
        })
        .detach();
    }

    fn create_branch(&self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.branch_input.read(cx).value().trim().to_string();
        if !crate::gitcmd::valid_branch_name(&self.work_dir(), &name) {
            *self.status_line.lock().unwrap() =
                (tr("Введите корректное имя ветки без пробелов.").into(), true);
            cx.notify();
            return;
        }
        self.branch_input.update(cx, |inp, cx| inp.set_value("", window, cx));
        self.run_owned(vec!["checkout".into(), "-b".into(), name], false, cx);
    }

    fn show_file_diff(&self, path: String, staged: bool, untracked: bool, cx: &mut Context<Self>) {
        let root = self.work_dir();
        let diff_box = self.diff.clone();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let view = cx
                .background_executor()
                .spawn(async move { load_file_diff(&root, &path, staged, untracked) })
                .await;
            *diff_box.lock().unwrap() = Some(view);
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn show_commit_diff(&self, hash: String, cx: &mut Context<Self>) {
        let root = self.work_dir();
        let diff_box = self.diff.clone();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let view = cx
                .background_executor()
                .spawn(async move { load_commit_diff(&root, &hash) })
                .await;
            *diff_box.lock().unwrap() = Some(view);
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

fn status_color(c: char) -> Hsla {
    match c {
        'M' => rgb(0xd29922).into(),
        'A' | '?' => rgb(0x3fb950).into(),
        'D' | 'U' => rgb(0xf85149).into(),
        _ => rgb(0x58a6ff).into(),
    }
}

fn render_diff_panel(diff: &DiffView, cx: &mut Context<GitModal>) -> AnyElement {
    let theme = cx.theme();
    let (border, muted, fg, bg) = (theme.border, theme.muted_foreground, theme.foreground, theme.secondary);
    let green: Hsla = rgb(0x3fb950).into();
    let red: Hsla = rgb(0xf85149).into();
    let blue: Hsla = rgb(0x58a6ff).into();

    v_flex()
        .border_1()
        .border_color(border)
        .rounded_md()
        .overflow_hidden()
        .child(
            h_flex()
                .px_2()
                .py_1()
                .bg(bg)
                .border_b_1()
                .border_color(border)
                .justify_between()
                .items_center()
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).truncate().child(diff.title.clone()))
                .child(
                    Button::new("git-diff-close")
                        .xsmall()
                        .ghost()
                        .label("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            *this.diff.lock().unwrap() = None;
                            cx.notify();
                        })),
                ),
        )
        .child(
            v_flex()
                .id("git-diff-body")
                .h(crate::ui::s(190.))
                .overflow_y_scroll()
                .p_2()
                .gap(px(1.))
                .text_xs()
                .children(diff.lines.iter().map(|line| {
                    let color = if line.starts_with('+') && !line.starts_with("+++") {
                        green
                    } else if line.starts_with('-') && !line.starts_with("---") {
                        red
                    } else if line.starts_with("@@") {
                        blue
                    } else if line.starts_with("diff ")
                        || line.starts_with("+++")
                        || line.starts_with("---")
                    {
                        muted
                    } else {
                        fg
                    };
                    div().text_color(color).child(line.clone())
                }))
                .when(diff.truncated, |d| {
                    d.child(
                        div()
                            .pt_1()
                            .text_color(muted)
                            .child(tr("… diff усечён до 350 строк")),
                    )
                }),
        )
        .into_any_element()
}

impl Render for GitModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, hover, secondary, primary, danger) = (
            theme.muted_foreground,
            theme.border,
            theme.list_hover,
            theme.secondary,
            theme.primary,
            theme.danger,
        );
        let summary = self.summary.lock().unwrap().clone();
        let diff = self.diff.lock().unwrap().clone();
        let out = self.output.lock().unwrap().clone();
        let (status_msg, status_err) = self.status_line.lock().unwrap().clone();
        let busy = self.busy.load(Ordering::Relaxed);
        let trusted = crate::gitcmd::repo_root(&self.dir).is_none_or(|r| crate::gitcmd::is_trusted(&r));

        let Some(repo) = summary else {
            return v_flex()
                .gap_3()
                .child(div().text_sm().child(tr("Папка не является Git-репозиторием")))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(self.dir.to_string_lossy().into_owned()),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .child(
                            Button::new("git-init")
                                .small()
                                .primary()
                                .label(tr("Инициализировать (git init)"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["init"], false, cx);
                                })),
                        )
                        .child(
                            Button::new("git-close-empty")
                                .small()
                                .label(tr("Закрыть"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
                .into_any_element();
        };

        let mut header_bar = h_flex()
            .gap_2()
            .items_center()
            .justify_between()
            .flex_wrap()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .px_2()
                            .py(crate::ui::s(2.))
                            .rounded_md()
                            .bg(secondary)
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("⎇ {}", repo.branch)),
                    )
                    .child(div().text_xs().text_color(muted).child(format!(
                        "↑{} ↓{} · {}: {}",
                        repo.ahead,
                        repo.behind,
                        tr("изменений"),
                        repo.dirty
                    )))
                    .when(repo.stash_count > 0, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(primary)
                                .child(format!("Stash: {}", repo.stash_count)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("git-fetch")
                            .xsmall()
                            .label("Fetch")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["fetch", "--all", "--prune"], false, cx);
                            })),
                    )
                    .child(
                        Button::new("git-pull")
                            .xsmall()
                            .label("Pull")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["pull", "--rebase"], false, cx);
                            })),
                    )
                    .child(
                        Button::new("git-push")
                            .xsmall()
                            .label("Push")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["push"], false, cx);
                            })),
                    )
                    .when(repo.dirty > 0, |d| {
                        d.child(
                            Button::new("git-stash")
                                .xsmall()
                                .label("Stash")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["stash", "push", "-u"], false, cx);
                                })),
                        )
                    })
                    .when(repo.stash_count > 0, |d| {
                        d.child(
                            Button::new("git-stash-pop")
                                .xsmall()
                                .label("Pop")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["stash", "pop"], false, cx);
                                })),
                        )
                    })
                    .when_some(repo.remote_url.clone(), |d, url| {
                        let label = remote_host_label(&url);
                        let tip = url.clone();
                        d.child(
                            Button::new("git-open-remote")
                                .xsmall()
                                .icon(Lucide::ExternalLink)
                                .label(label)
                                .tooltip(tip)
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .when(!trusted, |d| {
                        d.child(
                            Button::new("git-trust")
                                .xsmall()
                                .label(tr("Доверять этому репозиторию"))
                                .tooltip(tr("Разрешить хуки и фильтры репозитория и автоматический статус git в списке файлов"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let _ = crate::gitcmd::trust(&this.dir);
                                    this.refresh(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("git-refresh")
                            .xsmall()
                            .ghost()
                            .label("↻")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            );
        if busy {
            header_bar = header_bar.opacity(0.75);
        }

        let tab_btn = |id: &'static str, label: String, tab: Tab, active: bool, cx: &mut Context<Self>| {
            Button::new(id)
                .xsmall()
                .selected(active)
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    cx.notify();
                }))
        };

        let tabs_bar = h_flex()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .pb_2()
            .child(tab_btn(
                "git-tab-changes",
                format!("{} ({})", tr("Изменения"), repo.dirty),
                Tab::Changes,
                self.tab == Tab::Changes,
                cx,
            ))
            .child(tab_btn(
                "git-tab-history",
                format!("{} ({})", tr("История"), repo.commits.len()),
                Tab::History,
                self.tab == Tab::History,
                cx,
            ))
            .child(tab_btn(
                "git-tab-branches",
                format!("{} ({})", tr("Ветки"), repo.branches.len()),
                Tab::Branches,
                self.tab == Tab::Branches,
                cx,
            ))
            .child(tab_btn(
                "git-tab-output",
                tr("Вывод").into(),
                Tab::Output,
                self.tab == Tab::Output,
                cx,
            ));

        let body: AnyElement = match self.tab {
            Tab::Changes => {
                let staged = repo.staged.clone();
                let unstaged = repo.unstaged.clone();
                let list_h = if diff.is_some() { crate::ui::s(155.) } else { crate::ui::s(260.) };
                let has_staged = !staged.is_empty();
                let has_unstaged = !unstaged.is_empty();

                let files_box = v_flex()
                    .id("git-files-list")
                    .h(list_h)
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .p_2()
                    .gap_2()
                    .when(!has_staged && !has_unstaged, |d| {
                        let last = repo.commits.first().map(|c| {
                            format!("{} — {} ({})", c.hash, c.subject, c.when)
                        });
                        d.child(
                            v_flex()
                                .gap_1()
                                .py_4()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(muted)
                                        .child(tr("Рабочее дерево чистое — нет локальных изменений")),
                                )
                                .when_some(last, |d, line| {
                                    d.child(div().text_xs().text_color(muted).child(line))
                                }),
                        )
                    })
                    .when(has_staged, |d| {
                        d.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(muted)
                                                .child(format!("{} ({})", tr("Индексировано"), staged.len())),
                                        )
                                        .child(
                                            Button::new("git-unstage-all")
                                                .xsmall()
                                                .ghost()
                                                .label(tr("Снять все"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.run_git(&["reset", "HEAD"], false, cx);
                                                })),
                                        ),
                                )
                                .children(staged.into_iter().enumerate().map(|(i, ch)| {
                                    let p_diff = ch.path.clone();
                                    let p_unstage = ch.path.clone();
                                    h_flex()
                                        .id(("git-st", i))
                                        .px_2()
                                        .py(crate::ui::s(2.))
                                        .rounded_sm()
                                        .gap_2()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.show_file_diff(p_diff.clone(), true, false, cx);
                                        }))
                                        .child(
                                            div()
                                                .w(crate::ui::s(14.))
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(status_color(ch.status))
                                                .child(ch.status.to_string()),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().text_xs().child(ch.path))
                                        .child(
                                            Button::new(("git-unstage", i))
                                                .xsmall()
                                                .ghost()
                                                .label("−")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.run_owned(
                                                        vec!["reset".into(), "HEAD".into(), "--".into(), p_unstage.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                })),
                        )
                    })
                    .when(has_unstaged, |d| {
                        d.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(muted)
                                                .child(format!(
                                                    "{} ({})",
                                                    tr("Не индексировано"),
                                                    unstaged.len()
                                                )),
                                        )
                                        .child(
                                            Button::new("git-stage-all")
                                                .xsmall()
                                                .ghost()
                                                .label(tr("Добавить все"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.run_git(&["add", "-A"], false, cx);
                                                })),
                                        ),
                                )
                                .children(unstaged.into_iter().enumerate().map(|(i, ch)| {
                                    let p_diff = ch.path.clone();
                                    let p_stage = ch.path.clone();
                                    let p_disc = ch.path.clone();
                                    let untracked = ch.untracked;
                                    h_flex()
                                        .id(("git-us", i))
                                        .px_2()
                                        .py(crate::ui::s(2.))
                                        .rounded_sm()
                                        .gap_2()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.show_file_diff(p_diff.clone(), false, untracked, cx);
                                        }))
                                        .child(
                                            div()
                                                .w(crate::ui::s(14.))
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(status_color(ch.status))
                                                .child(if ch.status == '?' { "U".into() } else { ch.status.to_string() }),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().text_xs().child(ch.path))
                                        .when(!untracked, |row| {
                                            row.child(
                                                Button::new(("git-disc", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("↶")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.run_owned(
                                                            vec!["checkout".into(), "--".into(), p_disc.clone()],
                                                            false,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new(("git-stage", i))
                                                .xsmall()
                                                .ghost()
                                                .label("+")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.run_owned(
                                                        vec!["add".into(), "--".into(), p_stage.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                })),
                        )
                    });

                let commit_bar = h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.commit_input)))
                    .when(has_staged, |d| {
                        d.child(
                            Button::new("git-commit")
                                .small()
                                .primary()
                                .label(tr("Коммит"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit(false, window, cx);
                                })),
                        )
                    })
                    .when(!has_staged && has_unstaged, |d| {
                        d.child(
                            Button::new("git-commit-all")
                                .small()
                                .primary()
                                .label(tr("Добавить все и коммит"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit(true, window, cx);
                                })),
                        )
                    });

                v_flex()
                    .gap_2()
                    .child(files_box)
                    .when_some(diff.as_ref(), |d, dv| d.child(render_diff_panel(dv, cx)))
                    .when(has_staged || has_unstaged, |d| d.child(commit_bar))
                    .into_any_element()
            }

            Tab::History => {
                let list_h = if diff.is_some() { crate::ui::s(165.) } else { crate::ui::s(310.) };
                v_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .id("git-log-list")
                            .h(list_h)
                            .overflow_y_scroll()
                            .border_1()
                            .border_color(border)
                            .rounded_md()
                            .p_2()
                            .gap_1()
                            .children(repo.commits.iter().enumerate().map(|(i, c)| {
                                let h = c.hash.clone();
                                h_flex()
                                    .id(("git-log", i))
                                    .px_2()
                                    .py(crate::ui::s(3.))
                                    .rounded_sm()
                                    .gap_2()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.show_commit_diff(h.clone(), cx);
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(primary)
                                            .flex_shrink_0()
                                            .child(c.hash.clone()),
                                    )
                                    .when(!c.refs.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(secondary)
                                                .text_xs()
                                                .text_color(muted)
                                                .flex_shrink_0()
                                                .child(c.refs.clone()),
                                        )
                                    })
                                    .child(div().flex_1().min_w_0().truncate().text_xs().child(c.subject.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .flex_shrink_0()
                                            .child(format!("{} · {}", c.author, c.when)),
                                    )
                            })),
                    )
                    .when_some(diff.as_ref(), |d, dv| d.child(render_diff_panel(dv, cx)))
                    .into_any_element()
            }

            Tab::Branches => {
                let local_names: Vec<String> = repo.branches.iter().map(|b| b.name.clone()).collect();
                let extra_remotes: Vec<String> = repo
                    .remotes
                    .iter()
                    .filter(|r| {
                        let short = r.split_once('/').map(|(_, s)| s).unwrap_or(r);
                        !local_names.iter().any(|l| l == short)
                    })
                    .cloned()
                    .collect();

                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.branch_input)))
                            .child(
                                Button::new("git-new-branch")
                                    .small()
                                    .primary()
                                    .label(tr("Создать ветку"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.create_branch(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("git-branches-list")
                            .h(crate::ui::s(270.))
                            .overflow_y_scroll()
                            .border_1()
                            .border_color(border)
                            .rounded_md()
                            .p_2()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(tr("Локальные ветки")),
                            )
                            .children(repo.branches.iter().enumerate().map(|(i, b)| {
                                let name_sw = b.name.clone();
                                let name_mg = b.name.clone();
                                let name_dl = b.name.clone();
                                h_flex()
                                    .id(("git-br", i))
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .gap_2()
                                    .items_center()
                                    .when(b.current, |d| d.bg(secondary))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(if b.current { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .child(if b.current {
                                                format!("● {}", b.name)
                                            } else {
                                                b.name.clone()
                                            }),
                                    )
                                    .when(!b.upstream.is_empty(), |row| {
                                        row.child(div().text_xs().text_color(muted).child(b.upstream.clone()))
                                    })
                                    .when(!b.current, |row| {
                                        row.child(
                                            Button::new(("git-sw", i))
                                                .xsmall()
                                                .label(tr("Переключить"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.run_owned(
                                                        vec!["checkout".into(), name_sw.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new(("git-mg", i))
                                                .xsmall()
                                                .ghost()
                                                .label("Merge")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.run_owned(
                                                        vec!["merge".into(), name_mg.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new(("git-dl", i))
                                                .xsmall()
                                                .ghost()
                                                .label("×")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.run_owned(
                                                        vec!["branch".into(), "-d".into(), name_dl.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                    })
                            }))
                            .when(!extra_remotes.is_empty(), |d| {
                                d.child(
                                    div()
                                        .pt_2()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .child(tr("Удалённые ветки")),
                                )
                                .children(extra_remotes.into_iter().enumerate().map(|(i, r)| {
                                    let r_tr = r.clone();
                                    h_flex()
                                        .id(("git-rm", i))
                                        .px_2()
                                        .py_1()
                                        .gap_2()
                                        .items_center()
                                        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(r))
                                        .child(
                                            Button::new(("git-track", i))
                                                .xsmall()
                                                .label(tr("Отслеживать"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.run_owned(
                                                        vec!["checkout".into(), "--track".into(), r_tr.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                }))
                            }),
                    )
                    .into_any_element()
            }

            Tab::Output => v_flex()
                .gap_2()
                .child(
                    h_flex().gap_2().child(
                        Button::new("git-status-sb")
                            .xsmall()
                            .label("git status -sb")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["status", "-sb"], true, cx);
                            })),
                    ),
                )
                .child(
                    div()
                        .id("git-out")
                        .h(crate::ui::s(280.))
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(border)
                        .rounded_md()
                        .p_2()
                        .text_xs()
                        .text_color(muted)
                        .child(if out.is_empty() {
                            tr("Здесь отображается вывод выполненных Git-команд.").to_string()
                        } else {
                            out
                        }),
                )
                .into_any_element(),
        };

        v_flex()
            .gap_3()
            .child(header_bar)
            .child(tabs_bar)
            .child(body)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if status_err { danger } else { muted })
                            .child(if status_msg.is_empty() {
                                trf("Корень: {}", &[&repo.root.to_string_lossy()])
                            } else {
                                status_msg
                            }),
                    )
                    .child(
                        Button::new("git-close")
                            .small()
                            .primary()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{FileChange, normalize_remote_url, parse_log, parse_porcelain_z};

    #[test]
    fn normalizes_remote_urls() {
        assert_eq!(
            normalize_remote_url("https://github.com/kitsuneorg/folderfox.git"),
            Some("https://github.com/kitsuneorg/folderfox".into())
        );
        assert_eq!(
            normalize_remote_url("git@github.com:kitsuneorg/folderfox.git"),
            Some("https://github.com/kitsuneorg/folderfox".into())
        );
        assert_eq!(
            normalize_remote_url("ssh://git@gitlab.com:2222/team/app.git"),
            Some("https://gitlab.com/team/app".into())
        );
        assert_eq!(
            normalize_remote_url("https://secret_token@github.com/user/repo.git"),
            Some("https://github.com/user/repo".into())
        );
        assert_eq!(normalize_remote_url("C:\\local\\repo"), None);
    }

    #[test]
    fn parses_porcelain_z_changes() {
        let raw = b"M  src/main.rs\0 M src/pane.rs\0MM Cargo.toml\0?? new.txt\0R  new_name.rs\0old_name.rs\0!! target/\0";
        let (staged, unstaged) = parse_porcelain_z(raw);
        assert_eq!(staged.len(), 3);
        assert_eq!(staged[0], FileChange { status: 'M', path: "src/main.rs".into(), untracked: false });
        assert_eq!(staged[1], FileChange { status: 'M', path: "Cargo.toml".into(), untracked: false });
        assert_eq!(staged[2], FileChange { status: 'R', path: "new_name.rs".into(), untracked: false });
        assert_eq!(unstaged.len(), 3);
        assert_eq!(unstaged[0], FileChange { status: 'M', path: "src/pane.rs".into(), untracked: false });
        assert_eq!(unstaged[1], FileChange { status: 'M', path: "Cargo.toml".into(), untracked: false });
        assert_eq!(unstaged[2], FileChange { status: '?', path: "new.txt".into(), untracked: true });
    }

    #[test]
    fn parses_git_log() {
        let raw = "283c813\x1fdev\x1f2 minutes ago\x1fHEAD -> dev, tag: v0.12.0-dev.4\x1ffix preview\n";
        let log = parse_log(raw);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].hash, "283c813");
        assert_eq!(log[0].refs, "HEAD -> dev, tag: v0.12.0-dev.4");
        assert_eq!(log[0].subject, "fix preview");
    }
}
