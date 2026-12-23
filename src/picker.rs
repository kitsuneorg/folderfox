//! `folderfox --pick` (request JSON on stdin): the file-chooser window used by the portal backend.
//! The normal workspace with a bar under it; prints one JSON line to stdout
//! (`PickResult`) and exits. Closing the window means "cancelled".

use crate::ui::CenteredDialog as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fs;
use crate::i18n::{tr, trf};
#[cfg(target_os = "linux")]
use crate::portal::{Filter, Mode, PickRequest, PickResult, path_to_uri, safe_file_name};
use crate::workspace::Workspace;

/// Whether `name` is a single safe file name on Windows: no path separators,
/// reserved characters or control characters, no trailing dot or space, and
/// not a DOS device name (including with an extension like `NUL.txt`).
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn safe_windows_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    if name.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return false;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(suffix) = stem.strip_prefix(prefix)
            && matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        {
            return false;
        }
    }
    true
}

#[cfg(not(target_os = "linux"))]
mod types {
    use serde::{Deserialize, Serialize};
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    pub struct Filter {
        pub name: String,
        pub patterns: Vec<(u32, String)>,
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Mode {
        #[default]
        Open,
        Save,
        SaveFiles,
    }
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct PickRequest {
        pub mode: Mode,
        pub title: String,
        pub app_id: String,
        pub accept_label: String,
        pub multiple: bool,
        pub directory: bool,
        pub filters: Vec<Filter>,
        pub current_filter: Option<usize>,
        pub current_name: String,
        pub current_folder: String,
        pub current_file: String,
        pub files: Vec<String>,
    }
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct PickResult {
        pub uris: Vec<String>,
        pub cancelled: bool,
        pub filter: Option<usize>,
    }
    pub fn path_to_uri(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }
    pub fn safe_file_name(n: &str) -> bool {
        super::safe_windows_name(n)
    }
}
#[cfg(not(target_os = "linux"))]
pub use types::{Filter, Mode, PickRequest, PickResult, path_to_uri, safe_file_name};

#[cfg(windows)]
static WIN_PIPE_OUT: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

static ACTIVE: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);

/// True while this process is a file-chooser window.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

struct PickerHandle(WeakEntity<PickerRoot>);
impl Global for PickerHandle {}

/// Called by a pane when files are opened (double-click / Enter). Returns
/// true when the chooser took them.
pub fn try_activate(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) -> bool {
    if !active() {
        return false;
    }
    let Some(h) = cx.try_global::<PickerHandle>().and_then(|h| h.0.upgrade()) else { return true };
    // The pane or the workspace calling this is being updated, and the answer
    // reads both.
    window.defer(cx, move |window, cx| h.update(cx, |root, cx| root.activated(paths, window, cx)));
    true
}

// ---- pure helpers ---------------------------------------------------------

