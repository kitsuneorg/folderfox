//! Built-in Git UI: status/staging, inline colored diff, commit, history log,
//! branch management, stash, fetch/pull/push, and `git init`.

use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use std::cell::Cell;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffMode, DiffParseOptions, DiffSide, DiffState,
};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::git_data;
use crate::i18n::{tr, trf};

mod more;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub status: char,
    pub path: String,
    pub untracked: bool,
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

/// The changes shown under a list.
#[derive(Clone)]
struct DiffView {
    title: String,
    /// Shown instead of the changes, or above them when a part is missing.
    note: Option<String>,
    files: Vec<DiffFile>,
    /// Every hunk as a patch of its own, and the line its button stands under.
    hunks: Vec<(Vec<u8>, DiffLinePosition)>,
    /// The hunks are in the index already.
    staged: bool,
    /// The file the changes belong to, when they can be staged by hunk.
    path: Option<String>,
    /// The text of a file in conflict, as it was read.
    conflict: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Changes,
    History,
    /// Read-only historical folder browser.
    TimeMachine,
    Branches,
    Stashes,
    Tags,
    Trees,
    /// The authors of the lines of one file.
    Blame,
    Output,
}

/// Rows drawn at once per changed-files section; the rest is added on demand.
const CHANGED_PAGE: usize = 250;

/// How many rows of a section are visible, and how many are still hidden.
fn capped_window(total: usize, shown: usize) -> (usize, usize) {
    let visible = shown.min(total);
    (visible, total - visible)
}

/// Local commands (status, diff, log, ...) must not hang the window.
const GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Network commands (fetch/pull/push) may legitimately take longer.
const GIT_NETWORK_TIMEOUT: Duration = Duration::from_secs(300);

fn git_timeout(args: &[&str]) -> Duration {
    if args.first().is_some_and(|arg| {
        matches!(*arg, "fetch" | "pull" | "push" | "clone" | "ls-remote" | "submodule")
    }) {
        GIT_NETWORK_TIMEOUT
    } else {
        GIT_LOCAL_TIMEOUT
    }
}

/// Runs `cmd` with captured output. When `timeout` is `Some`, kills the child
/// if it exceeds the limit (used for read-only queries so mutating commands
/// like `add`/`commit`/`checkout` are never aborted mid-write).
fn run_git_output(mut cmd: std::process::Command, timeout: Option<Duration>) -> Result<std::process::Output, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| trf("git не найден: {}", &[&crate::i18n::say(&e)]))?;
    let stdout_rx = child.stdout.take().map(|mut pipe| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });
    let stderr_rx = child.stderr.take().map(|mut pipe| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if timeout.is_some_and(|t| started.elapsed() >= t) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}: {e}", tr("Ошибка")));
            }
        }
    };
    let Some(status) = status else {
        return Err(tr("Команда git превысила время ожидания и была остановлена").to_string());
    };
    // Bound pipe drain too: a background hook child may have inherited stdout/stderr.
    // When git itself exited with success, never turn a lingering hook pipe into a timeout error.
    let recv_pipe = |rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>| -> Result<Vec<u8>, String> {
        let Some(rx) = rx else { return Ok(Vec::new()) };
        let left = match timeout {
            Some(t) => t.saturating_sub(started.elapsed()).max(Duration::from_millis(200)),
            None => Duration::from_secs(2),
        };
        match rx.recv_timeout(left) {
            Ok(buf) => Ok(buf),
            Err(_) if timeout.is_none() && status.success() => Ok(Vec::new()),
            Err(_) => Err(tr("Команда git превысила время ожидания и была остановлена").to_string()),
        }
    };
    let stdout = recv_pipe(stdout_rx)?;
    let stderr = recv_pipe(stderr_rx)?;
    Ok(std::process::Output { status, stdout, stderr })
}

fn git_output_error(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.trim().is_empty() { stdout.into_owned() } else { stderr.into_owned() }
}

fn git_run(dir: &Path, args: &[&str], read_only: bool) -> Result<String, String> {
    git_run_asking(dir, args, read_only, false)
}

/// With `ask`, git may open a window for a name, password or passphrase: only
/// for commands the user started.
fn git_run_asking(dir: &Path, args: &[&str], read_only: bool, ask: bool) -> Result<String, String> {
    // A repo whose own config can run programs (filters, sshCommand, includes)
    // gets no git at all, even from the panel, until the user trusts it.
    if !crate::gitcmd::auto_query_allowed(dir) {
        return Err(tr("Репозиторий не доверенный: его настройки могут запускать программы. Нажмите «Доверять этому репозиторию».").to_string());
    }
    let mut cmd = crate::gitcmd::git(dir);
    if ask {
        crate::askpass::offer(&mut cmd);
    }
    if read_only {
        cmd.arg("--no-optional-locks");
    }
    cmd.args(args);
    let out = run_git_output(cmd, read_only.then(|| git_timeout(args)))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(if stdout.trim().is_empty() { stderr } else { stdout })
    } else {
        Err(git_output_error(&out))
    }
}

