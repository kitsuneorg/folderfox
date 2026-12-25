//! Listing model for `FilePane`: filtering, sorting, grouping, layout
//! persistence and background row rebuilds.

use super::*;

/// The text filter: substring, `*.jpg; *.png` masks, or `/regex/`.
pub(super) enum Matcher {
    All,
    Substr(String),
    Globs(Vec<Vec<char>>),
    Regex(regex::Regex),
    /// A regex that does not compile matches nothing.
    Nothing,
    /// `tag:` query with AND / OR / NOT and plain text terms.
    Tag {
        query: folderfox_core::tags::TagQuery,
        tags: Option<folderfox_core::tags::TagStore>,
        base: PathBuf,
        texts: HashMap<String, Matcher>,
    },
}

impl Matcher {
    pub(super) fn new(filter: &str) -> Self {
        let f = filter.trim();
        if f.is_empty() {
            Matcher::All
        } else if f.len() > 2 && f.starts_with('/') && f.ends_with('/') {
            match regex::RegexBuilder::new(&f[1..f.len() - 1]).case_insensitive(true).build() {
                Ok(re) => Matcher::Regex(re),
                Err(_) => Matcher::Nothing,
            }
        } else if f.contains(['*', '?']) {
            Matcher::Globs(
                f.split([';', ',', ' ']).filter(|p| !p.is_empty()).map(|p| p.chars().collect()).collect(),
            )
        } else {
            Matcher::Substr(f.to_string())
        }
    }

    pub(super) fn accepts(&self, e: &Entry) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Substr(s) => {
                e.name_lower.contains(s.as_str()) || e.label().is_some_and(|l| l.to_lowercase().contains(s.as_str()))
            }
            Matcher::Globs(globs) => {
                let name: Vec<char> = e.name_lower.chars().collect();
                globs.iter().any(|g| glob_match(g, &name))
            }
            Matcher::Regex(re) => re.is_match(&e.name),
            Matcher::Nothing => false,
            Matcher::Tag { query, tags, base, texts } => {
                let path = if let Some(full) = e.full() {
                    full.clone()
                } else if let Some(dir) = e.dir() {
                    dir.join(&e.name)
                } else {
                    base.join(&e.name)
                };
                let text_matches = |term: &str| texts.get(term).is_some_and(|m| m.accepts(e));
                let tag_list: Vec<folderfox_core::tags::TagDef> = tags
                    .as_ref()
                    .map(|store| store.tags_of(&path).into_iter().cloned().collect())
                    .unwrap_or_default();
                let tag_matches = |term: &str| {
                    let term_low = term.to_lowercase();
                    tag_list.iter().any(|d| {
                        d.id.to_lowercase() == term_low || d.name.to_lowercase() == term_low
                    })
                };
                query.root.eval(&tag_matches, &text_matches)
            }
        }
    }
}

/// `*` and `?` wildcard match (patterns are lowercased by the caller).
pub(super) fn glob_match(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// A line of the list: a group header or a row (index into `Listing::rows`).
#[derive(Clone, Copy)]
pub(super) enum Disp {
    Header(usize),
    Item(usize),
}

pub(super) struct GroupInfo {
    pub(super) title: String,
    pub(super) count: usize,
    pub(super) collapsed: bool,
}

pub(super) struct LayoutsCache {
    pub(super) store: folderfox_core::layouts::LayoutStore,
    pub(super) stamp: Option<(Option<std::time::SystemTime>, u64)>,
    pub(super) checked_at: Instant,
}

pub(super) static LAYOUTS_CACHE: std::sync::Mutex<Option<LayoutsCache>> = std::sync::Mutex::new(None);

pub(super) fn cached_layouts() -> folderfox_core::layouts::LayoutStore {
    let mut g = LAYOUTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let file = crate::util::config_dir().map(|d| d.join("layouts.json"));
    if let Some(c) = g.as_mut() {
        if c.checked_at.elapsed() < Duration::from_secs(3) {
            return c.store.clone();
        }
        c.checked_at = Instant::now();
        let cur = file
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| (m.modified().ok(), m.len()));
        if cur == c.stamp {
            return c.store.clone();
        }
        let store: folderfox_core::layouts::LayoutStore = file
            .as_deref()
            .map(crate::util::load_json_resilient)
            .unwrap_or_default();
        c.store = store.clone();
        c.stamp = cur;
        return store;
    }
    let stamp = file
        .as_deref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| (m.modified().ok(), m.len()));
    let store: folderfox_core::layouts::LayoutStore = file
        .as_deref()
        .map(crate::util::load_json_resilient)
        .unwrap_or_default();
    *g = Some(LayoutsCache {
        store: store.clone(),
        stamp,
        checked_at: Instant::now(),
    });
    store
}