/// Lowercased glob patterns of a filter (MIME types mapped to extensions).
/// `None` means "everything" (a bare `*` or an unknown MIME type).
pub fn filter_globs(f: &Filter) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for (kind, pat) in &f.patterns {
        if *kind == 0 {
            let p = simplify_glob(&pat.to_lowercase());
            if p == "*" {
                return None;
            }
            out.push(p);
        } else {
            out.extend(mime_globs(pat)?.iter().map(|e| format!("*.{e}")));
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn mime_globs(mime: &str) -> Option<&'static [&'static str]> {
    Some(match mime.to_lowercase().as_str() {
        "image/*" => &["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "tif", "tiff", "avif", "heic", "jxl", "jp2", "ico"],
        "image/png" => &["png"],
        "image/jpeg" => &["jpg", "jpeg", "jpe"],
        "image/gif" => &["gif"],
        "image/webp" => &["webp"],
        "image/svg+xml" => &["svg"],
        "image/bmp" => &["bmp"],
        "image/tiff" => &["tif", "tiff"],
        "audio/*" => &["mp3", "flac", "ogg", "opus", "wav", "m4a", "aac", "wma"],
        "audio/mpeg" => &["mp3"],
        "audio/flac" => &["flac"],
        "audio/ogg" => &["ogg", "opus"],
        "video/*" => &["mp4", "mkv", "webm", "avi", "mov", "wmv", "m4v"],
        "video/mp4" => &["mp4", "m4v"],
        "video/x-matroska" => &["mkv"],
        "video/webm" => &["webm"],
        "text/plain" => &["txt", "log", "md"],
        "text/html" => &["html", "htm"],
        "text/csv" => &["csv"],
        "text/markdown" => &["md"],
        "application/pdf" => &["pdf"],
        "application/json" => &["json"],
        "application/zip" => &["zip"],
        "application/x-tar" => &["tar"],
        "application/gzip" => &["gz"],
        "application/x-7z-compressed" => &["7z"],
        "application/xml" | "text/xml" => &["xml"],
        _ => return None,
    })
}

/// `[jJ]` style classes of one letter collapse to that letter (patterns are
/// lowercased first), so `*.[jJ][pP][gG]` becomes `*.jpg`.
fn simplify_glob(p: &str) -> String {
    let chars: Vec<char> = p.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == ']')
        {
            let class = &chars[i + 1..i + 1 + end];
            if !class.is_empty() && class.iter().all(|&c| c == class[0]) && class[0].is_alphanumeric() {
                out.push(class[0]);
                i += end + 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Matches one non-`*` pattern item at the start of `text`; returns the
/// number of pattern chars consumed.
fn glob_item(pat: &[char], text: &[char]) -> Option<usize> {
    let c = *text.first()?;
    match pat[0] {
        '?' => Some(1),
        '[' => {
            let Some(end) = pat[1..].iter().position(|&c| c == ']') else {
                return (c == '[').then_some(1);
            };
            let class = &pat[1..1 + end];
            let (neg, class) = match class.first() {
                Some('!') | Some('^') => (true, &class[1..]),
                _ => (false, class),
            };
            let mut hit = false;
            let mut i = 0;
            while i < class.len() {
                if i + 2 < class.len() && class[i + 1] == '-' {
                    hit |= class[i] <= c && c <= class[i + 2];
                    i += 3;
                } else {
                    hit |= class[i] == c;
                    i += 1;
                }
            }
            (hit != neg).then_some(end + 2)
        }
        p => (p == c).then_some(1),
    }
}

/// `*`, `?` and `[...]` matching on already lowercased input. Iterative with
/// single-star backtracking: O(pattern * text) worst case.
pub fn glob_match(pat: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pat.len() && pat[p] == '*' {
            star = Some((p + 1, t));
            p += 1;
        } else if p < pat.len()
            && let Some(n) = glob_item(&pat[p..], &text[t..])
        {
            p += n;
            t += 1;
        } else if let Some((sp, st)) = star {
            p = sp;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

/// Does `name` pass the filter?
pub fn filter_accepts(f: &Filter, name: &str) -> bool {
    let Some(globs) = filter_globs(f) else { return true };
    let text: Vec<char> = name.to_lowercase().chars().collect();
    globs.iter().any(|g| glob_match(&g.chars().collect::<Vec<_>>(), &text))
}

/// `name` with the extension of filter `to`: an extension of another offered
/// type is replaced, anything else after a dot belongs to the name.
pub fn name_for_filter(name: &str, to: &Filter, all: &[Filter]) -> String {
    let name = name.trim();
    let exts = |f: &Filter| -> Vec<String> {
        filter_globs(f)
            .unwrap_or_default()
            .iter()
            .filter_map(|g| g.strip_prefix("*.").filter(|e| !e.is_empty() && !e.contains(['*', '?', '['])))
            .map(str::to_string)
            .collect()
    };
    let Some(ext) = exts(to).into_iter().next() else { return name.to_string() };
    if name.is_empty() || filter_accepts(to, name) {
        return name.to_string();
    }
    // The longest one first: "a.tar.gz" loses ".tar.gz", not ".gz".
    let lower = name.to_lowercase();
    let known = all
        .iter()
        .flat_map(exts)
        .filter(|e| lower.ends_with(&format!(".{e}")) && lower.len() > e.len() + 1)
        .max_by_key(|e| e.len());
    // Extensions are ASCII, so the cut is at the same place in `name`.
    let stem = known
        .filter(|e| e.is_ascii())
        .and_then(|e| name.get(..name.len() - e.len() - 1))
        .unwrap_or(name);
    format!("{stem}.{ext}")
}

/// Text for the pane's mask filter (`*.jpg; *.png`), if it can express the filter.
pub fn pane_mask(f: &Filter) -> String {
    match filter_globs(f) {
        Some(g) if g.iter().all(|p| !p.contains(['[', ' ', ',', ';'])) => g.join("; "),
        _ => String::new(),
    }
}

/// JSON line for stdout.
pub fn reply_line(r: &PickResult) -> String {
    serde_json::to_string(r).unwrap_or_else(|_| "{\"cancelled\":true}".into())
}

fn is_real_dir(p: &Path) -> bool {
    !fs::is_home(p) && !fs::is_shell_path(p) && p.is_dir()
}

/// Folder to start in: the request's, else the folder of `current_file`,
/// else the last one of the main window, else home.
fn start_folder(req: &PickRequest) -> PathBuf {
    let pinned = load_app_pin(&req.app_id).unwrap_or_default();
    let cand = [
        pinned,
        PathBuf::from(&req.current_folder),
        Path::new(&req.current_file).parent().map(Path::to_path_buf).unwrap_or_default(),
        crate::session::load().and_then(|s| s.tabs.first().map(|t| t.left.clone())).unwrap_or_default(),
    ];
    cand.into_iter()
        .find(|p| !p.as_os_str().is_empty() && is_real_dir(p))
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Result of validating a file selection off the UI thread.
enum OpenCheck {
    Accept(Vec<PathBuf>),
    Navigate(PathBuf),
    Notify(String),
}

fn check_open_paths(
    paths: Vec<PathBuf>,
    multiple: bool,
    filter: Option<Filter>,
    navigate_single_dir: bool,
) -> OpenCheck {
    if navigate_single_dir && paths.len() == 1 && paths[0].is_dir() {
        return OpenCheck::Navigate(paths[0].clone());
    }
    let mut paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
    if paths.is_empty() {
        return OpenCheck::Notify(tr("Выберите файл").to_string());
    }
    if !multiple {
        paths.truncate(1);
    }
    if let Some(f) = filter.as_ref()
        && let Some(bad) = paths
            .iter()
            .find(|p| !filter_accepts(f, &p.file_name().unwrap_or_default().to_string_lossy()))
    {
        let name = bad.file_name().unwrap_or_default().to_string_lossy().into_owned();
        return OpenCheck::Notify(trf("«{}» не подходит под фильтр", &[&name]));
    }
    OpenCheck::Accept(paths)
}

#[derive(Clone)]
struct TargetInputs {
    directory: bool,
    selected: Option<PathBuf>,
    pane_path: PathBuf,
}

fn target_folder_checked(inputs: TargetInputs) -> Option<PathBuf> {
    if inputs.directory
        && let Some(one) = inputs.selected.as_ref()
        && one.is_dir()
    {
        return Some(one.clone());
    }
    is_real_dir(&inputs.pane_path).then_some(inputs.pane_path)
}

/// Result of validating save targets off the UI thread.
enum SaveCheck {
    InvalidName,
    DirIsFile(String),
    Clean(Vec<PathBuf>),
    Exists { targets: Vec<PathBuf>, existing: Vec<String> },
}

fn check_save_targets(dir: PathBuf, names: Vec<String>) -> SaveCheck {
    let targets: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
    if names.iter().any(|n| !safe_file_name(n))
        || targets.iter().any(|t| t.parent() != Some(dir.as_path()))
    {
        return SaveCheck::InvalidName;
    }
    if let Some(d) = targets.iter().find(|t| t.is_dir()) {
        let n = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
        return SaveCheck::DirIsFile(n);
    }
    let existing: Vec<String> = targets
        .iter()
        .filter(|t| std::fs::symlink_metadata(t).is_ok())
        .map(|t| t.to_string_lossy().into_owned())
        .collect();
    if existing.is_empty() {
        SaveCheck::Clean(targets)
    } else {
        SaveCheck::Exists { targets, existing }
    }
}

fn emit(r: &PickResult) {
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    #[cfg(windows)]
    {
        if let Ok(mut guard) = WIN_PIPE_OUT.lock()
            && let Some(mut pipe) = guard.take()
        {
            let resp = folderfox_dialog::proto::DialogResponse {
                cancelled: r.cancelled,
                paths: r.uris.clone(),
                filter_index: r.filter.map_or(1, |i| i as u32 + 1),
            };
            let _ = folderfox_dialog::proto::write_frame(&mut pipe, &resp);
            return;
        }
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", reply_line(r));
    let _ = out.flush();
}

/// Loads/saves per-app pinned folder for Open/Save dialogs (`picker_pins.json`).
fn load_app_pin(app_id: &str) -> Option<PathBuf> {
    if app_id.is_empty() {
        return None;
    }
    let path = crate::util::config_dir()?.join("picker_pins.json");
    let map: std::collections::BTreeMap<String, PathBuf> = crate::util::load_json_resilient(&path);
    map.get(app_id).cloned().filter(|p| p.is_dir())
}

fn save_app_pin(app_id: &str, folder: &Path) {
    if app_id.is_empty() {
        return;
    }
    let Some(path) = crate::util::config_dir().map(|d| d.join("picker_pins.json")) else {
        return;
    };
    let mut map: std::collections::BTreeMap<String, PathBuf> = crate::util::load_json_resilient(&path);
    map.insert(app_id.to_string(), folder.to_path_buf());
    let _ = crate::util::write_json_atomic(&path, &map, false);
}

// ---- window ---------------------------------------------------------------

pub struct PickerRoot {
    ws: Entity<Workspace>,
    req: PickRequest,
    name: Entity<InputState>,
    _name_sub: Subscription,
    filter_ix: Option<usize>,
    /// (folder, filter) the pane's mask was last set for.
    applied: Option<(PathBuf, Option<usize>)>,
    asking: bool,
    /// A filesystem check is running on a background thread.
    checking: bool,
    _poll: Option<Task<()>>,
}

impl PickerRoot {
    fn new(req: PickRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ws = cx.new(|cx| Workspace::new(window, cx));
        let start_req = req.clone();
        let start_ws = ws.clone();
        cx.spawn_in(window, async move |_this, cx| {
            let folder = cx
                .background_executor()
                .spawn(async move { start_folder(&start_req) })
                .await;
            let _ = start_ws.update_in(cx, |ws, window, cx| {
                let pane = ws.active_pane();
                pane.update(cx, |p, cx| p.navigate(folder, window, cx));
            });
        })
        .detach();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Имя файла")));
        if req.mode == Mode::Save {
            let initial = if !req.current_name.is_empty() {
                req.current_name.clone()
            } else {
                Path::new(&req.current_file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            };
            name.update(cx, |s, cx| s.set_value(initial, window, cx));
        }
        let name_sub = cx.subscribe_in(&name, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.accept(window, cx);
            }
        });
        let filter_ix = req.current_filter.or(if req.filters.is_empty() { None } else { Some(0) });
        let poll = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                if this.update_in(cx, |this, window, cx| this.sync_filter(window, cx)).is_err() {
                    break;
                }
            }
        });
        Self {
            ws,
            req,
            name,
            _name_sub: name_sub,
            filter_ix,
            applied: None,
            asking: false,
            checking: false,
            _poll: Some(poll),
        }
    }

    fn pane(&self, cx: &App) -> Entity<crate::pane::FilePane> {
        self.ws.read(cx).active_pane()
    }

    fn filter(&self) -> Option<&Filter> {
        self.filter_ix.and_then(|i| self.req.filters.get(i))
    }

    /// A file type chosen from the list; a name being saved follows it.
    fn choose_filter(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(to) = self.req.filters.get(ix) else { return };
        if self.req.mode == Mode::Save {
            let old = self.name.read(cx).value().to_string();
            let new = name_for_filter(&old, to, &self.req.filters);
            if new != old {
                self.name.update(cx, |s, cx| s.set_value(new, window, cx));
            }
        }
        self.filter_ix = Some(ix);
        self.sync_filter(window, cx);
        cx.notify();
    }

    /// The pane clears its text filter when navigating; put ours back.
    fn sync_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.req.directory || self.req.mode == Mode::SaveFiles {
            return;
        }
        let pane = self.pane(cx);
        let path = pane.read(cx).path.clone();
        if self.applied.as_ref() == Some(&(path.clone(), self.filter_ix)) {
            return;
        }
        let text = self.filter().map(pane_mask).unwrap_or_default();
        let input = pane.read(cx).filter.clone();
        input.update(cx, |s, cx| s.set_value(text, window, cx));
        self.applied = Some((path, self.filter_ix));
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        emit(&PickResult { cancelled: true, ..Default::default() });
        cx.quit();
    }

    fn finish(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let uris = paths.iter().map(|p| path_to_uri(p)).collect();
        emit(&PickResult { uris, cancelled: false, filter: self.filter_ix });
        cx.quit();
    }

    fn activated(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        match self.req.mode {
            Mode::Open if !self.req.directory => self.accept_files(paths, window, cx),
            Mode::Save => {
                if let Some(n) = paths.first().and_then(|p| p.file_name()) {
                    let n = n.to_string_lossy().into_owned();
                    self.name.update(cx, |s, cx| s.set_value(n, window, cx));
                    self.accept(window, cx);
                }
            }
            _ => {}
        }
    }

    fn accept_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_open_check(paths, false, window, cx);
    }

    fn begin_open_check(
        &mut self,
        paths: Vec<PathBuf>,
        navigate_single_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.checking {
            return;
        }
        self.checking = true;
        let filter = self.filter().cloned();
        let multiple = self.req.multiple;
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { check_open_paths(paths, multiple, filter, navigate_single_dir) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.checking = false;
                match outcome {
                    OpenCheck::Accept(paths) => this.finish(paths, cx),
                    OpenCheck::Navigate(dir) => {
                        let pane = this.pane(cx);
                        pane.update(cx, |p, cx| p.navigate(dir, window, cx));
                    }
                    OpenCheck::Notify(message) => window.push_notification(message, cx),
                }
            });
        })
        .detach();
    }

    fn target_inputs(&self, cx: &App) -> TargetInputs {
        let pane = self.pane(cx);
        let pane = pane.read(cx);
        let selected = if self.req.directory {
            match pane.selected_paths().as_slice() {
                [one] => Some(one.clone()),
                _ => None,
            }
        } else {
            None
        };
        TargetInputs { directory: self.req.directory, selected, pane_path: pane.path.clone() }
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        match self.req.mode {
            Mode::Open if !self.req.directory => {
                let pane = self.pane(cx);
                let mut paths = pane.read(cx).selected_paths();
                if paths.is_empty() {
                    paths.extend(pane.read(cx).cursor_item().map(|(p, _)| p));
                }
                self.begin_open_check(paths, true, window, cx);
            }
            Mode::Open => {
                let inputs = self.target_inputs(cx);
                self.checking = true;
                cx.spawn_in(window, async move |this, cx| {
                    let folder = cx
                        .background_executor()
                        .spawn(async move { target_folder_checked(inputs) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.checking = false;
                        match folder {
                            Some(dir) => this.finish(vec![dir], cx),
                            None => window.push_notification(tr("Выберите папку"), cx),
                        }
                    });
                })
                .detach();
            }
            Mode::Save => {
                let name = self.name.read(cx).value().trim().to_string();
                if !safe_file_name(&name) {
                    window.push_notification(tr("Введите имя файла"), cx);
                    return;
                }
                let inputs = self.target_inputs(cx);
                self.checking = true;
                cx.spawn_in(window, async move |this, cx| {
                    let folder = cx
                        .background_executor()
                        .spawn(async move { target_folder_checked(inputs) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.checking = false;
                        match folder {
                            Some(dir) => this.save_into(dir, vec![name], window, cx),
                            None => window.push_notification(tr("Откройте папку для сохранения"), cx),
                        }
                    });
                })
                .detach();
            }
            Mode::SaveFiles => {
                let inputs = self.target_inputs(cx);
                let names = self.req.files.clone();
                self.checking = true;
                cx.spawn_in(window, async move |this, cx| {
                    let folder = cx
                        .background_executor()
                        .spawn(async move { target_folder_checked(inputs) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.checking = false;
                        match folder {
                            Some(dir) => this.save_into(dir, names, window, cx),
                            None => window.push_notification(tr("Откройте папку для сохранения"), cx),
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn save_into(&mut self, dir: PathBuf, names: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.checking = true;
        cx.spawn_in(window, async move |this, cx| {
            let check = cx
                .background_executor()
                .spawn(async move { check_save_targets(dir, names) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.checking = false;
                match check {
                    SaveCheck::InvalidName => window.push_notification(tr("Недопустимое имя файла"), cx),
                    SaveCheck::DirIsFile(name) => {
                        window.push_notification(trf("«{}» — это папка", &[&name]), cx);
                    }
                    SaveCheck::Clean(targets) => this.finish(targets, cx),
                    SaveCheck::Exists { targets, existing } => {
                        if this.asking {
                            return;
                        }
                        this.asking = true;
                        let me = cx.entity().downgrade();
                        let text = trf("«{}» уже есть. Заменить?", &[&existing.join(", ")]);
                        ask_overwrite(text, window, cx, move |replace, cx| {
                            let _ = me.update(cx, |r, cx| {
                                r.asking = false;
                                if replace {
                                    r.finish(targets.clone(), cx);
                                }
                            });
                        });
                    }
                }
            });
        })
        .detach();
    }
}

/// Asks before files are replaced. `answer` gets `true` only from the button;
/// every other way to close the dialog is a `false` (it may come twice).
fn ask_overwrite(text: String, window: &mut Window, cx: &mut App, answer: impl Fn(bool, &mut App) + 'static) {
    let answer = std::rc::Rc::new(answer);
    window.open_centered(cx, move |dialog, _, _| {
        let (yes, no, esc, closed) = (answer.clone(), answer.clone(), answer.clone(), answer.clone());
        dialog
            .title(tr("Файл уже существует"))
            .w(crate::ui::s(480.))
            .close_button(false)
            .overlay_closable(false)
            // The Enter that saved the name may repeat: it decides nothing here.
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| {
                esc(false, cx);
                true
            })
            .on_close(move |_, _, cx| closed(false, cx))
            .child(text.clone())
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("ow-no").small().label(tr("Отмена")).on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        no(false, cx);
                    }))
                    .child(Button::new("ow-yes").small().primary().label(tr("Заменить")).on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            yes(true, cx);
                        },
                    )),
            )
    });
}

