//! The disk analyzer: a page in a tab (`disk:///<folder>`) with a map or rings
//! of what takes the space, a list of the folder, a filter and suggestions.
//!
//! `DiskView` belongs to the pane that shows the page and uses its focus
//! handle and key context, so the keys of a file list work here too. Going
//! into a folder is a navigation of the pane: back, forward and the address
//! bar behave as everywhere. The tree itself is in `disk_tree.rs`; pictures
//! are drawn off the UI thread.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use folderfox_core::treemap;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::disk_cleanup::{self, CleanupPlan};
use crate::disk_tree::{self, Changed, Filter, Hint, Kind, Progress, Tree};
use crate::fs;
use crate::i18n::{tr, trf};
use crate::pane::{self, FilePane};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, s, sf};

/// The page with all drives; a folder follows for its analysis.
pub const URI: &str = "disk:///";

pub fn is_page(path: &Path) -> bool {
    path.to_str().is_some_and(|p| p.starts_with(URI) || p == "disk:" || p == "disk:/" || p == "disk://")
}

/// The page that analyzes `dir`.
pub fn page(dir: &Path) -> PathBuf {
    let dir = dir.to_string_lossy();
    PathBuf::from(format!("{URI}{}", if cfg!(windows) { &dir } else { dir.trim_start_matches('/') }))
}

/// The folder a page is about; `None` for the one with all drives.
pub fn target(page: &Path) -> Option<PathBuf> {
    let rest = page.to_str()?.strip_prefix(URI)?;
    // The root of a Linux system is told from the drives page by a dot.
    match rest {
        "" => None,
        _ if cfg!(windows) => Some(PathBuf::from(rest)),
        "." => Some(PathBuf::from("/")),
        _ => Some(PathBuf::from(format!("/{rest}"))),
    }
}

pub fn title(page: &Path) -> String {
    match target(page) {
        Some(dir) => trf("Анализ: {}", &[&fs::display_name(&dir)]),
        None => tr("Анализ диска").to_string(),
    }
}

/// The page one level up.
pub fn up(path: &Path) -> Option<PathBuf> {
    let dir = target(path)?;
    Some(match dir.parent() {
        Some(p) => page_of_root(p),
        None => PathBuf::from(URI),
    })
}

pub fn page_of_root(dir: &Path) -> PathBuf {
    if !cfg!(windows) && dir == Path::new("/") { PathBuf::from(format!("{URI}.")) } else { page(dir) }
}

/// A saved tree younger than this is not refreshed by itself when nothing can
/// tell what changed (seconds).
const FRESH_FOR: u32 = 10 * 60;
/// How long the offer to undo a deletion stays.
const UNDO_FOR: Duration = Duration::from_secs(10);
/// Rings shown at once.
const RING_LEVELS: usize = 6;
/// Duplicates are looked for among files of this size and bigger.
const DUPLICATES_FROM: u64 = 1 << 20;

/// Ages of the last change: up to so many days.
const AGES: [(u32, &str, u32); 5] = [
    (30, "Месяц", 0xD9713C),
    (182, "Полгода", 0xD2A03E),
    (365, "Год", 0x8FA84C),
    (730, "Два года", 0x4F9A94),
    (u32::MAX, "Дольше", 0x5873A8),
];

fn age_of(newest: u32, now: u32) -> usize {
    let days = now.saturating_sub(newest) / 86_400;
    if newest == 0 { AGES.len() - 1 } else { AGES.iter().position(|a| days <= a.0).unwrap_or(AGES.len() - 1) }
}

fn kind_look(k: Kind) -> (&'static str, u32) {
    match k {
        Kind::Games => ("Игры", 0x8A70CC),
        Kind::Video => ("Видео", 0x4C8BD0),
        Kind::Photo => ("Фото", 0x3FA796),
        Kind::Audio => ("Музыка", 0xC97A9E),
        Kind::Documents => ("Документы", 0xCFA046),
        Kind::Archives => ("Архивы", 0xBF6C43),
        Kind::Backups => ("Резервные копии", 0x96865F),
        Kind::Projects => ("Проекты", 0x6CA650),
        Kind::Programs => ("Программы", 0x5C70BE),
        Kind::System => ("Система", 0x74808F),
        Kind::Other => ("Остальное", 0x656C76),
    }
}

fn hint_look(h: Hint) -> &'static str {
    match h {
        Hint::NodeModules => "Папки node_modules",
        Hint::Caches => "Кэши программ",
        Hint::Temp => "Временные файлы",
        Hint::WindowsOld => "Прошлая версия Windows",
        Hint::Huge => "Файлы больше 1 ГБ",
        Hint::Untouched => "Не менялись два года",
        Hint::Images => "Архивы и образы дисков",
        Hint::Duplicates => "Одинаковые файлы",
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Map,
    Rings,
}

#[derive(Clone, Copy, PartialEq)]
enum Tint {
    Kind,
    Age,
}

/// What stands out in the picture; the rest is faint.
#[derive(Clone, PartialEq)]
enum Lit {
    All,
    Nodes(Arc<Vec<usize>>),
    Kind(Kind),
    Age(usize),
}

fn lit_key(lit: &Lit) -> Option<u16> {
    match lit {
        Lit::Kind(kind) => Some(*kind as u8 as u16),
        Lit::Age(index) => Some(0x8000 | (*index as u16)),
        _ => None,
    }
}

enum Drawn {
    Map(treemap::Map),
    Rings(treemap::Rings),
}

struct Picture {
    image: Arc<RenderImage>,
    drawn: Drawn,
    /// Device pixels per layout pixel it was drawn with.
    scale: f32,
    /// The folder and the tree it shows.
    at: usize,
    tree: Arc<Tree>,
    /// Ground color of the picture, for dimming non-hovered categories.
    ground: u32,
    /// Map blocks as (category key, layout rect `[x0, y0, x1, y1]`).
    blocks: Arc<Vec<(u16, [f32; 4])>>,
}

/// Bytes by kind and by age of the folder on screen.
#[derive(Default, Clone)]
struct Facts {
    kinds: Vec<(Kind, u64)>,
    ages: [u64; AGES.len()],
}

/// What the picture was asked to look like; another wish makes a new one.
#[derive(Clone, PartialEq)]
struct Wish {
    tree: usize,
    at: usize,
    size: (u32, u32),
    shape: Shape,
    tint: Tint,
    lit: Lit,
    /// Rings have no outlines: the selection is part of the picture.
    selected: Vec<usize>,
    ground: u32,
}

struct Scan {
    progress: Arc<Progress>,
    _task: Task<()>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.progress.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Cleanup(disk_cleanup::Category),
}

fn category_label(category: disk_cleanup::Category) -> &'static str {
    match category {
        disk_cleanup::Category::Big => tr("Крупные файлы"),
        disk_cleanup::Category::Empty => tr("Пустые папки"),
        disk_cleanup::Category::Junk => tr("Временный мусор"),
        disk_cleanup::Category::Leftovers => tr("Хвосты программ"),
    }
}