/// Serializes read-modify-write updates of `layouts.json` from background threads.
pub(super) static LAYOUT_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Keeps the in-memory layout cache in step with a change made in the UI, so
/// navigating back to the folder before the debounced disk write still sees
/// its saved view and grouping.
pub(super) fn remember_layout(
    dir: &Path,
    group: Option<String>,
    view: Option<String>,
    zoom: Option<f32>,
) {
    let mut g = LAYOUTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = g.as_mut() {
        let mut layout = c.store.get(dir).unwrap_or_default();
        layout.group = group;
        layout.view = view;
        layout.zoom = zoom;
        c.store.set(dir, layout);
        c.checked_at = Instant::now();
    }
}

pub(super) fn is_virtual_layout_dir(dir: &Path) -> bool {
    crate::location::Location::parse(dir).is_virtual_layout()
}

/// Flushes a pending debounced layout write on drop (e.g. tab close) without
/// blocking the UI thread.
pub(super) struct PendingLayoutSave(pub(super) Option<(PathBuf, Option<String>, Option<String>, Option<f32>)>);

impl Drop for PendingLayoutSave {
    fn drop(&mut self) {
        if let Some((dir, group, view, zoom)) = self.0.take() {
            let _ = std::thread::Builder::new()
                .name("layout-save".into())
                .spawn(move || write_layout_fields(dir, group, view, zoom));
        }
    }
}

/// Writes one folder's view, zoom and grouping on a background thread.
pub(super) fn write_layout_fields(dir: PathBuf, group: Option<String>, view: Option<String>, zoom: Option<f32>) {
    if is_virtual_layout_dir(&dir) {
        return;
    }
    let Some(cfg) = crate::util::config_dir() else { return };
    let file = cfg.join("layouts.json");
    let _guard = LAYOUT_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store: folderfox_core::layouts::LayoutStore = crate::util::load_json_resilient(&file);
    let mut layout = store.get(&dir).unwrap_or_default();
    layout.group = group;
    layout.view = view;
    layout.zoom = zoom;
    store.set(&dir, layout);
    let _ = crate::util::write_json_atomic(&file, &store, false);
}

pub(super) fn layout_group_name(group: Group) -> Option<String> {
    match group {
        Group::Date => Some("date".into()),
        Group::Kind => Some("kind".into()),
        Group::Size => Some("size".into()),
        Group::Letter => Some("letter".into()),
        Group::None => None,
    }
}

pub(super) fn parse_layout_view(view: &str) -> Option<ViewMode> {
    match view {
        "table" | "details" => Some(ViewMode::Details),
        "compact" | "list" => Some(ViewMode::List),
        "tiles" | "cards" => Some(ViewMode::Cards),
        "icons" | "grid" => Some(ViewMode::Grid),
        "columns" => Some(ViewMode::Columns),
        "timeline" => Some(ViewMode::Timeline),
        _ => None,
    }
}

pub(super) fn layout_view_name(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Details => "table",
        ViewMode::List => "compact",
        ViewMode::Cards => "tiles",
        ViewMode::Grid => "icons",
        ViewMode::Columns => "columns",
        ViewMode::Timeline => "timeline",
    }
}

