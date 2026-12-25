//! Address bar: input history, path completion, clipboard-path parsing and
//! `%VAR%` / `~` expansion.

use super::*;

/// Path completions shown under the address bar at most.
const SUGGEST_MAX: usize = 12;

/// Last submitted values of a text field, navigated with Up/Down: newest last,
/// unique, capped, with the in-progress text kept as a draft.
#[derive(Clone, Debug, Default)]
pub(crate) struct InputHistory {
    pub(super) entries: Vec<String>,
    pub(super) index: Option<usize>,
    pub(super) draft: String,
}

const INPUT_HISTORY_MAX: usize = 50;

impl InputHistory {
    /// Records a non-empty value, moves a repeat to the newest end and resets navigation.
    pub fn push(&mut self, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            self.reset();
            return;
        }
        self.entries.retain(|entry| entry != value);
        self.entries.push(value.to_string());
        if self.entries.len() > INPUT_HISTORY_MAX {
            let excess = self.entries.len() - INPUT_HISTORY_MAX;
            self.entries.drain(..excess);
        }
        self.reset();
    }

    /// Forgets the navigation position and draft (the entries stay).
    pub fn reset(&mut self) {
        self.index = None;
        self.draft.clear();
    }

    /// Older entry: the first call saves `current` as the draft.
    pub fn prev(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            self.index = None;
            return None;
        }
        match self.index {
            None => {
                self.draft = current.to_string();
                let i = self.entries.len() - 1;
                self.index = Some(i);
                Some(self.entries[i].clone())
            }
            Some(0) => None,
            Some(i) => {
                let i = i.min(self.entries.len() - 1);
                if i == 0 {
                    self.index = Some(0);
                    return None;
                }
                self.index = Some(i - 1);
                Some(self.entries[i - 1].clone())
            }
        }
    }

    /// Newer entry; past the newest one restores the draft.
    pub fn next(&mut self) -> Option<String> {
        let i = self.index?;
        if i + 1 < self.entries.len() {
            self.index = Some(i + 1);
            Some(self.entries[i + 1].clone())
        } else {
            self.index = None;
            Some(std::mem::take(&mut self.draft))
        }
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_windows_drive_prefix(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_drive_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Turns the path part of a `file://` URI (already stripped of the scheme)
/// into a local path, handling `file:///...`, `file://localhost/...`,
/// `file:///C:/...` and UNC `file://server/share/...`.
fn parse_file_uri(rest: &str) -> Option<PathBuf> {
    if rest.is_empty() {
        return None;
    }
    if rest.starts_with('/') {
        let decoded = percent_decode(rest);
        let bytes = decoded.as_bytes();
        if bytes.len() >= 4
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && (bytes[3] == b'/' || bytes[3] == b'\\')
        {
            return Some(PathBuf::from(&decoded[1..]));
        }
        return Some(PathBuf::from(decoded));
    }
    let (authority, path) = match rest.split_once('/') {
        Some((authority, tail)) => (percent_decode(authority), format!("/{tail}")),
        None => (percent_decode(rest), String::new()),
    };
    let decoded_path = percent_decode(&path);
    let authority_lower = authority.to_ascii_lowercase();
    if authority_lower.is_empty() || authority_lower == "localhost" {
        if decoded_path.is_empty() {
            return None;
        }
        return Some(PathBuf::from(decoded_path));
    }
    if is_windows_drive_prefix(&authority) {
        return Some(PathBuf::from(format!("{authority}{decoded_path}")));
    }
    let tail = decoded_path.trim_start_matches('/').replace('/', "\\");
    if tail.is_empty() {
        Some(PathBuf::from(format!("\\\\{authority}")))
    } else {
        Some(PathBuf::from(format!("\\\\{authority}\\{tail}")))
    }
}

fn is_navigable_uri(text: &str) -> bool {
    // Virtual pages, GVfs/network URIs (`smb://`, `dav://`, `mtp://`,
    // `onedrive://`, `network:///`, `trash:///`, etc.) and `folderfox:home`
    // are all classified without filesystem I/O by `Location::parse`.
    if !matches!(
        crate::location::Location::parse(Path::new(text)),
        crate::location::Location::Local(_)
    ) {
        return true;
    }
    // Cloud-dialog schemes accepted before an account exists.
    const SCHEMES: &[&str] = &[
        "cloud://",
        "sftp://",
        "ssh://",
        "ftp://",
        "ftps://",
        "webdav://",
        "s3://",
        "immich://",
        "cloudreve://",
    ];
    let lower = text.to_ascii_lowercase();
    SCHEMES.iter().any(|scheme| lower.starts_with(scheme) && lower.len() > scheme.len())
}

/// True when an address-bar entry is a filename wildcard mask (`*.jpg`,
/// `*invoice*`, `report_?.pdf`) rather than a path, URI, alias, or command.
pub(super) fn is_address_glob_query(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.contains(['*', '?'])
        && !s.contains(['/', '\\'])
        && !s.starts_with('@')
        && !s.starts_with('>')
        && !is_uri_input(s)
}

/// Cleans clipboard text into a path. Accepts trimmed text, wrapping quotes,
/// `file://` URIs, absolute Unix paths, Windows drive paths, UNC paths and
/// navigable cloud/network URIs. Plain text and relative fragments are None.
pub(super) fn parse_clipboard_path(raw: &str) -> Option<PathBuf> {
    let mut text = raw.trim();
    if text.len() >= 2 {
        let bytes = text.as_bytes();
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            text = text[1..text.len() - 1].trim();
        }
    }
    if text.is_empty() || text.contains(['\r', '\n']) {
        return None;
    }
    if let Some(rest) = strip_prefix_ci(text, "file://") {
        return parse_file_uri(rest);
    }
    if is_navigable_uri(text) {
        return Some(PathBuf::from(text));
    }
    if is_windows_drive_path(text) || text.starts_with("\\\\") || text.starts_with('/') {
        return Some(PathBuf::from(text));
    }
    None
}

/// Whether pasting `text` into the address bar should replace the whole field
/// (a complete path) instead of inserting it at the caret.
pub(super) fn is_full_path_paste(text: &str) -> bool {
    parse_clipboard_path(text).is_some()
}

impl Workspace {
    pub(super) fn sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Don't overwrite what the user is typing (the watcher reloads often).
        if self.address.focus_handle(cx).is_focused(window) {
            return;
        }
        self.force_sync_address(window, cx);
    }

    pub(super) fn force_sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.pane().read(cx).path.clone();
        if self.crumbs_path.as_deref() != Some(path.as_path()) {
            self.crumbs_path = Some(path.clone());
            self.crumbs_scroll.set_offset(point(px(0.), px(0.)));
        }
        // The start page has no path to type.
        let text = if crate::location::Location::parse(&path).is_home() {
            String::new()
        } else {
            path.to_string_lossy().into_owned()
        };
        if self.address.read(cx).value().as_str() != text {
            self.address.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    pub(super) fn on_address_event(
        &mut self,
        input: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::PressEnter { .. } => {
                // Enter on a highlighted completion puts it into the path; the
                // next Enter opens the path. Handled here because Input::enter
                // emits PressEnter before capture_key_down runs.
                if self.suggest_ix.is_some() && self.accept_suggestion(window, cx) {
                    self.suggest_ix = None;
                    cx.notify();
                    return;
                }
                let first = self.suggest.first().cloned();
                self.clear_suggestions();
                let raw = input.read(cx).value().trim().trim_matches('"').to_string();
                if raw.is_empty() {
                    self.address_editing = false;
                    self.focus_active(window, cx);
                    return;
                }
                self.address_history.push(&raw);
                // 0. Wildcard/mask pattern (`*.jpg`, `*invoice*`) searches the
                // open folder (or every indexed drive when on Home).
                if is_address_glob_query(&raw) {
                    self.address_editing = false;
                    self.search_open = true;
                    self.search_history.push(&raw);
                    self.search.update(cx, |s, cx| s.set_value(raw.clone(), window, cx));
                    self.force_sync_address(window, cx);
                    let pane = self.pane().clone();
                    pane.update(cx, |pane, cx| pane.search(raw, window, cx));
                    self.focus_active(window, cx);
                    cx.notify();
                    return;
                }
                // 1. Address bar @alias resolution (`aliases.json`, cached in RAM).
                if raw.starts_with('@') {
                    let aliases = cached_aliases();
                    if let Some(target) = aliases.resolve(&raw) {
                        self.address_editing = false;
                        self.navigate(target, window, cx);
                        return;
                    }
                }
                // 2. FTP quick URIs open the Cloud & FTP dialog (cloud:// is a
                // folder of the pane and falls through to navigation below).
                let low = raw.to_ascii_lowercase();
                if low.starts_with("ftp://") || low.starts_with("ftps://") {
                    self.address_editing = false;
                    self.open_cloud_dialog(window, cx);
                    return;
                }
                // 2b. sftp:// on Windows goes through the built-in SFTP client
                // (Linux keeps GVfs / sshfs for it).
                if cfg!(windows)
                    && low.starts_with("sftp://")
                    && let Some(path) = crate::cloud_vfs::adhoc_sftp(&raw)
                {
                    self.address_editing = false;
                    self.navigate(path, window, cx);
                    return;
                }
                // 3. Environment variables in a path (%USERPROFILE%, %TEMP%),
                // never inside URIs (cloud://, trash:///, disk:/// and other schemes).
                let expanded = if is_uri_input(&raw) { raw.clone() } else { expand_env_vars(&raw) };
                // Virtual URIs (`folderfox:home`, `trash:///`, `shell`, cloud,
                // GVfs, embedded pages) resolve immediately without filesystem I/O.
                let path = expand_home(&expanded);
                if !matches!(
                    crate::location::Location::parse(&path),
                    crate::location::Location::Local(_)
                ) {
                    self.address_editing = false;
                    self.navigate(path, window, cx);
                    return;
                }
                // 4. Local/UNC paths and address-bar commands resolve off the GPUI thread
                // so slow network shares never freeze the UI.
                let target_pane = self.pane().entity_id();
                let cwd_raw = self.pane().read(cx).path.clone();
                self.addr_submit_gen = self.addr_submit_gen.wrapping_add(1);
                let rev = self.addr_submit_gen;
                let raw_owned = expanded.clone();
                let first_owned = first.clone();
                cx.spawn_in(window, async move |this, cx| {
                    enum AddrTarget {
                        Command(folderfox_core::addrcmd::ParsedCommand, PathBuf, bool),
                        Dir(PathBuf),
                        File(PathBuf),
                        First(PathBuf),
                        Missing,
                    }
                    let raw_bg = raw_owned.clone();
                    let path_bg = path.clone();
                    let resolved = cx
                        .background_spawn(async move {
                            let cwd = fs::local_folder(&cwd_raw).unwrap_or(cwd_raw);
                            if let Some(cmd) = folderfox_core::addrcmd::parse_if_command(&raw_bg, &cwd, |p| p.exists()) {
                                let ok = cwd.is_dir();
                                return AddrTarget::Command(cmd, cwd, ok);
                            }
                            if path_bg.is_dir() {
                                AddrTarget::Dir(path_bg)
                            } else if path_bg.is_file() {
                                AddrTarget::File(path_bg)
                            } else if let Some(first) = first_owned {
                                AddrTarget::First(first)
                            } else {
                                AddrTarget::Missing
                            }
                        })
                        .await;
                    let _ = this.update_in(cx, |ws, window, cx| {
                        if ws.addr_submit_gen != rev || ws.pane().entity_id() != target_pane {
                            return;
                        }
                        match resolved {
                            AddrTarget::Command(cmd, cwd, cwd_ok) => {
                                ws.address_editing = false;
                                let mut proc = std::process::Command::new(&cmd.program);
                                proc.args(&cmd.args);
                                if cwd_ok {
                                    proc.current_dir(&cwd);
                                }
                                match proc.spawn() {
                                    Ok(mut child) => {
                                        std::thread::spawn(move || {
                                            let _ = child.wait();
                                        });
                                        window.push_notification(trf("Запущено: {}", &[&raw_owned]), cx);
                                    }
                                    Err(e) => {
                                        window.push_notification(
                                            trf("Не удалось выполнить «{}»: {}", &[&raw_owned, &crate::i18n::say(&e)]),
                                            cx,
                                        );
                                    }
                                }
                                ws.force_sync_address(window, cx);
                                ws.focus_active(window, cx);
                            }
                            AddrTarget::Dir(p) | AddrTarget::First(p) => {
                                ws.address_editing = false;
                                ws.navigate(p, window, cx);
                            }
                            AddrTarget::File(p) => {
                                ws.address_editing = false;
                                if crate::picker::try_activate(vec![p.clone()], window, cx) {
                                    return;
                                }
                                ops::open_reporting(p, window, cx);
                                let pane = ws.pane().clone();
                                pane.update(cx, |pane, cx| pane.focus(window, cx));
                            }
                            AddrTarget::Missing => {
                                window.push_notification(trf("Путь не найден: {}", &[&raw_owned]), cx);
                            }
                        }
                    });
                })
                .detach();
            }
            InputEvent::Change => {
                self.addr_submit_gen = self.addr_submit_gen.wrapping_add(1);
                self.address_history.reset();
                if input.focus_handle(cx).is_focused(window) {
                    let text = input.read(cx).value().to_string();
                    self.update_suggestions(text, cx);
                }
            }
            // Leaving the field without Enter restores the real path.
            InputEvent::Blur => {
                self.addr_submit_gen = self.addr_submit_gen.wrapping_add(1);
                self.address_history.reset();
                self.address_editing = false;
                self.clear_suggestions();
                self.force_sync_address(window, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    /// `/` in the list: type a path. On Linux the address bar starts with
    /// "/", elsewhere it takes the whole path selected.
    pub(super) fn on_type_path(&mut self, _: &TypePath, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = true;
        self.address.update(cx, |input, cx| {
            if cfg!(not(windows)) {
                input.set_value("/", window, cx);
            }
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Back to the list from an input (Esc).
    pub(super) fn clear_suggestions(&mut self) {
        self.suggest.clear();
        self.suggest_ix = None;
        // A listing still running must not bring the popup back.
        self._suggest_task = None;
    }

    pub(super) fn leave_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = false;
        self.clear_suggestions();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Folders under what is typed: the parent of the last segment, those
    /// starting with it first.
    pub(super) fn update_suggestions(&mut self, text: String, cx: &mut Context<Self>) {
        self.suggest_ix = None;
        let text = text.trim().trim_matches('"').to_string();
        if text.is_empty() {
            self.clear_suggestions();
            cx.notify();
            return;
        }
        self._suggest_task = Some(cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { complete_path(&text) }).await;
            let _ = this.update(cx, |this, cx| {
                this.suggest = found;
                cx.notify();
            });
        }));
    }

    /// Puts the highlighted (or first) completion into the address bar.
    pub(super) fn accept_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(path) = self.suggest.get(self.suggest_ix.unwrap_or(0)).cloned() else { return false };
        let mut text = path.to_string_lossy().into_owned();
        if !text.ends_with(std::path::MAIN_SEPARATOR) {
            text.push(std::path::MAIN_SEPARATOR);
        }
        self.address.update(cx, |input, cx| input.set_value(text.clone(), window, cx));
        // set_value does not emit InputEvent::Change: list the new folder here.
        self.update_suggestions(text, cx);
        true
    }

    pub(super) fn on_address_complete(&mut self, _: &AddressComplete, window: &mut Window, cx: &mut Context<Self>) {
        if !self.suggest.is_empty() && self.accept_suggestion(window, cx) {
            self.suggest_ix = None;
            cx.notify();
        }
    }

    pub(super) fn on_address_complete_prev(&mut self, _: &AddressCompletePrev, _: &mut Window, cx: &mut Context<Self>) {
        if !self.suggest.is_empty() {
            let n = self.suggest.len();
            self.suggest_ix = Some(self.suggest_ix.map_or(n - 1, |i| (i + n - 1) % n));
            cx.notify();
        }
    }

    /// Keys in the address bar before the input sees them: Esc leaves,
    /// arrows move through the completions. Tab is handled via the `AddressBar`
    /// action binding (actions run before `capture_key_down` in GPUI).
    pub(super) fn on_address_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.modified() {
            return;
        }
        match ks.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.leave_input(window, cx);
            }
            "down" if !self.suggest.is_empty() => {
                cx.stop_propagation();
                let n = self.suggest.len();
                self.suggest_ix = Some(self.suggest_ix.map_or(0, |i| (i + 1) % n));
                cx.notify();
            }
            "up" if !self.suggest.is_empty() => {
                cx.stop_propagation();
                let n = self.suggest.len();
                self.suggest_ix = Some(self.suggest_ix.map_or(n - 1, |i| (i + n - 1) % n));
                cx.notify();
            }
            "up" if self.suggest.is_empty() => {
                cx.stop_propagation();
                let current = self.address.read(cx).value().to_string();
                if let Some(text) = self.address_history.prev(&current) {
                    self.address.update(cx, |input, cx| input.set_value(text, window, cx));
                }
                cx.notify();
            }
            "down" if self.suggest.is_empty() => {
                cx.stop_propagation();
                if let Some(text) = self.address_history.next() {
                    self.address.update(cx, |input, cx| input.set_value(text, window, cx));
                }
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn on_focus_address(&mut self, _: &FocusAddress, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = true;
        self.force_sync_address(window, cx);
        self.address.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// `Ctrl+Shift+L`: open the path copied to the clipboard. A folder opens
    /// in the active pane; a file opens its parent folder with the file
    /// selected. Local existence checks run off the UI thread.
    pub(super) fn on_goto_clipboard_path(&mut self, _: &GoToClipboardPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some(raw) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            window.push_notification(tr("В буфере обмена нет пути"), cx);
            return;
        };
        let Some(path) = parse_clipboard_path(&raw) else {
            window.push_notification(tr("В буфере обмена нет пути"), cx);
            return;
        };
        // Virtual folders, Home, Shell paths, cloud locations and GVfs URIs
        // resolve themselves; opening them works like the address bar's URI branch.
        if !matches!(
            crate::location::Location::parse(&path),
            crate::location::Location::Local(_)
        ) {
            #[cfg(windows)]
            {
                let raw_path = path.to_string_lossy();
                if raw_path.to_ascii_lowercase().starts_with("sftp://")
                    && let Some(cloud) = crate::cloud_vfs::adhoc_sftp(&raw_path)
                {
                    self.address_editing = false;
                    self.clear_suggestions();
                    self.navigate(cloud, window, cx);
                    return;
                }
            }
            self.address_editing = false;
            self.clear_suggestions();
            self.navigate(path, window, cx);
            return;
        }
        let pane = self.pane().clone();
        let pane_id = pane.entity_id();
        let shown = path.to_string_lossy().into_owned();
        let path_bg = path;
        cx.spawn_in(window, async move |this, cx| {
            enum ClipTarget {
                Dir(PathBuf),
                File(PathBuf),
                Missing,
            }
            let resolved = cx
                .background_spawn(async move {
                    if path_bg.is_dir() {
                        ClipTarget::Dir(path_bg)
                    } else if path_bg.is_file() {
                        ClipTarget::File(path_bg)
                    } else {
                        ClipTarget::Missing
                    }
                })
                .await;
            let _ = this.update_in(cx, |ws, window, cx| {
                let active = ws.pane().entity_id() == pane_id;
                if active {
                    ws.address_editing = false;
                    ws.clear_suggestions();
                }
                match resolved {
                    ClipTarget::Dir(dir) => {
                        pane.update(cx, |p, cx| p.navigate(dir, window, cx));
                    }
                    ClipTarget::File(file) => {
                        let dir = file.parent().map(Path::to_path_buf);
                        let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
                        if let (Some(dir), Some(name)) = (dir, name) {
                            pane.update(cx, |p, cx| p.navigate_to_item(dir, name, window, cx));
                        } else if active {
                            window.push_notification(trf("Путь не найден: {}", &[&shown]), cx);
                        }
                    }
                    ClipTarget::Missing => {
                        if active {
                            window.push_notification(trf("Путь не найден: {}", &[&shown]), cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Completions under the address bar.
    pub(super) fn render_suggestions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, border, active, muted) = (theme.popover, theme.border, theme.list_active, theme.muted_foreground);
        deferred(
            v_flex()
                .id("address-suggest")
                .absolute()
                .top_full()
                .left_0()
                .w_full()
                .mt_1()
                .p_1()
                .bg(bg)
                .border_1()
                .border_color(border)
                .rounded_md()
                .shadow_md()
                .occlude()
                .children(self.suggest.iter().enumerate().map(|(i, path)| {
                    let target = path.clone();
                    h_flex()
                        .id(("suggest", i))
                        .gap_2()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .text_sm()
                        .cursor_pointer()
                        .when(self.suggest_ix == Some(i), |d| d.bg(active))
                        .hover(move |d| d.bg(active))
                        .child(Icon::new(IconName::Folder).size_4().text_color(muted))
                        .child(div().truncate().child(path.to_string_lossy().into_owned()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.suggest.clear();
                                this.suggest_ix = None;
                                this.navigate(target.clone(), window, cx);
                                this.focus_active(window, cx);
                            }),
                        )
                }))
                .child(div().px_2().pt_1().text_xs().text_color(muted).child(tr("Tab — дополнить · ↑↓ — выбрать"))),
        )
        .with_priority(1)
    }
}

/// "~" and "~/..." to the home folder.
struct AliasesCache {
    map: folderfox_core::aliases::AliasMap,
    stamp: Option<(Option<std::time::SystemTime>, u64)>,
    checked_at: std::time::Instant,
}

static ALIASES_CACHE: std::sync::Mutex<Option<AliasesCache>> = std::sync::Mutex::new(None);

fn cached_aliases() -> folderfox_core::aliases::AliasMap {
    let mut g = ALIASES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let file = crate::util::config_dir().map(|d| d.join("aliases.json"));
    if let Some(c) = g.as_mut() {
        if c.checked_at.elapsed() < std::time::Duration::from_secs(3) {
            return c.map.clone();
        }
        c.checked_at = std::time::Instant::now();
        let cur = file
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| (m.modified().ok(), m.len()));
        if cur == c.stamp {
            return c.map.clone();
        }
        let map: folderfox_core::aliases::AliasMap = file
            .as_deref()
            .map(crate::util::load_json_resilient)
            .unwrap_or_default();
        c.map = map.clone();
        c.stamp = cur;
        return map;
    }
    let stamp = file
        .as_deref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| (m.modified().ok(), m.len()));
    let map: folderfox_core::aliases::AliasMap = file
        .as_deref()
        .map(crate::util::load_json_resilient)
        .unwrap_or_default();
    *g = Some(AliasesCache {
        map: map.clone(),
        stamp,
        checked_at: std::time::Instant::now(),
    });
    map
}

fn expand_home(text: &str) -> PathBuf {
    if let Some(home) = dirs::home_dir() {
        if text == "~" {
            return home;
        }
        if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            return home.join(rest);
        }
    }
    PathBuf::from(text)
}

/// Expands `%VAR%` environment variable references in a typed path.
/// Unknown names, `%%` and an unclosed `%` are left exactly as typed.
pub(crate) fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push('%');
            rest = after;
            continue;
        };
        let var = &after[..end];
        if var.is_empty() {
            out.push_str("%%");
        } else if let Some(value) = env_var(var) {
            out.push_str(&value);
        } else {
            out.push('%');
            out.push_str(var);
            out.push('%');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn env_var(name: &str) -> Option<String> {
    if let Ok(value) = std::env::var(name) {
        return Some(value);
    }
    #[cfg(windows)]
    if let Some((_, value)) = std::env::vars_os().find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(name)) {
        return value.into_string().ok();
    }
    None
}

/// Whether typed address-bar text is a URI (scheme `://` or a virtual page),
/// whose `%` characters must stay as typed rather than be expanded as variables.
pub(super) fn is_uri_input(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else { return false };
    let valid = scheme.len() >= 2
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return false;
    }
    rest.starts_with("//")
        || matches!(
            scheme.to_ascii_lowercase().as_str(),
            "folderfox" | "trash" | "disk" | "downloads" | "recent"
        )
}

/// Folders completing `text`: subfolders of its parent whose names start
/// with the last segment (then those containing it), at most SUGGEST_MAX.
fn complete_path(text: &str) -> Vec<PathBuf> {
    // Network addresses would start `gio list` on every key press; only
    // ssh aliases (read from ~/.ssh/config) are offered for sftp:// and ssh://.
    if let Some((scheme, rest)) = text.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if cfg!(windows) || !(scheme == "sftp" || scheme == "ssh") || rest.contains(['/', '@']) {
            return Vec::new();
        }
        return crate::sshconfig::complete(rest)
            .into_iter()
            .take(SUGGEST_MAX)
            .map(|h| PathBuf::from(format!("{scheme}://{}/", h.alias)))
            .collect();
    }
    let path = expand_home(text);
    let ends_with_sep = text.ends_with('/') || text.ends_with('\\');
    let (dir, prefix) = if ends_with_sep {
        (path, String::new())
    } else {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                (parent.to_path_buf(), name.to_string_lossy().to_lowercase())
            }
            _ => return Vec::new(),
        }
    };
    let Ok(entries) = fs::list_dir(&dir) else { return Vec::new() };
    let mut starts: Vec<&fs::Entry> = Vec::new();
    let mut contains: Vec<&fs::Entry> = Vec::new();
    for e in entries.iter().filter(|e| e.is_dir) {
        if e.name_lower.starts_with(&prefix) {
            starts.push(e);
        } else if !prefix.is_empty() && e.name_lower.contains(&prefix) {
            contains.push(e);
        }
    }
    // Hidden folders only when asked for with a leading dot.
    let hidden_ok = prefix.starts_with('.');
    let key = |e: &&fs::Entry| e.name_lower.clone();
    starts.sort_by_key(key);
    contains.sort_by_key(key);
    starts
        .into_iter()
        .chain(contains)
        .filter(|e| hidden_ok || !e.hidden)
        .filter(|e| !(prefix.is_empty() && ends_with_sep) || !e.hidden)
        .take(SUGGEST_MAX)
        .map(|e| dir.join(&e.name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use std::path::PathBuf;

    #[test]
    fn clipboard_accepts_virtual_and_network_uris() {
        for uri in [
            "trash:///",
            "recent:///",
            "disk:///",
            "disk:///home/me",
            "downloads:///",
            "git:///",
            "network:///",
            "folderfox:home",
            "mtp://device",
            "mtp://",
            "onedrive://account",
            "smb://nas/share",
            "dav://host/dir",
            "davs://host/dir",
            "afp://host/share",
            "nfs://host/export",
            "gphoto2://camera",
        ] {
            assert_eq!(parse_clipboard_path(uri), Some(PathBuf::from(uri)), "{uri}");
            assert!(is_full_path_paste(uri), "{uri}");
        }
        for plain in ["hello world", "src/main.rs", "https://example.com/x", "foo: bar"] {
            assert_eq!(parse_clipboard_path(plain), None, "{plain:?}");
            assert!(!is_full_path_paste(plain), "{plain:?}");
        }
    }
}