struct CategoryScan {
    stop: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for CategoryScan {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The parts of a finished tree that are walked before the view can show it.
struct PreparedTree {
    selected: Vec<usize>,
    at: usize,
    hints: Vec<(Hint, Vec<usize>, u64)>,
    children: Arc<Vec<usize>>,
}

/// Walks the new tree off the UI thread: remaps the selection from `old`,
/// finds the folder on screen, collects hints and the children of that folder.
fn prepare_tree(tree: &Tree, old: Option<&Tree>, dir: Option<&Path>, selected: &[usize]) -> PreparedTree {
    let selected = match old {
        Some(old) => selected
            .iter()
            .filter_map(|&id| {
                let path = old.path(id);
                let new = tree.nearest(&path);
                (!old.node(id).is_small() && tree.path(new) == path).then_some(new)
            })
            .collect(),
        None => selected.to_vec(),
    };
    let mut at = dir.map_or(0, |d| tree.nearest(d));
    while !tree.node(at).is_dir() {
        at = tree.parent(at).unwrap_or(0);
    }
    let hints = disk_tree::hints(tree, disk_tree::now());
    let children = Arc::new(tree.children(at).collect());
    PreparedTree { selected, at, hints, children }
}

/// A place offered on the first page besides the drives.
struct Spot {
    name: String,
    /// A folder to analyze, or a disk image to show in its folder.
    path: PathBuf,
    image: Option<u64>,
}

pub struct DiskView {
    pane: WeakEntity<FilePane>,
    focus: FocusHandle,
    /// The folder on screen; `None` for the drives.
    dir: Option<PathBuf>,
    tree: Option<Arc<Tree>>,
    at: usize,
    scan: Option<Scan>,
    /// Folders that changed during a scan: looked at after it.
    late: HashSet<PathBuf>,
    failed: bool,
    shape: Shape,
    tint: Tint,
    filter: Option<Entity<InputState>>,
    query: Filter,
    /// What the filter or a suggestion found, the biggest first.
    found: Option<Arc<Vec<usize>>>,
    hint: Option<Hint>,
    hints: Vec<(Hint, Vec<usize>, u64)>,
    duplicates: Option<Vec<Vec<usize>>>,
    hashing: Option<Scan>,
    lit: Lit,
    /// Row of the list the keys move from.
    cursor: Option<usize>,
    selected: Vec<usize>,
    hover: Option<usize>,
    /// Category under the pointer in the legend or picture, dimming the others.
    hover_cat: Option<Lit>,
    /// The secondary category breakdown starts collapsed to give the map room.
    legend_open: bool,
    picture: Option<Picture>,
    retired_pictures: Vec<Arc<RenderImage>>,
    facts: Facts,
    wish: Option<Wish>,
    _draw: Option<Task<()>>,
    /// The picture area in the window.
    area: Rc<Cell<Bounds<Pixels>>>,
    scroll: UniformListScrollHandle,
    smooth: crate::motion::SmoothScroll,
    cleanup_report: Option<disk_cleanup::CleanupOutcome>,
    cleaning: bool,
    /// What was moved to the Recycle Bin a moment ago.
    undo: Option<(Vec<PathBuf>, SystemTime, u64, Task<()>)>,
    tab: Tab,
    category_items: Vec<disk_cleanup::CleanupEntry>,
    category_selected: HashSet<PathBuf>,
    category_loading: bool,
    category_scan: Option<CategoryScan>,
    category_gen: u64,
    drives: Vec<fs::DriveInfo>,
    spots: Vec<Spot>,
    dup_set: Arc<HashSet<usize>>,
    children_rows: Arc<Vec<usize>>,
    filter_gen: u64,
    #[cfg(test)]
    rescan_count: usize,
    _filter_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl DiskView {
    pub fn new(pane: WeakEntity<FilePane>, focus: FocusHandle, path: &Path, cx: &mut Context<Self>) -> Self {
        let ui = crate::settings::General::get(cx).ui;
        let mut view = Self {
            pane,
            focus,
            #[cfg(test)]
            rescan_count: 0,
            dir: None,
            tree: None,
            at: 0,
            scan: None,
            late: HashSet::new(),
            failed: false,
            shape: if ui.disk_rings { Shape::Rings } else { Shape::Map },
            tint: if ui.disk_by_age { Tint::Age } else { Tint::Kind },
            filter: None,
            query: Filter::default(),
            found: None,
            hint: None,
            hints: Vec::new(),
            duplicates: None,
            hashing: None,
            lit: Lit::All,
            cursor: None,
            selected: Vec::new(),
            hover: None,
            hover_cat: None,
            legend_open: false,
            picture: None,
            retired_pictures: Vec::new(),
            facts: Facts::default(),
            wish: None,
            _draw: None,
            area: Default::default(),
            scroll: UniformListScrollHandle::new(),
            smooth: Default::default(),
            cleanup_report: None,
            cleaning: false,
            undo: None,
            tab: Tab::Overview,
            category_items: Vec::new(),
            category_selected: HashSet::new(),
            category_loading: false,
            category_scan: None,
            category_gen: 0,
            drives: Vec::new(),
            spots: Vec::new(),
            dup_set: Arc::default(),
            children_rows: Arc::default(),
            filter_gen: 0,
            _filter_task: None,
            _subs: Vec::new(),
        };
        view.show(path, cx);
        view
    }

    /// The pane went to another page.
    pub fn show(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.dir = target(path);
        self.tab = Tab::Overview;
        self.category_scan = None;
        self.category_items.clear();
        self.category_selected.clear();
        self.category_loading = false;
        self.category_gen = self.category_gen.wrapping_add(1);
        self.selected.clear();
        self.cursor = None;
        self.hover = None;
        self.hover_cat = None;
        let Some(dir) = self.dir.clone() else {
            self.scan = None;
            self.load_places(cx);
            cx.notify();
            return;
        };
        let known = self.tree.as_ref().filter(|t| dir.starts_with(&t.root)).map(|t| (t.nearest(&dir), t.clone()));
        match known {
            Some((at, tree)) if tree.path(at) == dir && tree.node(at).is_dir() => {
                self.at = at;
                self.children_rows = Arc::new(tree.children(at).collect());
                self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            // Inside the known tree, but newer than it.
            Some((at, tree)) => {
                self.at = at;
                self.children_rows = Arc::new(tree.children(at).collect());
                self.start(tree.root.clone(), Some((tree.clone(), Changed::Under(tree.path(at)))), cx);
            }
            None => self.open(dir, cx),
        }
        cx.notify();
    }

    /// Opens a folder: the saved tree at once, then what changed since.
    fn open(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.forget_tree();
        self.scan = None;
        let progress = Arc::new(Progress::default());
        let task = cx.spawn({
            let dir = dir;
            async move |this, cx| {
                let wanted = dir.clone();
                let saved = cx
                    .background_spawn(async move {
                        // The tree of a drive also answers for its folders.
                        let tree = dir.ancestors().find_map(Tree::load)?;
                        let at = tree.nearest(&dir);
                        (tree.path(at) == dir).then(|| {
                            let changed = tree.changed_since();
                            (tree, changed)
                        })
                    })
                    .await;
                let saved = match saved {
                    Some((tree, changed)) => {
                        let Ok((old_tree, selected, leaf)) =
                            this.update(cx, |v, _| (v.tree.clone(), v.selected.clone(), v.dir.clone()))
                        else {
                            return;
                        };
                        let (tree, prepared) = cx
                            .background_spawn(async move {
                                let prepared =
                                    prepare_tree(&tree, old_tree.as_deref(), leaf.as_deref(), &selected);
                                (tree, prepared)
                            })
                            .await;
                        Some((tree, changed, prepared))
                    }
                    None => None,
                };
                let _ = this.update(cx, |v, cx| match saved {
                    Some((tree, changed, prepared)) => {
                        let tree = Arc::new(tree);
                        let old = disk_tree::now().saturating_sub(tree.at) > FRESH_FOR;
                        v.apply_tree(tree.clone(), prepared, cx);
                        let refresh = match &changed {
                            Changed::Folders(f) => !f.is_empty(),
                            _ => old,
                        };
                        v.scan = None;
                        if refresh {
                            v.start(tree.root.clone(), Some((tree, changed)), cx);
                        }
                    }
                    None => v.start(wanted, None, cx),
                });
            }
        });
        self.scan = Some(Scan { progress, _task: task });
    }

    fn forget_tree(&mut self) {
        self.tree = None;
        self.at = 0;
        self.children_rows = Arc::default();
        self.dup_set = Arc::default();
        self.filter_gen = self.filter_gen.wrapping_add(1);
        self._filter_task = None;
        self.failed = false;
        if let Some(old) = self.picture.take() {
            self.retired_pictures.push(old.image);
        }
        self.wish = None;
        self.hints.clear();
        self.duplicates = None;
        self.hashing = None;
        self.clear_found();
    }

    fn clear_found(&mut self) {
        self.found = None;
        self.hint = None;
        self.lit = Lit::All;
    }

    fn start(&mut self, root: PathBuf, old: Option<(Arc<Tree>, Changed)>, cx: &mut Context<Self>) {
        let progress = Arc::new(Progress::default());
        self.failed = false;
        let shared = progress.clone();
        let task = cx.spawn(async move |this, cx| {
            let work = cx.background_spawn(async move {
                let skip = crate::index::unsized_paths();
                let tree = disk_tree::scan(&root, old.as_ref().map(|(t, c)| (&**t, c)), &skip, &shared)?;
                tree.save();
                Some(tree)
            });
            let mut work = std::pin::pin!(work);
            let tree = loop {
                // The counters on screen move while it runs.
                let tick = cx.background_executor().timer(Duration::from_millis(200));
                match futures::future::select(work.as_mut(), std::pin::pin!(tick)).await {
                    futures::future::Either::Left((tree, _)) => break tree,
                    futures::future::Either::Right(_) => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }
            };
            let tree = match tree {
                Some(tree) => {
                    let Ok((old_tree, selected, leaf)) =
                        this.update(cx, |v, _| (v.tree.clone(), v.selected.clone(), v.dir.clone()))
                    else {
                        return;
                    };
                    let (tree, prepared) = cx
                        .background_spawn(async move {
                            let prepared = prepare_tree(&tree, old_tree.as_deref(), leaf.as_deref(), &selected);
                            (tree, prepared)
                        })
                        .await;
                    Some((Arc::new(tree), prepared))
                }
                None => None,
            };
            let _ = this.update(cx, |v, cx| {
                v.scan = None;
                match tree {
                    Some((tree, prepared)) => v.apply_tree(tree, prepared, cx),
                    None => v.failed = v.tree.is_none(),
                }
                let late = std::mem::take(&mut v.late);
                if !late.is_empty() {
                    v.changed(late.into_iter().collect(), cx);
                }
                cx.notify();
            });
        });
        self.scan = Some(Scan { progress, _task: task });
    }

    /// Shows a new tree after its walks and aggregations were done off the UI thread.
    fn apply_tree(&mut self, tree: Arc<Tree>, prepared: PreparedTree, cx: &mut Context<Self>) {
        self.selected = prepared.selected;
        self.at = prepared.at;
        self.hover = None;
        self.hover_cat = None;
        self.cursor = None;
        self.duplicates = None;
        self.dup_set = Arc::default();
        self.hashing = None;
        // Synchronously drop stale node indices from the old tree before render
        // can index into the new (possibly smaller) tree.
        self._filter_task = None;
        self.filter_gen = self.filter_gen.wrapping_add(1);
        self.found = None;
        if matches!(self.lit, Lit::Nodes(_)) {
            self.lit = Lit::All;
        }
        self.hints = prepared.hints;
        self.children_rows = prepared.children;
        self.tree = Some(tree);
        match self.hint {
            Some(h) if h != Hint::Duplicates => self.pick_hint(h, cx),
            _ => self.apply_filter(cx),
        }
        cx.notify();
    }

    /// Folders changed by an operation of FolderFox.
    pub fn changed(&mut self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let mine: HashSet<PathBuf> = dirs.into_iter().filter(|d| d.starts_with(&tree.root)).collect();
        if mine.is_empty() {
            return;
        }
        if self.scan.is_some() {
            self.late.extend(mine);
            return;
        }
        self.start(tree.root.clone(), Some((tree, Changed::Folders(mine))), cx);
    }

    #[cfg(test)]
    pub(crate) fn test_rescan_count(&self) -> usize {
        self.rescan_count
    }

    /// F5: reads the folder on screen again with everything inside.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.rescan_count = self.rescan_count.wrapping_add(1);
        }
        if matches!(self.tab, Tab::Cleanup(_)) {
            if self.dir.is_some() {
                self.reload_category(cx);
            } else {
                self.load_places(cx);
            }
            cx.notify();
            return;
        }
        let Some(dir) = self.dir.clone() else {
            self.load_places(cx);
            return;
        };
        match self.tree.clone() {
            Some(tree) => self.start(tree.root.clone(), Some((tree, Changed::Under(dir))), cx),
            None => self.start(dir, None, cx),
        }
        cx.notify();
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.category_scan = None;
        self.category_items.clear();
        self.category_selected.clear();
        self.category_loading = false;
        self.category_gen = self.category_gen.wrapping_add(1);
        if let Tab::Cleanup(category) = tab
            && let Some(dir) = self.dir.clone()
        {
            self.start_category_scan(dir, category, cx);
        }
        cx.notify();
    }

    fn start_category_scan(&mut self, root: PathBuf, category: disk_cleanup::Category, cx: &mut Context<Self>) {
        let generation = self.category_gen.wrapping_add(1);
        self.category_gen = generation;
        self.category_loading = true;
        self.category_items.clear();
        self.category_selected.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_work = stop.clone();
        let task = cx.spawn(async move |this, cx| {
            let items = cx
                .background_spawn(async move { disk_cleanup::scan_category(&root, category, &stop_work) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.category_gen != generation || v.tab != Tab::Cleanup(category) {
                    return;
                }
                v.category_loading = false;
                v.category_items = items;
                v.category_scan = None;
                cx.notify();
            });
        });
        self.category_scan = Some(CategoryScan { stop, _task: task });
    }

    fn reload_category(&mut self, cx: &mut Context<Self>) {
        if let (Tab::Cleanup(category), Some(dir)) = (self.tab, self.dir.clone()) {
            self.start_category_scan(dir, category, cx);
        }
    }

    fn select_all_category(&mut self, cx: &mut Context<Self>) {
        self.category_selected = self.category_items.iter().map(|entry| entry.path.clone()).collect();
        cx.notify();
    }

    fn clear_category_selection(&mut self, cx: &mut Context<Self>) {
        self.category_selected.clear();
        cx.notify();
    }

    fn toggle_category_item(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.category_selected.remove(&path) {
            self.category_selected.insert(path);
        }
        cx.notify();
    }

    fn category_selected_size(&self) -> u64 {
        self.category_items
            .iter()
            .filter(|entry| self.category_selected.contains(&entry.path))
            .map(|entry| entry.size)
            .sum()
    }

    fn clean_category(&mut self, forever: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.dir.clone().filter(|_| !self.cleaning) else {
            return;
        };
        if !matches!(self.tab, Tab::Cleanup(_)) {
            return;
        }
        let selection = self.category_selected.clone();
        if selection.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = selection.iter().cloned().collect();
        let home = dirs::home_dir();
        if paths.iter().any(|p| p.parent().is_none() || Some(p) == home.as_ref()) {
            window.push_notification(tr("Эту папку целиком удалить нельзя"), cx);
            return;
        }
        let size = self.category_selected_size();
        let tab = self.tab;
        let empty_dirs_only = matches!(tab, Tab::Cleanup(disk_cleanup::Category::Empty));
        self.cleaning = true;
        cx.spawn_in(window, async move |this, cx| {
            let plan = cx
                .background_spawn(async move {
                    let free = fs::space_of(&root).map(|s| s.0);
                    if empty_dirs_only {
                        disk_cleanup::build_empty_plan(&root, &paths, free)
                    } else {
                        disk_cleanup::build_plan(&root, &paths, free)
                    }
                })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |v, cx| {
                    v.cleaning = false;
                    if v.dir.as_ref() == Some(&plan.root)
                        && v.tab == tab
                        && v.category_selected == selection
                    {
                        v.confirm_cleanup(plan, forever, size, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn delete_action(&mut self, forever: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Overview => self.delete(forever, window, cx),
            Tab::Cleanup(_) => self.clean_category(forever, window, cx),
        }
    }

    fn load_places(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (drives, spots) = cx.background_spawn(async { (fs::all_drives(), spots()) }).await;
            let _ = this.update(cx, |v, cx| {
                v.drives = drives;
                v.spots = spots;
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------ what is found

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_gen = self.filter_gen.wrapping_add(1);
        let rev = self.filter_gen;
        let Some(tree) = self.tree.clone() else { return };
        if self.query.is_empty() {
            self._filter_task = None;
            self.clear_found();
            cx.notify();
            return;
        }
        if self.query.duplicates && self.duplicates.is_none() {
            self.find_duplicates(cx);
        }
        let query = self.query.clone();
        let same = self.dup_set.clone();
        self.hint = None;
        let now = disk_tree::now();
        self._filter_task = Some(cx.spawn(async move |this, cx| {
            let ids = cx.background_spawn(async move { query.find(&tree, &same, now) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.filter_gen != rev {
                    return;
                }
                v.set_found(ids);
                cx.notify();
            });
        }));
    }

    fn set_found(&mut self, ids: Vec<usize>) {
        let ids = Arc::new(ids);
        self.lit = Lit::Nodes(ids.clone());
        self.found = Some(ids);
        self.cursor = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn pick_hint(&mut self, hint: Hint, cx: &mut Context<Self>) {
        let ids = match (hint, &self.duplicates) {
            (Hint::Duplicates, None) => {
                self.find_duplicates(cx);
                Vec::new()
            }
            (Hint::Duplicates, Some(groups)) => groups.concat(),
            _ => self.hints.iter().find(|h| h.0 == hint).map(|h| h.1.clone()).unwrap_or_default(),
        };
        self.set_found(ids);
        self.hint = Some(hint);
        cx.notify();
    }

    fn find_duplicates(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone().filter(|_| self.hashing.is_none()) else { return };
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        let task = cx.spawn(async move |this, cx| {
            let groups = cx
                .background_spawn(async move { disk_tree::duplicates(&tree, DUPLICATES_FROM, &shared.stop) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.dup_set = Arc::new(groups.iter().flatten().copied().collect());
                v.duplicates = Some(groups);
                v.hashing = None;
                if v.hint == Some(Hint::Duplicates) {
                    v.pick_hint(Hint::Duplicates, cx);
                } else if v.query.duplicates {
                    v.apply_filter(cx);
                }
                cx.notify();
            });
        });
        self.hashing = Some(Scan { progress, _task: task });
    }

    /// The rows of the list: what was found, or the cached children of `self.at`.
    fn rows(&self) -> Arc<Vec<usize>> {
        match &self.found {
            Some(f) => f.clone(),
            None => self.children_rows.clone(),
        }
    }

    // --------------------------------------------------------------- the picture

    fn draw(&mut self, window: &Window, ground: u32, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let scale = window.scale_factor();
        let area = self.area.get().size;
        let mut size = (f32::from(area.width) * scale, f32::from(area.height) * scale);
        if size.0 < 8. || size.1 < 8. {
            return;
        }
        if self.shape == Shape::Rings {
            let side = size.0.min(size.1);
            size = (side, side);
        }
        let wish = Wish {
            tree: Arc::as_ptr(&tree) as usize,
            at: self.at,
            size: (size.0 as u32, size.1 as u32),
            shape: self.shape,
            tint: self.tint,
            lit: self.lit.clone(),
            selected: if self.shape == Shape::Rings { self.selected.clone() } else { Vec::new() },
            ground,
        };
        if self.wish.as_ref() == Some(&wish) {
            return;
        }
        self.wish = Some(wish.clone());
        let strip = (sf(20.) * scale).round();
        let (tint, ground) = (wish.tint, wish.ground);
        self._draw = Some(cx.spawn_in(window, async move |this, cx| {
            let (shown, at) = (tree.clone(), wish.at);
            let (drawn, pixels, facts) = cx.background_spawn(async move { picture(&tree, &wish, strip) }).await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.facts = facts;
                let (w, h) = match &drawn {
                    Drawn::Map(_) => (size.0 as u32, size.1 as u32),
                    Drawn::Rings(r) => (r.size as u32, r.size as u32),
                };
                if let Some(img) = image::RgbaImage::from_raw(w, h, pixels) {
                    let image = Arc::new(RenderImage::new(vec![image::Frame::new(img)]));
                    let now = disk_tree::now();
                    let blocks: Arc<Vec<(u16, [f32; 4])>> = match &drawn {
                        Drawn::Map(map) => Arc::new(
                            map.blocks
                                .iter()
                                .map(|b| {
                                    let n = shown.node(b.id);
                                    let key = match tint {
                                        Tint::Kind => n.kind() as u8 as u16,
                                        Tint::Age => 0x8000 | age_of(n.newest, now) as u16,
                                    };
                                    (key, [b.x0 / scale, b.y0 / scale, b.x1 / scale, b.y1 / scale])
                                })
                                .collect::<Vec<_>>(),
                        ),
                        Drawn::Rings(_) => Arc::new(Vec::new()),
                    };
                    let picture = Picture { image, drawn, scale, at, tree: shown, ground, blocks };
                    if let Some(old) = v.picture.replace(picture) {
                        let _ = window.drop_image(old.image);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The node under a point of the window, if the picture is up to date.
    fn node_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let p = self.picture.as_ref().filter(|p| self.is_current(p))?;
        let area = self.area.get();
        let (mut x, mut y) = (f32::from(pos.x - area.origin.x) * p.scale, f32::from(pos.y - area.origin.y) * p.scale);
        match &p.drawn {
            Drawn::Map(m) => m.hit(x, y),
            Drawn::Rings(r) => {
                x -= (f32::from(area.size.width) * p.scale - r.size) / 2.;
                y -= (f32::from(area.size.height) * p.scale - r.size) / 2.;
                r.hit(x, y)
            }
        }
    }

    fn is_current(&self, p: &Picture) -> bool {
        p.at == self.at && self.tree.as_ref().is_some_and(|t| Arc::ptr_eq(t, &p.tree))
    }

    /// Category to keep crisp while the pointer is over a legend entry or a
    /// tile of the picture; the other categories are gently dimmed.
    fn hover_category(&self) -> Option<Lit> {
        if let Some(lit) = &self.hover_cat {
            return Some(lit.clone());
        }
        let tree = self.tree.as_ref()?;
        let id = self.hover?;
        let n = tree.node(id);
        Some(match self.tint {
            Tint::Kind => Lit::Kind(n.kind()),
            Tint::Age => Lit::Age(age_of(n.newest, disk_tree::now())),
        })
    }

    /// Where a node is on the map (layout pixels): its own place, or the one
    /// around everything inside it.
    fn place_of(&self, id: usize) -> Option<[f32; 4]> {
        let p = self.picture.as_ref().filter(|p| self.is_current(p))?;
        let Drawn::Map(map) = &p.drawn else { return None };
        let found = map.frames.iter().find(|f| f.id == id).map(|f| [f.x0, f.y0, f.x1, f.y1]).or_else(|| {
            let inside = |mut b: usize| loop {
                if b == id {
                    return true;
                }
                match p.tree.parent(b) {
                    // Numbers grow with depth: past it there is nothing to find.
                    Some(up) if up >= id => b = up,
                    _ => return false,
                }
            };
            map.blocks.iter().filter(|b| inside(b.id)).fold(None, |all: Option<[f32; 4]>, b| {
                let a = all.unwrap_or([b.x0, b.y0, b.x1, b.y1]);
                Some([a[0].min(b.x0), a[1].min(b.y0), a[2].max(b.x1), a[3].max(b.y1)])
            })
        })?;
        Some(found.map(|v| v / p.scale))
    }

    // ------------------------------------------------------------------ actions

    fn with_pane(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FilePane, &mut Window, &mut Context<FilePane>) + 'static,
    ) {
        // The pane calls this view back: after the current update.
        let pane = self.pane.clone();
        window.defer(cx, move |window, cx| {
            let _ = pane.update(cx, |p, cx| f(p, window, cx));
        });
    }

    fn go(&self, to: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.with_pane(window, cx, move |p, window, cx| p.navigate(to, window, cx));
    }

    /// Into a folder of the picture; a file is shown in its folder.
    fn enter(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        if tree.node(id).is_dir() {
            let dir = tree.path(id);
            if self.found.is_some() {
                self.reset_filter(window, cx);
            }
            self.go(page_of_root(&dir), window, cx);
        } else {
            self.reveal(id, window, cx);
        }
    }

    fn reveal(&self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &self.tree else { return };
        let path = tree.path(id);
        if tree.node(id).is_small() {
            self.go(path, window, cx);
        } else if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            let (dir, name) = (dir.to_path_buf(), name.to_string_lossy().into_owned());
            self.with_pane(window, cx, move |p, window, cx| p.navigate_to_item(dir, name, window, cx));
        } else {
            self.go(path, window, cx);
        }
    }

    fn reset_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.filter.clone() {
            f.update(cx, |f, cx| f.set_value("", window, cx));
        }
        self.query = Filter::default();
        self.clear_found();
        cx.notify();
    }

    fn select(&mut self, id: usize, add: bool, cx: &mut Context<Self>) {
        let small = self.tree.as_ref().is_some_and(|t| t.node(id).is_small());
        match self.selected.iter().position(|s| *s == id) {
            Some(i) if add => drop(self.selected.remove(i)),
            None if add && !small => self.selected.push(id),
            _ if add => {}
            _ => self.selected = vec![id],
        }
        let row = self.rows().iter().position(|r| *r == id);
        if let Some(row) = row {
            self.cursor = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, add: bool, cx: &mut Context<Self>) {
        let rows = self.rows();
        if rows.is_empty() {
            return;
        }
        let last = rows.len() as isize - 1;
        let to = self.cursor.map_or(if by < 0 { last } else { 0 }, |c| (c as isize + by).clamp(0, last)) as usize;
        self.cursor = Some(to);
        if add {
            if !self.selected.contains(&rows[to]) {
                self.select(rows[to], true, cx);
            }
        } else {
            self.select(rows[to], false, cx);
        }
    }

    /// The selected items without those inside other selected ones, and their
    /// size. The small files of a folder are not items.
    fn chosen(&self) -> (Vec<PathBuf>, u64) {
        let Some(tree) = &self.tree else { return Default::default() };
        let set: HashSet<usize> = self.selected.iter().copied().collect();
        let (mut paths, mut size) = (Vec::new(), 0);
        for &id in &self.selected {
            let covered = std::iter::successors(tree.parent(id), |p| tree.parent(*p)).any(|p| set.contains(&p));
            if !covered && !tree.node(id).is_small() {
                paths.push(tree.path(id));
                size += tree.node(id).size;
            }
        }
        (paths, size)
    }

    fn delete(&mut self, forever: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.dir.clone().filter(|_| !self.cleaning) else {
            return;
        };
        let (paths, size) = self.chosen();
        if paths.is_empty() {
            return;
        }
        let home = dirs::home_dir();
        if paths.iter().any(|p| p.parent().is_none() || Some(p) == home.as_ref()) {
            window.push_notification(tr("Эту папку целиком удалить нельзя"), cx);
            return;
        }
        self.cleaning = true;
        let selection = self.selected.clone();
        let tree = self.tree.clone();
        cx.spawn_in(window, async move |this, cx| {
            let plan = cx
                .background_spawn(async move {
                    let free = fs::space_of(&root).map(|s| s.0);
                    disk_cleanup::build_plan(&root, &paths, free)
                })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |v, cx| {
                    v.cleaning = false;
                    if v.dir.as_ref() == Some(&plan.root)
                        && v.selected == selection
                        && tree
                            .as_ref()
                            .zip(v.tree.as_ref())
                            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
                    {
                        v.confirm_cleanup(plan, forever, size, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn confirm_cleanup(
        &mut self,
        plan: CleanupPlan,
        forever: bool,
        size: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = plan.items.len();
        let plan = Arc::new(plan);
        if count == 0 {
            self.run_cleanup(plan, forever, size, cx);
            return;
        }
        let view = cx.entity().downgrade();
        let confirmed = plan.clone();
        let start = move |_: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |v, cx| v.run_cleanup(confirmed.clone(), forever, size, cx));
        };
        if !forever {
            pane::confirm_bulk(crate::ops::FileOp::Recycle, count, None, window, cx, start);
            return;
        }
        let body = if count == 1 {
            trf(
                "Удалить «{}» навсегда? Корзина не используется, отменить нельзя.",
                &[&fs::display_name(&plan.items[0].path)],
            )
        } else {
            let names = plan
                .items
                .iter()
                .take(4)
                .map(|i| fs::display_name(&i.path))
                .collect::<Vec<_>>();
            format!(
                "{}\n{}",
                trf(
                    "Объектов: {} в папке «{}». Корзина не используется, отменить нельзя.",
                    &[&count, &fs::display_name(&plan.root)]
                ),
                names.join(", ")
            )
        };
        // Like FilePane, never let Enter confirm an irreversible operation.
        window.open_centered(cx, move |dialog, _, _| {
            let start = start.clone();
            dialog
                .title(tr("Удалить навсегда?"))
                .child(body.clone())
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| true)
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("du-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("du-delete")
                                .danger()
                                .label(tr("Удалить навсегда"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    start(window, cx);
                                }),
                        ),
                )
        });
    }

    fn run_cleanup(&mut self, plan: Arc<CleanupPlan>, forever: bool, size: u64, cx: &mut Context<Self>) {
        if self.cleaning || self.dir.as_ref() != Some(&plan.root) {
            return;
        }
        self.cleaning = true;
        self.cleanup_report = None;
        self.undo = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (report, gone, since, size) = cx
                .background_spawn(async move {
                    let since = SystemTime::now();
                    let gone = std::cell::RefCell::new(Vec::new());
                    let report = disk_cleanup::execute_plan(&plan, forever, |batch| {
                        crate::ops::trash_paths(batch)?;
                        gone.borrow_mut().extend_from_slice(batch);
                        Ok(())
                    });
                    let dirs = plan
                        .items
                        .iter()
                        .filter_map(|i| i.path.parent().map(Path::to_owned))
                        .collect();
                    crate::ops::note_changed_dirs(dirs);
                    let gone = gone.into_inner();
                    let size = if report.skipped == 0 {
                        size
                    } else {
                        let moved: HashSet<_> = gone.iter().collect();
                        plan.items
                            .iter()
                            .filter(|i| moved.contains(&i.path))
                            .map(|i| i.expected_size)
                            .sum()
                    };
                    (report, gone, since, size)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.cleaning = false;
                if !gone.is_empty() {
                    v.offer_undo(gone, since, size, cx);
                }
                v.cleanup_report = Some(report);
                v.rescan(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn offer_undo(&mut self, gone: Vec<PathBuf>, since: SystemTime, size: u64, cx: &mut Context<Self>) {
        self.selected.clear();
        self.category_selected.clear();
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |v, cx| {
                v.undo = None;
                cx.notify();
            });
        });
        self.undo = Some((gone, since, size, timer));
        cx.notify();
    }

    fn look(&self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.hover.or(self.selected.last().copied()).unwrap_or(self.at);
        if let Some(tree) = &self.tree {
            pane::look_at(&tree.path(id), window, cx);
        }
    }

    // ------------------------------------------------------------------- render

    fn filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(f) = &self.filter {
            return f.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Фильтр: *.mp4 >1GB")));
        self._subs.push(cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.query = Filter::parse(&input.read(cx).value());
                this.apply_filter(cx);
            }
            InputEvent::PressEnter { .. } => this.focus.focus(window, cx),
            _ => {}
        }));
        self.filter = Some(input.clone());
        input
    }

    fn render_tab(&self, id: ElementId, label: &'static str, target: Tab, cx: &mut Context<Self>) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .label(label)
            .selected(self.tab == target)
            .on_click(cx.listener(move |this, _, _, cx| this.set_tab(target, cx)))
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        h_flex()
            .flex_wrap()
            .min_h(s(34.))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(self.render_tab("du-tab-overview".into(), tr("Обзор"), Tab::Overview, cx))
            .children(disk_cleanup::Category::ALL.into_iter().map(|category| {
                let target = Tab::Cleanup(category);
                self.render_tab(
                    ("du-tab-cleanup", category as usize).into(),
                    category_label(category),
                    target,
                    cx,
                )
            }))
    }

    fn render_category_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let total: u64 = self.category_items.iter().map(|entry| entry.size).sum();
        let status = if self.category_loading {
            tr("Сканирование…").to_string()
        } else {
            trf("Найдено: {}, {}", &[&self.category_items.len(), &fs::format_size(total)])
        };
        h_flex()
            .flex_wrap()
            .min_h(s(36.))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(div().flex_grow(1.).text_xs().text_color(muted).child(status))
            .child(
                Button::new("du-cat-select-all")
                    .ghost()
                    .xsmall()
                    .label(tr("Выбрать всё"))
                    .disabled(self.category_loading || self.category_items.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.select_all_category(cx))),
            )
            .child(
                Button::new("du-cat-clear")
                    .ghost()
                    .xsmall()
                    .label(tr("Снять выбор"))
                    .disabled(self.category_selected.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.clear_category_selection(cx))),
            )
            .child(
                Button::new("du-cat-trash")
                    .xsmall()
                    .danger()
                    .icon(Lucide::Trash)
                    .label(trf("В корзину ({})", &[&self.category_selected.len()]))
                    .disabled(self.category_selected.is_empty() || self.cleaning)
                    .on_click(cx.listener(|this, _, window, cx| this.clean_category(false, window, cx))),
            )
    }

    fn render_category(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, fg, hover_bg, active_bg) =
            (theme.muted_foreground, theme.foreground, theme.list_hover, theme.list_active);
        let mono = theme.mono_font_family.clone();
        let root = self.dir.clone().unwrap_or_default();
        let list = if self.category_loading {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(muted).child(tr("Сканирование…")))
                .into_any_element()
        } else if self.category_items.is_empty() {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(muted).child(tr("Ничего не найдено")))
                .into_any_element()
        } else {
            v_flex()
                .id("du-category-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_1()
                .py_1()
                .children(self.category_items.iter().enumerate().map(|(i, item)| {
                    let checked = self.category_selected.contains(&item.path);
                    let is_dir = item.is_dir;
                    let size = item.size;
                    let toggle_path = item.path.clone();
                    let shown = item
                        .path
                        .strip_prefix(&root)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| item.path.display().to_string());
                    h_flex()
                        .id(("du-cat-row", i))
                        .w_full()
                        .h(s(30.))
                        .px_1()
                        .gap_2()
                        .items_center()
                        .rounded_sm()
                        .when(checked, |d| d.bg(active_bg))
                        .when(!checked, |d| d.hover(|d| d.bg(hover_bg)))
                        .child(
                            Checkbox::new(("du-cat-chk", i))
                                .checked(checked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_category_item(toggle_path.clone(), cx);
                                })),
                        )
                        .child(
                            Icon::new(if is_dir { Lucide::Folder } else { Lucide::File })
                                .size(s(14.))
                                .text_color(muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(fg)
                                .child(shown),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(fs::format_size(size)),
                        )
                }))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(list)
            .child(self.render_category_foot(cx))
            .into_any_element()
    }

    fn render_category_foot(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let foot = h_flex()
            .h(s(32.))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(border)
            .bg(theme.secondary.opacity(0.45))
            .text_xs();
        let text = |t: String| div().flex_1().min_w_0().truncate().child(t);
        if let Some((gone, _, size, _)) = &self.undo {
            let offer = h_flex().size_full().gap_2().items_center();
            let offer = offer
                .child(text(trf("В корзину перемещено: {}, {}", &[&gone.len(), &fs::format_size(*size)])))
                .child(
                    Button::new("du-undo").small().icon(Lucide::Undo2).label(tr("Отменить")).on_click(cx.listener(
                        |this, _, window, cx| {
                            let Some((gone, since, ..)) = this.undo.take() else { return };
                            this.cleanup_report = None;
                            let back = crate::trash::undelete(gone, since);
                            cx.spawn_in(window, async move |_, cx| {
                                if let Ok(Err(e)) = back.await {
                                    let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
                                }
                            })
                            .detach();
                            cx.notify();
                        },
                    )),
                );
            return foot.child(crate::motion::fade("du-undo-in", offer)).into_any_element();
        }
        if self.category_selected.is_empty() {
            return div().into_any_element();
        }
        let size = self.category_selected_size();
        foot.child(text(trf("Выбрано: {}, {}", &[&self.category_selected.len(), &fs::format_size(size)])))
            .child(
                Button::new("du-cat-foot-trash")
                    .small()
                    .icon(Lucide::Trash)
                    .label(tr("В корзину"))
                    .disabled(self.cleaning)
                    .on_click(cx.listener(|this, _, window, cx| this.clean_category(false, window, cx))),
            )
            .into_any_element()
    }

    fn render_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.retired_pictures.drain(..) {
            let _ = window.drop_image(image);
        }
        let input = self.filter_input(window, cx);
        let border = cx.theme().border;
        let ready = self.tree.is_some();
        let choice = |id: &'static str, icon: Lucide, tip: &'static str, on: bool| {
            Button::new(id).ghost().small().icon(icon).named_tooltip(tip).selected(on).disabled(!ready)
        };
        h_flex()
            .h(s(36.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(choice("du-map", Lucide::LayoutDashboard, tr("Карта"), self.shape == Shape::Map).on_click(
                cx.listener(|this, _, _, cx| {
                    this.set_look(Shape::Map, this.tint, cx);
                }),
            ))
            .child(choice("du-rings", Lucide::ChartPie, tr("Кольца"), self.shape == Shape::Rings).on_click(
                cx.listener(|this, _, _, cx| {
                    this.set_look(Shape::Rings, this.tint, cx);
                }),
            ))
            .child(div().w(px(1.)).h(s(16.)).mx_1().bg(border))
            .child(choice("du-kind", Lucide::Shapes, tr("Цвет по содержимому"), self.tint == Tint::Kind).on_click(
                cx.listener(|this, _, _, cx| this.set_look(this.shape, Tint::Kind, cx)),
            ))
            .child(choice("du-age", Lucide::CalendarClock, tr("Цвет по возрасту"), self.tint == Tint::Age).on_click(
                cx.listener(|this, _, _, cx| this.set_look(this.shape, Tint::Age, cx)),
            ))
            .child(div().flex_1())
            .when(self.hashing.is_some(), |d| {
                d.child(div().min_w_0().truncate().text_xs().text_color(cx.theme().muted_foreground).child(tr("Сравниваю файлы…")))
            })
            .child(
                div()
                    .id("du-filter-help")
                    .w(s(290.))
                    .min_w_0()
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr("Фильтр: *.mp4 >1GB >2y :duplicates")).build(window, cx)
                    })
                    .child(Input::new(&input).small().cleanable(true).disabled(!ready)),
            )
    }

    /// The choice is remembered for the next analysis.
    fn set_look(&mut self, shape: Shape, tint: Tint, cx: &mut Context<Self>) {
        (self.shape, self.tint) = (shape, tint);
        self.hover_cat = None;
        let mut general = crate::settings::General::get(cx);
        general.ui.disk_rings = shape == Shape::Rings;
        general.ui.disk_by_age = tint == Tint::Age;
        crate::settings::set_general(general, cx);
        if matches!(self.lit, Lit::Kind(_) | Lit::Age(_)) {
            self.lit = self.found.clone().map_or(Lit::All, Lit::Nodes);
        }
        cx.notify();
    }

    fn render_picture(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (primary, fg, frame_bg) = (theme.primary, theme.foreground, theme.sidebar);
        let muted = theme.muted_foreground;
        let (area, view) = (self.area.clone(), cx.entity().downgrade());
        let mut boxed = div()
            .id("du-picture")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        if area.replace(bounds).size != bounds.size {
                            let view = view;
                            window.defer(cx, move |_, cx| drop(view.update(cx, |_, cx| cx.notify())));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let over = this.node_at(ev.position);
                if over != this.hover {
                    this.hover = over;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if !over && this.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    match this.node_at(ev.position) {
                        Some(id) if ev.click_count >= 2 => {
                            // Not all the way down at once: into the folder of
                            // this one that holds the place.
                            let Some(tree) = this.tree.clone() else { return };
                            let into = std::iter::successors(Some(id), |i| tree.parent(*i))
                                .take_while(|i| *i != this.at)
                                .last()
                                .unwrap_or(id);
                            this.enter(into, window, cx);
                        }
                        Some(id) => this.select(id, ev.modifiers.secondary(cx), cx),
                        // The middle of the rings leads up.
                        None if this.shape == Shape::Rings && ev.click_count >= 2 => {
                            this.with_pane(window, cx, |p, window, cx| p.go_up(window, cx));
                        }
                        None => {
                            this.selected.clear();
                            cx.notify();
                        }
                    }
                }),
            );
        let Some(p) = &self.picture else { return boxed };
        let (tree, scale) = (&p.tree, p.scale);
        let shown = p.image.size(0);
        let (w, h) = (shown.width.0 as f32 / scale, shown.height.0 as f32 / scale);
        let hover_cat = self.hover_category();
        let layer = |x: f32, y: f32, w: f32, h: f32| div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h));
        match &p.drawn {
            Drawn::Map(map) => {
                boxed = boxed.child(img(p.image.clone()).absolute().top_0().left_0().w(px(w)).h(px(h)));
                if let Some(hover_key) = hover_cat.as_ref().and_then(lit_key) {
                    let blocks = p.blocks.clone();
                    let ground = Hsla::from(rgb(p.ground));
                    boxed = boxed.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let dim = ground.opacity(0.62);
                                let (left, top) = (bounds.left(), bounds.top());
                                for &(key, [x0, y0, x1, y1]) in blocks.iter() {
                                    if key == hover_key {
                                        continue;
                                    }
                                    let rect = Bounds::new(
                                        point(left + px(x0), top + px(y0)),
                                        size(px(x1 - x0), px(y1 - y0)),
                                    );
                                    window.paint_quad(fill(rect, dim));
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                // Names of folders, then of the files that have the room.
                for f in map.frames.iter().filter(|f| f.x1 - f.x0 > sf(56.) * scale).take(250) {
                    let n = tree.node(f.id);
                    let wide = (f.x1 - f.x0) / scale;
                    boxed = boxed.child(
                        layer(f.x0 / scale, f.y0 / scale, wide, f.strip / scale)
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1()
                            .bg(frame_bg)
                            .text_xs()
                            .text_color(fg)
                            .child(div().min_w_0().truncate().child(tree.name(f.id).to_string()))
                            .when(wide > sf(130.), |d| {
                                d.child(div().flex_shrink_0().text_color(muted).child(fs::format_size(n.size)))
                            }),
                    );
                }
                let now = disk_tree::now();
                let roomy = |b: &&treemap::Block| b.x1 - b.x0 > sf(84.) * scale && b.y1 - b.y0 > sf(30.) * scale;
                for b in map.blocks.iter().filter(roomy).take(160) {
                    let n = tree.node(b.id);
                    let name = if n.is_small() { trf("Мелкие файлы: {}", &[&n.files]) } else { tree.name(b.id).to_string() };
                    let block_rgb = match self.tint {
                        Tint::Kind => kind_look(n.kind()).1,
                        Tint::Age => AGES[age_of(n.newest, now)].2,
                    };
                    let label_fg = if crate::design::tokens::relative_luminance(block_rgb) > 0.30 {
                        Hsla::from(rgb(0x141211))
                    } else {
                        white().opacity(0.95)
                    };
                    let block_lit = match self.tint {
                        Tint::Kind => Lit::Kind(n.kind()),
                        Tint::Age => Lit::Age(age_of(n.newest, now)),
                    };
                    let dimmed = hover_cat.as_ref().is_some_and(|hover| hover != &block_lit);
                    boxed = boxed.child(
                        layer(b.x0 / scale, b.y0 / scale, (b.x1 - b.x0) / scale, sf(20.))
                            .when(dimmed, |d| d.opacity(0.30))
                            .px_1()
                            .pt_0p5()
                            .text_xs()
                            .text_color(label_fg)
                            .truncate()
                            .child(name),
                    );
                }
                let outline = |id: usize, color: Hsla, wide: f32| {
                    let [x0, y0, x1, y1] = self.place_of(id)?;
                    Some(layer(x0, y0, x1 - x0, y1 - y0).border(px(wide)).border_color(color))
                };
                boxed
                    .children(self.hover.and_then(|id| outline(id, white().opacity(0.7), 1.)))
                    .children(self.selected.iter().take(300).filter_map(|id| outline(*id, primary, 2.)))
            }
            Drawn::Rings(r) => {
                let area = self.area.get().size;
                let (x, y) = ((f32::from(area.width) - w) / 2., (f32::from(area.height) - h) / 2.);
                let hole = r.hole() / scale;
                let n = tree.node(p.at);
                boxed.child(img(p.image.clone()).absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))).child(
                    layer(x + w / 2. - hole, y + h / 2. - hole, hole * 2., hole * 2.)
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .px_2()
                        .child(div().max_w_full().truncate().text_sm().child(tree.name(p.at).to_string()))
                        .child(div().text_xs().text_color(muted).child(fs::format_size(n.size))),
                )
            }
        }
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(tree) = self.tree.clone() else { return Vec::new() };
        let theme = cx.theme();
        let (muted, hover_bg, active_bg, track) = (theme.muted_foreground, theme.list_hover, theme.list_active, theme.border);
        let mono = theme.mono_font_family.clone();
        let (rows, now) = (self.rows(), disk_tree::now());
        let whole = match &self.found {
            Some(_) => rows.first().map_or(1, |r| tree.node(*r).size),
            None => tree.node(self.at).size,
        }
        .max(1);
        let mut out = Vec::new();
        for i in range {
            let Some(&id) = rows.get(i) else { continue };
            let n = *tree.node(id);
            let color = match self.tint {
                Tint::Kind => kind_look(n.kind()).1,
                Tint::Age => AGES[age_of(n.newest, now)].2,
            };
            let share = (n.size as f32 / whole as f32).clamp(0., 1.);
            let name = if n.is_small() { trf("Мелкие файлы: {}", &[&n.files]) } else { tree.name(id).to_string() };
            let on = self.selected.contains(&id);
            let place = self.found.as_ref().map(|_| {
                let path = tree.path(id);
                let dir = path.parent().unwrap_or(&path);
                dir.strip_prefix(&tree.root).unwrap_or(dir).display().to_string()
            });
            out.push(
                v_flex()
                    .id(("du-row", id))
                    .w_full()
                    .h(s(36.))
                    .px_2()
                    .justify_center()
                    .gap_1()
                    .when(on, |d| d.bg(active_bg))
                    .when(!on, |d| d.hover(|d| d.bg(hover_bg)))
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        let next = if *over { Some(id) } else { this.hover.filter(|h| *h != id) };
                        if next != this.hover {
                            this.hover = next;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        if ev.click_count() >= 2 {
                            this.enter(id, window, cx);
                        } else {
                            this.select(id, ev.modifiers().secondary(cx), cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_sm()
                            .child(div().size(s(8.)).flex_shrink_0().rounded_full().bg(rgb(color)))
                            .child(
                                Icon::new(if n.is_dir() { Lucide::Folder } else { Lucide::File })
                                    .size(s(14.))
                                    .text_color(muted),
                            )
                            .child(div().min_w_0().truncate().child(name))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .children(place.filter(|p| !p.is_empty())),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(muted)
                                    .child(fs::format_size(n.size)),
                            ),
                    )
                    .child(
                        div()
                            .h(s(4.))
                            .w_full()
                            .rounded_sm()
                            .bg(track)
                            .child(div().h_full().rounded_sm().w(relative(share.max(0.004))).bg(rgb(color))),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    fn render_legend(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover_bg, active_bg) = (theme.muted_foreground, theme.list_hover, theme.list_active);
        let mono = theme.mono_font_family.clone();
        let items: Vec<(&'static str, u32, u64, Lit)> = match self.tint {
            Tint::Kind => self.facts.kinds.iter().map(|(k, n)| (kind_look(*k).0, kind_look(*k).1, *n, Lit::Kind(*k))).collect(),
            Tint::Age => {
                AGES.iter().zip(self.facts.ages).enumerate().map(|(i, (a, n))| (a.1, a.2, n, Lit::Age(i))).collect()
            }
        };
        let hovered = self.hover_category();
        h_flex().flex_wrap().children(items.into_iter().filter(|i| i.2 > 0).enumerate().map(|(i, (name, color, size, lit))| {
            let on = self.lit == lit;
            let hover_here = hovered.as_ref().is_some_and(|hover| hover == &lit);
            let dimmed = hovered.as_ref().is_some_and(|hover| hover != &lit);
            let hover_lit = lit.clone();
            let click_lit = lit;
            h_flex()
                .id(("du-legend", i))
                .flex_grow(1.)
                .flex_basis(s(150.))
                .min_w_0()
                .h(s(24.))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .when(on, |d| d.bg(active_bg))
                .when(!on && hover_here, |d| d.bg(hover_bg))
                .when(!on, |d| d.hover(|d| d.bg(hover_bg)))
                .when(dimmed, |d| d.opacity(0.35))
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    let next = if *over {
                        Some(hover_lit.clone())
                    } else if this.hover_cat.as_ref() == Some(&hover_lit) {
                        None
                    } else {
                        this.hover_cat.clone()
                    };
                    if next != this.hover_cat {
                        this.hover_cat = next;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.lit = if this.lit == click_lit {
                        this.found.clone().map_or(Lit::All, Lit::Nodes)
                    } else {
                        click_lit.clone()
                    };
                    cx.notify();
                }))
                .child(div().size(s(8.)).flex_shrink_0().rounded_sm().bg(rgb(color)))
                .child(div().flex_1().min_w_0().truncate().child(tr(name)))
                .child(div().font_family(mono.clone()).text_color(muted).child(fs::format_size(size)))
        }))
    }

    fn render_hints(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover_bg, active_bg) = (theme.muted_foreground, theme.list_hover, theme.list_active);
        // What could be freed: one copy of every file stays.
        let spare = self.duplicates.as_ref().zip(self.tree.as_ref()).map(|(groups, tree)| {
            groups.iter().map(|g| tree.node(g[0]).size * (g.len() as u64 - 1)).sum::<u64>()
        });
        let same = match spare {
            Some(n) => fs::format_size(n),
            None if self.hashing.is_some() => "…".to_string(),
            None => tr("найти").to_string(),
        };
        let rows = self.hints.iter().map(|h| (h.0, fs::format_size(h.2))).chain([(Hint::Duplicates, same)]);
        v_flex().children(rows.enumerate().map(|(i, (hint, size))| {
            let on = self.hint == Some(hint);
            h_flex()
                .id(("du-hint", i))
                .h(s(24.))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .when(on, |d| d.bg(active_bg))
                .when(!on, |d| d.hover(|d| d.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.hint == Some(hint) {
                        this.reset_filter(window, cx);
                    } else {
                        this.pick_hint(hint, cx);
                    }
                }))
                .child(div().flex_1().min_w_0().truncate().child(tr(hint_look(hint))))
                .child(div().text_color(muted).child(size))
        }))
    }

    fn render_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let head = |text: String| div().px_2().pt_2().pb_1().text_xs().text_color(muted).truncate().child(text);
        let rows = self.rows();
        let title = match (&self.found, &self.tree) {
            (Some(f), Some(t)) => {
                let size = f.iter().map(|id| t.node(*id).size).sum::<u64>();
                trf("Найдено: {}, {}", &[&f.len(), &fs::format_size(size)])
            }
            (_, Some(t)) => {
                let n = t.node(self.at);
                trf("{} в файлах: {}", &[&fs::format_size(n.size), &n.files])
            }
            _ => String::new(),
        };
        v_flex()
            .w(relative(0.46))
            .max_w(s(310.))
            .min_w_0()
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(border)
            .child(
                h_flex().items_center().child(div().flex_1().min_w_0().child(head(title))).when(self.found.is_some(), |d| {
                    d.child(
                        Button::new("du-clear").ghost().xsmall().icon(Lucide::X).tooltip(tr("Показать всё")).on_click(
                            cx.listener(|this, _, window, cx| this.reset_filter(window, cx)),
                        ),
                    )
                    .pr_1()
                }),
            )
            .child(
                div().relative().flex_1().min_h_0().child(self.smooth.layer(&self.scroll.0.borrow().base_handle)).child(
                    uniform_list("du-rows", rows.len(), cx.processor(Self::render_rows))
                        .track_scroll(&self.scroll)
                        .size_full(),
                ),
            )
            // Preserve a scrollable file list even when the legend has many entries.
            .child(
                div()
                    .id("du-details")
                    .max_h(relative(0.48))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(border)
                    .pb_1()
                    .child(
                        h_flex()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(head(
                                if self.tint == Tint::Kind { tr("Содержимое") } else { tr("Последнее изменение") }
                                    .to_string(),
                            )))
                            .child(
                                Button::new("du-legend-toggle")
                                    .ghost()
                                    .xsmall()
                                    .icon(if self.legend_open { Lucide::ChevronDown } else { Lucide::ChevronRight })
                                    .named_tooltip(if self.legend_open { tr("Свернуть") } else { tr("Развернуть") })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.legend_open = !this.legend_open;
                                        if !this.legend_open {
                                            this.hover_cat = None;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .pr_1(),
                    )
                    .when(self.legend_open, |d| d.child(self.render_legend(cx)))
                    .child(div().mt_1().border_t_1().border_color(border))
                    .child(head(tr("Что можно удалить").to_string()))
                    .child(self.render_hints(cx)),
            )
    }

    /// Passive summary text for the Workspace status bar so `disk:///` does not
    /// render a duplicate status bar underneath `render_foot`.
    pub fn status_text(&self) -> String {
        let about = |id: usize| {
            let tree = self.tree.as_ref()?;
            let n = tree.node(id);
            let changed = (n.newest > 0)
                .then(|| fs::format_time(Some(std::time::UNIX_EPOCH + Duration::from_secs(n.newest as u64))));
            let files = (n.is_dir() || n.is_small()).then(|| trf("файлов: {}", &[&n.files]));
            let denied = (n.flags & disk_tree::DENIED != 0).then(|| tr("нет доступа").to_string());
            let whole = tree.node(self.at).size;
            let share = (id != self.at && whole > 0)
                .then(|| trf("{}% от «{}»", &[&format!("{:.1}", n.size as f64 * 100. / whole as f64), &tree.name(self.at)]));
            let parts = [Some(tree.path(id).display().to_string()), Some(fs::format_size(n.size)), share, files, changed, denied];
            Some(parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  "))
        };
        let (paths, size) = self.chosen();
        let over = self.hover.filter(|h| !self.selected.contains(h)).and_then(about);
        if paths.is_empty() {
            over.or_else(|| self.selected.first().and_then(|id| about(*id)))
                .or_else(|| about(self.at))
                .unwrap_or_default()
        } else {
            over.unwrap_or_else(|| match paths.len() {
                1 => about(*self.selected.last().unwrap_or(&self.at)).unwrap_or_default(),
                n => trf("Выбрано: {}, {}", &[&n, &fs::format_size(size)]),
            })
        }
    }

    /// Contextual action strip under the picture: hidden in idle/hover state
    /// (passive status lives in the Workspace status bar), shown only for Undo
    /// or active selection actions.
    fn render_cleanup(&self, report: &disk_cleanup::CleanupOutcome, cx: &mut Context<Self>) -> impl IntoElement {
        let mut details = vec![
            trf("Освобождено: {}", &[&fs::format_size(report.freed_bytes)]),
            trf("Удалено: {}", &[&report.deleted]),
        ];
        if report.skipped > 0 {
            details.push(trf("Пропущено: {}", &[&report.skipped]));
        }
        if let Some((before, after)) = report.free_before.zip(report.free_after) {
            details.push(trf(
                "Свободно: {} → {}",
                &[&fs::format_size(before), &fs::format_size(after)],
            ));
        }
        h_flex()
            .flex_shrink_0()
            .items_center()
            .px_3()
            .py_2()
            .gap_2()
            .bg(cx.theme().secondary.opacity(0.6))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().child(tr("Очистка завершена")))
                    .child(div().text_xs().child(details.join("  ·  ")))
                    .when_some(report.errors.first(), |d, error| {
                        d.child(div().text_xs().truncate().child(crate::i18n::say(error)))
                    }),
            )
            .child(
                Button::new("du-dismiss")
                    .small()
                    .ghost()
                    .label("×")
                    .named_tooltip(tr("Закрыть"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cleanup_report = None;
                        cx.notify();
                    })),
            )
    }

