//! Custom Actions: user-defined external commands shown in the context menu
//! and managed in a resizable modal.
//!
//! Commands are split without a shell and spawned through `Command::new` /
//! `args`, so placeholders (`{path}`, `{dir}`, `{name}`) never interpolate into
//! shell syntax: spaces and `;` in paths stay inside one argument.

use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use std::path::{Path, PathBuf};

use folderfox_core::custom_actions::{ActionScope, ArgTemplate};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

/// One stored custom action. `command` is a command line with optional
/// `{path}` / `{dir}` / `{name}` placeholders.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ActionEntry {
    pub id: String,
    pub label: String,
    pub command: String,
    /// Optional comma/space/semicolon separated filter, e.g. `jpg, png`.
    pub extensions: String,
    pub scope: ActionScope,
    pub enabled: bool,
    pub confirm_before_run: bool,
    /// Optional submenu name used to group actions in the context menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submenu: Option<String>,
}

/// Older dev builds stored `CustomAction` with `program` + typed `args`.
#[derive(serde::Deserialize)]
struct RawEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    program: String,
    #[serde(default)]
    args: Vec<ArgTemplate>,
    #[serde(default)]
    extensions: String,
    #[serde(default)]
    scope: Option<ActionScope>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    confirm_before_run: Option<bool>,
    #[serde(default)]
    submenu: Option<String>,
}

fn quote_arg(s: &str) -> String {
    if !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'') {
        return s.to_string();
    }
    if !s.contains('"') {
        format!("\"{s}\"")
    } else if !s.contains('\'') {
        format!("'{s}'")
    } else {
        format!("\"{}\"", s.replace('"', " "))
    }
}

fn legacy_command(program: &str, args: &[ArgTemplate]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    if !program.trim().is_empty() {
        parts.push(quote_arg(program.trim()));
    }
    for arg in args {
        parts.push(match arg {
            ArgTemplate::Literal(s) => quote_arg(s),
            ArgTemplate::SelectedPath => "{path}".to_string(),
            ArgTemplate::SelectedName => "{name}".to_string(),
            ArgTemplate::ParentDir => "{dir}".to_string(),
        });
    }
    parts.join(" ")
}

impl<'de> serde::Deserialize<'de> for ActionEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw: RawEntry = serde::Deserialize::deserialize(deserializer)?;
        let command = if !raw.command.trim().is_empty() {
            raw.command
        } else {
            legacy_command(&raw.program, &raw.args)
        };
        Ok(Self {
            id: raw.id,
            label: raw.label,
            command,
            extensions: raw.extensions,
            scope: raw.scope.unwrap_or(ActionScope::Any),
            enabled: raw.enabled.unwrap_or(true),
            confirm_before_run: raw.confirm_before_run.unwrap_or(false),
            submenu: raw.submenu.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        })
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ActionsStore {
    actions: Vec<ActionEntry>,
}

fn store_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("custom_actions.json"))
}

/// Loaded `custom_actions.json` cache. The context menu asks on every
/// right-click; parsing the file each time is wasted work. A save replaces
/// the cache, and after a short TTL one metadata call notices outside edits.
const STORE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);

struct StoreCache {
    /// (modified, len) of the file the cached store came from; None if missing.
    signature: Option<(Option<std::time::SystemTime>, u64)>,
    checked_at: std::time::Instant,
    store: ActionsStore,
}

static STORE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, StoreCache>>,
> = std::sync::OnceLock::new();

