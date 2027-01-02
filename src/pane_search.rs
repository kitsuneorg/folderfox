//! Search, history navigation and the filter.

use super::*;

/// Rewrites global tag prefixes (`alltag:` / `tag*:`) at token boundaries to
/// `tag:` and returns `(true, rewritten)` when at least one was present.
fn strip_global_tag_prefix(input: &str) -> (bool, String) {
    let lower = input.to_ascii_lowercase();
    if !lower.contains("alltag:") && !lower.contains("tag*:") {
        return (false, input.to_string());
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut is_global = false;
    let matches_ascii = |start: usize, pat: &str| -> bool {
        let mut idx = start;
        for b in pat.bytes() {
            let Some(&ch) = chars.get(idx) else { return false };
            if !ch.is_ascii() || ch.to_ascii_lowercase() as u8 != b {
                return false;
            }
            idx += 1;
        }
        true
    };
    while i < chars.len() {
        let at_boundary = i == 0 || {
            let prev = chars[i - 1];
            !prev.is_alphanumeric() && prev != '_'
        };
        if at_boundary && matches_ascii(i, "alltag:") {
            out.push_str("tag:");
            is_global = true;
            i += 7;
        } else if at_boundary && matches_ascii(i, "tag*:") {
            out.push_str("tag:");
            is_global = true;
            i += 5;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    (is_global, out)
}

/// True when `query` uses an explicit search prefix (`tag:`, `alltag:`,
/// `tag*:`, `тег:`, `content:`, `text:`, `disk:`) that must bypass NLQ parsing.
fn has_explicit_search_prefix(query: &str) -> bool {
    query.split_whitespace().any(|tok| {
        let lower = tok.to_lowercase();
        lower.starts_with("tag:")
            || lower.starts_with("alltag:")
            || lower.starts_with("tag*:")
            || lower.starts_with("тег:")
            || lower.starts_with("content:")
            || lower.starts_with("text:")
            || lower.starts_with("disk:")
    })
}

fn nlq_kind_matches(kind: folderfox_core::nlq::NlqKind, entry: &Entry) -> bool {
    use folderfox_core::nlq::NlqKind;
    use fs::Category;
    if entry.is_dir {
        return false;
    }
    let cat = Category::of_ext(&entry.ext);
    match kind {
        NlqKind::Image => cat == Category::Image,
        NlqKind::Video => cat == Category::Video,
        NlqKind::Audio => cat == Category::Audio,
        NlqKind::Document => cat == Category::Document,
        NlqKind::Archive => cat == Category::Archive,
        NlqKind::Code => cat == Category::Code,
    }
}

fn nlq_date_matches(
    range: folderfox_core::nlq::DateRange,
    modified: Option<std::time::SystemTime>,
    now: std::time::SystemTime,
) -> bool {
    use folderfox_core::nlq::DateRange;
    if range == DateRange::Any {
        return true;
    }
    let Some(mtime) = modified else {
        return false;
    };
    let secs = now.duration_since(mtime).unwrap_or_default().as_secs();
    const DAY: u64 = 24 * 3600;
    match range {
        DateRange::Any => true,
        DateRange::Today => secs < DAY,
        // Rolling 24–48h window so "yesterday" works consistently without local timezone I/O.
        DateRange::Yesterday => (DAY..2 * DAY).contains(&secs),
        DateRange::Week => secs < 7 * DAY,
        DateRange::Month => secs < 31 * DAY,
        DateRange::Year => secs < 366 * DAY,
    }
}

fn nlq_ext_parent_kind(ext: &str) -> Option<folderfox_core::nlq::NlqKind> {
    use folderfox_core::nlq::NlqKind;
    match fs::Category::of_ext(ext) {
        fs::Category::Image => Some(NlqKind::Image),
        fs::Category::Video => Some(NlqKind::Video),
        fs::Category::Audio => Some(NlqKind::Audio),
        fs::Category::Document => Some(NlqKind::Document),
        fs::Category::Archive => Some(NlqKind::Archive),
        fs::Category::Code => Some(NlqKind::Code),
        _ => None,
    }
}

/// Checks whether a search result entry satisfies a parsed natural-language query.
pub(crate) fn entry_matches_nlq(
    entry: &Entry,
    parsed: &folderfox_core::nlq::NlqParsed,
    now: std::time::SystemTime,
) -> bool {
    if !parsed.matched {
        return true;
    }
    let spec = &parsed.spec;
    if !spec.kinds.is_empty() || !spec.extensions.is_empty() {
        if entry.is_dir {
            return false;
        }
        let ext_ok = !spec.extensions.is_empty()
            && spec.extensions.contains(&entry.ext.to_ascii_lowercase());
        // An explicit extension (e.g. `pdf`) narrows its parent kind (`Document`),
        // while any other requested kind (e.g. `Image` in `pdf фото`) still matches.
        let kind_ok = spec.kinds.iter().any(|&k| {
            let narrowed = spec
                .extensions
                .iter()
                .any(|e| nlq_ext_parent_kind(e) == Some(k));
            !narrowed && nlq_kind_matches(k, entry)
        });
        if !ext_ok && !kind_ok {
            return false;
        }
    }
    if let Some(min) = spec.size.min_bytes
        && (entry.is_dir || entry.size < min)
    {
        return false;
    }
    if let Some(max) = spec.size.max_bytes
        && (entry.is_dir || entry.size > max)
    {
        return false;
    }
    if !nlq_date_matches(spec.date, entry.modified, now) {
        return false;
    }
    if !parsed.residual_query.is_empty() {
        let full_lower = entry.full().map(|p| p.to_string_lossy().to_lowercase());
        let ok = parsed.residual_query.split_whitespace().all(|term| {
            let needle = term.to_lowercase();
            entry.name_lower.contains(&needle)
                || full_lower.as_deref().is_some_and(|f| f.contains(&needle))
        });
        if !ok {
            return false;
        }
    }
    true
}

/// Picks the query string sent to the underlying search engine for an NLQ query.
fn nlq_backend_query(parsed: &folderfox_core::nlq::NlqParsed) -> String {
    if !parsed.residual_query.is_empty() {
        return parsed.residual_query.clone();
    }
    if parsed.spec.extensions.len() == 1
        && let Some(ext) = parsed.spec.extensions.iter().next()
    {
        return format!(".{ext}");
    }
    String::new()
}

/// The order of a column as the index knows it.
fn index_order(col: usize, desc: bool) -> Option<crate::index::Order> {
    use crate::index::{Order, SortBy};
    let by = match col {
        COL_NAME => SortBy::Name,
        COL_SIZE => SortBy::Size,
        COL_MODIFIED => SortBy::Modified,
        _ => return None,
    };
    Some(Order { by, desc })
}

impl FilePane {
    /// Shows Everything results for `query` instead of the folder; an empty
    /// query returns to the folder.
    pub fn search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let query = query.trim().to_string();
        let (prefixed, stripped) = crate::content_search::parse_query(&query);
        if query.is_empty() || (prefixed && stripped.is_empty()) {
            self.leave_search(cx);
        } else {
            let already_searching = self.search.is_some();
            self.search = Some(query.clone());
            self.listing.parent_row = false;
            // Results are not tied to the folder: stop watching it.
            self._watcher = None;
            self._watch_task = None;
            self._trash_task = None;
            self.trash_sig = None;
            self.watched = None;
            self.polled = None;
            self._poll_task = None;
            self._rebuild_task = None;
            // Flicker-free search: keep previous results visible while the next query runs.
            if !already_searching {
                self.listing.clear();
                self.invalidate_lines();
                self.last_dropped_selection = None;
                self.selected.clear();
                self.refresh_sel_stats();
                self.cursor = None;
                self.anchor = None;
            }
            self.run_search(query, true, cx);
        }
        self.focus(window, cx);
    }

    pub(super) fn cancel_content_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    }

    /// Whether the active search looks inside file contents.
    pub(super) fn content_search_active(&self) -> bool {
        match &self.search {
            Some(q) => {
                let (prefixed, _) = crate::content_search::parse_query(q);
                prefixed || self.search_content
            }
            None => self.search_content,
        }
    }

    /// Toggles "search inside files" for the active query, re-running it.
    pub(super) fn toggle_content_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.search.clone() else {
            return;
        };
        let (prefixed, stripped) = crate::content_search::parse_query(&current);
        if prefixed {
            // Dropping the `text:` prefix switches back to a name search.
            self.search_content = false;
            self.search = Some(stripped);
        } else {
            self.search_content = !self.search_content;
        }
        if self.search.as_deref().is_none_or(|q| q.trim().is_empty()) {
            self.leave_search(cx);
        } else if let Some(query) = self.search.clone() {
            self.run_search(query, true, cx);
        }
        self.focus(window, cx);
    }

    /// Clears the list and shows a search error (keeps the pane focused).
    fn fail_search(&mut self, message: String, fresh: bool, cx: &mut Context<Self>) {
        self.cancel_content_search();
        self.search_snippets.clear();
        self.loading = false;
        self.error = Some(message);
        self.listing.entries = Arc::new(Vec::new());
        self.invalidate_lines();
        self.after_rebuild(None, None, fresh, fresh, fresh, cx);
        cx.emit(PaneEvent::Listed);
        cx.notify();
    }

    pub(super) fn run_search(&mut self, query: String, fresh: bool, cx: &mut Context<Self>) {
        self.loading = true;
        self.fresh = fresh;
        self.reveal = fresh;
        self.search_gen = self.search_gen.wrapping_add(1);
        self.cancel_content_search();
        let generation = self.search_gen;
        let (prefixed, stripped) = crate::content_search::parse_query(&query);
        // Check tag queries BEFORE `self.search_content` so `tag:` / `тег:` /
        // `alltag:` / `tag*:` work even when the content-search toggle was left enabled.
        let (force_global, without_global) = strip_global_tag_prefix(&query);
        let normalized = crate::tags::normalize_tag_prefixes(&without_global);
        if !prefixed
            && let Some(tag_query) = folderfox_core::tags::parse_tag_query(&normalized)
        {
            self.run_tag_search(tag_query, force_global, generation, cx);
            return;
        }
        if prefixed || self.search_content {
            let content_query = if prefixed { stripped } else { query };
            self.run_content_search(content_query, generation, fresh, cx);
            return;
        }
        self.search_snippets.clear();
        let nlq = if !has_explicit_search_prefix(&query) {
            let parsed = folderfox_core::nlq::parse_nlq(&query);
            parsed.matched.then_some(parsed)
        } else {
            None
        };
        let backend_query = nlq.as_ref().map_or(query, nlq_backend_query);
        if let Some(parsed) = nlq.clone()
            && backend_query.is_empty()
        {
            self.run_nlq_walk_search(parsed, generation, cx);
            return;
        }
        let reply = everything::search(
            backend_query,
            self.path.clone(),
            crate::settings::General::get(cx).search_engine(),
            index_order(self.listing.sort_col, self.listing.sort_desc),
        );
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let result = reply.await.unwrap_or_else(|_| Err(tr("поиск прерван").into()));
            let _ = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                let result = result
                    .map(|entries| {
                        if let Some(ref parsed) = nlq {
                            let now = std::time::SystemTime::now();
                            entries
                                .into_iter()
                                .filter(|e| entry_matches_nlq(e, parsed, now))
                                .collect()
                        } else {
                            entries
                        }
                    })
                    .map_err(|e| std::io::Error::other(trf("Поиск: {}", &[&crate::i18n::say(&e)])));
                this.apply_listing(result.map(|e| (e, None)), cx);
            });
        }));
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// After a change of the sort column: when the fast index had more hits
    /// than fit, others may come first now, so it is asked again.
    pub(super) fn resort_search(&mut self, cx: &mut Context<Self>) {
        use everything::Engine;
        let full = self.listing.entries.len() >= everything::MAX_RESULTS as usize;
        if !full || self.content_search_active() || !crate::index::sorts() {
            return;
        }
        let own = matches!(crate::settings::General::get(cx).search_engine(), Engine::Auto | Engine::FolderFox);
        if own
            && index_order(self.listing.sort_col, self.listing.sort_desc).is_some()
            && let Some(query) = self.search.clone()
        {
            self.run_search(query, false, cx);
        }
    }

    pub(crate) fn clear_content_search_flag(&mut self) {
        self.search_content = false;
    }

    /// Walks the current local directory recursively for pure-attribute NLQ
    /// queries (e.g. "фото вчера", "видео > 100 мб") that have no text term to
    /// send to the index backend.
    fn run_nlq_walk_search(
        &mut self,
        parsed: folderfox_core::nlq::NlqParsed,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = fs::local_folder(&self.path) else {
            self.apply_listing(Ok((Vec::new(), None)), cx);
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = Some(cancel.clone());
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let entries: Vec<Entry> = cx
                .background_spawn(async move {
                    const NLQ_WALK_CAP: usize = 10_000;
                    let max_hits = everything::MAX_RESULTS as usize;
                    let now = std::time::SystemTime::now();
                    let mut stack = vec![root];
                    let mut visited = 0usize;
                    let mut out = Vec::new();
                    while let Some(dir) = stack.pop() {
                        if cancel.load(AtomicOrdering::Relaxed)
                            || visited >= NLQ_WALK_CAP
                            || out.len() >= max_hits
                        {
                            break;
                        }
                        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                        for item in rd.flatten() {
                            if cancel.load(AtomicOrdering::Relaxed)
                                || visited >= NLQ_WALK_CAP
                                || out.len() >= max_hits
                            {
                                break;
                            }
                            visited += 1;
                            let path = item.path();
                            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
                            let is_link = meta.file_type().is_symlink();
                            let is_dir = meta.is_dir();
                            if is_dir && !is_link {
                                stack.push(path.clone());
                            }
                            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                                continue;
                            };
                            let hidden = name.starts_with('.');
                            let size = if is_dir { 0 } else { meta.len() };
                            let mut entry = Entry::new(name, is_dir, hidden, size, meta.modified().ok());
                            entry.link = is_link;
                            if entry_matches_nlq(&entry, &parsed, now) {
                                if let Some(parent) = path.parent() {
                                    entry.set_dir(parent.to_path_buf());
                                }
                                out.push(entry);
                            }
                        }
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                this.apply_listing(Ok((entries, None)), cx);
            });
        }));
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// Evaluates a `tag:` / `тег:` / `alltag:` / `tag*:` query from the search bar
    /// against `TagsGlobal`, scoped to the active local folder (or across all tagged
    /// paths when `force_global` is true or from Home), filtering and resolving
    /// filesystem metadata + true on-disk casing off the UI thread.
    fn run_tag_search(
        &mut self,
        tag_query: folderfox_core::tags::TagQuery,
        force_global: bool,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.search_snippets.clear();
        let is_home = self.loc.is_home();
        let scope_root = if force_global || is_home { None } else { fs::local_folder(&self.path) };
        // Non-local locations (Cloud/GVfs/Shell) must not leak all local tagged files
        // unless a global tag search was explicitly requested.
        if !force_global && !is_home && scope_root.is_none() {
            self.apply_listing(Ok((Vec::new(), None)), cx);
            return;
        }
        let store = cx
            .try_global::<crate::tags::TagsGlobal>()
            .map(|g| g.0.clone())
            .unwrap_or_default();
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = Some(cancel.clone());
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let entries: Vec<Entry> = cx
                .background_spawn(async move {
                    const NEGATIVE_WALK_CAP: usize = 10_000;
                    // On Windows `TagStore::key` lowercases paths; recover true on-disk
                    // casing without following symlinks and without turning mapped
                    // network drives (`Z:\...`) into UNC paths (`\\server\share\...`).
                    fn real_case_path(path: &Path, is_symlink: bool) -> PathBuf {
                        #[cfg(windows)]
                        {
                            use std::path::Component;
                            let strip_verbatim = |p: PathBuf| -> PathBuf {
                                let s = p.to_string_lossy();
                                if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                                    PathBuf::from(format!(r"\\{rest}"))
                                } else if let Some(rest) = s.strip_prefix(r"\\?\") {
                                    PathBuf::from(rest)
                                } else {
                                    p
                                }
                            };
                            let same_drive_prefix = |orig: &Path, resolved: &Path| -> bool {
                                match (orig.components().next(), resolved.components().next()) {
                                    (Some(Component::Prefix(a)), Some(Component::Prefix(b))) => {
                                        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
                                    }
                                    _ => true,
                                }
                            };
                            let resolve_components = |src: &Path| -> PathBuf {
                                let mut cur = PathBuf::new();
                                for comp in src.components() {
                                    match comp {
                                        Component::Normal(seg) => {
                                            let target_low = seg.to_string_lossy().to_lowercase();
                                            let found = std::fs::read_dir(&cur).ok().and_then(|rd| {
                                                rd.flatten().find_map(|item| {
                                                    let real_name = item.file_name();
                                                    (real_name.to_string_lossy().to_lowercase() == target_low)
                                                        .then_some(real_name)
                                                })
                                            });
                                            cur.push(found.unwrap_or_else(|| seg.to_os_string()));
                                        }
                                        other => cur.push(other.as_os_str()),
                                    }
                                }
                                cur
                            };
                            if !is_symlink
                                && let Ok(canon) = std::fs::canonicalize(path)
                            {
                                let stripped = strip_verbatim(canon);
                                if same_drive_prefix(path, &stripped) {
                                    return stripped;
                                }
                            }
                            resolve_components(path)
                        }
                        #[cfg(not(windows))]
                        {
                            let _ = is_symlink;
                            path.to_path_buf()
                        }
                    }

                    // Exact 3-valued satisfiability for untagged files: returns
                    // `(can_be_true, can_be_false)` when every `Tag(_)` is false
                    // and `Text(_)` may be either true or false.
                    fn can_satisfy_untagged(node: &folderfox_core::tags::QueryNode) -> (bool, bool) {
                        use folderfox_core::tags::QueryNode;
                        match node {
                            QueryNode::Tag(_) | QueryNode::Never => (false, true),
                            QueryNode::Text(_) => (true, true),
                            QueryNode::Not(a) => {
                                let (t, f) = can_satisfy_untagged(a);
                                (f, t)
                            }
                            QueryNode::And(a, b) => {
                                let (at, af) = can_satisfy_untagged(a);
                                let (bt, bf) = can_satisfy_untagged(b);
                                (at && bt, af || bf)
                            }
                            QueryNode::Or(a, b) => {
                                let (at, af) = can_satisfy_untagged(a);
                                let (bt, bf) = can_satisfy_untagged(b);
                                (at || bt, af && bf)
                            }
                        }
                    }

                    let push_entry =
                        |path: PathBuf, meta: std::fs::Metadata, normalize_case: bool, out: &mut Vec<Entry>| {
                            let is_link = meta.file_type().is_symlink();
                            let path = if normalize_case {
                                real_case_path(&path, is_link)
                            } else {
                                path
                            };
                            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                                return;
                            };
                            let is_dir = meta.is_dir();
                            let hidden = name.starts_with('.');
                            let size = if is_dir { 0 } else { meta.len() };
                            let mut entry = Entry::new(name, is_dir, hidden, size, meta.modified().ok());
                            entry.link = is_link;
                            if let Some(parent) = path.parent() {
                                entry.set_dir(parent.to_path_buf());
                            }
                            out.push(entry);
                        };

                    let matches_untagged = can_satisfy_untagged(&tag_query.root).0;
                    let mut out = Vec::new();
                    if matches_untagged && let Some(root) = scope_root.as_ref() {
                        // Negative query (e.g. `-tag:red`, `-tag:red -draft`): walk
                        // the scoped folder with a safety cap and without descending
                        // into symlink dirs. Walked paths already have true on-disk case.
                        let mut stack = vec![root.clone()];
                        let mut visited = 0usize;
                        while let Some(dir) = stack.pop() {
                            if cancel.load(AtomicOrdering::Relaxed) || visited >= NEGATIVE_WALK_CAP {
                                break;
                            }
                            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                            for item in rd.flatten() {
                                if cancel.load(AtomicOrdering::Relaxed) || visited >= NEGATIVE_WALK_CAP {
                                    break;
                                }
                                visited += 1;
                                let path = item.path();
                                let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
                                let is_link = meta.file_type().is_symlink();
                                if meta.is_dir() && !is_link {
                                    stack.push(path.clone());
                                }
                                let name_low = item.file_name().to_string_lossy().to_lowercase();
                                if store.query_matches(&path, &tag_query, &|term| {
                                    name_low.contains(&term.to_lowercase())
                                }) {
                                    push_entry(path, meta, false, &mut out);
                                }
                            }
                        }
                    } else {
                        fn drive_key(path: &Path) -> Option<String> {
                            #[cfg(windows)]
                            {
                                use std::path::Component;
                                match path.components().next() {
                                    Some(Component::Prefix(p)) => {
                                        Some(p.as_os_str().to_string_lossy().to_lowercase())
                                    }
                                    _ => None,
                                }
                            }
                            #[cfg(not(windows))]
                            {
                                let _ = path;
                                None
                            }
                        }

                        fn is_offline_drive_error(err: &std::io::Error) -> bool {
                            #[cfg(windows)]
                            {
                                // ERROR_NOT_READY, ERROR_BAD_NETPATH, ERROR_DEV_NOT_EXIST,
                                // ERROR_UNEXP_NET_ERR, ERROR_NETNAME_DELETED,
                                // ERROR_DEVICE_NOT_CONNECTED, ERROR_NETWORK_UNREACHABLE.
                                matches!(err.raw_os_error(), Some(21 | 53 | 55 | 59 | 64 | 1167 | 1231))
                            }
                            #[cfg(not(windows))]
                            {
                                let _ = err;
                                false
                            }
                        }

                        // Cache offline/disconnected drives during a single search pass so
                        // remaining tagged paths on an unplugged volume are skipped quickly.
                        let mut offline_drives: std::collections::HashSet<String> =
                            std::collections::HashSet::new();
                        for key in store.files.keys() {
                            if cancel.load(AtomicOrdering::Relaxed) {
                                break;
                            }
                            let path = PathBuf::from(key);
                            if let Some(root) = scope_root.as_ref()
                                && !crate::util::path_starts_with(&path, root)
                            {
                                continue;
                            }
                            let dkey = drive_key(&path);
                            if let Some(dk) = dkey.as_ref()
                                && offline_drives.contains(dk)
                            {
                                continue;
                            }
                            let name_low = path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_lowercase())
                                .unwrap_or_default();
                            if !store.query_matches(&path, &tag_query, &|term| {
                                name_low.contains(&term.to_lowercase())
                            }) {
                                continue;
                            }
                            let meta = match std::fs::symlink_metadata(&path) {
                                Ok(meta) => meta,
                                Err(err) => {
                                    if is_offline_drive_error(&err)
                                        && let Some(dk) = dkey
                                    {
                                        offline_drives.insert(dk);
                                    }
                                    continue;
                                }
                            };
                            push_entry(path, meta, true, &mut out);
                        }
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                this.apply_listing(Ok((entries, None)), cx);
            });
        }));
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// Streams content-search hits into the listing, keeping a snippet per
    /// matched file for the rows.
    fn run_content_search(&mut self, query: String, generation: u64, fresh: bool, cx: &mut Context<Self>) {
        let root = match fs::local_folder(&self.path) {
            Some(root) => root,
            None => {
                let msg = tr("Поиск по содержимому работает только в обычных папках");
                self.fail_search(trf("Поиск: {}", &[&msg]), fresh, cx);
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = Some(cancel.clone());
        let options = crate::content_search::SearchOptions::default();
        let rx = match crate::content_search::spawn(root, query, options, cancel.clone()) {
            Ok(rx) => rx,
            Err(e) => {
                self.fail_search(trf("Поиск: {}", &[&e]), fresh, cx);
                return;
            }
        };
        // Streaming results replace the previous list right away.
        self.search_snippets.clear();
        self.error = None;
        let keep = self.cursor_entry().map(|e| e.key());
        self.listing.entries = Arc::new(Vec::new());
        self.after_rebuild(keep, None, false, false, false, cx);
        self.invalidate_lines();
        cx.emit(PaneEvent::Changed);
        cx.notify();

        self._load_task = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            let mut rx = rx;
            let mut batch: Vec<crate::content_search::ContentHit> = Vec::new();
            let mut first = true;
            let mut last_flush = Instant::now();
            loop {
                let next = rx.next().await;
                let done = next.is_none();
                if let Some(hit) = next {
                    batch.push(hit);
                }
                if !done {
                    while batch.len() < 128 {
                        match rx.try_recv() {
                            Ok(hit) => batch.push(hit),
                            Err(_) => break,
                        }
                    }
                }
                let flush =
                    done || first || batch.len() >= 16 || last_flush.elapsed() >= Duration::from_millis(60);
                if flush && (!batch.is_empty() || done) {
                    let hits = std::mem::take(&mut batch);
                    last_flush = Instant::now();
                    if !hits.is_empty() {
                        let is_first = first;
                        // Metadata and path reconstruction stay off the UI thread.
                        let converted = cx
                            .background_spawn(async move {
                                hits.into_iter()
                                    .map(|hit| {
                                        let page_path = hit.path.clone();
                                        let mut entry = fs::entry_of(&hit.path).unwrap_or_else(|| {
                                            let hidden = hit
                                                .path
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .is_some_and(|n| n.starts_with('.'));
                                            let meta = std::fs::metadata(&hit.path).ok();
                                            let size = meta.as_ref().map_or(0, |m| m.len());
                                            let modified = meta.and_then(|m| m.modified().ok());
                                            Entry::found(hit.path.clone(), false, hidden, size, modified)
                                        });
                                        if entry.dir().is_none()
                                            && let Some(parent) = page_path.parent()
                                        {
                                            entry.set_dir(parent.to_path_buf());
                                        }
                                        if entry.full().is_none()
                                            && entry.dir().map(|d| d.join(&entry.name)).as_deref()
                                                != Some(page_path.as_path())
                                        {
                                            entry.set_full(Some(page_path));
                                        }
                                        (entry, hit.line_no, hit.snippet)
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .await;
                        let applied = this.update(cx, |this, cx| {
                            if this.search_gen != generation {
                                return false;
                            }
                            let keep = this.cursor_entry().map(|e| e.key());
                            let mut fresh_hits = Vec::new();
                            for (entry, line_no, snippet) in converted {
                                let key = this.entry_path(&entry);
                                if this.search_snippets.contains_key(&key) {
                                    continue;
                                }
                                this.search_snippets.insert(key, (line_no, snippet));
                                fresh_hits.push(entry);
                            }
                            if !fresh_hits.is_empty() {
                                Arc::make_mut(&mut this.listing.entries).extend(fresh_hits);
                                this.error = None;
                                if is_first {
                                    this.after_rebuild(keep, None, fresh, fresh, fresh, cx);
                                } else {
                                    this.after_more_entries(keep, cx);
                                }
                            }
                            true
                        });
                        if applied.unwrap_or(false) {
                            if is_first {
                                first = false;
                            }
                        } else {
                            return;
                        }
                    }
                    if done {
                        let _ = this.update(cx, |this, cx| {
                            if this.search_gen != generation {
                                return;
                            }
                            this.loading = false;
                            if first {
                                this.after_rebuild(None, None, false, false, false, cx);
                            }
                            cx.emit(PaneEvent::Listed);
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        }));
    }

    pub fn leave_search(&mut self, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        self.cancel_content_search();
        self.search_snippets.clear();
        if self.search.take().is_some() {
            self.load(self.path.clone(), true, cx);
        }
    }

    pub fn is_search(&self) -> bool {
        self.search.is_some()
    }

    /// Puts the cursor on `name` once the folder is listed.
    pub fn select_name(&mut self, name: String) {
        self.pending_select = Some(name);
    }

    pub fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Backspace in search results returns to the folder.
        if self.search.is_some() {
            self.leave_search(cx);
            self.focus(window, cx);
            return;
        }
        let Some(parent) = fs::parent_of(&self.path) else { return };
        let child = fs::display_name(&self.path);
        self.navigate(parent, window, cx);
        self.pending_select = Some(child);
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() {
            self.leave_search(cx);
            self.focus(window, cx);
            return;
        }
        if let Some(prev) = self.back.pop() {
            let cur = self.path.clone();
            self.forward.push(cur.clone());
            self.clear_filter(window, cx);
            self.load(prev.clone(), true, cx);
            self.ensure_git_view(window, cx);
            if cur.parent() == Some(prev.as_path()) {
                self.pending_select = Some(fs::display_name(&cur));
            }
        }
        self.focus(window, cx);
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = self.forward.pop() {
            self.back.push(self.path.clone());
            self.clear_filter(window, cx);
            self.load(next, true, cx);
            self.ensure_git_view(window, cx);
        }
        self.focus(window, cx);
    }

    /// The Back menu: most recently visited folders first, capped for display.
    pub fn back_history(&self) -> Vec<PathBuf> {
        self.back.iter().rev().take(HISTORY_MENU_MAX).cloned().collect()
    }

    /// The Forward menu: the next folder to visit first, capped for display.
    pub fn forward_history(&self) -> Vec<PathBuf> {
        self.forward.iter().rev().take(HISTORY_MENU_MAX).cloned().collect()
    }

    /// Back / Forward of a saved session, nearest first like
    /// `back_history` and `forward_history` give them.
    pub fn restore_history(&mut self, back: &[PathBuf], forward: &[PathBuf]) {
        self.back = back.iter().rev().cloned().collect();
        self.forward = forward.iter().rev().cloned().collect();
    }

    /// Jumps `steps` entries back in history, preserving the exact stack
    /// semantics of repeated `go_back` (skipped folders become Forward).
    pub fn jump_back(&mut self, steps: usize, cx: &mut Context<Self>) {
        let steps = steps.min(self.back.len());
        if steps == 0 {
            return;
        }
        self.listing.filter.clear();
        self.listing.spec = Default::default();
        let len = self.back.len();
        let keep = len - steps;
        let target = self.back[keep].clone();
        let skipped = self.back.split_off(keep + 1);
        self.back.truncate(keep);
        let from = if steps == 1 { self.path.clone() } else { skipped[0].clone() };
        self.forward.push(self.path.clone());
        self.forward.extend(skipped.into_iter().rev());
        self.load(target.clone(), true, cx);
        if from.parent() == Some(target.as_path()) {
            self.pending_select = Some(fs::display_name(&from));
        }
    }

    /// Jumps `steps` entries forward in history, symmetric to `jump_back`.
    pub fn jump_forward(&mut self, steps: usize, cx: &mut Context<Self>) {
        let steps = steps.min(self.forward.len());
        if steps == 0 {
            return;
        }
        self.listing.filter.clear();
        self.listing.spec = Default::default();
        let len = self.forward.len();
        let keep = len - steps;
        let target = self.forward[keep].clone();
        let skipped = self.forward.split_off(keep + 1);
        self.forward.truncate(keep);
        self.back.push(self.path.clone());
        self.back.extend(skipped.into_iter().rev());
        self.load(target, true, cx);
    }

    /// Clears the filter text field (needs a window); the history menu calls
    /// this before `jump_back`/`jump_forward` so their stale text cannot apply
    /// to the folder being opened.
    pub(crate) fn clear_filter_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_filter(window, cx);
    }

    /// Opens `dir` with the cursor on its item `name`.
    pub fn navigate_to_item(&mut self, dir: PathBuf, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(dir, window, cx);
        self.select_name(name);
    }

    pub(crate) fn set_filter(&mut self, filter: String, cx: &mut Context<Self>) {
        let keep = self.cursor_entry().map(|e| e.key());
        self.listing.filter = filter;
        self.after_rebuild(keep, None, true, true, false, cx);
    }

    /// The filter field changed: small folders follow every key, big ones wait
    /// for a pause in typing.
    pub(super) fn filter_typed(&mut self, filter: String, cx: &mut Context<Self>) {
        let Some(delay) = filter_delay(self.listing.entries.len(), &filter) else {
            self.set_filter(filter, cx);
            return;
        };
        let keep = self.cursor_entry().map(|e| e.key());
        self.listing.filter = filter;
        let goal = self.rebuild_goal(keep, None, true, true, false);
        self.rebuild_later(goal, delay, cx);
        // The status bar shows the filter at once.
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// Applies a typed filter that still waits for a pause.
    pub(super) fn flush_filter(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self._rebuild_task.take_if(|job| job.waiting) {
            self.start_rebuild(job.goal, cx);
        }
    }

    /// The tag store to snapshot for a rebuild, only when tags are enabled (or
    /// exist) and the filter actually has `tag:` tokens.
    pub(super) fn tag_store_for_filter(&self, cx: &App) -> Option<folderfox_core::tags::TagStore> {
        if folderfox_core::tags::TagQuery::parse(&crate::tags::normalize_tag_prefixes(&self.listing.filter)).is_none()
            && crate::tags::parse_tag_filter(&self.listing.filter).is_none()
        {
            return None;
        }
        let enabled = cx.try_global::<crate::settings::General>().is_none_or(|g| g.ui.feat_tags);
        let store = cx.try_global::<crate::tags::TagsGlobal>()?;
        if !enabled && store.0.files.is_empty() {
            return None;
        }
        Some(store.0.clone())
    }

    /// Sidebar tag click: runs a global `alltag:<id>` search across all tagged
    /// files on this PC, or leaves search when that tag is already active.
    pub(crate) fn search_tag_global(&mut self, tag_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let query = format!("alltag:{}", tag_id.to_lowercase());
        let already = self
            .search
            .as_deref()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(&query));
        if already {
            self.leave_search(cx);
            self.focus(window, cx);
        } else {
            self.search(query, window, cx);
        }
    }

    /// Filter-bar tag click: sets the filter to `tag:<id>` (or clears it when
    /// that tag is already the whole filter) and shows the filter bar.
    pub(crate) fn toggle_tag_filter(&mut self, tag_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let query = format!("tag:{}", tag_id.to_lowercase());
        let current = self.filter.read(cx).value().trim().to_lowercase();
        let next = if current == query { String::new() } else { query };
        self.filter_open = true;
        let value = next.clone();
        self.filter.update(cx, |input, cx| input.set_value(value, window, cx));
        self.set_filter(next, cx);
        cx.notify();
    }

    /// Why the list is empty and what to do, over the empty list: a folder
    /// with nothing, a filter that hides all, only hidden items, a search
    /// with no results. None while loading, on an error (it has its own
    /// line) or when the setting is off.
    pub(super) fn render_empty_hint(&self, empty: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let hints = cx.try_global::<crate::settings::General>().is_none_or(|g| g.empty_hints);
        if !empty || !hints || self.error.is_some() || self.in_timeline() {
            return None;
        }
        if self.loading || self.first_rows_pending() {
            let muted = cx.theme().muted_foreground;
            return Some(
                div()
                    .absolute()
                    .top(crate::ui::s(48.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(div().text_sm().text_color(muted).child(tr("Загрузка…")))
                    .into_any_element(),
            );
        }
        let entries = &self.listing.entries;
        let (text, button): (&str, Option<(&str, fn(&mut Self, &mut Window, &mut Context<Self>))>) = if !self.listing.filter.is_empty() || self.listing.spec.is_active() {
            (tr("Нет совпадений с фильтром"), Some((tr("Сбросить фильтр"), |this, window, cx| {
                this.clear_filter(window, cx);
                this.listing.spec = Default::default();
                this.set_filter(String::new(), cx);
            })))
        } else if self.search.is_some() {
            (tr("Ничего не найдено"), None)
        } else if entries.is_empty() {
            let button: Option<(&str, fn(&mut Self, &mut Window, &mut Context<Self>))> = if self.in_trash() {
                None
            } else {
                Some((tr("Создать папку"), |this, window, cx| this.on_new_folder(&NewFolder, window, cx)))
            };
            (if self.in_trash() { tr("Корзина пуста") } else { tr("Папка пуста") }, button)
        } else {
            (tr("Здесь только скрытые файлы"), Some((tr("Показать скрытые"), |this, _, cx| this.toggle_hidden(cx))))
        };
        let muted = cx.theme().muted_foreground;
        Some(
            div()
                .absolute()
                .top(crate::ui::s(48.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().text_color(muted).child(text))
                        .when_some(button, |d, (label, act)| {
                            d.child(Button::new("empty-hint").xsmall().outline().label(label).on_click(
                                cx.listener(move |this, _, window, cx| act(this, window, cx)),
                            ))
                        }),
                )
                .into_any_element(),
        )
    }

    pub(super) fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |input, cx| input.set_value("", window, cx));
        self.listing.filter.clear();
    }

    /// Clears both the text filter and structured filter spec and refreshes rows.
    pub fn reset_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had = !self.listing.filter.is_empty()
            || self.listing.spec.is_active()
            || !self.filter.read(cx).value().is_empty();
        self.clear_filter(window, cx);
        self.listing.spec = Default::default();
        self.filter_open = false;
        if had {
            self.set_filter(String::new(), cx);
        }
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }
}

#[cfg(test)]
mod nlq_tests {
    use super::{entry_matches_nlq, has_explicit_search_prefix, nlq_backend_query};
    use crate::fs::Entry;
    use folderfox_core::nlq::parse_nlq;
    use std::time::{Duration, SystemTime};

    fn make_entry(name: &str, is_dir: bool, size: u64, modified: Option<SystemTime>) -> Entry {
        Entry::new(name.to_string(), is_dir, false, size, modified)
    }

    #[test]
    fn explicit_prefixes_bypass_nlq() {
        assert!(has_explicit_search_prefix("tag:work pdf"));
        assert!(has_explicit_search_prefix("alltag:red"));
        assert!(has_explicit_search_prefix("tag*:photo"));
        assert!(has_explicit_search_prefix("тег:дом"));
        assert!(has_explicit_search_prefix("content:invoice"));
        assert!(has_explicit_search_prefix("text:report"));
        assert!(has_explicit_search_prefix("disk:c"));
        assert!(!has_explicit_search_prefix("pdf report > 5 mb"));
        assert!(!has_explicit_search_prefix("фото вчера"));
    }

    #[test]
    fn nlq_matches_kind_extension_size_date_and_residual() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100 * 24 * 3600);
        let today = Some(now - Duration::from_secs(2 * 3600));
        let yesterday = Some(now - Duration::from_secs(30 * 3600));
        let old = Some(now - Duration::from_secs(40 * 24 * 3600));

        let parsed = parse_nlq("pdf report > 5 mb сегодня");
        assert!(parsed.matched);
        assert_eq!(nlq_backend_query(&parsed), "report");

        let hit = make_entry("Annual_Report.pdf", false, 6 * 1024 * 1024, today);
        let wrong_ext = make_entry("Annual_Report.docx", false, 6 * 1024 * 1024, today);
        let too_small = make_entry("Annual_Report.pdf", false, 1024, today);
        let too_old = make_entry("Annual_Report.pdf", false, 6 * 1024 * 1024, old);
        let wrong_name = make_entry("Budget.pdf", false, 6 * 1024 * 1024, today);
        let dir = make_entry("report.pdf", true, 0, today);

        assert!(entry_matches_nlq(&hit, &parsed, now));
        assert!(!entry_matches_nlq(&wrong_ext, &parsed, now));
        assert!(!entry_matches_nlq(&too_small, &parsed, now));
        assert!(!entry_matches_nlq(&too_old, &parsed, now));
        assert!(!entry_matches_nlq(&wrong_name, &parsed, now));
        assert!(!entry_matches_nlq(&dir, &parsed, now));

        let y_parsed = parse_nlq("фото вчера");
        assert_eq!(nlq_backend_query(&y_parsed), "");
        let photo_y = make_entry("cat.jpg", false, 100_000, yesterday);
        let photo_t = make_entry("cat.jpg", false, 100_000, today);
        let doc_y = make_entry("notes.txt", false, 100_000, yesterday);
        assert!(entry_matches_nlq(&photo_y, &y_parsed, now));
        assert!(!entry_matches_nlq(&photo_t, &y_parsed, now));
        assert!(!entry_matches_nlq(&doc_y, &y_parsed, now));

        let ext_only = parse_nlq("pdf");
        assert_eq!(nlq_backend_query(&ext_only), ".pdf");

        let mixed = parse_nlq("pdf фото");
        assert!(mixed.matched);
        let pdf = make_entry("doc.pdf", false, 100, today);
        let jpg = make_entry("pic.jpg", false, 100, today);
        let txt = make_entry("notes.txt", false, 100, today);
        assert!(entry_matches_nlq(&pdf, &mixed, now));
        assert!(entry_matches_nlq(&jpg, &mixed, now));
        assert!(!entry_matches_nlq(&txt, &mixed, now));
    }
}