    fn render_foot(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let foot = h_flex()
            .flex_wrap()
            .min_h(s(32.))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(border)
            .bg(theme.secondary.opacity(0.45))
            .text_xs();
        let text = |t: String| div().flex_1().min_w_0().truncate().child(t);
        if let Some((gone, _, size, _)) = &self.undo {
            let offer = h_flex().size_full().gap_2().items_center();
            let offer = offer.child(text(trf("В корзину перемещено: {}, {}", &[&gone.len(), &fs::format_size(*size)]))).child(
                Button::new("du-undo").small().icon(Lucide::Undo2).label(tr("Отменить")).on_click(cx.listener(
                    |this, _, window, cx| {
                        let Some((gone, since, ..)) = this.undo.take() else { return };
                        this.cleanup_report = None;
                        let back = crate::trash::undelete(gone, since);
                        cx.spawn_in(window, async move |_, cx| {
                            if let Ok(Err(e)) = back.await {
                                let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
                            }
                        })
                        .detach();
                        cx.notify();
                    },
                )),
            );
            return foot.child(crate::motion::fade("du-undo-in", offer)).into_any_element();
        }
        let (paths, _) = self.chosen();
        if paths.is_empty() {
            return div().into_any_element();
        }
        let line = self.status_text();
        foot.child(text(line))
            .when(self.selected.len() == 1, |d| {
                d.child(Button::new("du-show").small().ghost().label(tr("Показать в папке")).on_click(cx.listener(
                    |this, _, window, cx| {
                        if let Some(id) = this.selected.first() {
                            this.reveal(*id, window, cx);
                        }
                    },
                )))
            })
            .child(
                Button::new("du-trash")
                    .small()
                    .icon(Lucide::Trash)
                    .label(tr("В корзину"))
                    .on_click(cx.listener(|this, _, window, cx| this.delete(false, window, cx))),
            )
            .into_any_element()
    }