/// Every entry of the folder plus the visible, sorted row order.
pub(super) struct Listing {
    /// The folder as it is now (loads and watch events change it).
    pub(super) entries: Arc<Vec<Entry>>,
    /// What `rows` index into: the `entries` snapshot of the last finished
    /// rebuild. A rebuild of a big folder runs in the background, and the
    /// rows on screen must keep pointing at the entries they were made from.
    pub(super) view: Arc<Vec<Entry>>,
    /// Indices into `view` after filtering and sorting (selectable rows;
    /// rows of collapsed groups are left out).
    pub(super) rows: Vec<usize>,
    /// What the list draws: headers and rows.
    pub(super) display: Vec<Disp>,
    /// Display line of each row.
    pub(super) row_disp: Vec<usize>,
    /// Row of each visible item by key: selection lookups without scanning
    /// the whole folder on every frame.
    pub(super) row_index: HashMap<String, usize>,
    /// Characters of the longest name shown.
    pub(super) longest: usize,
    pub(super) groups: Vec<GroupInfo>,
    pub(super) filter: String,
    pub(super) spec: FilterSpec,
    pub(super) group: Group,
    pub(super) collapsed: HashSet<String>,
    /// Computed recursive sizes of folders, by key (the size column).
    pub(super) dir_sizes: HashMap<String, u64>,
    pub(super) show_hidden: bool,
    pub(super) show_system: bool,
    pub(super) parent_row: bool,
    pub(super) sort_col: usize,
    pub(super) sort_desc: bool,
    /// Secondary sort column and direction (Shift+click in Details headers).
    pub(super) sort_secondary: Option<(usize, bool)>,
}

impl Listing {
    /// Forgets the folder's items and rows (a new folder is loading).
    pub(super) fn clear(&mut self) {
        self.entries = Arc::new(Vec::new());
        self.view = self.entries.clone();
        self.rows.clear();
        self.display.clear();
        self.row_disp.clear();
        self.groups.clear();
        self.row_index.clear();
    }

    /// Everything a rebuild needs, owned (it may run on another thread).
    pub(super) fn input(&self, freeze: bool, base_path: &Path, tags: Option<folderfox_core::tags::TagStore>) -> RebuildInput {
        let filter = crate::tags::normalize_tag_prefixes(&self.filter);
        let tag_query = folderfox_core::tags::TagQuery::parse(&filter).or_else(|| {
            crate::tags::parse_tag_filter(&self.filter)
                .and_then(|tag| folderfox_core::tags::TagQuery::parse(&format!("tag:{tag}")))
        });
        RebuildInput {
            entries: self.entries.clone(),
            filter,
            tag_query,
            tags,
            base_path: base_path.to_path_buf(),
            spec: self.spec.clone(),
            group: self.group,
            collapsed: self.collapsed.clone(),
            dir_sizes: self.dir_sizes.clone(),
            show_hidden: self.show_hidden,
            show_system: self.show_system,
            parent_row: self.parent_row,
            sort_col: self.sort_col,
            sort_desc: self.sort_desc,
            sort_secondary: self.sort_secondary,
            freeze,
        }
    }

    pub(super) fn apply(&mut self, out: RebuildOutput) {
        self.view = out.view;
        self.rows = out.rows;
        self.display = out.display;
        self.row_disp = out.row_disp;
        self.groups = out.groups;
        self.row_index = out.row_index;
        self.longest = out.longest;
    }

    #[cfg(test)]
    pub(super) fn rebuild(&mut self) {
        self.rebuild_with(false, Path::new(""), None);
    }

    /// Rebuilds rows from `entries`, keeping their current order when frozen.
    pub(super) fn rebuild_with(&mut self, freeze: bool, base_path: &Path, tags: Option<folderfox_core::tags::TagStore>) {
        let out = compute_rows(self.input(freeze, base_path, tags));
        self.apply(out);
    }

    /// Display line of a row, for scrolling to it.
    pub(super) fn disp_of(&self, row: usize) -> usize {
        self.row_disp.get(row).copied().unwrap_or(row)
    }