fn git_read_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    if !crate::gitcmd::auto_query_allowed(dir) {
        return Err(tr("Репозиторий не доверенный: его настройки могут запускать программы. Нажмите «Доверять этому репозиторию».").to_string());
    }
    let mut cmd = crate::gitcmd::git(dir);
    cmd.arg("--no-optional-locks").args(args);
    let out = run_git_output(cmd, Some(git_timeout(args)))?;
    if out.status.success() { Ok(out.stdout) } else { Err(git_output_error(&out)) }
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
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            fields.next(); // consume original path
        }
        if x == '?' && y == '?' {
            unstaged.push(FileChange { status: '?', path, untracked: true });
            continue;
        }
        if x == '!' && y == '!' {
            continue;
        }
        // In conflict: listed apart, since adding it would call it resolved.
        if x == 'U' || y == 'U' || (x == y && matches!(x, 'A' | 'D')) {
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

pub fn inspect_repo(dir: &Path) -> Result<Option<RepoSummary>, String> {
    if !dir.ancestors().any(|a| a.join(".git").exists()) {
        return Ok(None);
    }
    let root = match git_run(dir, &["rev-parse", "--show-toplevel"], true) {
        Ok(s) => PathBuf::from(s.trim()),
        Err(e) if crate::gitcmd::auto_query_allowed(dir) && e == tr("Команда git превысила время ожидания и была остановлена") => {
            return Err(e);
        }
        Err(_) => dir.to_path_buf(),
    };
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

    // A failing `git status` is an error, never an empty ("clean") listing.
    // An untrusted repository is still summarised so the trust banner shows.
    let (staged, unstaged) = if crate::gitcmd::auto_query_allowed(&root) {
        let raw = git_read_bytes(&root, &["status", "--porcelain=v1", "-z", "-uall", crate::gitcmd::IGNORE_SUBMODULES])?;
        parse_porcelain_z(&raw)
    } else {
        (Vec::new(), Vec::new())
    };
    let dirty = staged.len() + unstaged.len();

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
                // Made by hand: git would take such a name for an option.
                if name.is_empty() || name.starts_with('-') {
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
                .filter(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with("/HEAD"))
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

    Ok(Some(RepoSummary {
        root,
        branch,
        ahead,
        behind,
        dirty,
        staged,
        unstaged,
        branches,
        remotes,
        stash_count,
        remote_url,
    }))
}

impl DiffView {
    fn note(title: String, note: String) -> Self {
        Self { title, note: Some(note), files: Vec::new(), hunks: Vec::new(), staged: false, path: None, conflict: None }
    }

    fn new(title: String, patch: Result<git_data::Patch, String>) -> Self {
        let patch = match patch {
            Ok(patch) if patch.data.is_empty() => return Self::note(title, tr("(нет текстовых различий)").into()),
            Ok(patch) => patch,
            Err(e) => return Self::note(title, e),
        };
        let options = DiffParseOptions::new().truncated_hunks(patch.cut);
        match DiffFile::parse_with(&String::from_utf8_lossy(&patch.data), options) {
            Ok(files) if files.iter().all(DiffFile::is_binary) => Self::note(title, tr("(бинарный файл)").into()),
            Ok(files) => {
                let note = patch.cut.then(|| tr("Изменений слишком много: показано только начало.").to_string());
                Self { note, files, ..Self::note(title, String::new()) }
            }
            Err(e) => Self::note(title, e.to_string()),
        }
    }

    /// Offers the hunks of one file for the index, or out of it.
    fn with_hunks(mut self, patch: &[u8], path: &str, staged: bool) -> Self {
        if let [file] = &self.files[..] {
            self.hunks = git_data::hunks(patch)
                .into_iter()
                .filter_map(|hunk| {
                    let (side, line) = hunk_end(&hunk)?;
                    Some((hunk, DiffLinePosition::new(file.path().clone(), side, line)))
                })
                .collect();
            (self.staged, self.path) = (staged, Some(path.to_string()));
        }
        self
    }
}

/// The last line of a hunk: on the new side, or the old one when all is deleted.
fn hunk_end(hunk: &[u8]) -> Option<(DiffSide, usize)> {
    let head = hunk.split(|b| *b == b'\n').find(|l| l.starts_with(b"@@ "))?;
    let head = String::from_utf8_lossy(head);
    let mut ranges = head.split(' ').skip(1);
    let mut range = |sign: char| -> Option<(usize, usize)> {
        let text = ranges.next()?.strip_prefix(sign)?;
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let (old, new) = (range('-')?, range('+')?);
    Some(if new.1 > 0 { (DiffSide::Modified, new.0 + new.1 - 1) } else { (DiffSide::Original, (old.0 + old.1).max(2) - 1) })
}

/// The patch that adds a file git does not know yet.
fn new_file_patch(root: &Path, path: &str) -> Result<git_data::Patch, String> {
    const SHOWN: usize = 512 * 1024;
    let mut data = Vec::new();
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(root.join(path)).map_err(|e| crate::i18n::say(&e))?;
    if !meta.is_file() {
        return Ok(git_data::Patch::default());
    }
    std::fs::File::open(root.join(path))
        .and_then(|f| f.take(SHOWN as u64 + 1).read_to_end(&mut data))
        .map_err(|e| trf("Ошибка чтения: {}", &[&crate::i18n::say(&e)]))?;
    if data.is_empty() {
        return Ok(git_data::Patch::default());
    }
    if data[..data.len().min(8192)].contains(&0) {
        return Err(tr("(бинарный файл)").into());
    }
    let cut = data.len() > SHOWN;
    data.truncate(SHOWN);
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut patch = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", lines.len());
    for line in &lines {
        patch.push('+');
        patch.push_str(line);
    }
    if !text.ends_with('\n') {
        patch.push_str("\n\\ No newline at end of file\n");
    }
    Ok(git_data::Patch { data: patch.into_bytes(), cut })
}

fn load_file_diff(root: &Path, path: &str, staged: bool, untracked: bool) -> DiffView {
    if untracked {
        return DiffView::new(trf("{} (новый)", &[&path]), new_file_patch(root, path));
    }
    let title = if staged { trf("{} (индексировано)", &[&path]) } else { path.to_string() };
    let patch = git_data::file_patch(root, path, staged);
    let whole = patch.as_ref().ok().filter(|p| !p.cut).map(|p| p.data.clone());
    let view = DiffView::new(title, patch);
    match whole {
        Some(data) => view.with_hunks(&data, path, staged),
        None => view,
    }
}

/// Virtual tab URI prefix for the embedded Git view (`git:///<folder>`).
pub const URI: &str = "git:///";

pub fn is_page(path: &Path) -> bool {
    path.to_str().is_some_and(|p| p.starts_with(URI) || p == "git:" || p == "git:/" || p == "git://")
}

/// The virtual tab path for the Git view of `dir`.
pub fn page(dir: &Path) -> PathBuf {
    let dir = dir.to_string_lossy();
    PathBuf::from(format!("{URI}{}", if cfg!(windows) { &dir } else { dir.trim_start_matches('/') }))
}

/// The folder a `git:///` tab inspects.
pub fn target(page: &Path) -> Option<PathBuf> {
    let rest = page.to_str()?.strip_prefix(URI)?;
    match rest {
        "" => None,
        _ if cfg!(windows) => Some(PathBuf::from(rest)),
        "." => Some(PathBuf::from("/")),
        _ => Some(PathBuf::from(format!("/{rest}"))),
    }
}

pub fn title(page: &Path) -> String {
    match target(page) {
        Some(dir) => {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.to_string_lossy().into_owned());
            format!("Git: {name}")
        }
        None => "Git".into(),
    }
}

#[allow(dead_code)]
pub fn open(dir: PathBuf, window: &mut Window, cx: &mut App) {
    open_at(dir, None, window, cx);
}

/// Opens the history of one file, or the authors of its lines.
pub fn open_file(path: &Path, blame: bool, window: &mut Window, cx: &mut App) {
    let path = path.to_path_buf();
    window
        .spawn(cx, async move |cx| {
            let found = cx
                .background_spawn(async move {
                    let root = path.ancestors().skip(1).find(|a| a.join(".git").exists())?;
                    let inside = path.strip_prefix(root).ok()?;
                    let inside =
                        inside.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                    Some((root.to_path_buf(), inside))
                })
                .await;
            if let Some((root, inside)) = found {
                let _ = cx.update(|window, cx| open_at(root, Some((inside, blame)), window, cx));
            }
        })
        .detach();
}

/// Debug builds: opens one tab with something picked in it, for screenshots.
#[cfg(debug_assertions)]
pub fn debug_open(dir: PathBuf, tab: String, window: &mut Window, cx: &mut App) {
    let dialog_size = std::rc::Rc::new(Cell::new((0., 0.)));
    let view = cx.new(|cx| {
        let mut v = GitModal::new(dir, window, cx);
        v.dialog_size = Some(dialog_size.clone());
        v
    });
    let shown = view.clone();
    let initial_h = (window.viewport_size().height - crate::ui::s(110.)).max(crate::ui::s(420.));
    window.open_resizable_centered_with_size(
        cx,
        ResizableSpec::new(size(crate::ui::s(960.), initial_h), size(crate::ui::s(640.), crate::ui::s(420.))),
        dialog_size,
        move |dialog, _, _| dialog.title(tr("Git-репозиторий")).child(shown.clone()),
    );
    cx.spawn(async move |cx| {
        for step in 0..2 {
            cx.background_executor().timer(std::time::Duration::from_millis(900)).await;
            view.update(cx, |this, cx| this.debug_show(&tab, step, cx));
        }
    })
    .detach();
}

fn open_at(dir: PathBuf, file: Option<(String, bool)>, window: &mut Window, cx: &mut App) {
    let dialog_size = std::rc::Rc::new(Cell::new((0., 0.)));
    let view = cx.new(|cx| {
        let mut view = GitModal::new(dir, window, cx);
        view.dialog_size = Some(dialog_size.clone());
        match file {
            Some((path, true)) => view.show_blame(path, cx),
            Some((path, false)) => view.show_history(Some(path), cx),
            None => {}
        }
        view
    });
    let initial_h = (window.viewport_size().height - crate::ui::s(110.)).max(crate::ui::s(420.));
    window.open_resizable_centered_with_size(
        cx,
        ResizableSpec::new(size(crate::ui::s(960.), initial_h), size(crate::ui::s(640.), crate::ui::s(420.))),
        dialog_size,
        move |dialog, _, _| dialog.title(tr("Git-репозиторий")).child(view.clone()),
    );
}

/// Applies syntax highlighting through the isolated preview worker, with a
/// per-installation call budget and size limits for diff fragments.
struct DiffHighlighter {
    dark: bool,
    calls: Arc<AtomicUsize>,
}

impl DiffHighlighter {
    fn new(dark: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(crate::viewers::code::DIFF_MAX_CALLS));
        Self { dark, calls }
    }

    fn is_dark(&self) -> bool {
        self.dark
    }

    fn reset(&self) {
        self.calls
            .store(crate::viewers::code::DIFF_MAX_CALLS, Ordering::Relaxed);
    }

    fn build(&self) -> impl Fn(&str, &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> + Send + Sync + 'static {
        let dark = self.dark;
        let calls = self.calls.clone();
        move |language, text| {
            crate::viewers::code::highlight_language_fragment(text, language, dark, &calls)
                .into_iter()
                .map(|(range, [r, g, b], bold, italic)| {
                    let color = gpui_kit::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b));
                    (
                        range,
                        HighlightStyle {
                            color: Some(color.into()),
                            font_weight: bold.then_some(FontWeight::BOLD),
                            font_style: italic.then_some(FontStyle::Italic),
                            ..Default::default()
                        },
                    )
                })
                .collect()
        }
    }
}

