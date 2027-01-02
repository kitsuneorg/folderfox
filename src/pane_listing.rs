//! Listing model for `FilePane`: filtering, sorting, grouping, layout
//! persistence and background row rebuilds.

use super::*;

/// The text filter: substring, `*.jpg; *.png` masks, or `/regex/`.
pub(super) enum Matcher {
    All,
    Substr(String),
    Globs(GlobSet),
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
            Matcher::Globs(GlobSet::new(f))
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
            Matcher::Globs(globs) => globs.matches(&e.name_lower),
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

pub(super) struct GlobSet(Vec<Glob>);

struct Glob {
    pattern: Vec<char>,
    fast: Option<FastGlob>,
}

enum FastGlob {
    Prefix(String),
    Suffix(String),
}

impl GlobSet {
    fn new(filter: &str) -> Self {
        let patterns = filter.split([';', ',', ' ']).filter(|p| !p.is_empty());
        Self(patterns.map(|p| {
            let fast = match (p.strip_prefix('*'), p.strip_suffix('*')) {
                (Some(s), _) if !s.contains(['*', '?']) => Some(FastGlob::Suffix(s.to_owned())),
                (_, Some(s)) if !s.contains(['*', '?']) => Some(FastGlob::Prefix(s.to_owned())),
                _ => None,
            };
            Glob { pattern: p.chars().collect(), fast }
        }).collect())
    }

    fn matches(&self, name: &str) -> bool {
        // glob_match checks equality before wildcards, so a literal '*' can consume a star.
        let literal_star = name.contains('*');
        let mut chars: Option<Vec<char>> = None;
        self.0.iter().any(|glob| match &glob.fast {
            Some(FastGlob::Prefix(s)) if !literal_star => name.starts_with(s),
            Some(FastGlob::Suffix(s)) if !literal_star => name.ends_with(s),
            _ => glob_match(&glob.pattern, chars.get_or_insert_with(|| name.chars().collect())),
        })
    }
}

#[cfg(test)]
mod glob_tests {
    use core::prelude::v1::test;
    use super::*;