    pub(super) fn entry(&self, row: usize) -> Option<&Entry> {
        self.rows.get(row).and_then(|&i| self.view.get(i))
    }

    pub(super) fn row_of(&self, name: &str) -> Option<usize> {
        self.row_index.get(name).copied()
    }

    pub(super) fn has_parent_row(&self) -> bool {
        self.entry(0).is_some_and(is_parent_entry)
    }
}

/// Applies a Details header click to the sort state.
/// A plain click sets/toggles the primary column and clears the secondary;
/// Shift+click toggles the primary if it is the same column, else flips or
/// starts a secondary sort on that column.
pub(super) fn apply_header_sort(
    sort_col: &mut usize,
    sort_desc: &mut bool,
    sort_secondary: &mut Option<(usize, bool)>,
    col: usize,
    shift: bool,
) {
    if !shift {
        if *sort_col == col {
            *sort_desc = !*sort_desc;
        } else {
            *sort_col = col;
            *sort_desc = false;
        }
        *sort_secondary = None;
    } else if *sort_col == col {
        *sort_desc = !*sort_desc;
    } else if let Some((sec_col, sec_desc)) = *sort_secondary {
        if sec_col == col {
            *sort_secondary = Some((col, !sec_desc));
        } else {
            *sort_secondary = Some((col, false));
        }
    } else {
        *sort_secondary = Some((col, false));
    }
}

/// Folders with at least this many entries are filtered and sorted on a
/// background thread; smaller ones at once.
pub(super) const ASYNC_REBUILD_MIN: usize = 4_000;

/// Folders with at least this many entries wait for a pause in typing before
/// the filter is applied; smaller ones follow every key at once.
pub(super) const FILTER_DEBOUNCE_MIN: usize = 1_000;
pub(super) const FILTER_DEBOUNCE: Duration = Duration::from_millis(75);

/// How long the filter text just typed waits before the rows are rebuilt.
/// Clearing the filter never waits.
pub(super) fn filter_delay(entries: usize, filter: &str) -> Option<Duration> {
    (entries >= FILTER_DEBOUNCE_MIN && !filter.is_empty()).then_some(FILTER_DEBOUNCE)
}


/// Where the user's cursor and selection were at some moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct CursorMark {
    pub(super) key: Option<String>,
    pub(super) row: Option<usize>,
    /// `FilePane::sel_rev` at that moment.
    pub(super) sel_rev: u64,
}

/// What a rebuild does with the cursor once its rows are ready.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RebuildGoal {
    /// Item to put the cursor on.
    pub(super) cursor_name: Option<String>,
    /// Row to fall back to when that item is gone.
    pub(super) fallback_row: Option<usize>,
    pub(super) select_first: bool,
    pub(super) reveal: bool,
    pub(super) fresh: bool,
    /// The cursor when the rebuild was asked for.
    pub(super) seen: CursorMark,
    /// The user moved the cursor or changed the selection since then.
    pub(super) moved: bool,
}

impl RebuildGoal {
    /// The rows are about to be replaced: a cursor the user moved meanwhile
    /// wins over the item remembered when the rebuild was asked for.
    pub(super) fn settle(&mut self, now: CursorMark) {
        if now.key.is_some() && (now.key != self.seen.key || now.sel_rev != self.seen.sel_rev) {
            self.moved = true;
            self.cursor_name = now.key.clone();
            if self.fallback_row.is_some() {
                self.fallback_row = now.row;
            }
        }
        self.seen = now;
    }

    /// Takes over what a rebuild that never finished still had to do: without
    /// this a folder opened a moment ago would be left without a cursor, and
    /// an item to select (just renamed or created) would be forgotten.
    pub(super) fn supersede(&mut self, mut old: RebuildGoal) {
        old.settle(self.seen.clone());
        // Any other name was asked for explicitly by the newer rebuild.
        if self.cursor_name.is_none() || self.cursor_name == self.seen.key {
            self.cursor_name = old.cursor_name.or(self.cursor_name.take());
        }
        self.fallback_row = self.fallback_row.or(old.fallback_row);
        self.select_first |= old.select_first;
        self.reveal |= old.reveal;
        self.fresh |= old.fresh;
        self.moved |= old.moved;
    }
}