    /// The first page: drives, WSL and disk images of virtual machines.
    fn render_places(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, muted, hover_bg, track, bar) =
            (theme.border, theme.muted_foreground, theme.list_hover, theme.border, theme.primary);
        let row = |id: ElementId, icon: Lucide, name: String, note: String| {
            h_flex()
                .id(id)
                .w_full()
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .hover(|d| d.bg(hover_bg))
                .child(Icon::new(icon).size(s(18.)).text_color(muted))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().text_sm().text_color(muted).child(note))
        };
        let drives = self.drives.iter().filter(|d| d.mounted).enumerate().map(|(i, d)| {
            let note = d.space.map_or(String::new(), |(free, total)| {
                trf("занято {} из {}", &[&fs::format_size(total.saturating_sub(free)), &fs::format_size(total)])
            });
            let used = d.space.filter(|s| s.1 > 0).map(|(free, total)| 1. - free as f32 / total as f32);
            let to = page_of_root(&d.path);
            row(("du-drive", i).into(), Lucide::HardDrive, d.title(), note)
                .when_some(used, |r, used| {
                    r.child(
                        div()
                            .w(s(180.))
                            .h(s(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(track)
                            .child(div().h_full().rounded_full().w(relative(used.clamp(0., 1.))).bg(bar)),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| this.go(to.clone(), window, cx)))
        });
        let spots = self.spots.iter().enumerate().map(|(i, spot)| {
            let (icon, note) = match spot.image {
                Some(size) => (Lucide::Disc3, fs::format_size(size)),
                None => (Lucide::Terminal, String::new()),
            };
            let (path, image) = (spot.path.clone(), spot.image.is_some());
            row(("du-spot", i).into(), icon, spot.name.clone(), note).on_click(cx.listener(move |this, _, window, cx| {
                let Some((dir, name)) = path.parent().zip(path.file_name()).filter(|_| image) else {
                    return this.go(page_of_root(&path), window, cx);
                };
                let (dir, name) = (dir.to_path_buf(), name.to_string_lossy().into_owned());
                this.with_pane(window, cx, move |p, window, cx| p.navigate_to_item(dir, name, window, cx));
            }))
        });
        let has_spots = !self.spots.is_empty();
        div()
            .id("du-places")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(s(760.))
                    .mx_auto()
                    .p_4()
                    .gap_1()
                    .child(div().px_3().pb_2().text_lg().child(tr("Что занимает место")))
                    .children(drives)
                    .when(has_spots, |d| {
                        d.child(
                            div()
                                .mt_3()
                                .pt_3()
                                .px_3()
                                .pb_1()
                                .border_t_1()
                                .border_color(border)
                                .text_sm()
                                .text_color(muted)
                                .child(tr("WSL и диски виртуальных машин")),
                        )
                        .children(spots)
                    }),
            )
            .into_any_element()
    }

    fn render_waiting(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let body = v_flex().size_full().items_center().justify_center().gap_2();
        if self.failed {
            return body.text_color(muted).child(tr("Папку не удалось прочитать")).into_any_element();
        }
        let (files, bytes) = self.scan.as_ref().map_or((0, 0), |s| {
            (s.progress.files.load(Ordering::Relaxed), s.progress.bytes.load(Ordering::Relaxed))
        });
        body.child(div().text_lg().child(fs::format_size(bytes)))
            .child(div().text_sm().text_color(muted).child(trf("Просмотрено файлов: {}", &[&files])))
            .into_any_element()
    }
}