    #[test]
    fn compiled_filters_agree_with_glob_match() {
        for filter in [
            "*", "*.jpg", "camera*", "фото*", "*🙂", "*.jpg; *.png, camera*",
            "readme;*.txt", "??;*🙂", "a*b", "**", "*?*", "*, ;", "*????.jpg",
        ] {
            let compiled = GlobSet::new(filter);
            for name in [
                "", ".", ".jpg", "a.jpg", "a.JPG", "b.png", "camera", "camera01", "readme",
                "фото🙂", "🙂", "e\u{301}", "*", "*x.jpg", "camera*01", "a*b", "a**b", "a?b",
            ] {
                let text: Vec<_> = name.chars().collect();
                let expected = filter.split([';', ',', ' ']).filter(|p| !p.is_empty())
                    .any(|p| glob_match(&p.chars().collect::<Vec<_>>(), &text));
                assert_eq!(compiled.matches(name), expected, "{filter:?} on {name:?}");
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
    pub(super) folder_sort: crate::settings::FolderSortMode,
    /// Counts of visible directories and files (excluding synthetic `..`).
    pub(super) dir_count: usize,
    pub(super) file_count: usize,
    /// See [`SortedRows`].
    pub(super) sorted: Option<Arc<SortedRows>>,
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
        self.dir_count = 0;
        self.file_count = 0;
        self.sorted = None;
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
            sorted: self.sorted.clone(),
            sort_col: self.sort_col,
            sort_desc: self.sort_desc,
            sort_secondary: self.sort_secondary,
            folder_sort: self.folder_sort,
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
        self.dir_count = out.dir_count;
        self.file_count = out.file_count;
        self.sorted = out.sorted;
    }

    /// Re-sorts currently visible rows by a dynamic property column using typed comparison.
    pub(super) fn apply_prop_sort(
        &mut self,
        canon: &str,
        desc: bool,
        prop_cols: &[folderfox_core::propcols::PropColumn],
        prop_cache: &HashMap<PathBuf, Vec<folderfox_core::propcols::PropValue>>,
        base_path: &Path,
    ) {
        if self.group != Group::None {
            return;
        }
        let Some(col_ix) = prop_cols.iter().position(|c| c.canonical == canon) else {
            return;
        };
        let has_parent = self.has_parent_row();
        let start = usize::from(has_parent);
        let view = &self.view;
        let asc = !desc;
        let dirs_first = matches!(self.folder_sort, crate::settings::FolderSortMode::AlwaysFirst);
        let val_of = |i: usize| -> Option<&folderfox_core::propcols::PropValue> {
            let e = view.get(i)?;
            if e.is_dir {
                return None;
            }
            let fp = if let Some(full) = e.full() {
                full.clone()
            } else if let Some(dir) = e.dir() {
                dir.join(&e.name)
            } else {
                base_path.join(&e.name)
            };
            prop_cache.get(&fp).and_then(|vals| vals.get(col_ix))
        };
        if let Some(slice) = self.rows.get_mut(start..) {
            slice.sort_by(|&a, &b| {
                let (x, y) = (&view[a], &view[b]);
                let dir_ord = if dirs_first { y.is_dir.cmp(&x.is_dir) } else { Ordering::Equal };
                dir_ord
                    .then_with(|| folderfox_core::propcols::cmp_optional_typed(val_of(a), val_of(b), asc))
                    .then_with(|| fs::natural_cmp(&x.sort_name(), &y.sort_name()))
            });
        }
        if self.group == Group::None {
            self.display = (0..self.rows.len()).map(Disp::Item).collect();
            self.row_disp = (0..self.rows.len()).collect();
        }
        self.row_index = row_index(self.view.as_slice(), &self.rows);
        self.sorted = None;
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
    pub(super) folder_sort: crate::settings::FolderSortMode,
    /// Keep the entries' existing order instead of sorting.
    pub(super) freeze: bool,
    /// The order of an earlier rebuild, reused when it still applies.
    pub(super) sorted: Option<Arc<SortedRows>>,
}

/// The sorted order of every item shown without a filter. Typing a filter
/// picks from it: a stable sort of a subset keeps the same order.
pub(super) struct SortedRows {
    /// Weak: any change of the entries moves them to a new allocation
    /// (`Arc::make_mut` does while this is held), so the address tells.
    entries: std::sync::Weak<Vec<Entry>>,
    sort_col: usize,
    sort_desc: bool,
    sort_secondary: Option<(usize, bool)>,
    folder_sort: crate::settings::FolderSortMode,
    show_hidden: bool,
    show_system: bool,
    /// Folder sizes the order depends on (empty unless sorted by size).
    dir_sizes: HashMap<String, u64>,
    order: Vec<usize>,
}

impl SortedRows {
    fn key(&self) -> SortKey<'_> {
        let order = (self.sort_col, self.sort_desc, self.sort_secondary, self.folder_sort);
        (self.entries.as_ptr(), order, (self.show_hidden, self.show_system), &self.dir_sizes)
    }
}

/// Everything the order depends on.
type SortKey<'a> = (
    *const Vec<Entry>,
    (usize, bool, Option<(usize, bool)>, crate::settings::FolderSortMode),
    (bool, bool),
    &'a HashMap<String, u64>,
);

pub(super) struct RebuildOutput {
    pub(super) view: Arc<Vec<Entry>>,
    pub(super) rows: Vec<usize>,
    pub(super) display: Vec<Disp>,
    pub(super) row_disp: Vec<usize>,
    pub(super) groups: Vec<GroupInfo>,
    pub(super) row_index: HashMap<String, usize>,
    pub(super) longest: usize,
    pub(super) dir_count: usize,
    pub(super) file_count: usize,
    pub(super) sorted: Option<Arc<SortedRows>>,
}

pub(super) fn row_index(entries: &[Entry], rows: &[usize]) -> HashMap<String, usize> {
    // Keys are built in entry order: following the sorted rows would jump
    // around memory, which is slow in big folders.
    const NONE: usize = usize::MAX;
    let mut row_of = vec![NONE; entries.len()];
    for (r, &i) in rows.iter().enumerate() {
        row_of[i] = r;
    }
    let mut map = HashMap::with_capacity(rows.len());
    for (e, &r) in entries.iter().zip(&row_of) {
        if r != NONE {
            // Of two entries with one key the later row wins.
            let slot = map.entry(e.key()).or_insert(r);
            *slot = (*slot).max(r);
        }
    }
    map
}

/// Rows from which a sort is split between the cores.
const PARALLEL_SORT_FROM: usize = 16 * 1024;

/// A stable sort, in parallel for long listings.
fn sort_rows(rows: &mut [usize], compare: impl Fn(&usize, &usize) -> Ordering + Sync) {
    use rayon::slice::ParallelSliceMut as _;
    if rows.len() < PARALLEL_SORT_FROM {
        rows.sort_by(compare);
    } else {
        rows.par_sort_by(compare);
    }
}

/// Filters, sorts and groups the entries (no UI state: runs on any thread).
pub(super) fn compute_rows(input: RebuildInput) -> RebuildOutput {
    prof_scope!("compute rows");
    let mut span = crate::perf::span("rows");
    span.items(input.entries.len() as u64);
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

    // Characters of the longest name, for the width of the name column. Read
    // before sorting, while the rows still follow the entries in memory.
    let mut longest = rows.iter().map(|&i| entries[i].shown(true).chars().count()).max().unwrap_or(0);

    let (col, desc) = (input.sort_col, input.sort_desc);
    let secondary = input.sort_secondary;
    let folder_sort = input.folder_sort;
    let dirs_first = match folder_sort {
        crate::settings::FolderSortMode::AlwaysFirst => true,
        crate::settings::FolderSortMode::FirstByNameOnly => col == COL_NAME,
        crate::settings::FolderSortMode::Mixed => false,
    };
    let dir_sizes = &input.dir_sizes;
    // What a folder's size sorts by once it has been counted: looked up
    // once per row, and only when the size column takes part.
    let by_size = col == COL_SIZE || secondary.is_some_and(|(c, _)| c == COL_SIZE);
    let no_sizes = HashMap::new();
    let used_sizes = if by_size { dir_sizes } else { &no_sizes };
    let mut sorted = input.sorted.clone();
    let key: SortKey =
        (Arc::as_ptr(entries), (col, desc, secondary, folder_sort), (show_hidden, show_system), used_sizes);
    let cached = sorted.clone().filter(|s| !input.freeze && s.key() == key);
    if let Some(cached) = cached {
        let mut shown = vec![false; entries.len()];
        for &i in &rows {
            shown[i] = true;
        }
        rows.clear();
        rows.extend(cached.order.iter().copied().filter(|&i| shown[i]));
    } else if !input.freeze {
        let mut counted = Vec::new();
        if by_size && !dir_sizes.is_empty() {
            counted = vec![0; entries.len()];
            for &i in &rows {
                let e = &entries[i];
                counted[i] =
                    if e.is_dir { dir_sizes.get(e.key_ref().as_ref()).copied().unwrap_or(e.size) } else { e.size };
            }
        }
        let sort_key = |col: usize, a: usize, b: usize| -> Ordering {
            let (x, y) = (&entries[a], &entries[b]);
            match col {
                COL_MODIFIED => x.modified.cmp(&y.modified),
                // The folder where the column shows one (search, Recycle Bin).
                COL_TYPE => x.dir().cmp(&y.dir()).then_with(|| x.ext.cmp(&y.ext)),
                COL_SIZE if counted.is_empty() => x.size.cmp(&y.size),
                COL_SIZE => counted[a].cmp(&counted[b]),
                COL_LINK_TARGET => x.target().cmp(&y.target()),
                crate::columns::COL_CLOUD_STATUS => (x.sync_state as u8).cmp(&(y.sync_state as u8)),
                _ => Ordering::Equal,
            }
        };
        sort_rows(&mut rows, |&a, &b| {
            let (x, y) = (&entries[a], &entries[b]);
            let dir_ord = if dirs_first { y.is_dir.cmp(&x.is_dir) } else { Ordering::Equal };
            dir_ord.then_with(|| {
                if let Some((sec_col, sec_desc)) = secondary {
                    let primary = sort_key(col, a, b);
                    let primary = if desc { primary.reverse() } else { primary };
                    let ord = primary.then_with(|| {
                        let sec = sort_key(sec_col, a, b);
                        if sec_desc { sec.reverse() } else { sec }
                    });
                    ord.then_with(|| fs::natural_cmp(&x.sort_name(), &y.sort_name()))
                } else {
                    let ord = sort_key(col, a, b).then_with(|| fs::natural_cmp(&x.sort_name(), &y.sort_name()));
                    if desc { ord.reverse() } else { ord }
                }
            })
        });
        // Only the order of everything shown is worth keeping.
        sorted = (input.filter.is_empty() && !spec.is_active()).then(|| {
            Arc::new(SortedRows {
                entries: Arc::downgrade(entries),
                sort_col: col,
                sort_desc: desc,
                sort_secondary: secondary,
                folder_sort,
                show_hidden,
                show_system,
                dir_sizes: used_sizes.clone(),
                order: rows.clone(),
            })
        });
    }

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
    let mut dir_count = 0usize;
    let mut file_count = 0usize;
    for (pos, &i) in out_rows.iter().enumerate() {
        if input.parent_row && pos == 0 {
            continue;
        }
        if view[i].is_dir {
            dir_count += 1;
        } else {
            file_count += 1;
        }
    }
    let row_index = row_index(view.as_slice(), &out_rows);
    RebuildOutput { view, rows: out_rows, display, row_disp, groups, row_index, longest, dir_count, file_count, sorted }
}

pub(super) fn parent_row_entry_if(on: bool) -> Option<Entry> {
    on.then(parent_row_entry)
}

#[cfg(test)]
mod folder_sort_tests {
    // `gpui_kit::*` shadows `#[test]` via `use super::*`; use the std attribute.
    use core::prelude::v1::test;
    use super::*;
    use crate::settings::FolderSortMode;