impl Render for PickerRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::set_dpi(window.scale_factor());
        let border = cx.theme().border;
        let bg = cx.theme().background;
        let label = if !self.req.accept_label.is_empty() {
            self.req.accept_label.replace('_', "")
        } else {
            match self.req.mode {
                Mode::Open if self.req.directory => tr("Выбрать папку").to_string(),
                Mode::Open => tr("Выбрать").to_string(),
                _ => tr("Сохранить").to_string(),
            }
        };
        let saving = self.req.mode == Mode::Save;
        let filter_btn = self.filter().map(|f| f.name.clone()).filter(|_| {
            !self.req.directory && self.req.mode != Mode::SaveFiles
        });
        let filters: Vec<SharedString> = self.req.filters.iter().map(|f| f.name.clone().into()).collect();
        let (chosen, me) = (self.filter_ix, cx.entity().downgrade());
        v_flex()
            .size_full()
            .bg(bg)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape"
                    && !ev.keystroke.modifiers.modified()
                    && !window.has_active_dialog(cx)
                {
                    this.cancel(cx);
                }
            }))
            .child(div().flex_1().min_h_0().child(self.ws.clone()))
            .child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .items_center()
                    .border_t_1()
                    .border_color(border)
                    .when(saving, |d| d.child(div().flex_1().child(Input::new(&self.name).small())))
                    .when(!saving, |d| d.child(div().flex_1()))
                    .when_some(filter_btn, |d, name| {
                        let button = Button::new("pick-filter").small().label(name);
                        if filters.len() < 2 {
                            return d.child(button);
                        }
                        d.child(button.dropdown_caret(true).dropdown_menu_with_anchor(
                            Anchor::BottomRight,
                            move |mut menu, _, _| {
                                for (i, name) in filters.iter().enumerate() {
                                    let me = me.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(name.clone()).checked(chosen == Some(i)).on_click(
                                            move |_, window, cx| {
                                                let _ = me.update(cx, |r, cx| r.choose_filter(i, window, cx));
                                            },
                                        ),
                                    );
                                }
                                menu.scrollable(true).max_h(crate::ui::s(360.))
                            },
                        ))
                    })
                    .when(!self.req.app_id.is_empty(), |d| {
                        let app_id = self.req.app_id.clone();
                        d.child(
                            Button::new("pick-pin-app")
                                .small()
                                .ghost()
                                .label(tr("Закрепить папку для программы"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.checking {
                                        return;
                                    }
                                    let inputs = this.target_inputs(cx);
                                    let app_id = app_id.clone();
                                    cx.spawn_in(window, async move |this, cx| {
                                        let pinned = cx
                                            .background_executor()
                                            .spawn(async move {
                                                let dir = target_folder_checked(inputs)?;
                                                save_app_pin(&app_id, &dir);
                                                Some(dir)
                                            })
                                            .await;
                                        let _ = this.update_in(cx, |_, window, cx| {
                                            if pinned.is_some() {
                                                window.push_notification(
                                                    tr("Папка закреплена для этой программы"),
                                                    cx,
                                                );
                                            }
                                        });
                                    })
                                    .detach();
                                })),
                        )
                    })
                    .child(
                        Button::new("pick-cancel")
                            .small()
                            .label(tr("Отмена"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("pick-ok")
                            .small()
                            .primary()
                            .label(label)
                            .on_click(cx.listener(|this, _, window, cx| this.accept(window, cx))),
                    ),
            )
    }
}