/// Everything slow about a picture.
fn picture(tree: &Tree, wish: &Wish, strip: f32) -> (Drawn, Vec<u8>, Facts) {
    let now = disk_tree::now();
    // The folder on screen and what is inside, by number: parents come first.
    let mut inside = vec![false; tree.len()];
    let mut kinds = [0u64; Kind::ALL.len()];
    let mut facts = Facts::default();
    inside[wish.at] = true;
    for id in wish.at + 1..tree.len() {
        if !tree.parent(id).is_some_and(|p| inside[p]) {
            continue;
        }
        inside[id] = true;
        let n = tree.node(id);
        if !n.is_dir() {
            kinds[n.kind() as usize] += n.size;
            facts.ages[age_of(n.newest, now)] += n.size;
        }
    }
    facts.kinds = Kind::ALL.into_iter().zip(kinds).filter(|k| k.1 > 0).collect();
    facts.kinds.sort_by_key(|k| std::cmp::Reverse(k.1));

    let mut lit = vec![matches!(wish.lit, Lit::All); tree.len()];
    match &wish.lit {
        Lit::All => {}
        Lit::Nodes(ids) => {
            ids.iter().for_each(|id| lit[*id] = true);
            for id in 1..lit.len() {
                lit[id] |= tree.parent(id).is_some_and(|p| lit[p]);
            }
            for id in (1..lit.len()).rev() {
                if let Some(p) = tree.parent(id).filter(|_| lit[id]) {
                    lit[p] = true;
                }
            }
        }
        Lit::Kind(_) | Lit::Age(_) => {
            for id in (0..lit.len()).rev() {
                let n = tree.node(id);
                lit[id] |= !n.is_dir()
                    && match wish.lit {
                        Lit::Kind(k) => n.kind() == k,
                        Lit::Age(a) => age_of(n.newest, now) == a,
                        _ => false,
                    };
                if let Some(p) = tree.parent(id).filter(|_| lit[id]) {
                    lit[p] = true;
                }
            }
        }
    }
    let paint = |id: usize| {
        let n = tree.node(id);
        let color = match wish.tint {
            _ if wish.selected.contains(&id) => 0xFFFFFF,
            Tint::Kind => kind_look(n.kind()).1,
            Tint::Age => AGES[age_of(n.newest, now)].2,
        };
        (color, !lit[id])
    };
    struct Sizes<'a>(&'a Tree);
    impl treemap::Source for Sizes<'_> {
        fn size(&self, id: usize) -> u64 {
            self.0.node(id).size
        }
        fn children(&self, id: usize) -> std::ops::Range<usize> {
            self.0.children(id)
        }
    }
    let (w, h) = wish.size;
    match wish.shape {
        Shape::Map => {
            let map = treemap::layout(&Sizes(tree), wish.at, w as f32, h as f32, strip);
            let px = treemap::paint_map(&map, w, h, wish.ground, &paint);
            (Drawn::Map(map), px, facts)
        }
        Shape::Rings => {
            let rings = treemap::rings(&Sizes(tree), wish.at, w as f32, RING_LEVELS);
            let px = treemap::paint_rings(&rings, wish.ground, &paint);
            (Drawn::Rings(rings), px, facts)
        }
    }
}