    fn sample_entries() -> Arc<Vec<Entry>> {
        Arc::new(vec![
            Entry::new("b_file.txt".into(), false, false, 100, None),
            Entry::new("z_dir".into(), true, false, 0, None),
            Entry::new("a_file.txt".into(), false, false, 500, None),
            Entry::new("m_dir".into(), true, false, 0, None),
        ])
    }

    fn sort_names(mode: FolderSortMode, sort_col: usize) -> Vec<String> {
        let entries = sample_entries();
        let out = compute_rows(RebuildInput {
            entries,
            filter: String::new(),
            tag_query: None,
            tags: None,
            base_path: PathBuf::new(),
            spec: FilterSpec::default(),
            group: Group::None,
            collapsed: HashSet::new(),
            dir_sizes: HashMap::new(),
            show_hidden: true,
            show_system: true,
            parent_row: false,
            sort_col,
            sort_desc: false,
            sort_secondary: None,
            folder_sort: mode,
            freeze: false,
            sorted: None,
        });
        out.rows.iter().map(|&i| out.view[i].name.clone()).collect()
    }

    #[test]
    fn folder_sort_modes_place_directories_as_configured() {
        assert_eq!(
            sort_names(FolderSortMode::AlwaysFirst, COL_NAME),
            vec!["m_dir", "z_dir", "a_file.txt", "b_file.txt"]
        );
        assert_eq!(
            sort_names(FolderSortMode::AlwaysFirst, COL_SIZE),
            vec!["m_dir", "z_dir", "b_file.txt", "a_file.txt"]
        );
        assert_eq!(
            sort_names(FolderSortMode::FirstByNameOnly, COL_NAME),
            vec!["m_dir", "z_dir", "a_file.txt", "b_file.txt"]
        );
        assert_eq!(
            sort_names(FolderSortMode::FirstByNameOnly, COL_SIZE),
            vec!["m_dir", "z_dir", "b_file.txt", "a_file.txt"]
        );
        assert_eq!(
            sort_names(FolderSortMode::Mixed, COL_NAME),
            vec!["a_file.txt", "b_file.txt", "m_dir", "z_dir"]
        );
        assert_eq!(
            sort_names(FolderSortMode::Mixed, COL_SIZE),
            vec!["m_dir", "z_dir", "b_file.txt", "a_file.txt"]
        );
    }

    #[test]
    fn counts_exclude_synthetic_parent_row() {
        let out = compute_rows(RebuildInput {
            entries: sample_entries(),
            filter: String::new(),
            tag_query: None,
            tags: None,
            base_path: PathBuf::new(),
            spec: FilterSpec::default(),
            group: Group::None,
            collapsed: HashSet::new(),
            dir_sizes: HashMap::new(),
            show_hidden: true,
            show_system: true,
            parent_row: true,
            sort_col: COL_NAME,
            sort_desc: false,
            sort_secondary: None,
            folder_sort: FolderSortMode::AlwaysFirst,
            freeze: false,
            sorted: None,
        });
        assert!(is_parent_entry(&out.view[out.rows[0]]));
        assert_eq!(out.dir_count, 2);
        assert_eq!(out.file_count, 2);
    }
}
