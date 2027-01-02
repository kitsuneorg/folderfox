//! Ctrl+P quick jump: rows, peek and the dialog body.

use super::*;

#[derive(Clone, Debug)]
struct JumpRow {
    path: PathBuf,
    is_file: bool,
    score: Option<f32>,
    kind: String,
    snippet: String,
    location: String,
}

/// Rows sharing the same parent folder, in first-appearance folder order.
#[derive(Clone, Debug)]
struct JumpGroup {
    folder: PathBuf,
    folder_label: String,
    rows: Vec<JumpRow>,
}

/// Groups jump rows by their parent folder while preserving the folder's
/// first-appearance order and the relative ranking order inside each group.
fn group_jump_rows(rows: &[JumpRow]) -> Vec<JumpGroup> {
    let mut groups: Vec<JumpGroup> = Vec::new();
    for row in rows {
        let folder = row
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| row.path.clone());
        if let Some(group) = groups.iter_mut().find(|group| group.folder == folder) {
            group.rows.push(row.clone());
        } else {
            let folder_label = folder.to_string_lossy().into_owned();
            groups.push(JumpGroup {
                folder,
                folder_label,
                rows: vec![row.clone()],
            });
        }
    }
    groups
}

/// Flattens grouped rows back into the exact top-to-bottom visual order.
fn ordered_jump_rows(rows: &[JumpRow]) -> Vec<JumpRow> {
    group_jump_rows(rows)
        .into_iter()
        .flat_map(|group| group.rows)
        .collect()
}

#[derive(Clone)]
struct JumpPeek {
    path: PathBuf,
    is_file: bool,
    loading: bool,
    error: Option<String>,
    size: Option<u64>,
    modified: Option<std::time::SystemTime>,
    snippet: Option<String>,
    dimensions: Option<(u32, u32)>,
    folder_stats: Option<(usize, usize)>,
    sibling_count: Option<usize>,
}

/// Reads the small preview facts of a Quick Jump row off the UI thread.
fn load_jump_peek(path: PathBuf, is_file: bool) -> JumpPeek {
    use std::io::Read as _;
    let meta = std::fs::metadata(&path).ok();
    let mut peek = JumpPeek {
        path: path.clone(),
        is_file,
        loading: false,
        error: None,
        size: is_file.then(|| meta.as_ref().map(|m| m.len())).flatten(),
        modified: meta.as_ref().and_then(|m| m.modified().ok()),
        snippet: None,
        dimensions: None,
        folder_stats: None,
        sibling_count: None,
    };
    if meta.is_none() {
        peek.error = Some(tr("Не удалось открыть").to_string());
        return peek;
    }
    if !is_file {
        if let Ok(read) = std::fs::read_dir(&path) {
            let (mut folders, mut files) = (0usize, 0usize);
            for entry in read.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    folders += 1;
                } else {
                    files += 1;
                }
            }
            peek.folder_stats = Some((folders, files));
        }
        return peek;
    }
    if let Some(parent) = path.parent() {
        if let Ok(read) = std::fs::read_dir(parent) {
            let mut count = 0usize;
            for entry in read {
                if entry.is_err() {
                    continue;
                }
                count += 1;
                if count > 500 {
                    break;
                }
            }
            peek.sibling_count = Some(count);
        }
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let image = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff"
    );
    if image {
        peek.dimensions = image::image_dimensions(&path).ok();
    }
    let binary = image
        || matches!(
            ext.as_str(),
            "mp3"
                | "wav"
                | "flac"
                | "ogg"
                | "m4a"
                | "aac"
                | "mp4"
                | "mkv"
                | "mov"
                | "avi"
                | "webm"
                | "zip"
                | "7z"
                | "rar"
                | "tar"
                | "gz"
                | "xz"
                | "bz2"
                | "zst"
                | "iso"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "bin"
                | "pdf"
        );
    if !binary && peek.size.is_some_and(|size| size > 0) {
        if let Ok(file) = std::fs::File::open(&path) {
            let mut buf = Vec::new();
            if file.take(4096).read_to_end(&mut buf).is_ok() && !buf.contains(&0) {
                let text = String::from_utf8_lossy(&buf);
                let mut lines = Vec::new();
                for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    if lines.len() >= 3 {
                        break;
                    }
                    lines.push(line);
                }
                if !lines.is_empty() {
                    let mut snippet = lines.join(" · ");
                    if snippet.chars().count() > 180 {
                        snippet = snippet.chars().take(179).collect::<String>();
                        snippet.push('…');
                    }
                    peek.snippet = Some(snippet);
                }
            }
        }
    }
    peek
}