/// A rebuild on its way: sorting on a worker, or waiting for a pause in typing.
pub(super) struct RebuildJob {
    pub(super) goal: RebuildGoal,
    /// Not started yet (the filter is still being typed).
    pub(super) waiting: bool,
    pub(super) _task: Task<()>,
}

/// Synthetic parent-folder row name. It is never a real directory name.
pub(super) const PARENT_ROW_NAME: &str = "..";

pub(super) fn parent_row_entry() -> Entry {
    Entry::new(PARENT_ROW_NAME.into(), true, false, 0, None)
}

/// True for the synthetic ".." row (never a real item).
pub(super) fn is_parent_entry(e: &Entry) -> bool {
    e.is_dir && e.name == PARENT_ROW_NAME && e.dir().is_none() && e.full().is_none()
}

pub(super) struct RebuildInput {
    pub(super) entries: Arc<Vec<Entry>>,
    pub(super) filter: String,
    pub(super) tag_query: Option<folderfox_core::tags::TagQuery>,
    pub(super) tags: Option<folderfox_core::tags::TagStore>,
    pub(super) base_path: PathBuf,
    pub(super) spec: FilterSpec,
    pub(super) group: Group,
    pub(super) collapsed: HashSet<String>,
    pub(super) dir_sizes: HashMap<String, u64>,
    pub(super) show_hidden: bool,
    pub(super) show_system: bool,
    /// Prepend the synthetic ".." row (never filtered or grouped).
    pub(super) parent_row: bool,
    pub(super) sort_col: usize,
    pub(super) sort_desc: bool,
    /// Secondary sort column and direction (Shift+click in Details headers).
    pub(super) sort_secondary: Option<(usize, bool)>,
    /// Keep the entries' existing order instead of sorting.
    pub(super) freeze: bool,
}

pub(super) struct RebuildOutput {
    pub(super) view: Arc<Vec<Entry>>,
    pub(super) rows: Vec<usize>,
    pub(super) display: Vec<Disp>,
    pub(super) row_disp: Vec<usize>,
    pub(super) groups: Vec<GroupInfo>,
    pub(super) row_index: HashMap<String, usize>,
    pub(super) longest: usize,
}

pub(super) fn row_index(entries: &[Entry], rows: &[usize]) -> HashMap<String, usize> {
    rows.iter().enumerate().map(|(r, &i)| (entries[i].key(), r)).collect()
}