/// Reads the request (one JSON line) from stdin.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn read_request_line() -> String {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    let _ = std::io::BufReader::new(std::io::stdin().take(4 << 20)).read_line(&mut line);
    line
}

/// Entry point of `folderfox --pick`; runs the GPUI app.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn run(json: &str) -> i32 {
    let Ok(req) = serde_json::from_str::<PickRequest>(json) else {
        eprintln!("folderfox --pick: bad request");
        emit(&PickResult { cancelled: true, ..Default::default() });
        return 2;
    };
    run_request(req)
}

/// Entry point of `folderfox --pick-pipe <pipe_name>` invoked by `folderfox_dialog.dll` on Windows.
#[cfg(windows)]
pub fn run_windows_pipe(pipe_name: &str) -> i32 {
    use folderfox_dialog::proto::{DialogMode, DialogRequest, read_frame};
    let mut pipe = match std::fs::OpenOptions::new().read(true).write(true).open(pipe_name) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("folderfox --pick-pipe: cannot open pipe {pipe_name}: {e}");
            return 2;
        }
    };
    let req: DialogRequest = match read_frame(&mut pipe) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("folderfox --pick-pipe: bad request: {e}");
            return 2;
        }
    };
    *WIN_PIPE_OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipe);
    let filters = req
        .filters
        .into_iter()
        .map(|f| {
            let patterns = f
                .spec
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| (0u32, s.to_string()))
                .collect();
            Filter { name: f.name, patterns }
        })
        .collect::<Vec<_>>();
    let pick = PickRequest {
        mode: match req.mode {
            DialogMode::Save => Mode::Save,
            DialogMode::Open | DialogMode::Folder => Mode::Open,
        },
        title: req.title,
        app_id: req.app_exe,
        accept_label: req.ok_label,
        multiple: req.multi,
        directory: req.mode == DialogMode::Folder,
        current_filter: req.filter_index.checked_sub(1).map(|i| i as usize).filter(|&i| i < filters.len()),
        filters,
        current_name: req.file_name,
        current_folder: req.folder.unwrap_or_default(),
        current_file: String::new(),
        files: Vec::new(),
    };
    run_request(pick)
}