/// Enabled, usable plugin advertising `Capability::Search`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchProvider {
    id: String,
    name: String,
}

fn discover_search_providers(cx: &App) -> Vec<SearchProvider> {
    let g = crate::settings::General::get(cx);
    crate::plugins::list()
        .iter()
        .filter(|p| {
            p.usable_for(&g.plugins)
                && g.plugins.active(&p.manifest.id)
                && p.manifest
                    .capabilities
                    .contains(&folderfox_plugin::Capability::Search)
        })
        .map(|p| {
            let localized = p.manifest.name.get(&g.language).trim();
            let name = if localized.is_empty() {
                p.manifest.id.clone()
            } else {
                localized.to_string()
            };
            SearchProvider {
                id: p.manifest.id.clone(),
                name,
            }
        })
        .collect()
}

/// Ctrl+P: universal fuzzy jump to known folders AND indexed files, plus optional
/// search plugins advertising `Capability::Search`. Ctrl+Enter opens in split.
pub(in crate::workspace) struct QuickJump {
    pub(in crate::workspace) input: Entity<InputState>,
    items: Vec<PathBuf>,
    root: PathBuf,
    file_results: Vec<PathBuf>,
    file_error: Option<String>,
    search_providers: Vec<SearchProvider>,
    active_provider: Option<usize>,
    semantic_loading: bool,
    semantic_searched: bool,
    semantic_error: String,
    semantic_results: Vec<folderfox_plugin::SearchHit>,
    search_gen: u64,
    _search_task: Option<Task<()>>,
    peek: Option<JumpPeek>,
    peek_hold_space: bool,
    _peek_task: Option<Task<()>>,
    group_by_folder: bool,
    keyboard_nav: bool,
    selected: usize,
    scroll: ScrollHandle,
    workspace: WeakEntity<Workspace>,
    _subs: Vec<Subscription>,
}