/// WSL distributions and the disk images of virtual machines (Windows).
fn spots() -> Vec<Spot> {
    let mut out: Vec<Spot> = crate::wsl::distros()
        .into_iter()
        .map(|name| Spot { path: crate::wsl::root_of(&name), name: format!("WSL: {name}"), image: None })
        .collect();
    if cfg!(windows)
        && let Some(local) = dirs::data_local_dir()
    {
        let mut places = vec![local.join("Docker").join("wsl")];
        for base in [local.join("Packages"), local.join("wsl")] {
            places.extend(std::fs::read_dir(base).into_iter().flatten().flatten().map(|e| e.path()));
        }
        let mut images = Vec::new();
        for p in places {
            for dir in [p.join("LocalState"), p.join("disk"), p.join("main"), p.join("data"), p] {
                for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = e.path();
                    if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("vhdx"))
                        && let Ok(m) = e.metadata()
                    {
                        images.push(Spot { name: path.display().to_string(), path, image: Some(m.len()) });
                    }
                }
            }
        }
        images.sort_by_key(|i| std::cmp::Reverse(i.image));
        out.extend(images);
    }
    out
}

impl Render for DiskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = crate::glass::canvas(cx);
        let c = Rgba::from(bg);
        let part = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
        self.draw(window, part(c.r) << 16 | part(c.g) << 8 | part(c.b), cx);
        let cleanup_tab = matches!(self.tab, Tab::Cleanup(_));
        let body = if self.dir.is_none() {
            self.render_places(cx)
        } else if cleanup_tab {
            self.render_category(cx)
        } else if self.tree.is_none() {
            self.render_waiting(cx)
        } else {
            h_flex()
                .size_full()
                .child(
                    v_flex().flex_1().min_w_0().h_full().child(self.render_picture(cx)).child(self.render_foot(cx)),
                )
                .child(self.render_panel(cx))
                .into_any_element()
        };
        let tabs = self.dir.is_some().then(|| self.render_tabs(cx).into_any_element());
        let bar = if self.dir.is_none() {
            None
        } else if cleanup_tab {
            Some(self.render_category_toolbar(cx).into_any_element())
        } else {
            Some(self.render_bar(window, cx).into_any_element())
        };
        v_flex()
            .id("disk-view")
            .size_full()
            .overflow_hidden()
            .bg(bg)
            .track_focus(&self.focus)
            .key_context(pane::CONTEXT)
            .on_action(cx.listener(|this, _: &pane::Open, window, cx| {
                if matches!(this.tab, Tab::Overview)
                    && let Some(id) = this.selected.last().copied()
                {
                    this.enter(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::GoUp, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_up(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoBack, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_back(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::GoForward, window, cx| {
                this.with_pane(window, cx, |p, window, cx| p.go_forward(window, cx));
            }))
            .on_action(cx.listener(|this, _: &pane::Refresh, _, cx| this.rescan(cx)))
            .on_action(cx.listener(|this, _: &crate::workspace::CopyOrRefresh, _, cx| this.rescan(cx)))
            .on_action(cx.listener(|this, _: &pane::DeleteToTrash, window, cx| this.delete_action(false, window, cx)))
            .on_action(cx.listener(|this, _: &pane::DeletePermanently, window, cx| {
                this.delete_action(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &pane::QuickLook, window, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.look(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::SelectPrev, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(-1, false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::SelectNext, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(1, false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::ExtendPrev, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(-1, true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::ExtendNext, _, cx| {
                if matches!(this.tab, Tab::Overview) {
                    this.step(1, true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &pane::ClearSelection, window, cx| {
                if matches!(this.tab, Tab::Cleanup(_)) {
                    this.clear_category_selection(cx);
                    return;
                }
                if this.selected.is_empty() {
                    this.reset_filter(window, cx);
                }
                this.selected.clear();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &pane::CopyPath, window, cx| {
                let paths = match this.tab {
                    Tab::Overview => this.chosen().0,
                    Tab::Cleanup(_) => {
                        let mut paths: Vec<PathBuf> = this.category_selected.iter().cloned().collect();
                        paths.sort();
                        paths
                    }
                };
                if !paths.is_empty() {
                    this.with_pane(window, cx, move |p, window, cx| p.copy_paths(paths, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &crate::workspace::FocusFilter, window, cx| {
                if let Some(f) = &this.filter {
                    f.read(cx).focus_handle(cx).focus(window, cx);
                }
            }))
            .children(tabs)
            .children(bar)
            .children(self.cleanup_report.as_ref().map(|report| self.render_cleanup(report, cx)))
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::{is_page, page, page_of_root, prepare_tree, target, up};
    use core::prelude::v1::test;
    use std::path::{Path, PathBuf};

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn pages_and_folders() {
        let dir = if cfg!(windows) { r"C:\Users\me" } else { "/home/me" };
        let p = page(Path::new(dir));
        assert!(is_page(&p) && is_page(Path::new("disk:///")) && !is_page(Path::new(dir)));
        assert_eq!(target(&p), Some(PathBuf::from(dir)));
        assert_eq!(target(Path::new("disk:///")), None);
        // Up to the root of the drive, then to all drives.
        let mut at = p;
        for _ in 0..2 {
            at = up(&at).unwrap();
        }
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        assert_eq!(target(&at), Some(PathBuf::from(root)));
        assert_eq!(at, page_of_root(Path::new(root)));
        assert_eq!(target(&up(&at).unwrap()), None);
        assert_eq!(up(Path::new("disk:///")), None);
    }

    #[test]
    fn prepared_tree_remaps_selection_and_collects_children() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/file.bin"), vec![0u8; 300 * 1024]).unwrap();
        let tree = crate::disk_tree::scan(
            dir.path(),
            None,
            &[],
            &crate::disk_tree::Progress::default(),
        )
        .unwrap();
        let sub = tree.nearest(&dir.path().join("sub"));
        let prepared = prepare_tree(&tree, None, Some(&dir.path().join("sub")), &[sub]);
        assert_eq!(prepared.at, sub);
        assert_eq!(prepared.selected, vec![sub]);
        assert_eq!(*prepared.children, tree.children(sub).collect::<Vec<_>>());
        // Remapping from an identical old tree keeps the selection.
        let remapped = prepare_tree(&tree, Some(&tree), Some(dir.path()), &[sub]);
        assert_eq!(remapped.at, 0);
        assert_eq!(remapped.selected, vec![sub]);
    }
}