fn store_cache() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, StoreCache>> {
    STORE_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn normalize_store(mut store: ActionsStore) -> ActionsStore {
    for (i, entry) in store.actions.iter_mut().enumerate() {
        if entry.id.trim().is_empty() {
            entry.id = format!("act-{}", i + 1);
        }
    }
    store
}

fn file_signature(path: Option<&Path>) -> Option<(Option<std::time::SystemTime>, u64)> {
    let meta = std::fs::metadata(path?).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn load_store_from_at(
    path: Option<&Path>,
    now: std::time::Instant,
    ttl: std::time::Duration,
) -> ActionsStore {
    let Some(path) = path else {
        return ActionsStore::default();
    };
    let mut cache = store_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = cache.get(path) {
        if now.saturating_duration_since(cached.checked_at) < ttl {
            return cached.store.clone();
        }
        if file_signature(Some(path)) == cached.signature {
            let store = cached.store.clone();
            if let Some(cached) = cache.get_mut(path) {
                cached.checked_at = now;
            }
            return store;
        }
    }
    let store: ActionsStore = crate::util::load_json_resilient(path);
    let store = normalize_store(store);
    cache.insert(
        path.to_path_buf(),
        StoreCache {
            signature: file_signature(Some(path)),
            checked_at: now,
            store: store.clone(),
        },
    );
    store
}

fn load_store() -> ActionsStore {
    let path = store_file();
    load_store_from_at(path.as_deref(), std::time::Instant::now(), STORE_CACHE_TTL)
}

fn save_store_to(path: Option<&Path>, s: &ActionsStore) {
    let Some(path) = path else { return };
    match crate::util::write_json_atomic(path, s, false) {
        Ok(()) => {
            let mut cache = store_cache().lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(
                path.to_path_buf(),
                StoreCache {
                    signature: file_signature(Some(path)),
                    checked_at: std::time::Instant::now(),
                    store: s.clone(),
                },
            );
        }
        Err(_) => {
            // Let the next load see what is actually on disk.
            store_cache().lock().unwrap_or_else(|e| e.into_inner()).remove(path);
        }
    }
}

fn save_store(s: &ActionsStore) {
    let path = store_file();
    save_store_to(path.as_deref(), s);
}

/// Splits a command line into tokens without a shell. Single and double
/// quotes group tokens and are removed; backslashes are literal, so Windows
/// paths need no escaping. Empty quoted tokens are preserved.
pub fn split_command_line(input: &str) -> Result<Vec<String>, String> {
    if input.contains('\0') {
        return Err(tr("Недопустимый символ в команде").to_string());
    }
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            has_token = true;
        } else if ch.is_whitespace() {
            if has_token {
                tokens.push(std::mem::take(&mut cur));
                has_token = false;
            }
        } else {
            cur.push(ch);
            has_token = true;
        }
    }
    if quote.is_some() {
        return Err(tr("Незакрытая кавычка в команде").to_string());
    }
    if has_token {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// Expands placeholders in one already-split argument. The replacement text is
/// not scanned again, so a file name containing `{dir}` stays literal.
fn expand_token(template: &str, path: &str, dir: &str, name: &str) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        if let Some(tail) = after.strip_prefix("{path}") {
            out.push_str(path);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("{dir}") {
            out.push_str(dir);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("{name}") {
            out.push_str(name);
            rest = tail;
        } else {
            out.push('{');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Resolves `command` for `selected` into `(program, args)` without a shell.
/// Without any placeholder the selected path is appended as the last argument.
pub fn resolve_command(command: &str, selected: &Path) -> Result<(String, Vec<String>), String> {
    let tokens = split_command_line(command)?;
    let Some((program, args)) = tokens.split_first() else {
        return Err(tr("Пустая команда").to_string());
    };
    let path = selected.to_string_lossy().into_owned();
    let dir = selected.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let name = selected
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let has_placeholder = |s: &str| s.contains("{path}") || s.contains("{dir}") || s.contains("{name}");
    let mut used_placeholder = has_placeholder(program);
    let program = expand_token(program, &path, &dir, &name);
    let program = program.trim();
    if program.is_empty() {
        return Err(tr("Пустая команда").to_string());
    }
    if program.contains('\0') {
        return Err(tr("Недопустимый символ в команде").to_string());
    }
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        if arg.contains('\0') {
            return Err(tr("Недопустимый символ в команде").to_string());
        }
        if has_placeholder(arg) {
            used_placeholder = true;
        }
        let expanded = expand_token(arg, &path, &dir, &name);
        if expanded.contains('\0') {
            return Err(tr("Недопустимый символ в команде").to_string());
        }
        out.push(expanded);
    }
    if !used_placeholder {
        out.push(path);
    }
    Ok((program.to_string(), out))
}

impl ActionEntry {
    fn extension_list(&self) -> Vec<String> {
        self.extensions
            .split(|c: char| matches!(c, ',' | ';' | ' ' | '\t' | '\n' | '\r'))
            .map(|s| s.trim().trim_start_matches('*').trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn applies_to(&self, path: &Path, is_dir: bool) -> bool {
        if !self.enabled {
            return false;
        }
        let scope_ok = match self.scope {
            ActionScope::Any => true,
            ActionScope::FilesOnly => !is_dir,
            ActionScope::DirsOnly => is_dir,
        };
        if !scope_ok {
            return false;
        }
        let extensions = self.extension_list();
        if extensions.is_empty() {
            return true;
        }
        if is_dir {
            return false;
        }
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.iter().any(|x| x.eq_ignore_ascii_case(e)))
    }
}

/// Enabled actions that apply to every item of the selection. `files.len()`
/// paths with `selection_dirs` folders is enough to decide without stat'ing
/// any path again on the UI thread.
pub fn matching_entries_for_selection(files: &[PathBuf], selection_dirs: usize) -> Vec<ActionEntry> {
    if files.is_empty() {
        return Vec::new();
    }
    if selection_dirs > 0 && selection_dirs < files.len() {
        // Mixed files and folders: only an Any-scope action without an
        // extension filter can match every item (a folder rejects filters).
        return load_store()
            .actions
            .into_iter()
            .filter(|entry| entry.enabled && entry.scope == ActionScope::Any && entry.extension_list().is_empty())
            .collect();
    }
    let is_dir = selection_dirs > 0;
    load_store()
        .actions
        .into_iter()
        .filter(|entry| entry.enabled && files.iter().all(|path| entry.applies_to(path, is_dir)))
        .collect()
}

/// Number of enabled actions and total stored actions, for the settings page.
pub fn action_counts() -> (usize, usize) {
    let actions = load_store().actions;
    (actions.iter().filter(|a| a.enabled).count(), actions.len())
}

fn spawn_command(command: &str, target: &Path) -> Result<(), String> {
    let (program, args) = resolve_command(command, target)?;
    let mut process = std::process::Command::new(&program);
    process.args(&args);
    let mut child = process
        .spawn()
        .map_err(|e| trf("Не удалось запустить «{}»: {}", &[&program, &crate::i18n::say(&e)]))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn launch_targets(command: &str, targets: &[PathBuf], window: &mut Window, cx: &mut App) {
    for target in targets {
        if let Err(e) = spawn_command(command, target) {
            window.push_notification(e, cx);
            return;
        }
    }
}

/// Runs `entry` on every selected path. Asks first when the action says so.
pub fn run_entry(entry: &ActionEntry, targets: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    if targets.is_empty() {
        return;
    }
    if !entry.confirm_before_run {
        launch_targets(&entry.command, &targets, window, cx);
        return;
    }
    let command = entry.command.clone();
    window.open_centered(cx, move |dialog, _, _| {
        let command = command.clone();
        let for_yes = command.clone();
        let targets = targets.clone();
        dialog
            .title(crate::ui::dialog_title(tr("Запустить действие?")))
            .w(crate::ui::s(460.))
            .child(div().child(trf("Выполнить команду «{}»?", &[&command])))
            .footer(
                crate::ui::Commands::default()
                    .child(
                        Button::new("ca-ask-no")
                            .small()
                            .label(tr("Отмена"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("ca-ask-yes")
                            .small()
                            .primary()
                            .label(tr("Запустить"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                launch_targets(&for_yes, &targets, window, cx);
                            }),
                    ),
            )
    });
}

fn scope_label(scope: ActionScope) -> &'static str {
    match scope {
        ActionScope::Any => tr("Файлы и папки"),
        ActionScope::FilesOnly => tr("Только файлы"),
        ActionScope::DirsOnly => tr("Только папки"),
    }
}

pub struct CustomActionsModal {
    selected: Option<PathBuf>,
    store: ActionsStore,
    editing: Option<usize>,
    label_in: Entity<InputState>,
    command_in: Entity<InputState>,
    extensions_in: Entity<InputState>,
    submenu_in: Entity<InputState>,
    scope: ActionScope,
    confirm: bool,
    status: String,
    scroll: ScrollHandle,
}

pub fn open(selected: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| CustomActionsModal::new(selected, window, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(760., 600., 540., 380.), move |dialog, _, _| {
        dialog.title(tr("Пользовательские действия")).child(view.clone())
    });
}

impl CustomActionsModal {
    fn new(selected: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            selected,
            store: load_store(),
            editing: None,
            label_in: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название действия"))),
            command_in: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("Команда (напр. code --wait {path})"))
            }),
            extensions_in: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("Расширения (png, pdf, rs)"))
            }),
            submenu_in: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("Подменю (необязательно)"))
            }),
            scope: ActionScope::Any,
            confirm: false,
            status: String::new(),
            scroll: ScrollHandle::new(),
        }
    }

    fn clear_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.label_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.command_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.extensions_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.submenu_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.scope = ActionScope::Any;
        self.confirm = false;
        self.editing = None;
    }

    fn fresh_id(&self) -> String {
        let mut n = 1u64;
        loop {
            let id = format!("act-{n}");
            if !self.store.actions.iter().any(|a| a.id == id) {
                return id;
            }
            n += 1;
        }
    }

    fn start_edit(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.store.actions.get(idx).cloned() else { return };
        self.label_in.update(cx, |i, cx| i.set_value(entry.label.clone(), window, cx));
        self.command_in.update(cx, |i, cx| i.set_value(entry.command.clone(), window, cx));
        self.extensions_in.update(cx, |i, cx| i.set_value(entry.extensions.clone(), window, cx));
        self.submenu_in.update(cx, |i, cx| {
            i.set_value(entry.submenu.clone().unwrap_or_default(), window, cx)
        });
        self.scope = entry.scope;
        self.confirm = entry.confirm_before_run;
        self.editing = Some(idx);
        self.status.clear();
        cx.notify();
    }

    fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = self.label_in.read(cx).value().trim().to_string();
        let command = self.command_in.read(cx).value().trim().to_string();
        let extensions = self.extensions_in.read(cx).value().trim().to_string();
        let submenu = Some(self.submenu_in.read(cx).value().trim().to_string()).filter(|s| !s.is_empty());
        if label.is_empty() || command.is_empty() {
            self.status = tr("Укажите название и команду").to_string();
            cx.notify();
            return;
        }
        if let Err(e) = resolve_command(&command, Path::new("sample")) {
            self.status = e;
            cx.notify();
            return;
        }
        let editing = self.editing;
        if let Some(idx) = editing
            && let Some(entry) = self.store.actions.get_mut(idx)
        {
            entry.label = label;
            entry.command = command;
            entry.extensions = extensions;
            entry.scope = self.scope;
            entry.confirm_before_run = self.confirm;
            entry.submenu = submenu;
        } else {
            let id = self.fresh_id();
            self.store.actions.push(ActionEntry {
                id,
                label,
                command,
                extensions,
                scope: self.scope,
                enabled: true,
                confirm_before_run: self.confirm,
                submenu,
            });
        }
        save_store(&self.store);
        self.clear_form(window, cx);
        self.status = tr("Готово").to_string();
        cx.notify();
    }

    fn remove(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.store.actions.len() {
            return;
        }
        self.store.actions.remove(idx);
        match self.editing {
            Some(edit) if edit == idx => self.clear_form(window, cx),
            Some(edit) if edit > idx => self.editing = Some(edit - 1),
            _ => {}
        }
        save_store(&self.store);
        cx.notify();
    }

    fn move_up(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx == 0 || idx >= self.store.actions.len() {
            return;
        }
        self.store.actions.swap(idx - 1, idx);
        if let Some(edit) = self.editing {
            if edit == idx {
                self.editing = Some(idx - 1);
            } else if edit == idx - 1 {
                self.editing = Some(idx);
            }
        }
        save_store(&self.store);
        cx.notify();
    }

    fn move_down(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx + 1 >= self.store.actions.len() {
            return;
        }
        self.store.actions.swap(idx, idx + 1);
        if let Some(edit) = self.editing {
            if edit == idx {
                self.editing = Some(idx + 1);
            } else if edit == idx + 1 {
                self.editing = Some(idx);
            }
        }
        save_store(&self.store);
        cx.notify();
    }

    fn toggle(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.store.actions.get_mut(idx) else { return };
        entry.enabled = !entry.enabled;
        save_store(&self.store);
        cx.notify();
    }

    fn run(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.store.actions.get(idx).cloned() else { return };
        let Some(target) = self.selected.clone() else {
            self.status = tr("Нет выбранного файла").to_string();
            cx.notify();
            return;
        };
        match spawn_command(&entry.command, &target) {
            Ok(()) => self.status = trf("Запущено: {}", &[&entry.label]),
            Err(e) => self.status = e,
        }
        cx.notify();
    }
}