impl QuickJump {
    pub(in crate::workspace) fn new(items: Vec<PathBuf>, root: PathBuf, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Папка или файл: часть пути или имени")));
        let search_providers = discover_search_providers(cx);
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.selected = 0;
                this.keyboard_nav = false;
                this.peek = None;
                this.peek_hold_space = false;
                this._peek_task = None;
                this.scroll.scroll_to_item(0);
                this.schedule_search(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                let in_split = window.modifiers().control;
                this.accept(in_split, window, cx);
            }
            _ => {}
        })];
        Self {
            input,
            items,
            root,
            file_results: Vec::new(),
            file_error: None,
            search_providers,
            active_provider: None,
            semantic_loading: false,
            semantic_searched: false,
            semantic_error: String::new(),
            semantic_results: Vec::new(),
            search_gen: 0,
            _search_task: None,
            peek: None,
            peek_hold_space: false,
            _peek_task: None,
            group_by_folder: false,
            keyboard_nav: false,
            selected: 0,
            scroll: ScrollHandle::new(),
            workspace,
            _subs: subs,
        }
    }

    fn current_provider(&self) -> Option<&SearchProvider> {
        self.active_provider.and_then(|idx| self.search_providers.get(idx))
    }

    fn set_provider(&mut self, provider: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let next = provider.filter(|idx| *idx < self.search_providers.len());
        if self.active_provider == next {
            return;
        }
        self.active_provider = next;
        self.selected = 0;
        self.keyboard_nav = false;
        self.peek = None;
        self._peek_task = None;
        self.scroll.scroll_to_item(0);
        self.semantic_error.clear();
        self.semantic_searched = false;
        self.semantic_results.clear();
        let placeholder = match self.current_provider() {
            None => tr("Папка или файл: часть пути или имени").to_string(),
            Some(p) if self.search_providers.len() == 1 || p.id == "semantic" => {
                tr("Поиск по смыслу: опишите содержимое файла").to_string()
            }
            Some(p) => trf("Поиск: {}", &[&p.name]),
        };
        self.input.update(cx, |inp, cx| inp.set_placeholder(placeholder, window, cx));
        self.schedule_search(cx);
        cx.notify();
    }

    fn cycle_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_providers.is_empty() {
            return;
        }
        let next = match self.active_provider {
            None => Some(0),
            Some(idx) if idx + 1 < self.search_providers.len() => Some(idx + 1),
            Some(_) => None,
        };
        self.set_provider(next, window, cx);
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let generation = self.search_gen;
        self.file_results.clear();
        self.file_error = None;
        let query = self.input.read(cx).value().trim().to_string();
        if query.chars().count() < 2 {
            self._search_task = None;
            self.file_results.clear();
            self.semantic_results.clear();
            self.semantic_loading = false;
            self.semantic_searched = false;
            self.semantic_error.clear();
            return;
        }
        if let Some(provider) = self.current_provider().cloned() {
            self.semantic_loading = true;
            self.semantic_searched = false;
            self.semantic_error.clear();
            self._search_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(220)).await;
                let (tx, rx) = futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let res = crate::plugins::search_with(
                        &provider.id,
                        &query,
                        None,
                        25,
                        std::time::Duration::from_secs(20),
                    );
                    let _ = tx.send(res);
                });
                if let Ok(res) = rx.await {
                    let _ = this.update(cx, |this, cx| {
                        if this.search_gen != generation {
                            return;
                        }
                        this.semantic_loading = false;
                        this.semantic_searched = true;
                        match res {
                            Ok(hits) => {
                                this.semantic_results = hits;
                                this.semantic_error.clear();
                            }
                            Err(err) => {
                                this.semantic_results.clear();
                                this.semantic_error = err;
                            }
                        }
                        cx.notify();
                    });
                }
            }));
            return;
        }
        self.semantic_loading = false;
        let root = self.root.clone();
        let engine = crate::settings::General::get(cx).search_engine();
        self._search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(120)).await;
            let reply = crate::everything::search(query, root, engine, None);
            let result = reply.await.unwrap_or_else(|e| Err(e.to_string()));
            match result {
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.search_gen != generation {
                            return;
                        }
                        this.file_error = Some(e);
                        cx.notify();
                    });
                }
                Ok(entries) => {
                let files: Vec<PathBuf> = entries
                    .into_iter()
                    .filter(|e| !e.is_dir)
                    .take(25)
                    .filter_map(|e| e.full().cloned())
                    .collect();
                let _ = this.update(cx, |this, cx| {
                    if this.search_gen != generation {
                        return;
                    }
                    this.file_results = files;
                    cx.notify();
                });
                }
            }
        }));
    }

    /// Subsequence match over the lowercased path; closer, later and
    /// name-only matches rank higher.
    fn folder_matches(&self, cx: &App) -> Vec<PathBuf> {
        let q: Vec<char> = self.input.read(cx).value().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        if q.is_empty() {
            return self.items.iter().take(40).cloned().collect();
        }
        let mut scored: Vec<(i64, &PathBuf)> = self
            .items
            .iter()
            .filter_map(|p| {
                let text: Vec<char> = p.to_string_lossy().to_lowercase().chars().collect();
                let name_start = text.iter().rposition(|c| *c == '\\' || *c == '/').map_or(0, |i| i + 1);
                let (mut qi, mut score, mut last) = (0, 0i64, None::<usize>);
                for (i, c) in text.iter().enumerate() {
                    if qi < q.len() && *c == q[qi] {
                        score += if last == Some(i.wrapping_sub(1)) { 8 } else { 1 };
                        if i >= name_start {
                            score += 4;
                        }
                        last = Some(i);
                        qi += 1;
                    }
                }
                (qi == q.len()).then_some((score * 100 - text.len() as i64, p))
            })
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        scored.into_iter().take(25).map(|(_, p)| p.clone()).collect()
    }

    fn rows(&self, cx: &App) -> (Vec<JumpRow>, usize) {
        if self.active_provider.is_some() {
            let out = self
                .semantic_results
                .iter()
                .map(|h| JumpRow {
                    path: h.path.clone(),
                    is_file: true,
                    score: Some(h.score),
                    kind: h.kind.clone(),
                    snippet: h.snippet.clone(),
                    location: h.location.clone(),
                })
                .collect();
            return (out, 0);
        }
        let folders = self.folder_matches(cx);
        let folder_count = folders.len();
        let mut out: Vec<JumpRow> = folders
            .into_iter()
            .map(|path| JumpRow {
                path,
                is_file: false,
                score: None,
                kind: String::new(),
                snippet: String::new(),
                location: String::new(),
            })
            .collect();
        for f in &self.file_results {
            out.push(JumpRow {
                path: f.clone(),
                is_file: true,
                score: None,
                kind: String::new(),
                snippet: String::new(),
                location: String::new(),
            });
        }
        (out, folder_count)
    }

    /// Rows in the exact visual top-to-bottom order. Folders stay above file
    /// results; when `group_by_folder` is enabled, file/semantic rows are
    /// flattened in the same folder-grouped order they are rendered in.
    fn display_rows(&self, cx: &App) -> Vec<JumpRow> {
        let (rows, _) = self.rows(cx);
        if !self.group_by_folder {
            return rows;
        }
        let mut out: Vec<JumpRow> = rows.iter().filter(|row| !row.is_file).cloned().collect();
        let file_rows: Vec<JumpRow> = rows.into_iter().filter(|row| row.is_file).collect();
        out.extend(ordered_jump_rows(&file_rows));
        out
    }

    fn toggle_group_by_folder(&mut self, cx: &mut Context<Self>) {
        self.group_by_folder = !self.group_by_folder;
        self.selected = 0;
        self.keyboard_nav = false;
        self.scroll.scroll_to_item(0);
        self.refresh_peek_for_selection(cx);
        cx.notify();
    }

    fn highlighted_row(&self, cx: &App) -> Option<JumpRow> {
        let rows = self.display_rows(cx);
        rows.get(self.selected).cloned()
    }

    fn toggle_peek(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.highlighted_row(cx) else { return };
        if self.peek.as_ref().is_some_and(|peek| peek.path == row.path) {
            self.close_peek(cx);
            return;
        }
        self.start_peek(row.path, row.is_file, cx);
    }

    fn start_peek(&mut self, path: PathBuf, is_file: bool, cx: &mut Context<Self>) {
        self.peek = Some(JumpPeek {
            path: path.clone(),
            is_file,
            loading: true,
            error: None,
            size: None,
            modified: None,
            snippet: None,
            dimensions: None,
            folder_stats: None,
            sibling_count: None,
        });
        let loaded_path = path.clone();
        self._peek_task = Some(cx.spawn(async move |this, cx| {
            let data = cx
                .background_spawn(async move { load_jump_peek(loaded_path, is_file) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.peek.as_ref().is_some_and(|peek| peek.path == data.path) {
                    this.peek = Some(data);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn refresh_peek_for_selection(&mut self, cx: &mut Context<Self>) {
        if self.peek.is_none() {
            return;
        }
        let Some(row) = self.highlighted_row(cx) else { return };
        if self.peek.as_ref().is_some_and(|peek| peek.path == row.path) {
            return;
        }
        self.start_peek(row.path, row.is_file, cx);
    }

    fn close_peek(&mut self, cx: &mut Context<Self>) -> bool {
        self.peek_hold_space = false;
        if self.peek.take().is_some() {
            self._peek_task = None;
            cx.notify();
            true
        } else {
            false
        }
    }

    fn accept(&mut self, in_split: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Avoid jumping to a stale provider result while a new query is in flight.
        if self.active_provider.is_some() && self.semantic_loading {
            return;
        }
        let rows = self.display_rows(cx);
        let Some(row) = rows.get(self.selected).cloned() else { return };
        window.close_dialog(cx);
        let _ = self.workspace.update(cx, |ws, cx| {
            let (target_dir, select_name) = if row.is_file {
                let parent = row.path.parent().map(Path::to_path_buf).unwrap_or_else(|| row.path.clone());
                let name = row.path.file_name().map(|n| n.to_string_lossy().into_owned());
                (parent, name)
            } else {
                (row.path, None)
            };
            if in_split {
                ws.split_active_pane(folderfox_core::split_tree::SplitAxis::Horizontal, target_dir, false, window, cx);
                if let Some(name) = select_name {
                    ws.pane().update(cx, |p, _| p.select_name(name));
                }
            } else {
                ws.navigate(target_dir, window, cx);
                if let Some(name) = select_name {
                    ws.pane().update(cx, |p, _| p.select_name(name));
                }
            }
        });
    }
}

impl Render for QuickJump {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, folder_count) = self.rows(cx);
        let count = rows.len();
        self.selected = self.selected.min(count.saturating_sub(1));
        let theme = cx.theme();
        let (active, muted, primary, danger, border, fg, panel) = (
            theme.list_active,
            theme.muted_foreground,
            theme.primary,
            theme.danger,
            theme.border,
            theme.foreground,
            theme.secondary,
        );
        let _ = window;
        let peek_view = self.peek.clone().map(|peek| {
            let name = fs::display_name(&peek.path);
            let parent = peek
                .path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut meta_parts: Vec<String> = Vec::new();
            if let Some(size) = peek.size {
                meta_parts.push(fs::format_size(size));
            }
            if let Some(modified) = peek.modified {
                meta_parts.push(fs::format_time(Some(modified)));
            }
            if let Some((w, h)) = peek.dimensions {
                meta_parts.push(format!("{}×{}", w, h));
            }
            if let Some((folders, files)) = peek.folder_stats {
                meta_parts.push(trf("Папок: {} · файлов: {}", &[&folders, &files]));
            }
            if let Some(siblings) = peek.sibling_count {
                if siblings > 500 {
                    meta_parts.push(tr("В папке: >500 эл.").to_string());
                } else {
                    meta_parts.push(trf("В папке: {} эл.", &[&siblings]));
                }
            }
            let meta_line = if peek.loading {
                tr("Загрузка…").to_string()
            } else if let Some(err) = &peek.error {
                err.clone()
            } else {
                meta_parts.join(" · ")
            };
            let has_meta = !meta_line.is_empty();
            let meta_color = if peek.error.is_some() { danger } else { muted };
            let snippet = peek.snippet;
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(panel.opacity(0.5))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(if peek.is_file { Lucide::FileText } else { Lucide::Folder })
                                .size_4()
                                .flex_shrink_0()
                                .text_color(primary),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .truncate()
                                        .child(name),
                                )
                                .child(div().text_xs().text_color(muted).truncate().child(parent)),
                        )
                        .child(
                            Button::new("jump-peek-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .named_tooltip(tr("Закрыть"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_peek(cx);
                                })),
                        ),
                )
                .when(has_meta, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(meta_color)
                            .truncate()
                            .child(meta_line),
                    )
                })
                .when_some(snippet, |d, snippet| {
                    d.child(div().text_xs().text_color(muted).truncate().child(snippet))
                })
        });
        let list_max_h = if peek_view.is_some() {
            crate::ui::s(260.)
        } else {
            crate::ui::s(380.)
        };
        let mut list_children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 2);
        if self.active_provider.is_some() {
            if self.semantic_loading {
                list_children.push(
                    div()
                        .px_2()
                        .py_3()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Поиск по смыслу…"))
                        .into_any_element(),
                );
            } else if !self.semantic_error.is_empty() {
                list_children.push(
                    div()
                        .px_2()
                        .py_3()
                        .text_xs()
                        .text_color(danger)
                        .child(self.semantic_error.clone())
                        .into_any_element(),
                );
            } else if rows.is_empty() {
                let empty_msg = if self.semantic_searched {
                    tr("Ничего не найдено по смыслу")
                } else {
                    tr("Введите запрос (от 2 символов) для поиска по смыслу")
                };
                list_children.push(
                    div()
                        .px_2()
                        .py_3()
                        .text_xs()
                        .text_color(muted)
                        .child(empty_msg)
                        .into_any_element(),
                );
            }
        } else if let Some(e) = self.file_error.as_ref() {
            list_children.push(div().px_2().py_3().text_xs().text_color(danger).child(e.clone()).into_any_element());
        } else if folder_count > 0 {
            list_children.push(
                div()
                    .px_2()
                    .pt_1()
                    .text_size(crate::ui::s(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(tr("Папки"))
                    .into_any_element(),
            );
        }
        enum JumpEntry {
            Section(&'static str),
            GroupHeader { folder: PathBuf, label: String, count: usize },
            Row { row: JumpRow, index: usize, indented: bool },
        }
        let mut entries: Vec<JumpEntry> = Vec::with_capacity(rows.len() + 4);
        if self.active_provider.is_some() {
            if self.group_by_folder {
                let mut index = 0usize;
                for group in group_jump_rows(&rows) {
                    let group_count = group.rows.len();
                    entries.push(JumpEntry::GroupHeader {
                        folder: group.folder,
                        label: group.folder_label,
                        count: group_count,
                    });
                    for row in group.rows {
                        entries.push(JumpEntry::Row { row, index, indented: true });
                        index += 1;
                    }
                }
            } else {
                for (index, row) in rows.iter().cloned().enumerate() {
                    entries.push(JumpEntry::Row { row, index, indented: false });
                }
            }
        } else {
            let folder_rows: Vec<JumpRow> = rows.iter().take(folder_count).cloned().collect();
            let file_rows: Vec<JumpRow> = rows.iter().skip(folder_count).cloned().collect();
            for (index, row) in folder_rows.into_iter().enumerate() {
                entries.push(JumpEntry::Row { row, index, indented: false });
            }
            if !file_rows.is_empty() {
                entries.push(JumpEntry::Section(tr("Файлы")));
                if self.group_by_folder {
                    let mut index = folder_count;
                    for group in group_jump_rows(&file_rows) {
                        let group_count = group.rows.len();
                        entries.push(JumpEntry::GroupHeader {
                            folder: group.folder,
                            label: group.folder_label,
                            count: group_count,
                        });
                        for row in group.rows {
                            entries.push(JumpEntry::Row { row, index, indented: true });
                            index += 1;
                        }
                    }
                } else {
                    for (offset, row) in file_rows.into_iter().enumerate() {
                        entries.push(JumpEntry::Row {
                            row,
                            index: folder_count + offset,
                            indented: false,
                        });
                    }
                }
            }
        }
        let mut group_header_index = 0usize;
        let mut row_child_indices: Vec<usize> = vec![0; count];
        for entry in entries {
            match entry {
                JumpEntry::Section(title) => {
                    list_children.push(
                        div()
                            .px_2()
                            .pt_2()
                            .text_size(crate::ui::s(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(title)
                            .into_any_element(),
                    );
                }
                JumpEntry::GroupHeader { folder, label, count: group_count } => {
                    let group_id = group_header_index;
                    group_header_index += 1;
                    let open_folder = folder;
                    list_children.push(
                        h_flex()
                            .id(("jump-group", group_id))
                            .px_2()
                            .pt_2()
                            .pb_0p5()
                            .gap_1p5()
                            .items_center()
                            .cursor_pointer()
                            .child(
                                Icon::new(Lucide::Folder)
                                    .size_3p5()
                                    .flex_shrink_0()
                                    .text_color(muted),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(muted)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(label),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .rounded_full()
                                    .bg(primary.opacity(0.14))
                                    .text_size(crate::ui::s(10.))
                                    .text_color(primary)
                                    .flex_shrink_0()
                                    .child(group_count.to_string()),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.active_provider.is_some() && this.semantic_loading {
                                    return;
                                }
                                window.close_dialog(cx);
                                let folder = open_folder.clone();
                                let _ = this
                                    .workspace
                                    .update(cx, |ws, cx| ws.navigate(folder, window, cx));
                            }))
                            .into_any_element(),
                    );
                }
                JumpEntry::Row { row, index, indented } => {
                    if let Some(slot) = row_child_indices.get_mut(index) {
                        *slot = list_children.len();
                    }
                    let label = fs::display_name(&row.path);
                    let full = row
                        .path
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| row.path.to_string_lossy().into_owned());
                    let icon = if !row.is_file {
                        Lucide::Folder
                    } else {
                        match row.kind.as_str() {
                            "code" => Lucide::Code,
                            "text" | "doc" | "pdf" => Lucide::FileText,
                            "image" | "video" => Lucide::Image,
                            "audio" => Lucide::Music,
                            _ => Lucide::File,
                        }
                    };
                    let score_badge = row.score.map(|s| format!("{}%", (s * 100.0).round() as u32));
                    let peek_open = self
                        .peek
                        .as_ref()
                        .is_some_and(|peek| peek.path == row.path);
                    let loc = row.location;
                    let snippet = row.snippet;
                    let item = v_flex()
                        .id(("jump", index))
                        .px_2()
                        .py_1()
                        .gap_0p5()
                        .rounded_md()
                        .when(indented, |d| d.pl_4())
                        .cursor_pointer()
                        .when(index == self.selected, |d| d.bg(active))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(icon).size_3p5().text_color(if row.is_file { muted } else { primary }))
                                .child(div().text_sm().flex_shrink_0().child(label))
                                .when_some(score_badge, |d, pct| {
                                    d.child(div().text_xs().text_color(primary).flex_shrink_0().child(pct))
                                })
                                .when(!loc.is_empty(), |d| {
                                    d.child(div().text_xs().text_color(muted).flex_shrink_0().child(loc))
                                })
                                .when(!indented, |d| {
                                    d.child(div().text_xs().text_color(muted).truncate().child(full))
                                })
                                .when(index == self.selected, |d| {
                                    d.child(
                                        div()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .child(
                                                Button::new(("jump-peek", index))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(if peek_open { Lucide::ScanEye } else { Lucide::Eye })
                                                    .named_tooltip(format!("{}  Ctrl+Space", tr("Просмотр")))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.selected = index;
                                                        this.toggle_peek(cx);
                                                    })),
                                            ),
                                    )
                                }),
                        )
                        .when(!snippet.is_empty(), |d| {
                            d.child(div().pl_5().text_xs().text_color(muted).truncate().child(snippet))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.selected = index;
                            this.accept(window.modifiers().control, window, cx);
                        }));
                    list_children.push(item.into_any_element());
                }
            }
        }
        let active_provider = self.active_provider;
        let semantic_mode = active_provider.is_some();
        let has_providers = !self.search_providers.is_empty();
        let single_provider = self.search_providers.len() == 1;
        let provider_buttons: Vec<(usize, String)> = self
            .search_providers
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                let label = if single_provider && p.id == "semantic" {
                    tr("По смыслу").to_string()
                } else {
                    p.name.clone()
                };
                (idx, label)
            })
            .collect();
        v_flex()
            .gap_2()
            .key_context("QuickJump")
            .on_action(cx.listener(|this, _: &QuickJumpToggleMode, window, cx| {
                this.cycle_provider(window, cx);
            }))
            .on_action(cx.listener(|this, _: &super::QuickJumpClosePeek, _window, cx| {
                if this.peek.is_some() {
                    this.close_peek(cx);
                } else {
                    cx.propagate();
                }
            }))
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                let mods = ev.keystroke.modifiers;
                if (key == "space" || ev.keystroke.key_char.as_deref() == Some(" "))
                    && !mods.alt
                    && !mods.platform
                    && !mods.shift
                {
                    if mods.control {
                        window.prevent_default();
                        cx.stop_propagation();
                        if !ev.is_held {
                            this.peek_hold_space = false;
                            this.toggle_peek(cx);
                        }
                        return;
                    }
                    if this.input.read(cx).value().is_empty() {
                        window.prevent_default();
                        cx.stop_propagation();
                        if !ev.is_held {
                            if this.peek.is_none() {
                                this.toggle_peek(cx);
                                this.peek_hold_space = true;
                            } else {
                                this.close_peek(cx);
                            }
                        }
                        return;
                    }
                }
                match key {
                    "down" => {
                        cx.stop_propagation();
                        this.keyboard_nav = true;
                        this.selected = (this.selected + 1).min(count.saturating_sub(1));
                        let child_ix = row_child_indices.get(this.selected).copied().unwrap_or(this.selected);
                        this.scroll.scroll_to_item(child_ix);
                        this.refresh_peek_for_selection(cx);
                        cx.notify();
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.keyboard_nav = true;
                        this.selected = this.selected.saturating_sub(1);
                        let child_ix = row_child_indices.get(this.selected).copied().unwrap_or(this.selected);
                        this.scroll.scroll_to_item(child_ix);
                        this.refresh_peek_for_selection(cx);
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _window, cx| {
                if this.peek_hold_space && ev.keystroke.key.as_str() == "space" {
                    this.close_peek(cx);
                }
            }))
            .when(has_providers, |d| {
                d.child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("jump-mode-std")
                                .xsmall()
                                .when(!semantic_mode, |b| b.primary())
                                .when(semantic_mode, |b| b.ghost())
                                .label(tr("Файлы и папки"))
                                .on_click(cx.listener(|this, _, window, cx| this.set_provider(None, window, cx))),
                        )
                        .children(provider_buttons.into_iter().map(|(idx, label)| {
                            let is_active = active_provider == Some(idx);
                            Button::new(("jump-mode-provider", idx))
                                .xsmall()
                                .when(is_active, |b| b.primary())
                                .when(!is_active, |b| b.ghost())
                                .icon(Lucide::Search)
                                .label(label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.set_provider(Some(idx), window, cx);
                                }))
                        }))
                        .child(div().flex_1())
                        .child(
                            Button::new("jump-open-sem-full")
                                .xsmall()
                                .ghost()
                                .icon(Lucide::ScanEye)
                                .label(tr("Окно с превью"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let root = this.root.clone();
                                    let ws = this.workspace.clone();
                                    window.close_dialog(cx);
                                    crate::semantic_ui::open(root, ws, window, cx);
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(if semantic_mode { Lucide::Search } else { Lucide::Folder })
                            .size_4()
                            .flex_shrink_0()
                            .text_color(if semantic_mode { primary } else { muted }),
                    )
                    .child(div().flex_1().min_w_0().child(Input::new(&self.input)))
                    .child(
                        Button::new("jump-group-folder")
                            .xsmall()
                            .selected(self.group_by_folder)
                            .icon(Lucide::FolderTree)
                            .label(tr("По папкам"))
                            .on_click(cx.listener(|this, _, _window, cx| this.toggle_group_by_folder(cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("jump-list")
                    .max_h(list_max_h)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(list_children),
            )
            .when_some(peek_view, |d, peek| d.child(peek))
            .child(div().text_xs().text_color(muted).child(if has_providers {
                tr("↑↓ — выбор · Tab — по смыслу · Enter — перейти · Ctrl+Enter — в сплит")
            } else {
                tr("↑↓ — выбор · Enter — перейти · Ctrl+Enter — в сплит")
            }))
    }
}

#[cfg(test)]
#[path = "workspace_quick_jump_tests.rs"]
mod tests;