/// Filters, sorts and groups the entries (no UI state: runs on any thread).
pub(super) fn compute_rows(input: RebuildInput) -> RebuildOutput {
    prof_scope!("compute rows");
    let entries = &input.entries;
    let matcher = match input.tag_query {
        Some(query) => {
            let texts = query
                .text_terms()
                .into_iter()
                .map(|term| {
                    let matcher = Matcher::new(&term);
                    (term, matcher)
                })
                .collect();
            Matcher::Tag { query, tags: input.tags, base: input.base_path, texts }
        }
        None => Matcher::new(&input.filter),
    };
    let spec = &input.spec;
    let (show_hidden, show_system) = (input.show_hidden, input.show_system);
    let mut rows: Vec<usize> = (0..entries.len())
        .filter(|&i| {
            let e = &entries[i];
            (show_hidden || !e.hidden) && (show_system || !e.system) && matcher.accepts(e) && spec.accepts(e)
        })
        .collect();

    let (col, desc) = (input.sort_col, input.sort_desc);
    let secondary = input.sort_secondary;
    let dir_sizes = &input.dir_sizes;
    if !input.freeze {
        let sort_key = |col: usize, x: &Entry, y: &Entry| -> Ordering {
            let size = |e: &Entry| if e.is_dir { dir_sizes.get(&e.key()).copied().unwrap_or(e.size) } else { e.size };
            match col {
                COL_MODIFIED => x.modified.cmp(&y.modified),
                // The folder where the column shows one (search, Recycle Bin).
                COL_TYPE => x.dir().cmp(&y.dir()).then_with(|| x.ext.cmp(&y.ext)),
                COL_SIZE => size(x).cmp(&size(y)),
                COL_LINK_TARGET => x.target().cmp(&y.target()),
                crate::columns::COL_CLOUD_STATUS => (x.sync_state as u8).cmp(&(y.sync_state as u8)),
                _ => Ordering::Equal,
            }
        };
        rows.sort_by(|&a, &b| {
            let (x, y) = (&entries[a], &entries[b]);
            // Folders always come first, as in Explorer.
            y.is_dir.cmp(&x.is_dir).then_with(|| {
                if let Some((sec_col, sec_desc)) = secondary {
                    let primary = sort_key(col, x, y);
                    let primary = if desc { primary.reverse() } else { primary };
                    let ord = primary.then_with(|| {
                        let sec = sort_key(sec_col, x, y);
                        if sec_desc { sec.reverse() } else { sec }
                    });
                    ord.then_with(|| fs::natural_cmp(&x.sort_name(), &y.sort_name()))
                } else {
                    let ord = sort_key(col, x, y).then_with(|| fs::natural_cmp(&x.sort_name(), &y.sort_name()));
                    if desc { ord.reverse() } else { ord }
                }
            })
        });
    }

    // Characters of the longest name, for the width of the name column.
    let mut longest = rows.iter().map(|&i| entries[i].shown(true).chars().count()).max().unwrap_or(0);
    let (mut groups, mut display) = (Vec::new(), Vec::new());
    let (mut out_rows, mut row_disp);
    if input.group == Group::None {
        out_rows = rows;
        display = (0..out_rows.len()).map(Disp::Item).collect();
        row_disp = (0..out_rows.len()).collect();
    } else {
        // Stable sort by group keeps the column order inside each group.
        let group = input.group;
        let mut keyed: Vec<((u32, String), usize)> = rows.into_iter().map(|i| (group.key(&entries[i]), i)).collect();
        if !input.freeze {
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
        }
        row_disp = Vec::new();
        out_rows = Vec::new();
        let mut last: Option<(u32, String)> = None;
        for (key, i) in keyed {
            if last.as_ref() != Some(&key) {
                let collapsed = input.collapsed.contains(&key.1);
                groups.push(GroupInfo { title: key.1.clone(), count: 0, collapsed });
                display.push(Disp::Header(groups.len() - 1));
                last = Some(key);
            }
            let g: &mut GroupInfo = groups.last_mut().unwrap();
            g.count += 1;
            if !g.collapsed {
                row_disp.push(display.len());
                display.push(Disp::Item(out_rows.len()));
                out_rows.push(i);
            }
        }
    }
    let view: Arc<Vec<Entry>> = if let Some(parent) = parent_row_entry_if(input.parent_row) {
        let parent_ix = input.entries.len();
        let mut v = (*input.entries).clone();
        v.push(parent);
        out_rows.insert(0, parent_ix);
        // Rows are stored in display order: shift every existing row reference.
        for d in &mut display {
            if let Disp::Item(n) = d {
                *n += 1;
            }
        }
        display.insert(0, Disp::Item(0));
        for d in &mut row_disp {
            *d += 1;
        }
        row_disp.insert(0, 0);
        longest = longest.max(PARENT_ROW_NAME.chars().count());
        Arc::new(v)
    } else {
        input.entries.clone()
    };
    let row_index = row_index(view.as_slice(), &out_rows);
    RebuildOutput { view, rows: out_rows, display, row_disp, groups, row_index, longest }
}

pub(super) fn parent_row_entry_if(on: bool) -> Option<Entry> {
    on.then(parent_row_entry)
}