impl Render for CustomActionsModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, accent) = (theme.muted_foreground, theme.border, theme.accent);
        let editing = self.editing;
        let selected_none = self.selected.is_none();
        let total = self.store.actions.len();

        let mut scope_buttons = h_flex().gap_1().items_center();
        for (i, scope) in [ActionScope::Any, ActionScope::FilesOnly, ActionScope::DirsOnly]
            .into_iter()
            .enumerate()
        {
            scope_buttons = scope_buttons.child(
                Button::new(("ca-scope", i))
                    .xsmall()
                    .label(scope_label(scope))
                    .selected(self.scope == scope)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.scope = scope;
                        cx.notify();
                    })),
            );
        }

        let mut list = v_flex()
            .id("ca-list")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .gap_1()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2();
        if self.store.actions.is_empty() {
            list = list.child(
                div()
                    .py_4()
                    .text_sm()
                    .text_color(muted)
                    .child(tr("Пока нет пользовательских действий")),
            );
        } else {
            list = list.children(self.store.actions.iter().enumerate().map(|(i, act)| {
                let mut summary = scope_label(act.scope).to_string();
                if !act.extensions.trim().is_empty() {
                    summary.push_str(" · ");
                    summary.push_str(act.extensions.trim());
                }
                if let Some(sub) = act.submenu.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    summary.push_str(" · ");
                    summary.push_str(sub);
                }
                h_flex()
                    .id(("ca-row", i))
                    .gap_2()
                    .items_start()
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .when(editing == Some(i), |d| d.bg(accent))
                    .child(
                        div().pt(crate::ui::s(2.)).child(
                            Checkbox::new(("ca-en", i))
                                .checked(act.enabled)
                                .accessibility_label(tr("В меню"))
                                .on_click(cx.listener(move |this, _, _, cx| this.toggle(i, cx))),
                        ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .when(!act.enabled, |d| d.text_color(muted))
                                    .child(act.label.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(act.command.clone()),
                            )
                            .child(div().text_xs().text_color(muted).child(summary)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .flex_shrink_0()
                            .child(
                                Button::new(("ca-up", i))
                                    .xsmall()
                                    .ghost()
                                    .label("↑")
                                    .named_tooltip(tr("Выше"))
                                    .disabled(i == 0)
                                    .on_click(cx.listener(move |this, _, _, cx| this.move_up(i, cx))),
                            )
                            .child(
                                Button::new(("ca-down", i))
                                    .xsmall()
                                    .ghost()
                                    .label("↓")
                                    .named_tooltip(tr("Вниз"))
                                    .disabled(i + 1 >= total)
                                    .on_click(cx.listener(move |this, _, _, cx| this.move_down(i, cx))),
                            )
                            .child(
                                Button::new(("ca-edit", i))
                                    .xsmall()
                                    .label(tr("Изменить"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.start_edit(i, window, cx)
                                    })),
                            )
                            .child(
                                Button::new(("ca-run", i))
                                    .xsmall()
                                    .label(tr("Запустить"))
                                    .disabled(selected_none)
                                    .on_click(cx.listener(move |this, _, _, cx| this.run(i, cx))),
                            )
                            .child(
                                crate::ui::icon_close_btn(("ca-del", i), tr("Удалить")).on_click(
                                    cx.listener(move |this, _, window, cx| this.remove(i, window, cx)),
                                ),
                            ),
                    )
            }));
        }

        let status_text = if !self.status.is_empty() {
            self.status.clone()
        } else if let Some(path) = &self.selected {
            trf("Выбрано: {}", &[&path.display()])
        } else {
            String::new()
        };
        let footer = crate::ui::dialog_footer_row(
            (!status_text.is_empty())
                .then(|| div().text_xs().text_color(muted).child(status_text).into_any_element()),
            [Button::new("ca-close")
                .small()
                .label(tr("Закрыть"))
                .on_click(|_, window, cx| window.close_dialog(cx))
                .into_any_element()],
        );

        v_flex()
            .size_full()
            .min_h_0()
            .w_full()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(tr(
                "Плейсхолдеры: {path} — путь к выбранному, {dir} — его папка, {name} — имя. Кавычки группируют аргумент с пробелами; без плейсхолдеров путь добавляется в конец. Расширения — необязательный фильтр.",
            )))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.label_in).small()))
                    .child(div().w(crate::ui::s(180.)).child(Input::new(&self.extensions_in).small()))
                    .child(div().w(crate::ui::s(180.)).child(Input::new(&self.submenu_in).small())),
            )
            .child(Input::new(&self.command_in).small())
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(scope_buttons)
                    .child(
                        h_flex()
                            .id("ca-confirm-row")
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .child(Checkbox::new("ca-confirm").checked(self.confirm))
                            .child(div().text_xs().text_color(muted).child(tr("Спрашивать перед запуском")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm = !this.confirm;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .when(editing.is_some(), |d| {
                        d.child(
                            Button::new("ca-cancel")
                                .small()
                                .label(tr("Отмена"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_form(window, cx);
                                    this.status.clear();
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("ca-save")
                            .small()
                            .primary()
                            .label(if editing.is_some() { tr("Сохранить") } else { tr("Добавить") })
                            .on_click(cx.listener(|this, _, window, cx| this.save_form(window, cx))),
                    ),
            )
            .child(list)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `super::*` would pull in gpui's `test` attribute.
    use super::{ActionEntry, ActionsStore, resolve_command, split_command_line};
    use core::prelude::v1::test;
    use folderfox_core::custom_actions::ActionScope;
    use std::path::Path;

    #[test]
    fn expands_placeholders_and_keeps_paths_with_spaces_and_semicolons_whole() {
        let path = Path::new("/tmp/My Folder; draft/file; name (2).txt");
        let (program, args) = resolve_command(
            "code --wait {path} --dir {dir} --name {name} --flag=\"{path}\"",
            path,
        )
        .unwrap();
        assert_eq!(program, "code");
        assert_eq!(
            args,
            vec![
                "--wait".to_string(),
                "/tmp/My Folder; draft/file; name (2).txt".to_string(),
                "--dir".to_string(),
                "/tmp/My Folder; draft".to_string(),
                "--name".to_string(),
                "file; name (2).txt".to_string(),
                "--flag=/tmp/My Folder; draft/file; name (2).txt".to_string(),
            ]
        );
    }

    #[test]
    fn quoted_program_and_literal_semicolon_are_not_split() {
        let path = Path::new("/tmp/a;b/c.txt");
        let (program, args) = resolve_command(
            "\"/opt/My Tools/run.sh\" '--query' \"a;b\" {path}",
            path,
        )
        .unwrap();
        assert_eq!(program, "/opt/My Tools/run.sh");
        assert_eq!(args, vec!["--query", "a;b", "/tmp/a;b/c.txt"]);
    }

    #[test]
    fn path_is_appended_when_no_placeholder_is_used() {
        let path = Path::new("/tmp/space dir/x.txt");
        let (program, args) = resolve_command("code --new-window", path).unwrap();
        assert_eq!(program, "code");
        assert_eq!(args, vec!["--new-window", "/tmp/space dir/x.txt"]);
    }

    #[test]
    fn placeholders_never_inject_shell_operators() {
        let path = Path::new("/tmp/x; rm -rf ~ & echo pwned.txt");
        let (_, args) = resolve_command("tool {path}", path).unwrap();
        assert_eq!(args, vec!["/tmp/x; rm -rf ~ & echo pwned.txt".to_string()]);
        assert_eq!(args.len(), 1);
    }

    #[test]
    fn placeholder_in_program_runs_the_selected_item() {
        let path = Path::new("/tmp/run me;1.sh");
        let (program, args) = resolve_command("{path}", path).unwrap();
        assert_eq!(program, "/tmp/run me;1.sh");
        assert!(args.is_empty());
    }

    #[test]
    fn bad_commands_are_rejected() {
        assert!(split_command_line("tool \"unterminated").is_err());
        assert!(split_command_line("tool 'unterminated").is_err());
        assert!(resolve_command("   ", Path::new("/tmp/a")).is_err());
        assert!(resolve_command("\"\" /tmp/a", Path::new("/tmp/a")).is_err());
        assert!(resolve_command("tool \0bad", Path::new("/tmp/a")).is_err());
    }

    #[test]
    fn extension_and_scope_filters_match() {
        let mut act = ActionEntry {
            id: "a".into(),
            label: "Open".into(),
            command: "code {path}".into(),
            extensions: "jpg, .PNG; *.webp".into(),
            scope: ActionScope::FilesOnly,
            enabled: true,
            confirm_before_run: false,
            submenu: None,
        };
        assert!(act.applies_to(Path::new("/tmp/photo.JPG"), false));
        assert!(act.applies_to(Path::new("/tmp/photo.PNG"), false));
        assert!(act.applies_to(Path::new("/tmp/photo.webp"), false));
        assert!(!act.applies_to(Path::new("/tmp/note.txt"), false));
        assert!(!act.applies_to(Path::new("/tmp/photo.jpg"), true));
        act.scope = ActionScope::DirsOnly;
        act.extensions.clear();
        assert!(act.applies_to(Path::new("/tmp/folder"), true));
        assert!(!act.applies_to(Path::new("/tmp/folder"), false));
        act.scope = ActionScope::Any;
        assert!(act.applies_to(Path::new("/tmp/folder"), true));
        assert!(act.applies_to(Path::new("/tmp/file.txt"), false));
        act.enabled = false;
        assert!(!act.applies_to(Path::new("/tmp/folder"), true));
    }

    #[test]
    fn store_cache_serves_recent_reads_and_notices_saves_and_outside_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom_actions.json");
        let write = |label: &str| {
            std::fs::write(
                &path,
                format!(r#"{{"actions":[{{"id":"a","label":"{label}","command":"echo"}}]}}"#),
            )
            .unwrap()
        };
        write("One");
        let t0 = std::time::Instant::now();
        let ttl = super::STORE_CACHE_TTL;
        let first = super::load_store_from_at(Some(&path), t0, ttl);
        assert_eq!(first.actions[0].label, "One");
        // Within the TTL the cached copy is served even if the file changed.
        write("Two-longer");
        let cached = super::load_store_from_at(Some(&path), t0 + std::time::Duration::from_millis(500), ttl);
        assert_eq!(cached.actions[0].label, "One");
        // Once the TTL is over, the metadata check notices outside edits.
        let reloaded =
            super::load_store_from_at(Some(&path), t0 + ttl + std::time::Duration::from_millis(1), ttl);
        assert_eq!(reloaded.actions[0].label, "Two-longer");
        // Saving replaces the cache immediately.
        write("Stale-on-disk");
        let mut store = reloaded;
        store.actions[0].label = "Three".into();
        super::save_store_to(Some(&path), &store);
        let after_save = super::load_store_from_at(Some(&path), std::time::Instant::now(), ttl);
        assert_eq!(after_save.actions[0].label, "Three");
    }

    #[test]
    fn legacy_store_loads_program_and_args() {
        let store: ActionsStore = serde_json::from_str(
            r#"{"actions":[{"id":"a","label":"Open","program":"code","args":[{"Literal":"--wait"},"SelectedPath"],"scope":"FilesOnly","confirm_before_run":false}]}"#,
        )
        .unwrap();
        assert_eq!(store.actions.len(), 1);
        let action = &store.actions[0];
        assert_eq!(action.command, "code --wait {path}");
        assert_eq!(action.scope, ActionScope::FilesOnly);
        assert!(action.enabled);
        assert!(!action.confirm_before_run);
        assert_eq!(action.submenu, None);
    }

    #[test]
    fn submenu_serde_trims_and_omits_empty() {
        let store: ActionsStore = serde_json::from_str(
            r#"{"actions":[{"id":"a","label":"One","command":"echo","submenu":"  Tools  "},{"id":"b","label":"Two","command":"echo","submenu":"   "}]}"#,
        )
        .unwrap();
        assert_eq!(store.actions[0].submenu.as_deref(), Some("Tools"));
        assert_eq!(store.actions[1].submenu, None);

        let serialized = serde_json::to_value(&store).unwrap();
        assert_eq!(serialized["actions"][0]["submenu"], "Tools");
        assert!(serialized["actions"][1].get("submenu").is_none());
    }
}