/// Responsive layout tier driven by actual logical panel width (`panel_w / scale`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayoutMode {
    /// >= 820 logical px: side-by-side list + diff and full inline toolbars.
    Wide,
    /// 520..819 logical px: stacked vertical split and wrapped filter chips.
    Medium,
    /// < 520 logical px: single-column compact mode with diff back-navigation.
    Narrow,
}

impl LayoutMode {
    pub(super) fn from_logical_width(w: f32) -> Self {
        if w >= 820. {
            Self::Wide
        } else if w >= 520. {
            Self::Medium
        } else {
            Self::Narrow
        }
    }
}

pub struct GitModal {
    dir: PathBuf,
    embedded: bool,
    tab: Tab,
    /// Actual measured `(width, height)` in window px from the last paint pass.
    panel_size: std::rc::Rc<Cell<(f32, f32)>>,
    /// Live resized `(width, height)` of the host modal dialog surface, when opened via `open_at`.
    dialog_size: Option<std::rc::Rc<Cell<(f32, f32)>>>,
    summary: Arc<Mutex<Option<Arc<RepoSummary>>>>,
    load_error: Arc<Mutex<Option<String>>>,
    diff: Arc<Mutex<Option<Arc<DiffView>>>>,
    /// Count what was asked for, so a late answer to an old question is dropped.
    shown: Cell<u64>,
    refreshed: Cell<u64>,
    /// The repository check has answered at least once.
    loaded: Cell<bool>,
    /// Whether the repository is trusted; checked off the UI thread.
    trusted: Cell<Option<bool>>,
    shown_staged: usize,
    shown_unstaged: usize,
    diff_state: Entity<DiffState>,
    diff_highlighter: DiffHighlighter,
    output: Arc<Mutex<String>>,
    status_line: Arc<Mutex<(String, bool)>>,
    busy: Arc<AtomicBool>,
    commit_input: Entity<InputState>,
    branch_input: Entity<InputState>,
    more: more::More,
    _diff_sub: Subscription,
}

impl GitModal {
    /// Opens Git embedded inside a workspace tab (`git:///<folder>`).
    pub fn new_page(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(dir, window, cx);
        this.embedded = true;
        this
    }

    fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let summary = Arc::new(Mutex::new(None));
        let load_error = Arc::new(Mutex::new(None));
        let diff = Arc::new(Mutex::new(None));
        let output = Arc::new(Mutex::new(String::new()));
        let status_line = Arc::new(Mutex::new((String::new(), false)));
        let busy = Arc::new(AtomicBool::new(false));
        let commit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Сообщение коммита…")));
        let branch_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Имя новой ветки…")));
        let diff_highlighter = DiffHighlighter::new(cx.theme().mode.is_dark());
        let hl = diff_highlighter.build();
        let diff_state = cx.new(move |cx| DiffState::new([], cx).with_syntax_highlighter(hl));
        // A conflict resolved there shows the button that saves the file.
        let _diff_sub = cx.observe(&diff_state, |_, _, cx| cx.notify());
        let m = Self {
            dir,
            embedded: false,
            tab: Tab::Changes,
            panel_size: std::rc::Rc::new(Cell::new((0., 0.))),
            dialog_size: None,
            summary,
            load_error,
            diff,
            shown: Cell::new(0),
            refreshed: Cell::new(0),
            loaded: Cell::new(false),
            trusted: Cell::new(None),
            shown_staged: CHANGED_PAGE,
            shown_unstaged: CHANGED_PAGE,
            diff_state,
            diff_highlighter,
            output,
            status_line,
            busy,
            commit_input,
            branch_input,
            more: more::More::new(window, cx),
            _diff_sub,
        };
        m.refresh(cx);
        m
    }

    fn work_dir(&self) -> PathBuf {
        self.summary
            .lock().unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.root.clone())
            .unwrap_or_else(|| self.dir.clone())
    }

    pub(crate) fn refresh(&self, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let asked = self.refreshed.get() + 1;
        self.refreshed.set(asked);
        cx.spawn(async move |this, cx| {
            let (info, lists, trusted) = cx
                .background_executor()
                .spawn(async move {
                    let info = inspect_repo(&dir);
                    let lists = match &info {
                        Ok(Some(i)) => more::Lists::read(&i.root),
                        _ => more::Lists::default(),
                    };
                    let trusted = crate::gitcmd::repo_root(&dir).is_none_or(|r| crate::gitcmd::is_trusted(&r));
                    (info, lists, trusted)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.refreshed.get() != asked {
                    return;
                }
                match info {
                    Ok(info) => {
                        *this.summary.lock().unwrap_or_else(|e| e.into_inner()) = info.map(Arc::new);
                        *this.load_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    }
                    Err(e) => {
                        *this.summary.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        *this.load_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    }
                }
                this.loaded.set(true);
                this.trusted.set(Some(trusted));
                this.set_lists(lists, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_owned(&self, args: Vec<String>, read_only: bool, cx: &mut Context<Self>) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let dir = self.work_dir();
        let ask = crate::settings::General::get(cx).ui.feat_git_ask;
        let out_box = self.output.clone();
        let status_line = self.status_line.clone();
        let busy = self.busy.clone();
        let weak = cx.entity().downgrade();
        let preview = format!("git {}…", args.join(" "));
        *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (preview.clone(), false);
        *out_box.lock().unwrap_or_else(|e| e.into_inner()) = preview;
        cx.notify();

        cx.spawn(async move |_, cx| {
            // One refresh below re-reads the repository after the command.
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _activity = (!read_only).then(crate::ops::acquire_activity);
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    git_run_asking(&dir, &refs, read_only, ask)
                })
                .await;
            match res {
                Ok(s) => {
                    let full = if s.trim().is_empty() { tr("Готово").to_string() } else { s };
                    let first = full.lines().next().unwrap_or(tr("Готово")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = full;
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, false);
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or(tr("Ошибка")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = format!("{}:\n{e}", tr("Ошибка"));
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, true);
                }
            }
            busy.store(false, Ordering::SeqCst);
            let _ = weak.update(cx, |this, cx| {
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_git(&self, args: &[&str], read_only: bool, cx: &mut Context<Self>) {
        self.run_owned(args.iter().map(|s| (*s).to_string()).collect(), read_only, cx);
    }

    fn commit(&self, stage_all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.commit_input.read(cx).value().trim().to_string();
        if msg.is_empty() {
            *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) = (tr("Введите сообщение коммита.").into(), true);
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
        let input = self.commit_input.clone();
        let amend = self.more.amend;
        let weak = cx.entity().downgrade();
        *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (tr("Выполняется коммит…").into(), false);
        cx.notify();

        cx.spawn_in(window, async move |_, cx| {
            // The refresh in the update below reads the summary once.
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _activity = crate::ops::acquire_activity();
                    if stage_all
                        && let Err(e) = git_run(&dir, &["add", "-A"], false)
                    {
                        return Err(e);
                    }
                    let args: &[&str] = if amend { &["commit", "--amend", "-m", &msg] } else { &["commit", "-m", &msg] };
                    git_run(&dir, args, false)
                })
                .await;
            let ok = res.is_ok();
            match res {
                Ok(s) => {
                    let first = s.lines().next().unwrap_or(tr("Коммит создан")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = s;
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, false);
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or(tr("Ошибка коммита")).to_string();
                    *out_box.lock().unwrap_or_else(|e| e.into_inner()) = format!("{}:\n{e}", tr("Ошибка"));
                    *status_line.lock().unwrap_or_else(|e| e.into_inner()) = (first, true);
                }
            }
            busy.store(false, Ordering::SeqCst);
            let _ = cx.update(|window, cx| {
                if ok {
                    input.update(cx, |inp, cx| inp.set_value("", window, cx));
                }
                let _ = weak.update(cx, |this, cx| {
                    if ok {
                        this.hide();
                        this.more.amend = false;
                    }
                    this.refresh(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Switches between a new commit and replacing the last one, whose message
    /// is put into the empty field.
    fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.more.amend = !self.more.amend;
        cx.notify();
        let typed = self.commit_input.read(cx).value().trim().to_string();
        if !self.more.amend {
            // A new commit does not get the message of the old one.
            if self.more.old_message.take().is_some_and(|old| old == typed) {
                self.commit_input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            return;
        }
        if !typed.is_empty() {
            return;
        }
        let root = self.work_dir();
        cx.spawn_in(window, async move |this, cx| {
            let last = cx.background_executor().spawn(async move { git_data::message(&root, "HEAD") }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Ok(last) = last else { return };
                if this.more.amend && this.commit_input.read(cx).value().trim().is_empty() {
                    this.commit_input.update(cx, |input, cx| input.set_value(last.clone(), window, cx));
                    this.more.old_message = Some(last);
                }
            });
        })
        .detach();
    }

    fn create_branch(&self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.branch_input.read(cx).value().trim().to_string();
        if !crate::gitcmd::branch_name_precheck(&name) {
            *self.status_line.lock().unwrap_or_else(|e| e.into_inner()) =
                (tr("Введите корректное имя ветки без пробелов.").into(), true);
            cx.notify();
            return;
        }
        self.branch_input.update(cx, |inp, cx| inp.set_value("", window, cx));
        self.run_owned(vec!["checkout".into(), "-b".into(), name], false, cx);
    }

    /// Puts the changes shown away, and those still being read.
    fn hide(&self) {
        self.shown.set(self.shown.get() + 1);
        *self.diff.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Loads changes off the UI thread and shows them.
    fn show(&self, load: impl FnOnce(&Path) -> DiffView + Send + 'static, cx: &mut Context<Self>) {
        let root = self.work_dir();
        let asked = self.shown.get() + 1;
        self.shown.set(asked);
        cx.spawn(async move |this, cx| {
            let view = cx.background_executor().spawn(async move { load(&root) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.shown.get() != asked {
                    return;
                }
                this.set_diff_files(&view.files, cx);
                *this.diff.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(view));
                cx.notify();
            });
        })
        .detach();
    }

    fn set_diff_files(&mut self, files: &[DiffFile], cx: &mut Context<Self>) {
        let dark = cx.theme().mode.is_dark();
        let reinstall = self.diff_highlighter.is_dark() != dark;
        if reinstall {
            self.diff_highlighter = DiffHighlighter::new(dark);
        }
        self.diff_highlighter.reset();
        let hl = reinstall.then(|| self.diff_highlighter.build());
        let files = files.to_vec();
        self.diff_state.update(cx, |state, cx| {
            if let Some(hl) = hl {
                state.set_files(std::iter::empty::<DiffFile>(), cx);
                state.set_syntax_highlighter(hl, cx);
            }
            state.set_files(files, cx);
        });
    }

    fn show_file_diff(&self, path: String, staged: bool, untracked: bool, cx: &mut Context<Self>) {
        self.show(move |root| load_file_diff(root, &path, staged, untracked), cx);
    }

    /// Moves hunk `ix` of the file shown into the index, or out of it.
    fn move_hunk(&self, ix: usize, cx: &mut Context<Self>) {
        let Some(view) = self.diff.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let (Some((hunk, _)), Some(path)) = (view.hunks.get(ix).cloned(), view.path.clone()) else { return };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (root, asked) = (self.work_dir(), self.shown.get());
        cx.spawn(async move |this, cx| {
            let staged = view.staged;
            let done = cx
                .background_executor()
                .spawn(async move {
                    let _activity = crate::ops::acquire_activity();
                    git_data::apply_hunk(&root, &hunk, staged)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy.store(false, Ordering::SeqCst);
                let line = match done {
                    Ok(()) if staged => (tr("Фрагмент снят с индекса").to_string(), false),
                    Ok(()) => (tr("Фрагмент добавлен в индекс").to_string(), false),
                    Err(e) => (e.lines().next().unwrap_or(tr("Ошибка")).to_string(), true),
                };
                *this.status_line.lock().unwrap_or_else(|e| e.into_inner()) = line;
                this.refresh(cx);
                // Unless something else was opened meanwhile.
                if this.shown.get() == asked {
                    this.show_file_diff(path, staged, false, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_diff_panel(&self, view: &DiffView, cx: &mut Context<Self>) -> AnyElement {
        let h = self.more.room * if view.conflict.is_some() { 0.95 } else { 0.52 };
        self.render_diff_panel_sized(view, h, cx)
    }

    fn render_diff_panel_sized(&self, view: &DiffView, diff_h: f32, cx: &mut Context<Self>) -> AnyElement {
        self.render_diff_panel_inner(view, Some(diff_h), 0., cx)
    }

    /// Flexible-height diff panel used inside fixed-height responsive History/Blame/Stash containers.
    fn render_diff_panel_fill(&self, view: &DiffView, min_h: f32, cx: &mut Context<Self>) -> AnyElement {
        self.render_diff_panel_inner(view, None, min_h, cx)
    }

    fn render_diff_panel_inner(
        &self,
        view: &DiffView,
        fixed_h: Option<f32>,
        min_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (border, muted, bg) = (theme.border, theme.muted_foreground, theme.secondary);
        let split = self.diff_state.read(cx).mode() == DiffMode::Split;
        let resolved = view.conflict.is_some()
            && view.path.as_ref().is_some_and(|p| self.diff_state.read(cx).resolved_text(p).is_some());
        let weak = cx.entity().downgrade();
        let label = if view.staged { tr("Убрать фрагмент из индекса") } else { tr("Фрагмент в индекс") };
        let marks = view.hunks.iter().enumerate().map(|(i, (_, at))| DiffAnnotation::line(("git-hunk", i), at.clone()));
        let body = Diff::new(&self.diff_state)
            .size_full()
            .annotations(marks)
            .render_annotation(move |mark, _, _| {
                let ix = match mark.id() {
                    ElementId::NamedInteger(_, ix) => *ix as usize,
                    _ => usize::MAX,
                };
                let weak = weak.clone();
                h_flex().px_2().py_1().child(Button::new(mark.id().clone()).xsmall().label(label).on_click(
                    move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.move_hunk(ix, cx));
                    },
                ))
            });
        v_flex()
            .when(fixed_h.is_none(), |d| d.flex_1().min_h(px(min_h)))
            .border_1()
            .border_color(border)
            .rounded_md()
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::MEDIUM).child(view.title.clone()),
                    )
                    .when(resolved, |d| {
                        d.child(
                            Button::new("git-save-conflict")
                                .xsmall()
                                .primary()
                                .label(tr("Сохранить и отметить решённым"))
                                .on_click(cx.listener(|this, _, _, cx| this.save_conflict(cx))),
                        )
                    })
                    .when(!view.files.is_empty() && view.conflict.is_none(), |d| {
                        d.child(
                            Button::new("git-diff-split")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::Columns2)
                                .selected(split)
                                .label(tr("Рядом"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.diff_state.update(cx, |state, cx| {
                                        let split = state.mode() == DiffMode::Split;
                                        state.set_mode(if split { DiffMode::Unified } else { DiffMode::Split }, cx);
                                    });
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        crate::ui::icon_close_btn("git-diff-close", tr("Закрыть просмотр")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.hide();
                                cx.notify();
                            },
                        )),
                    ),
            )
            .when_some(view.note.clone(), |d, note| {
                d.child(div().flex_shrink_0().p_2().text_xs().text_color(muted).child(note))
            })
            .when(!view.files.is_empty(), |d| {
                d.child(match fixed_h {
                    Some(diff_h) => div().h(px(diff_h)).text_xs().child(body),
                    None => div().flex_1().min_h_0().text_xs().child(body),
                })
            })
            .into_any_element()
    }

    /// Compact back-to-list header shown above a diff in narrow (`< 520 px`) mode.
    fn render_diff_back_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                Button::new("git-diff-back")
                    .xsmall()
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(tr("Назад к списку"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hide();
                        this.more.clear_picked();
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

fn status_color(c: char, cx: &App) -> Hsla {
    let t = cx.theme();
    match c {
        'M' => t.warning,
        'A' | '?' => t.success,
        'D' | 'U' => t.danger,
        _ => t.info,
    }
}

impl Render for GitModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        if self.diff_highlighter.is_dark() != dark {
            self.diff_highlighter = DiffHighlighter::new(dark);
            let hl = self.diff_highlighter.build();
            let state = self.diff_state.clone();
            cx.defer(move |cx| {
                state.update(cx, |state, cx| state.set_syntax_highlighter(hl, cx));
            });
        }
        let scale = crate::ui::scale();
        let (measured_w, measured_h) = self.panel_size.get();
        let (dialog_w, dialog_h) = self.dialog_size.as_ref().map(|c| c.get()).unwrap_or((0., 0.));
        let viewport = window.viewport_size();
        let panel_w = if measured_w >= 100. {
            measured_w
        } else if dialog_w >= 100. {
            dialog_w
        } else if self.embedded {
            f32::from(viewport.width)
        } else {
            f32::from(viewport.width).min(crate::ui::sf(980.))
        };
        // Embedded panes read their parent-constrained height from `measured_h`;
        // resizable modal dialogs read the live surface height directly from the
        // dialog's `ResizeState` so manual vertical resize updates `room` immediately
        // without any content-to-height feedback loop.
        let (panel_h, base_taken) = if self.embedded && measured_h >= 120. {
            (measured_h, 220.)
        } else if !self.embedded && dialog_h >= 240. {
            (dialog_h, 225.)
        } else {
            (f32::from(viewport.height), if self.embedded { 220. } else { 310. })
        };
        let layout = LayoutMode::from_logical_width(panel_w / scale);
        self.more.layout = layout;
        self.more.inner_w = (panel_w - crate::ui::sf(24.)).max(crate::ui::sf(240.));
        let chrome_extra = if self.more.lists.pending.is_some() { 96. } else { 0. }
            + if self.more.has_confirm() { 44. } else { 0. }
            + if layout == LayoutMode::Narrow { 52. } else { 0. };
        let taken = base_taken + chrome_extra;
        self.more.room = (panel_h - crate::ui::sf(taken)).max(crate::ui::sf(180.));
        let room = self.more.room;
        let theme = cx.theme();
        let (fg, muted, border, hover, secondary, primary, danger, warning) = (
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.list_hover,
            theme.secondary,
            theme.primary,
            theme.danger,
            theme.warning,
        );
        let summary = self.summary.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let load_error = self.load_error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let diff = self.diff.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.more.sync_search(window, cx);
        let out = self.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (status_msg, status_err) = self.status_line.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let busy = self.busy.load(Ordering::Relaxed);
        let loaded = self.loaded.get();
        let trusted = self.trusted.get().unwrap_or(true);

        let Some(repo) = summary else {
            if !loaded {
                return v_flex()
                    .gap_3()
                    .child(div().text_sm().child(tr("Загрузка…")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(self.dir.to_string_lossy().into_owned()),
                    )
                    .into_any_element();
            }
            if let Some(err) = load_error {
                return v_flex()
                    .gap_3()
                    .child(div().text_sm().child(tr("Не удалось прочитать состояние репозитория")))
                    .child(div().text_xs().text_color(danger).child(err))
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
                                Button::new("git-refresh-error")
                                    .small()
                                    .primary()
                                    .label(tr("Обновить состояние"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            )
                            .when(!self.embedded, |d| {
                                d.child(
                                    Button::new("git-close-error")
                                        .small()
                                        .label(tr("Закрыть"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                            }),
                    )
                    .into_any_element();
            }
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
                        .when(!self.embedded, |d| {
                            d.child(
                                Button::new("git-close-empty")
                                    .small()
                                    .label(tr("Закрыть"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                        }),
                )
                .into_any_element();
        };

        let mut header_bar = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .px_2()
                            .py(crate::ui::s(2.))
                            .rounded_md()
                            .bg(secondary)
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(Icon::new(Lucide::GitBranch).size_3().text_color(warning))
                            .child(repo.branch.clone()),
                    )
                    .child(div().text_xs().text_color(muted).truncate().child(format!(
                        "↑{} ↓{} · {}: {}",
                        repo.ahead,
                        repo.behind,
                        tr("изменений"),
                        repo.dirty
                    ))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("git-fetch")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::Download)
                            .label(tr("Получить"))
                            .tooltip("git fetch --all --prune")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["fetch", "--all", "--prune"], false, cx);
                            })),
                    )
                    .child(
                        Button::new("git-pull")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::ArrowDown)
                            .label(tr("Подтянуть"))
                            .tooltip("git pull --rebase")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["pull", "--rebase"], false, cx);
                            })),
                    )
                    .child(
                        Button::new("git-push")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::ArrowUp)
                            .selected(repo.ahead > 0)
                            .label(tr("Отправить"))
                            .tooltip("git push")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_git(&["push"], false, cx);
                            })),
                    )
                    .when(repo.dirty > 0, |d| {
                        d.child(
                            Button::new("git-stash")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::Archive)
                                .named_tooltip(tr("Отложить"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git(&["stash", "push", "-u"], false, cx);
                                })),
                        )
                    })
                    .when(repo.stash_count > 0, |d| {
                        d.child(
                            Button::new("git-stash-pop")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::PackageOpen)
                                .named_tooltip(tr("Вернуть отложенное"))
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
                                .ghost()
                                .icon(Lucide::ExternalLink)
                                .label(label)
                                .tooltip(tip)
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .child(div().w(px(1.)).h(crate::ui::s(14.)).bg(border))
                    .child(
                        Button::new("git-refresh")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::RefreshCw)
                            .named_tooltip(tr("Обновить состояние"))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            );
        if busy {
            header_bar = header_bar.opacity(0.75);
        }

        let trust_banner = (!trusted).then(|| {
            h_flex()
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .rounded_md()
                .bg(secondary)
                .border_1()
                .border_color(warning.opacity(0.5))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .min_w_0()
                        .child(Icon::new(Lucide::ShieldCheck).size_3p5().text_color(warning))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(tr("Репозиторий не доверен: хуки и автостатус отключены")),
                        ),
                )
                .child(
                    Button::new("git-trust")
                        .xsmall()
                        .label(tr("Доверять"))
                        .tooltip(tr("Разрешить хуки и фильтры репозитория и автоматический статус git в списке файлов"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let dir = this.dir.clone();
                            cx.spawn(async move |this, cx| {
                                let done = cx
                                    .background_spawn(async move {
                                        let _activity = crate::ops::acquire_activity();
                                        crate::gitcmd::trust(&dir).is_ok()
                                    })
                                    .await;
                                if done {
                                    let _ = this.update(cx, |this, cx| {
                                        this.refresh(cx);
                                        cx.notify();
                                    });
                                }
                            })
                            .detach();
                        })),
                )
        });

        let tab_btn = |id: &'static str, label: &'static str, count: Option<usize>, tab: Tab, active: bool, cx: &mut Context<Self>| {
            let count = count.filter(|&n| n > 0);
            h_flex()
                .id(id)
                .role(Role::Tab)
                .aria_selected(active)
                .h_full()
                .px_1()
                .gap_1()
                .items_center()
                .text_xs()
                .cursor_pointer()
                .border_b_2()
                .when(active, |d| d.font_weight(FontWeight::SEMIBOLD).text_color(fg).border_color(primary))
                .when(!active, |d| d.text_color(muted).border_color(transparent_black()).hover(move |s| s.text_color(fg)))
                .child(label)
                .when_some(count, |d, n| d.child(div().text_color(muted).child(n.to_string())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.tab != tab {
                        this.hide();
                    }
                    this.tab = tab;
                    if tab == Tab::History {
                        let file = this.more.history_file();
                        this.show_history(file, cx);
                    } else if tab == Tab::TimeMachine {
                        this.open_time_machine(None, cx);
                    }
                    cx.notify();
                }))
        };

        let tabs_bar = h_flex()
            .id("git-tabs-bar")
            .h(crate::ui::s(32.))
            .gap_3()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(border)
            .items_center()
            .child(tab_btn("git-tab-changes", tr("Изменения"), Some(repo.dirty), Tab::Changes, self.tab == Tab::Changes, cx))
            .child(tab_btn("git-tab-history", tr("История"), None, Tab::History, self.tab == Tab::History, cx))
            .child(tab_btn("git-tab-timemachine", tr("Машина времени"), None, Tab::TimeMachine, self.tab == Tab::TimeMachine, cx))
            .child(tab_btn("git-tab-branches", tr("Ветки"), Some(repo.branches.len()), Tab::Branches, self.tab == Tab::Branches, cx))
            .child(tab_btn("git-tab-stashes", tr("Отложенное"), Some(self.more.lists.stashes.len()), Tab::Stashes, self.tab == Tab::Stashes, cx))
            .child(tab_btn("git-tab-tags", tr("Теги"), Some(self.more.lists.tags.len()), Tab::Tags, self.tab == Tab::Tags, cx))
            .child(tab_btn("git-tab-trees", tr("Рабочие копии"), Some(self.more.lists.trees.len()), Tab::Trees, self.tab == Tab::Trees, cx))
            .when(self.more.blame.is_some(), |d| {
                d.child(tab_btn("git-tab-blame", tr("Авторы строк"), None, Tab::Blame, self.tab == Tab::Blame, cx))
            })
            .child(tab_btn("git-tab-output", tr("Вывод"), None, Tab::Output, self.tab == Tab::Output, cx));

        let body: AnyElement = match self.tab {
            Tab::Changes => {
                let staged = &repo.staged;
                let unstaged = &repo.unstaged;
                let (staged_visible, staged_more) = capped_window(staged.len(), self.shown_staged);
                let (unstaged_visible, unstaged_more) = capped_window(unstaged.len(), self.shown_unstaged);
                let list_h = px(if diff.is_some() {
                    (room * 0.36).max(crate::ui::sf(110.))
                } else {
                    (room - crate::ui::sf(56.)).max(crate::ui::sf(120.))
                });
                let has_staged = !staged.is_empty();
                let no_conflicts = self.more.lists.conflicts.is_empty();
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
                                .children(staged.iter().take(staged_visible).enumerate().map(|(i, ch)| {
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
                                                .w(crate::ui::s(16.))
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(status_color(ch.status, cx))
                                                .child(ch.status.to_string()),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().text_xs().child(ch.path.clone()))
                                        .child(
                                            Button::new(("git-unstage", i))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Minus)
                                                .named_tooltip(tr("Убрать из индекса"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.run_owned(
                                                        vec!["reset".into(), "HEAD".into(), "--".into(), git_data::literal(&p_unstage)],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                }))
                                .when(staged_more > 0, |d| {
                                    d.child(
                                        h_flex().justify_center().py_1().child(
                                            Button::new("git-st-more")
                                                .xsmall()
                                                .ghost()
                                                .label(trf(
                                                    "Показать ещё: {}",
                                                    &[&staged_more.min(CHANGED_PAGE)],
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shown_staged += CHANGED_PAGE;
                                                    cx.notify();
                                                })),
                                        ),
                                    )
                                }),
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
                                        .when(no_conflicts, |d| d.child(
                                            Button::new("git-stage-all")
                                                .xsmall()
                                                .ghost()
                                                .label(tr("Добавить все"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.run_git(&["add", "-A"], false, cx);
                                                })),
                                        )),
                                )
                                .children(unstaged.iter().take(unstaged_visible).enumerate().map(|(i, ch)| {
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
                                                .w(crate::ui::s(16.))
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(status_color(ch.status, cx))
                                                .child(if ch.status == '?' { "U".into() } else { ch.status.to_string() }),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().text_xs().child(ch.path.clone()))
                                        .when(!untracked, |row| {
                                            row.child(
                                                Button::new(("git-disc", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(Lucide::Undo2)
                                                    .named_tooltip(tr("Откатить изменения"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let path = p_disc.clone();
                                                        this.ask_first(
                                                            trf("Отменить несохранённые в Git изменения файла {}?", &[&path]),
                                                            move |this, cx| {
                                                                let spec = git_data::literal(&path);
                                                                this.run_owned(vec!["checkout".into(), "--".into(), spec], false, cx)
                                                            },
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new(("git-stage", i))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Plus)
                                                .named_tooltip(tr("Добавить в индекс"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.run_owned(
                                                        vec!["add".into(), "--".into(), git_data::literal(&p_stage)],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                }))
                                .when(unstaged_more > 0, |d| {
                                    d.child(
                                        h_flex().justify_center().py_1().child(
                                            Button::new("git-us-more")
                                                .xsmall()
                                                .ghost()
                                                .label(trf(
                                                    "Показать ещё: {}",
                                                    &[&unstaged_more.min(CHANGED_PAGE)],
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shown_unstaged += CHANGED_PAGE;
                                                    cx.notify();
                                                })),
                                        ),
                                    )
                                }),
                        )
                    });

                let resolving = diff.as_deref().is_some_and(|d| d.conflict.is_some());
                let amend = self.more.amend;
                // Its replacement would differ from what others already have.
                let sent = amend && repo.ahead == 0 && repo.branches.iter().any(|b| b.current && !b.upstream.is_empty());
                let amend_and_commit_btns = h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("git-amend")
                            .small()
                            .ghost()
                            .selected(amend)
                            .label(tr("Исправить последний"))
                            .tooltip(tr("Заменить последний коммит вместо нового (git commit --amend)"))
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_amend(window, cx))),
                    )
                    .when(amend && !has_staged, |d| {
                        d.child(Button::new("git-commit-amend").small().primary().label(tr("Коммит")).on_click(
                            cx.listener(|this, _, window, cx| this.commit(false, window, cx)),
                        ))
                    })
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
                    .when(!amend && !has_staged && has_unstaged, |d| {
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
                let commit_bar: AnyElement = if layout == LayoutMode::Narrow {
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .child(div().w_full().min_w_0().child(Input::new(&self.commit_input)))
                        .child(amend_and_commit_btns)
                        .into_any_element()
                } else {
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w(crate::ui::s(180.)).child(Input::new(&self.commit_input)))
                        .child(amend_and_commit_btns)
                        .into_any_element()
                };

                let narrow_diff_only = layout == LayoutMode::Narrow && diff.is_some();
                v_flex()
                    .gap_2()
                    .when(!resolving && !narrow_diff_only, |d| d.child(files_box))
                    .when(narrow_diff_only && !resolving, |d| d.child(self.render_diff_back_bar(cx)))
                    .when_some(diff.as_deref(), |d, dv| {
                        let panel = if narrow_diff_only {
                            let h = (self.more.room - crate::ui::sf(36.)).max(crate::ui::sf(200.));
                            self.render_diff_panel_sized(dv, h, cx)
                        } else {
                            self.render_diff_panel(dv, cx)
                        };
                        d.child(panel)
                    })
                    .when(no_conflicts, |d| d.child(commit_bar))
                    .when(sent, |d| {
                        d.child(div().text_xs().text_color(danger).child(tr(
                            "Последний коммит уже отправлен: после исправления обычная отправка не пройдёт.",
                        )))
                    })
                    .into_any_element()
            }

            Tab::History => self.render_history(diff.as_deref(), cx),
            Tab::TimeMachine => self.render_time_machine(cx),
            Tab::Stashes => self.render_stashes(diff.as_deref(), cx),
            Tab::Tags => self.render_tags(cx),
            Tab::Trees => self.render_trees(cx),
            Tab::Blame => self.render_blame(diff.as_deref(), cx),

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
                            .h(px(room - crate::ui::sf(40.)))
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
                                                .label(tr("Слить"))
                                                .tooltip("git merge")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.run_owned(
                                                        vec!["merge".into(), name_mg.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            crate::ui::icon_close_btn(("git-dl", i), tr("Удалить ветку")).on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.run_owned(
                                                        vec!["branch".into(), "-d".into(), name_dl.clone()],
                                                        false,
                                                        cx,
                                                    );
                                                }),
                                            ),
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
                                this.run_git(&["status", "-sb", crate::gitcmd::IGNORE_SUBMODULES], true, cx);
                            })),
                    ),
                )
                .child(
                    div()
                        .id("git-out")
                        .h(px(room - crate::ui::sf(30.)))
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

        let root = v_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(header_bar)
            .children(trust_banner)
            .children(self.render_confirm(cx))
            .children(self.render_pending(cx))
            .child(tabs_bar)
            .child(body)
            .child(crate::ui::dialog_footer_row(
                Some(
                    div()
                        .text_color(if status_err { danger } else { muted })
                        .child(if status_msg.is_empty() {
                            trf("Корень: {}", &[&repo.root.to_string_lossy()])
                        } else {
                            status_msg
                        })
                        .into_any_element(),
                ),
                if self.embedded {
                    Vec::new()
                } else {
                    vec![Button::new("git-close")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element()]
                },
            ));
        let size_cell = self.panel_size.clone();
        let weak_self = cx.entity().downgrade();
        let track_height = self.embedded;
        let measurer = canvas(
            move |bounds, window, cx| {
                let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let (pw, ph) = size_cell.get();
                let changed = (pw - w).abs() >= 1.0 || (track_height && (ph - h).abs() >= 1.0);
                if changed {
                    size_cell.set((w, if track_height { h } else { ph }));
                    let weak = weak_self.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        if self.embedded {
            div()
                .relative()
                .size_full()
                .child(measurer)
                .child(div().id("git-page-scroll").size_full().p_3().overflow_y_scroll().child(root))
                .into_any_element()
        } else {
            div().relative().w_full().child(measurer).child(root).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DiffSide, FileChange, hunk_end, inspect_repo, load_file_diff, normalize_remote_url, parse_porcelain_z,
        run_git_output,
    };

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn git_page_uri_roundtrip() {
        let dir = if cfg!(windows) {
            std::path::PathBuf::from(r"C:\work\folderfox")
        } else {
            std::path::PathBuf::from("/tmp/repo")
        };
        let uri = super::page(&dir);
        assert!(super::is_page(&uri));
        assert_eq!(super::target(&uri), Some(dir));
        assert!(super::title(&uri).starts_with("Git: "));
        assert!(!super::is_page(std::path::Path::new("/tmp/repo")));
    }

    #[test]
    fn the_git_window_runs_nothing_from_a_submodule() {
        let trap = crate::gitcmd::submodule_trap::Trap::new();
        let repo = inspect_repo(&trap.repo).unwrap().unwrap();
        assert_eq!(repo.unstaged, vec![FileChange { status: 'M', path: "top".into(), untracked: false }]);
        assert!(repo.staged.is_empty() && !trap.sprung());
    }

    #[test]
    fn a_failing_git_status_is_an_error_not_a_clean_repo() {
        let dir = std::env::temp_dir().join(format!(
            "folderfox-badgit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // `.git` exists (so this looks like a repository) but git cannot run status.
        std::fs::write(dir.join(".git"), "gitdir: /nonexistent/folderfox.git\n").unwrap();
        let result = inspect_repo(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_err(), "status failure must be an error: {result:?}");
    }

    #[test]
    fn a_hung_git_command_is_killed_after_the_timeout() {
        let cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "20", "127.0.0.1"]);
            c
        } else {
            let mut c = std::process::Command::new("sleep");
            c.arg("10");
            c
        };
        let started = std::time::Instant::now();
        let err = run_git_output(cmd, Some(std::time::Duration::from_millis(150))).unwrap_err();
        let elapsed = started.elapsed();
        assert!(!err.is_empty());
        assert!(elapsed < std::time::Duration::from_secs(3), "{elapsed:?}");
    }

    #[test]
    fn finds_the_line_under_a_hunk() {
        let end = |h: &str| hunk_end(format!("--- a/f\n+++ b/f\n{h}\n").as_bytes());
        assert_eq!(end("@@ -1,3 +4,5 @@ fn x"), Some((DiffSide::Modified, 8)));
        assert_eq!(end("@@ -1 +1 @@"), Some((DiffSide::Modified, 1)));
        assert_eq!(end("@@ -2,3 +1,0 @@"), Some((DiffSide::Original, 4)));
        assert_eq!(end("no hunk"), None);
    }

    #[test]
    fn a_new_file_is_shown_as_added() {
        let dir = std::env::temp_dir().join(format!("folderfox-newfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a b.txt"), "one\r\ntwo").unwrap();
        std::fs::write(dir.join("bin"), [0u8, 1]).unwrap();
        let view = load_file_diff(&dir, "a b.txt", false, true);
        assert!(view.note.is_none() && view.files.len() == 1 && view.files[0].additions() == 2 && view.hunks.is_empty());
        assert!(load_file_diff(&dir, "bin", false, true).files.is_empty());
        assert!(load_file_diff(&dir, "gone", false, true).note.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cap_windows_for_large_changed_lists() {
        use super::capped_window;
        assert_eq!(capped_window(10_000, 250), (250, 9_750));
        assert_eq!(capped_window(10_000, 500), (500, 9_500));
        assert_eq!(capped_window(3, 250), (3, 0));
        assert_eq!(capped_window(0, 250), (0, 0));
    }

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
        assert_eq!(parse_porcelain_z(b"UU a\0AA b\0DU c\0UD d\0DD e\0"), (vec![], vec![]));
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
    fn parses_worktree_renames_and_intent_to_add() {
        // ` R new\0old\0` is a worktree rename (the old path must be consumed),
        // ` A` is an intent-to-add file from `git add -N`.
        let (staged, unstaged) = parse_porcelain_z(b" R new_name.rs\0old_name.rs\0 A intent.txt\0");
        assert!(staged.is_empty(), "staged: {staged:?}");
        assert_eq!(
            unstaged,
            vec![
                FileChange { status: 'R', path: "new_name.rs".into(), untracked: false },
                FileChange { status: 'A', path: "intent.txt".into(), untracked: false },
            ]
        );
        // A copy in the worktree consumes its source the same way.
        let (staged, unstaged) = parse_porcelain_z(b" C copy.rs\0source.rs\0 R moved.rs\0from.rs\0");
        assert!(staged.is_empty());
        assert_eq!(
            unstaged,
            vec![
                FileChange { status: 'C', path: "copy.rs".into(), untracked: false },
                FileChange { status: 'R', path: "moved.rs".into(), untracked: false },
            ]
        );
    }
}