fn run_request(req: PickRequest) -> i32 {
    ACTIVE.store(true, Ordering::Relaxed);
    crate::run_app(move |cx| {
        let title = if req.title.is_empty() { tr("Выбор файла").to_string() } else { req.title.clone() };
        let bounds = Bounds::centered(None, size(px(1000.), px(680.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("folderfox-picker".into()),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..gpui_kit::component::TitleBar::title_bar_options()
            }),
            window_decorations: Some(WindowDecorations::Client),
            ..gpui_kit::component::TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let root = cx.new(|cx| PickerRoot::new(req, window, cx));
            cx.set_global(PickerHandle(root.downgrade()));
            root
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("folderfox --pick: cannot open the window: {e}");
                emit(&PickResult { cancelled: true, ..Default::default() });
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        // Closing the window without answering = cancelled.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                emit(&PickResult { cancelled: true, ..Default::default() });
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    // gpui_kit's glob re-exports its own `test` attribute.
    use core::prelude::v1::test;

    fn f(pats: &[(u32, &str)]) -> Filter {
        Filter { name: "t".into(), patterns: pats.iter().map(|(k, p)| (*k, p.to_string())).collect() }
    }

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    #[gpui_kit::test]
    fn enter_neither_answers_nor_closes_the_overwrite_question(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(|cx| cx.set_reduce_motion(true));
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Host);
            gpui_kit::component::Root::new(view, window, cx)
        });
        let answers = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let got = answers.clone();
        cx.update(|window, cx| {
            ask_overwrite("a.txt".into(), window, cx, move |replace, _| got.borrow_mut().push(replace));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter enter");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(answers.borrow().is_empty());
        // Closing it always tells the picker, so it can ask again.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(!answers.borrow().is_empty() && answers.borrow().iter().all(|replace| !replace));
    }

    #[test]
    fn name_follows_the_chosen_type() {
        let all = [f(&[(0, "*.md")]), f(&[(0, "*.txt")]), f(&[(0, "*.tar.gz")]), f(&[(0, "*.gz")]), f(&[(0, "*")])];
        let to = |name: &str, i: usize| name_for_filter(name, &all[i], &all);
        assert_eq!(to("notes.md", 1), "notes.txt");
        assert_eq!(to("notes.TXT", 1), "notes.TXT");
        assert_eq!(to("a.tar.gz", 0), "a.md");
        assert_eq!(to("план v1.2", 0), "план v1.2.md");
        assert_eq!(to("notes.md", 4), "notes.md");
        assert_eq!(to("", 0), "");
        assert_eq!(to(".md", 1), ".md.txt");
    }

    #[test]
    fn glob_basics() {
        let m = |p: &str, t: &str| {
            glob_match(&p.chars().collect::<Vec<_>>(), &t.chars().collect::<Vec<_>>())
        };
        assert!(m("*.png", "a.png"));
        assert!(!m("*.png", "a.jpg"));
        assert!(m("?.txt", "a.txt"));
        assert!(m("*.[jp]pg", "x.jpg"));
        assert!(m("*.[a-c]", "x.b"));
        assert!(!m("*.[!a-c]", "x.b"));
        assert!(m("*", ""));
        assert!(m("a*b*c", "aXbYc"));
        assert!(!m("a*b*c", "aXbY"));
        assert!(m("[", "["));
    }

    #[test]
    fn glob_pathological() {
        let pat = "*a".repeat(40) + "b";
        let text = "a".repeat(5000);
        let t = std::time::Instant::now();
        let m = glob_match(&pat.chars().collect::<Vec<_>>(), &text.chars().collect::<Vec<_>>());
        assert!(!m);
        assert!(t.elapsed().as_secs() < 5);
    }

    #[test]
    fn filters() {
        let img = f(&[(0, "*.[pP][nN][gG]"), (1, "image/jpeg")]);
        assert!(filter_accepts(&img, "A.PNG"));
        assert!(filter_accepts(&img, "b.jpeg"));
        assert!(!filter_accepts(&img, "c.txt"));
        assert_eq!(pane_mask(&f(&[(0, "*.[pP][nN][gG]"), (0, "*.gif")])), "*.png; *.gif");
        assert!(filter_accepts(&f(&[(0, "*")]), "anything"));
        // Unknown MIME types accept everything.
        assert!(filter_accepts(&f(&[(1, "application/x-weird")]), "x.y"));
        assert_eq!(pane_mask(&f(&[(0, "*")])), "");
    }

    #[test]
    fn windows_safe_names_reject_reserved_and_bad_chars() {
        assert!(safe_windows_name("report.pdf"));
        assert!(safe_windows_name("план 1.txt"));
        assert!(safe_windows_name(".hidden"));
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "a:b",
            "a*b",
            "a?b",
            "a\"b",
            "a<b",
            "a>b",
            "a|b",
            "a\0b",
            "a\nb",
            "trail.",
            "trail ",
            "CON",
            "nul",
            "Nul.txt",
            "aux.tar.gz",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.txt",
            "CONOUT$",
        ] {
            assert!(!safe_windows_name(bad), "{bad:?} must be rejected");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reply_json() {
        let r = PickResult { uris: vec!["file:///a".into()], cancelled: false, filter: Some(1) };
        assert_eq!(crate::portal::parse_reply(&reply_line(&r)), Some(r));
    }

    #[test]
    fn open_checks_validate_files_and_single_directory_navigation() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let file = dir.path().join("a.png");
        std::fs::write(&file, "x").unwrap();
        match check_open_paths(vec![folder.clone()], false, None, true) {
            OpenCheck::Navigate(got) => assert_eq!(got, folder),
            _ => panic!("expected navigation into the selected folder"),
        }
        match check_open_paths(vec![folder.clone(), file.clone()], false, None, false) {
            OpenCheck::Accept(paths) => assert_eq!(paths, vec![file.clone()]),
            _ => panic!("expected the selected file"),
        }
        let filter = f(&[(0, "*.txt")]);
        assert!(matches!(
            check_open_paths(vec![file], true, Some(filter), false),
            OpenCheck::Notify(_)
        ));
        assert!(matches!(
            check_open_paths(vec![folder], true, None, false),
            OpenCheck::Notify(_)
        ));
    }

    #[test]
    fn save_checks_report_existing_and_folder_targets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let folder = dir.path().join("sub");
        std::fs::create_dir(&folder).unwrap();
        assert!(matches!(
            check_save_targets(dir.path().to_path_buf(), vec!["../escape.txt".into()]),
            SaveCheck::InvalidName
        ));
        match check_save_targets(dir.path().to_path_buf(), vec!["a.txt".into()]) {
            SaveCheck::Exists { existing, .. } => {
                assert_eq!(existing, vec![file.to_string_lossy().into_owned()]);
            }
            _ => panic!("expected overwrite question"),
        }
        match check_save_targets(dir.path().to_path_buf(), vec!["sub".into()]) {
            SaveCheck::DirIsFile(name) => assert_eq!(name, "sub"),
            _ => panic!("expected directory target report"),
        }
        match check_save_targets(dir.path().to_path_buf(), vec!["new.txt".into()]) {
            SaveCheck::Clean(targets) => assert_eq!(targets, vec![dir.path().join("new.txt")]),
            _ => panic!("expected clean save target"),
        }
    }
}
