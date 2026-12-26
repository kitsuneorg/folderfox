//! One folder view: a virtualized details list with multi-selection,
//! navigation history, folder watcher and the file actions bound to it.

use crate::ui::{ButtonA11y as _, CenteredDialog as _};
use crate::i18n::{tr, trf};
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dragout;
use crate::everything;
use crate::fs::{self, Entry};
use crate::icons;
use gpui_kit::assets::IconName as Lucide;
use crate::ops::{self, FileOp};
use crate::shellmenu;
use crate::{apps, menu};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};

gpui_kit::actions!(
    folderfox,
    [
        Open,
        GoUp,
        GoBack,
        GoForward,
        Refresh,
        Rename,
        NewFolder,
        MoveToNewFolder,
        CreateArchive,
        ExtractHere,
        ExtractToFolder,
        ShowProperties,
        DeleteToTrash,
        DeletePermanently,
        CopyFiles,
        DuplicateFiles,
        CopyPath,
        CopyNames,
        OpenInNewWindow,
        CutFiles,
        PasteFiles,
        ToggleHidden,
        SelectPrev,
        SelectNext,
        SelectFirst,
        SelectLast,
        SelectPageUp,
        SelectPageDown,
        ExtendPrev,
        ExtendNext,
        ExtendFirst,
        ExtendLast,
        ExtendPageUp,
        ExtendPageDown,
        SelectAll,
        InvertSelection,
        SelectSameExt,
        ClearSelection,
        SelectLeft,
        SelectRight,
        ExtendLeft,
        ExtendRight,
        BatchRenameOpen,
        ContextMenu,
        QuickLook,
        AddToShelf,
        OpenTagPicker,
        RotateImageCw,
        RotateImageCcw,
        QuickConvert,
        ToggleFreezeOrder,
    ]
);

pub(crate) const CONTEXT: &str = "FilePane";



#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKind {
    Details,
    /// Small icons and names in lines, without columns.
    List,
    Tiles,
    Icons,
}

/// The views offered in the View menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Details,
    List,
    Cards,
    Grid,
    Columns,
    Timeline,
}

impl ViewMode {

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Details => tr("Таблица"),
            ViewMode::List => tr("Список"),
            ViewMode::Cards => tr("Карточки"),
            ViewMode::Grid => tr("Сетка"),
            ViewMode::Columns => tr("Колонки"),
            ViewMode::Timeline => tr("Лента"),
        }
    }
}

const LIST_LEVEL: Level = Level { kind: ViewKind::List, cell_w: 230., cell_h: 26., visual: 18. };
/// Zoom positions "Cards" and "Grid" start from when the last grid was the other one.
const CARDS_ZOOM: f32 = 8.;

/// One step of the view zoom (Ctrl+wheel, the slider in the status bar).
#[derive(Clone, Copy)]
struct Level {
    kind: ViewKind,
    /// Row height (details) or cell size (tiles, icons), before UI scale.
    cell_w: f32,
    cell_h: f32,
    /// Icon or thumbnail size.
    visual: f32,
}

/// Anchor levels of the view zoom. The zoom position is continuous: between
/// two anchors of the same kind the sizes are interpolated, so one wheel
/// notch changes the icon size by about 10% (see `level_at`).
const LEVELS: [Level; 18] = [
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 16., visual: 10. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 19., visual: 12. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 22., visual: 14. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 26., visual: 16. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 30., visual: 19. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 33., visual: 23. },
    Level { kind: ViewKind::Details, cell_w: 0., cell_h: 36., visual: 28. },
    Level { kind: ViewKind::Tiles, cell_w: 240., cell_h: 52., visual: 32. },
    Level { kind: ViewKind::Tiles, cell_w: 246., cell_h: 56., visual: 40. },
    Level { kind: ViewKind::Tiles, cell_w: 250., cell_h: 60., visual: 49. },
    Level { kind: ViewKind::Icons, cell_w: 90., cell_h: 101., visual: 55. },
    Level { kind: ViewKind::Icons, cell_w: 100., cell_h: 116., visual: 70. },
    Level { kind: ViewKind::Icons, cell_w: 112., cell_h: 132., visual: 86. },
    Level { kind: ViewKind::Icons, cell_w: 130., cell_h: 149., visual: 103. },
    Level { kind: ViewKind::Icons, cell_w: 150., cell_h: 170., visual: 124. },
    Level { kind: ViewKind::Icons, cell_w: 170., cell_h: 196., visual: 150. },
    Level { kind: ViewKind::Icons, cell_w: 190., cell_h: 216., visual: 170. },
    Level { kind: ViewKind::Icons, cell_w: 220., cell_h: 236., visual: 190. },
];
impl Level {
    /// The level at the current UI scale: cell sizes and icon size in real
    /// pixels. Rendering, hit-testing, paging and scroll math all use this.
    fn scaled(self) -> Level {
        Level { cell_w: crate::ui::sf(self.cell_w), cell_h: crate::ui::sf(self.cell_h), visual: crate::ui::sf(self.visual), ..self }
    }
}

/// Largest zoom position (the last anchor level).
pub const ZOOM_MAX: f32 = (LEVELS.len() - 1) as f32;
/// The 100% position (the old default row height 26 px).
pub const DEFAULT_ZOOM: f32 = 3.;
/// Zoom position of the Tiles button the first time.
const DEFAULT_GRID_ZOOM: f32 = 11.;
/// One Ctrl+wheel notch, in zoom positions (about 10% of the icon size).
const ZOOM_STEP: f32 = 0.5;
/// Positions this close to an anchor level snap onto it, so 100% is exact.
const ZOOM_SNAP: f32 = 0.08;
/// A wheel notch is one line or this many pixels (touchpads send pixels).
const WHEEL_NOTCH_PX: f32 = 40.;
/// Zoom positions of the 9 levels older builds saved in `session.json`.
const OLD_LEVELS: [f32; 9] = [0., 1., 2., 3., 6., 9., 11., 14., 17.];

/// Clamps a zoom position into range; NaN becomes the default.
pub fn clamp_zoom(z: f32) -> f32 {
    if z.is_finite() { z.clamp(0., ZOOM_MAX) } else { DEFAULT_ZOOM }
}

static SMOOTH_ZOOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static LIST_SCROLLBAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static AUTOSCROLL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Applies the General toggles of the list features (at load and on change).
pub fn configure_list_features(smooth_zoom: bool, scrollbar: bool, autoscroll: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    SMOOTH_ZOOM.store(smooth_zoom, Relaxed);
    LIST_SCROLLBAR.store(scrollbar, Relaxed);
    AUTOSCROLL.store(autoscroll, Relaxed);
}

fn smooth_zoom() -> bool {
    SMOOTH_ZOOM.load(std::sync::atomic::Ordering::Relaxed)
}

/// The old whole level nearest to `z`.
fn nearest_old_level(z: f32) -> f32 {
    OLD_LEVELS[zoom_to_old(z) as usize]
}

/// Snaps a position within `ZOOM_SNAP` of an anchor level onto it; with
/// smooth zoom off, onto the nearest of the old whole levels.
pub fn snap_zoom(z: f32) -> f32 {
    let z = clamp_zoom(z);
    if !smooth_zoom() {
        return nearest_old_level(z);
    }
    let near = z.round();
    if (z - near).abs() <= ZOOM_SNAP { near } else { z }
}

/// The view level at zoom position `z`, in design pixels: sizes are
/// interpolated between the two neighbouring anchors when both have the same
/// kind; across a kind boundary the nearest anchor is used, so there is never
/// a half-way layout between a table and tiles.
fn level_at(z: f32) -> Level {
    let z = clamp_zoom(z);
    let (lo, hi) = (z.floor() as usize, z.ceil() as usize);
    let (a, b) = (LEVELS[lo], LEVELS[hi]);
    if lo == hi {
        return a;
    }
    if a.kind != b.kind {
        return LEVELS[z.round() as usize];
    }
    let t = z - lo as f32;
    let mix = |x: f32, y: f32| x + (y - x) * t;
    Level { kind: a.kind, cell_w: mix(a.cell_w, b.cell_w), cell_h: mix(a.cell_h, b.cell_h), visual: mix(a.visual, b.visual) }
}

/// Size of the file icons at zoom position `z` in percent of the default view.
/// Icon size at zoom `z`, in design px: what the view size is shown as, so
/// that it does not read like the interface scale (a percentage).
pub fn zoom_px(z: f32) -> u32 {
    level_at(z).visual.round() as u32
}


/// The zoom position after `notches` wheel notches (positive = bigger).
pub fn zoom_after_wheel(z: f32, notches: f32) -> f32 {
    if !smooth_zoom() {
        let cur = zoom_to_old(z) as i32;
        let next = (cur + if notches > 0. { 1 } else { -1 }).clamp(0, OLD_LEVELS.len() as i32 - 1);
        return OLD_LEVELS[next as usize];
    }
    snap_zoom(clamp_zoom(z) + notches * ZOOM_STEP)
}

/// Zoom position of a level index saved by an older build.
pub fn zoom_from_old(index: u8) -> f32 {
    OLD_LEVELS[(index as usize).min(OLD_LEVELS.len() - 1)]
}

/// The old level index nearest to `z`, written for older builds.
pub fn zoom_to_old(z: f32) -> u8 {
    let z = clamp_zoom(z);
    let mut best = 0;
    for (i, p) in OLD_LEVELS.iter().enumerate() {
        if (p - z).abs() < (OLD_LEVELS[best] - z).abs() {
            best = i;
        }
    }
    best as u8
}

/// Updates `auto_group_downloads` in `layouts.json` off the UI thread under
/// `LAYOUT_FILE_LOCK`, keeps the in-memory cache in sync, and notifies open panes.
pub fn set_date_grouping_async(enabled: bool, cx: &mut App) {
    if !enabled {
        crate::signals::bump_date_groups_epoch(cx);
    }
    {
        let mut g = LAYOUTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.as_mut() {
            c.store.set_date_grouping(enabled);
            c.checked_at = Instant::now();
        }
    }
    let Some(file) = crate::util::config_dir().map(|d| d.join("layouts.json")) else {
        return;
    };
    cx.background_spawn(async move {
        let _guard = LAYOUT_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut store: folderfox_core::layouts::LayoutStore =
            crate::util::load_json_resilient(&file);
        store.set_date_grouping(enabled);
        let _ = crate::util::write_json_atomic(&file, &store, false);
        let stamp = std::fs::metadata(&file)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        let mut g = LAYOUTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(LayoutsCache {
            store,
            stamp,
            checked_at: Instant::now(),
        });
    })
    .detach();
}

/// The UI scale set by the workspace (Ctrl+= / Ctrl+-), 1.0 by default.
pub struct UiScale(pub f32);
impl Global for UiScale {}

/// Text and icon sizes of the file list: fixed, so the interface scale
/// leaves the files alone (they have their own zoom levels).
pub(crate) const LIST_TEXT: f32 = 16.;
const LIST_SMALL: f32 = 12.;
const LIST_ICON: f32 = 16.;

/// Files cut (Ctrl+X) and not pasted yet: drawn faded in every pane.
#[derive(Default)]
pub struct CutMarks(pub std::collections::HashSet<PathBuf>);
impl Global for CutMarks {}

/// Replaces the cut marks (empty = none) and repaints all panes.
fn set_cut_marks(paths: &[PathBuf], cx: &mut App) {
    let had = cx.try_global::<CutMarks>().is_some_and(|c| !c.0.is_empty());
    if !had && paths.is_empty() {
        return;
    }
    cx.set_global(CutMarks(paths.iter().cloned().collect()));
    cx.refresh_windows();
}

pub fn ui_scale(cx: &App) -> f32 {
    cx.try_global::<UiScale>().map_or(1.0, |s| s.0)
}

/// Result of comparing the two panes, per entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Not in the other pane.
    Only,
    Newer,
    Older,
    /// Same date, other size.
    Differs,
}

#[path = "pane_helpers.rs"]
mod helpers;
#[path = "timeline.rs"]
mod timeline;
pub use helpers::{BatchRename, DateBand, FilterSpec, Group, SizeBand};
pub(crate) use helpers::{COL_MODIFIED, COL_NAME, COL_SIZE, COL_TYPE, batch_rename_active};
pub(crate) const COL_LINK_TARGET: usize = 4;
pub(crate) const COL_CLOUD_STATUS: usize = crate::columns::COL_CLOUD_STATUS;
pub(crate) const COLUMNS: [&str; 6] = ["Имя", "Изменён", "Тип", "Размер", "Цель ссылки", "Облако"];
use helpers::*;

#[path = "pane_dnd.rs"]
mod dnd;
#[path = "pane_listing.rs"]
mod listing;
pub use dnd::{DraggedFiles, drop_files};
#[allow(unused_imports)]
pub(crate) use dnd::{
    DragActionHint, DragItemIcon, DragPreview, DragVisual, clear_drag_hint, update_drag_hint,
};
#[cfg(test)]
pub(crate) use dnd::last_drag_paths_for_test;
use dnd::*;
use listing::*;



/// The open own context menu.
struct OpenMenu {
    menu: Entity<PopupMenu>,
    spec: menu::Spec,
    filter: String,
    pos: Point<Pixels>,
    _sub: Subscription,
}


/// What to do with a shortcut once its target is known.
#[derive(Debug, PartialEq)]
enum ShortcutAction {
    Enter(PathBuf),
    Launch,
    Ignore,
}

/// `folder` is the target when it is a folder. Finding it can take long (a
/// share that is gone), so a pane that shows something else by then is not
/// pulled away, and a file chooser does not answer with a file left behind.
fn shortcut_action(folder: Option<PathBuf>, still_here: bool, picking: bool) -> ShortcutAction {
    match folder {
        Some(folder) if still_here => ShortcutAction::Enter(folder),
        None if still_here || !picking => ShortcutAction::Launch,
        _ => ShortcutAction::Ignore,
    }
}

/// How many entries one history popup lists.
const HISTORY_MENU_MAX: usize = 15;


/// More items than this in one move or delete ask "are you sure?" first.
pub const BULK_CONFIRM: usize = 15;

/// Runs `go` at once, or after a confirmation dialog when `op` moves or
/// deletes more than [`BULK_CONFIRM`] items. (Permanent delete asks on its
/// own; copies never ask.)
pub fn confirm_bulk(
    op: FileOp,
    count: usize,
    dest: Option<&Path>,
    window: &mut Window,
    cx: &mut App,
    go: impl Fn(&mut Window, &mut App) + 'static,
) {
    if count <= BULK_CONFIRM || !matches!(op, FileOp::Move | FileOp::Recycle) {
        // Deferred: callers run inside an update of the pane that `go`
        // updates again, which gpui refuses (panic on re-entrant update).
        window.defer(cx, move |window, cx| go(window, cx));
        return;
    }
    let (title, body, ok) = match op {
        FileOp::Recycle => (
            tr("Удалить в корзину?"),
            trf("Объектов: {}. Их можно будет восстановить из корзины.", &[&count]),
            tr("Удалить"),
        ),
        _ => (
            tr("Переместить?"),
            trf("Объектов: {} → {}", &[&count, &dest.map(fs::display_name).unwrap_or_default()]),
            tr("Переместить"),
        ),
    };
    let go = std::rc::Rc::new(go);
    window.open_centered(cx, move |dialog, _, _| {
        let confirm = {
            let go = go.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                go(window, cx);
                true
            }
        };
        let on_click = confirm.clone();
        dialog
            .title(title)
            .child(body.clone())
            .on_ok(confirm)
            .on_cancel(|_, _, _| true)
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("bulk-cancel").label(tr("Отмена")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("bulk-ok").primary().label(ok).on_click(move |ev, window, cx| {
                        window.close_dialog(cx);
                        on_click(ev, window, cx);
                    })),
            )
    });
}

#[derive(Clone, Copy)]
enum Move {
    Prev,
    Next,
    Left,
    Right,
    First,
    Last,
    PageUp,
    PageDown,
}

pub enum PaneEvent {
    /// The folder, history, zoom or view settings changed.
    Changed,
    /// Only the cursor or selection changed (folder path unchanged).
    SelectionChanged,
    /// The items of the folder were read or patched (subfolders may differ).
    Listed,
}

/// Folders remembered for folded group headers.
const COLLAPSED_FOLDERS_MAX: usize = 128;


/// A real file system path: not MTP, not a URI, not inside an archive.
/// Opens the quick look window for a file or folder on disk.
pub(crate) fn look_at(path: &Path, window: &mut Window, cx: &mut App) {
    if let Ok(exe) = std::env::current_exe() {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--look").arg(path);
        // Pass the center of the current monitor so DirectLook opens on the exact same screen.
        if let Some(disp) = window.display(cx) {
            let b = disp.bounds();
            let cx_pt = f32::from(b.origin.x) + f32::from(b.size.width) * 0.5;
            let cy_pt = f32::from(b.origin.y) + f32::from(b.size.height) * 0.5;
            cmd.arg("--at").arg(format!("{cx_pt:.0},{cy_pt:.0}"));
        }
        if let Ok(mut child) = cmd.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return;
        }
    }
    window.dispatch_action(Box::new(crate::workspace::TogglePreview), cx);
}

/// Adds the programs that keep the files open to the error of an operation
/// (Windows can tell them).
async fn with_holders(error: String, paths: Vec<PathBuf>, cx: &mut AsyncWindowContext) -> String {
    #[cfg(windows)]
    {
        let found = cx.background_spawn(async move { folderfox_win::lockers::who_holds(&paths) }).await;
        let mut names: Vec<String> = found.unwrap_or_default().into_iter().map(|l| l.name).collect();
        names.sort();
        names.dedup();
        if !names.is_empty() {
            return format!("{error}. {}", trf("Файлы заняты: {}", &[&names.join(", ")]));
        }
    }
    #[cfg(not(windows))]
    let _ = (paths, cx);
    error
}

fn on_disk(p: &Path) -> bool {
    crate::location::Location::parse(p).is_on_disk() && !fs::archive::is_inside(p)
}

/// An archive file (zip, 7z, tar...) on disk.
fn is_archive_file(p: &Path) -> bool {
    p.file_name().is_some_and(|n| fs::archive::is_archive_name(&n.to_string_lossy().to_lowercase())) && p.is_file()
}

/// Hover metadata card shown near the cursor after a short hover delay.
struct HoverCard {
    row: usize,
    path: PathBuf,
    entry: Entry,
    pos: Point<Pixels>,
    created: Option<std::time::SystemTime>,
    folder_size: Option<u64>,
    visible: bool,
}

/// Inline rename of a freshly created local item, drawn in its own row.
struct InlineRename {
    /// Folder the item was created in; renaming is dropped if the pane leaves it.
    dir: PathBuf,
    /// Entry key (the file name inside the current folder).
    key: String,
    /// Name the item was created with: unchanged keeps it as is.
    original: String,
    /// Full path of the created item when inline rename started.
    original_path: PathBuf,
    input: Entity<InputState>,
    window: AnyWindowHandle,
    _sub: Subscription,
}

fn format_relative_time(t: std::time::SystemTime) -> String {
    let Ok(elapsed) = std::time::SystemTime::now().duration_since(t) else {
        return fs::format_time(Some(t));
    };
    let secs = elapsed.as_secs();
    if secs < 60 {
        return tr("только что").to_string();
    }
    let mins = secs / 60;
    if mins < 60 {
        return trf("{} мин назад", &[&mins]);
    }
    let hours = mins / 60;
    if hours < 24 {
        return trf("{} ч назад", &[&hours]);
    }
    let days = hours / 24;
    if days < 30 {
        return trf("{} дн назад", &[&days]);
    }
    fs::format_time(Some(t))
}


/// Embedded non-list page hosted inside a [`FilePane`].
///
/// Storing all embedded pages in a single enum guarantees at most one page view
/// exists per pane and replaces ad-hoc parallel `Option<Entity<...>>` fields.
pub(crate) enum PageView {
    List,
    Disk(Entity<crate::disk_usage::DiskView>),
    Downloads(Entity<crate::downloads_ui::DownloadsView>),
    Git(Entity<crate::git_ui::GitModal>),
}

/// State saved before a drag spring-opens a folder so Escape can return.
struct SpringBackState {
    origin_dir: PathBuf,
    scroll_offset: Point<Pixels>,
    selected_paths: Vec<PathBuf>,
}

/// Selection and scroll offset to reapply once the spring-back folder lists.
struct SpringRestore {
    dir: PathBuf,
    load_gen: u64,
    selected_paths: Vec<PathBuf>,
    scroll_offset: Point<Pixels>,
}

pub struct FilePane {
    pub path: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    listing: Listing,
    /// Selected entry names (stable across reloads and re-sorting).
    selected: HashSet<String>,
    /// Cached selection summary: (count, total_file_bytes, single_entry_details).
    sel_stats: (usize, u64, Option<(String, bool, u64)>),
    /// The side F5/F6 copy from (set by the workspace; always on with one
    /// pane). Apart from keyboard focus: the address bar may hold that.
    side_active: bool,
    /// List width (window px) the header and the rows of this frame are both
    /// laid out for: one measure, so a column never shows under another's
    /// header. Taken at the start of `render`; rows that find another width
    /// ask for the next frame.
    list_w: std::cell::Cell<f32>,
    /// Cached density multiplier from `ResolvedDesign` used by `row_height`.
    row_height_scale: f32,
    /// Design width of a localized timestamp, shared by header and rows.
    date_width: f32,
    /// Keyboard focus row and the anchor of Shift ranges.
    cursor: Option<usize>,
    /// The cursor row is drawn: false right after a folder opens (no file
    /// looks selected), true from the first keyboard move or click.
    cursor_shown: bool,
    anchor: Option<usize>,
    scroll: UniformListScrollHandle,
    /// Columns while an edge is dragged; saved for all panes on release.
    col_live: Option<crate::columns::Columns>,
    /// Folded group titles by folder path, capped in size, so Back/Up keeps them.
    collapsed_groups: HashMap<PathBuf, HashSet<String>>,
    /// Pending layout fields waiting for the 150 ms debounce; flushed if the
    /// folder changes or the pane closes before the timer fires.
    pending_layout_save: PendingLayoutSave,
    /// Debounced background write of the current folder's layout.
    _layout_save_task: Option<Task<()>>,
    /// True while a saved per-folder view/zoom is being applied from disk.
    restoring_layout: bool,
    /// The folder already had a saved view or zoom, so adaptive view stays out.
    layout_view_saved: bool,
    /// Baseline view/zoom to restore when leaving a folder that had its own saved layout.
    view_before_layout: Option<(ViewMode, f32)>,
    /// Sort order to return to after an Immich photo library.
    sort_before_feed: Option<(usize, bool)>,
    /// Column being resized: (column, mouse x at start, width at start).
    resizing: Option<(usize, Pixels, Pixels)>,
    /// View zoom position: continuous, 0..=ZOOM_MAX (see `level_at`).
    zoom: f32,
    /// A view outside the zoom scale: the list of small names or the columns
    /// of the parent folders.
    special: Option<ViewMode>,
    /// The grid was chosen by the "adaptive view" setting, not by hand.
    auto_grid: bool,
    /// The parent folders shown by the Columns view.
    parents: Option<Entity<crate::parent_columns::ParentColumns>>,
    /// The localized names setting this listing was read with.
    localized: bool,
    /// Last table and last grid zoom, for the Table / Tiles buttons.
    last_zoom: [f32; 2],
    /// Pending touchpad wheel distance (in notches) below one zoom move.
    wheel_acc: f32,
    /// Middle-button autoscroll in progress, and its frame timer.
    autoscroll: Option<AutoScroll>,
    _autoscroll_task: Option<Task<()>>,
    smooth: crate::motion::SmoothScroll,
    /// Counts folders shown and layouts switched; a new number fades the rows in.
    shown: usize,
    /// Last date-grouping switch-off this pane applied.
    date_groups_epoch: u32,
    ops_rev: u64,
    /// Git status letter per entry name, when inside a repository.
    git: HashMap<String, char>,
    /// Short branch summary for the status bar (`dev ↑1`), if inside a repo.
    git_branch: Option<String>,
    _git_task: Option<Task<()>>,
    /// A git status put off by watcher changes: when the first of them came,
    /// and the timer.
    git_later: Option<(Instant, Task<()>)>,
    /// Compare marks from "Сравнить панели".
    marks: HashMap<String, Mark>,
    /// Folder sizes in the size column (Ctrl+Shift+S).
    /// Folder sizes: the setting, the choice made in this pane (Ctrl+Shift+S)
    /// and whether the folder is on a local drive.
    sizes_auto: bool,
    sizes_manual: Option<bool>,
    sizes_local: bool,
    /// Some sizes are still being counted.
    sizes_busy: bool,
    _sizes_job: Option<(StopOnDrop, Task<()>)>,
    /// Grid views: lines of cells, cells per line, line of each row (cached by rows_rev + display len + cols).
    lines: Arc<[Line]>,
    lines_key: (u64, usize, usize),
    cols: usize,
    row_line: Vec<usize>,
    /// Cached drag-selection paths; invalidated by `refresh_sel_stats()`.
    sel_paths_cache: Option<Arc<[PathBuf]>>,
    /// A plain click on an already selected row of a multi-selection: the
    /// selection collapses to that row on release, unless a drag started.
    pending_collapse: Option<usize>,
    /// Rubber-band selection with the mouse (armed on press, live after a
    /// few pixels of movement).
    band: Option<Band>,
    /// Right-button mouse gesture in progress (see `gesture.rs`).
    gesture: Option<Gesture>,
    focus_handle: FocusHandle,
    /// Inline fallback context menu and where it is anchored.
    ctx_menu: Option<OpenMenu>,
    /// Spring-loaded folder target armed while hovering a drag over a folder (~600 ms).
    spring_target: Option<PathBuf>,
    /// When the current spring target was first hovered, for its dwell progress bar.
    spring_hover_at: Option<Instant>,
    /// Where a spring-open drag came from, to restore when the drag is cancelled.
    spring_back: Option<SpringBackState>,
    /// Ghost Drop Preview shown while Alt-dragging files over the pane.
    ghost_drop: Option<GhostDropPreview>,
    /// Background byte-size estimate for the active Ghost Drop Preview.
    _ghost_drop_task: Option<Task<()>>,
    /// Monotonic counter incremented on folder change to bind `SpringRestore`
    /// to its intended load.
    load_gen: u64,
    /// Restore selection/scroll once the spring-back folder has listed.
    pending_spring_restore: Option<SpringRestore>,
    /// Last multi-selection cleared by Esc, empty-space click or single-row click,
    /// together with its normalized `path_key` set for O(N) lookups.
    last_dropped_selection: Option<(PathBuf, Vec<PathBuf>, HashSet<String>)>,
    /// Cached `(rows_rev, count)` for O(1) `restorable_selection_count()`.
    restorable_cache: Cell<Option<(u64, usize)>>,
    _spring_task: Option<Task<()>>,
    /// Getting the menu of the file under the pointer ready.
    _menu_task: Option<Task<()>>,
    /// Banner shown when displaying a cached offline snapshot of an unreachable network share.
    offline_banner: Option<String>,
    /// Hover info card near cursor.
    hover_card: Option<HoverCard>,
    /// Row currently under the mouse pointer (used by Space / DirectLook).
    hovered_row: Option<usize>,
    /// Tag name whose colored dot is under the pointer; other rows dim.
    hovered_tag: Option<String>,
    _hover_task: Option<Task<()>>,
    pub filter: Entity<InputState>,
    /// The toolbar filter field is expanded (Ctrl+F or its icon); it folds
    /// back to an icon once left empty.
    pub filter_open: bool,
    error: Option<String>,
    /// Name to put the cursor on once the next listing arrives.
    pending_select: Option<String>,
    /// Row to fall back to when the cursor entry disappeared (e.g. deleted).
    last_row: Option<usize>,
    /// True when the next listing is for a newly opened folder.
    fresh: bool,
    /// Scroll the cursor row into view when the next listing arrives.
    reveal: bool,
    loading: bool,
    /// Everything query whose results are shown instead of the folder.
    search: Option<String>,
    /// Search looks inside file contents (`text:` prefix or the toggle).
    search_content: bool,
    /// Matched line number and snippet by result path, for content search.
    search_snippets: HashMap<PathBuf, (usize, String)>,
    /// Generation of the active search: stale streamed hits are dropped.
    search_gen: u64,
    /// Cancellation flag of an in-flight content search.
    search_cancel: Option<Arc<AtomicBool>>,
    watched: Option<PathBuf>,
    dirty_watch: bool,
    /// True while a large-directory watcher patch runs off the UI thread.
    patch_busy: bool,
    /// Generation of the active directory for async watcher patches (separate from `rebuild_rev`).
    patch_gen: u64,
    /// Watcher changes queued while an async large-directory patch is running.
    pending_watch_patch: Vec<(String, Option<Entry>)>,
    /// Background task for large-directory watcher patches (separate from `_rebuild_task`
    /// so changing filter/sort never cancels an in-flight watcher patch).
    _patch_task: Option<Task<()>>,
    /// Keep the current visual row order on watcher updates and append new
    /// entries at the end instead of sorting under the cursor (Alt+F).
    freeze_order: bool,
    /// The pane shows a plain local folder (not home, trash, cloud, archive):
    /// writable archive files in it accept dropped files.
    archive_drops_enabled: bool,
    /// Names changed by watcher events in the last few seconds, newest last.
    changing_now: Vec<ChangingEntry>,
    /// Prunes `changing_now` and repaints once the entries expire.
    _changing_task: Option<Task<()>>,
    /// Subdirectory hovering/keyboard selection is about to pre-read.
    read_ahead_target: Option<PathBuf>,
    /// Debounced background pre-read of `read_ahead_target`.
    _read_ahead_task: Option<Task<()>>,
    _watcher: Option<HeldWatcher>,
    _watch_task: Option<Task<()>>,
    /// The folder read again every WATCH_POLL when it is on a network share
    /// (shares may not tell of changes), on a fixed beat of its own: events
    /// and failed subscriptions do not move it.
    polled: Option<PathBuf>,
    _poll_task: Option<Task<()>>,
    /// Polls the Recycle Bin (no file watcher there) while it is shown.
    _trash_task: Option<Task<()>>,
    trash_sig: Option<crate::trash::Signature>,
    /// The last subscription failed: changes meanwhile were missed.
    watch_failed: bool,
    _load_task: Option<Task<()>>,
    typeahead: String,
    typeahead_at: Instant,
    /// The typed prefix matched nothing (drawn in the danger colour).
    typeahead_miss: bool,
    /// Hides the type-ahead badge once the prefix expires.
    _typeahead_task: Option<Task<()>>,
    name_input: Option<Entity<InputState>>,
    /// Inline rename of a just-created item inside its row.
    inline_rename: Option<InlineRename>,
    /// A rename or a new item is being made off the window's thread.
    name_busy: bool,
    /// The open name dialog, closed by its id (never "the top one": a
    /// conflict question may be over it).
    name_dialog: Option<gpui_kit::component::dialog::DialogId>,
    name_mode: NameMode,
    /// Rebuild generation: a background rebuild applies only if still current.
    rebuild_rev: u64,
    /// Counts the changes of the rows on screen.
    rows_rev: u64,
    timeline: timeline::Timeline,
    /// Typed classification of `self.path` (parsed immediately, refined with archive probe by loader).
    loc: crate::location::Location,
    /// Active embedded page view (at most one page entity exists at any time).
    page_view: PageView,
    /// Counts `refresh()` calls in tests so F5 is verifiably wired to embedded pages.
    #[cfg(test)]
    refresh_count: usize,
    _disk_sub: Option<Subscription>,
    _rebuild_task: Option<RebuildJob>,
    /// Entries were added after the rebuild in flight had started.
    rows_lag: bool,
    /// Counts the changes of the selection.
    sel_rev: u64,
    /// Shortcuts and archives being looked up off the window's thread.
    links_opening: HashSet<PathBuf>,
    /// Lazily loaded property/plugin column values keyed by full path.
    prop_cache: HashMap<PathBuf, Vec<folderfox_core::propcols::PropValue>>,
    prop_pending: HashSet<PathBuf>,
    prop_cache_key: (Vec<String>, crate::plugins::Prefs, u64),
    _name_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PaneEvent> for FilePane {}

impl FilePane {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Фильтр этой папки  Ctrl+F")));
        let signals = crate::signals::entity(cx);
        let init_date_groups_epoch = signals.read(cx).date_groups_epoch;
        let init_ops_rev = signals.read(cx).ops_rev;
        let subs = vec![
            cx.subscribe_in(&filter, window, |this, input, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::Change => {
                        let value = input.read(cx).value().to_lowercase();
                        this.filter_typed(value, cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        this.flush_filter(cx);
                        this.focus(window, cx);
                    }
                    InputEvent::Blur if this.filter_open && input.read(cx).value().is_empty() => {
                        this.filter_open = false;
                        cx.emit(PaneEvent::Changed);
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            // The filter hint follows the interface language.
            cx.observe_global_in::<crate::settings::General>(window, |this, window, cx| {
                this.filter.update(cx, |f, cx| f.set_placeholder(tr("Фильтр этой папки  Ctrl+F"), window, cx));
                this.sync_hidden(cx);
                this.sync_sizes(cx);
            }),
            // Density changes rescale rows and repaint the pane.
            cx.observe_global_in::<crate::design::resolve::ResolvedDesign>(window, |this, _window, cx| {
                this.row_height_scale = crate::design::resolve::ResolvedDesign::get(cx).row_height_scale;
                cx.notify();
            }),
            // Redraw when icons and thumbnails finish loading.
            cx.observe(&icons::IconCache::global(cx), |_, _, cx| cx.notify()),
            cx.observe(&crate::preview::ThumbCache::global(cx), |_, _, cx| cx.notify()),
            cx.observe(&signals, |this, signals, cx| {
                let (epoch, ops_rev) = {
                    let sig = signals.read(cx);
                    (sig.date_groups_epoch, sig.ops_rev)
                };
                let mut changed = false;
                if epoch != this.date_groups_epoch {
                    this.date_groups_epoch = epoch;
                    if this.listing.group == Group::Date {
                        this.listing.group = Group::None;
                        let keep = this.cursor_entry().map(|e| e.key());
                        this.after_rebuild(keep, None, false, false, false, cx);
                    }
                    changed = true;
                }
                if ops_rev != this.ops_rev {
                    this.ops_rev = ops_rev;
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            }),
        ];

        let mut this = Self {
            path: path.clone(),
            back: Vec::new(),
            forward: Vec::new(),
            listing: Listing {
                entries: Arc::new(Vec::new()),
                view: Arc::new(Vec::new()),
                rows: Vec::new(),
                display: Vec::new(),
                row_disp: Vec::new(),
                row_index: HashMap::new(),
                longest: 0,
                groups: Vec::new(),
                filter: String::new(),
                spec: FilterSpec::default(),
                group: Group::None,
                collapsed: HashSet::new(),
                dir_sizes: HashMap::new(),
                show_hidden: crate::settings::General::get(cx).show_hidden,
                show_system: crate::settings::General::get(cx).show_system,
                parent_row: false,
                sort_col: COL_NAME,
                sort_desc: false,
                sort_secondary: None,
            },
            selected: HashSet::new(),
            sel_stats: (0, 0, None),
            side_active: true,
            list_w: std::cell::Cell::new(0.),
            row_height_scale: crate::design::resolve::ResolvedDesign::get(cx).row_height_scale,
            date_width: 0.,
            cursor: None,
            cursor_shown: false,
            band: None,
            gesture: None,
            anchor: None,
            scroll: UniformListScrollHandle::new(),
            // Name is flexible (this is its minimum); the rest fit their content.
            col_live: None,
            collapsed_groups: HashMap::new(),
            pending_layout_save: PendingLayoutSave(None),
            _layout_save_task: None,
            restoring_layout: false,
            layout_view_saved: false,
            view_before_layout: None,
            sort_before_feed: None,
            resizing: None,
            zoom: DEFAULT_ZOOM,
            special: None,
            auto_grid: false,
            parents: None,
            localized: crate::settings::General::get(cx).localized_names,
            last_zoom: [DEFAULT_ZOOM, DEFAULT_GRID_ZOOM],
            wheel_acc: 0.,
            autoscroll: None,
            _autoscroll_task: None,
            smooth: Default::default(),
            shown: 0,
            date_groups_epoch: init_date_groups_epoch,
            ops_rev: init_ops_rev,
            git: HashMap::new(),
            git_branch: None,
            _git_task: None,
            git_later: None,
            marks: HashMap::new(),
            sizes_auto: cx.try_global::<crate::settings::General>().is_none_or(|g| g.folder_sizes),
            sizes_manual: None,
            sizes_local: false,
            sizes_busy: false,
            _sizes_job: None,
            lines: Arc::from([]),
            lines_key: (u64::MAX, 0, 0),
            cols: 1,
            row_line: Vec::new(),
            sel_paths_cache: None,
            pending_collapse: None,
            focus_handle: cx.focus_handle(),
            ctx_menu: None,
            spring_target: None,
            spring_hover_at: None,
            spring_back: None,
            ghost_drop: None,
            _ghost_drop_task: None,
            load_gen: 0,
            pending_spring_restore: None,
            last_dropped_selection: None,
            restorable_cache: Cell::new(None),
            _spring_task: None,
            _menu_task: None,
            offline_banner: None,
            hover_card: None,
            hovered_row: None,
            hovered_tag: None,
            _hover_task: None,
            filter,
            filter_open: false,
            error: None,
            pending_select: None,
            last_row: None,
            fresh: true,
            reveal: true,
            loading: false,
            search: None,
            search_content: false,
            search_snippets: HashMap::new(),
            search_gen: 0,
            search_cancel: None,
            watched: None,
            dirty_watch: false,
            patch_busy: false,
            patch_gen: 0,
            pending_watch_patch: Vec::new(),
            _patch_task: None,
            freeze_order: false,
            archive_drops_enabled: false,
            changing_now: Vec::new(),
            _changing_task: None,
            read_ahead_target: None,
            _read_ahead_task: None,
            _watcher: None,
            _watch_task: None,
            polled: None,
            _poll_task: None,
            _trash_task: None,
            trash_sig: None,
            watch_failed: false,
            _load_task: None,
            typeahead: String::new(),
            typeahead_at: Instant::now(),
            typeahead_miss: false,
            _typeahead_task: None,
            name_input: None,
            inline_rename: None,
            name_busy: false,
            name_dialog: None,
            name_mode: NameMode::NewFolder,
            prop_cache: HashMap::new(),
            prop_pending: HashSet::new(),
            prop_cache_key: (Vec::new(), crate::plugins::Prefs::default(), 0),
            rebuild_rev: 0,
            rows_rev: 0,
            timeline: Default::default(),
            loc: crate::location::Location::parse(&path),
            page_view: PageView::List,
            #[cfg(test)]
            refresh_count: 0,
            _disk_sub: None,
            _rebuild_task: None,
            rows_lag: false,
            sel_rev: 0,
            links_opening: HashSet::new(),
            _name_sub: None,
            _subs: subs,
        };
        this.load(path, true, cx);
        this.ensure_git_view(window, cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    /// Typed classification of the pane's current location.
    pub fn location(&self) -> &crate::location::Location {
        &self.loc
    }

    /// Active capabilities combining [`Self::location`] with ephemeral search mode.
    pub fn caps(&self) -> crate::location::LocationCaps {
        crate::location::ViewCtx { loc: &self.loc, searching: self.search.is_some() }.caps()
    }

    /// The folder shown, when it is one on disk: no archive, cloud or virtual page.
    pub fn local_folder(&self) -> Option<PathBuf> {
        self.loc.is_on_disk().then(|| self.path.clone())
    }

    /// Full path and entry under the cursor, for the preview pane.
    /// The entry under a visible cursor (none right after a folder opens).
    pub fn cursor_item(&self) -> Option<(PathBuf, Entry)> {
        if !self.cursor_shown && self.selected.is_empty() {
            return None;
        }
        self.cursor_entry().filter(|e| !is_parent_entry(e)).map(|e| (self.entry_path(e), e.clone()))
    }

    pub fn filter_spec(&self) -> &FilterSpec {
        &self.listing.spec
    }

    pub fn group(&self) -> Group {
        self.listing.group
    }

    /// Applies a change to the filters or grouping, keeping the cursor.
    pub fn update_view(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut FilterSpec, &mut Group)) {
        let keep = self.cursor_entry().map(|e| e.key());
        let prev_group = self.listing.group;
        f(&mut self.listing.spec, &mut self.listing.group);
        if self.listing.group != prev_group && !self.loc.is_home() {
            self.queue_layout_save(cx);
        }
        self.after_rebuild(keep, None, true, true, false, cx);
    }

    /// Flushes any pending debounced layout write immediately on a worker thread.
    fn flush_pending_layout_save(&mut self, cx: &mut Context<Self>) {
        self._layout_save_task = None;
        if let Some((dir, group, view, zoom)) = self.pending_layout_save.0.take() {
            cx.background_spawn(async move {
                write_layout_fields(dir, group, view, zoom);
            })
            .detach();
        }
    }

    /// Saves the current folder's view, zoom and grouping after a short pause
    /// so a wheel zoom or repeated menu choice writes once, on a worker thread.
    fn queue_layout_save(&mut self, cx: &mut Context<Self>) {
        if self.restoring_layout || self.search.is_some() || is_virtual_layout_dir(&self.path) {
            return;
        }
        let dir = self.path.clone();
        if self.pending_layout_save.0.as_ref().is_some_and(|(prev_dir, _, _, _)| *prev_dir != dir) {
            self.flush_pending_layout_save(cx);
        }
        let group = layout_group_name(self.listing.group);
        let view = Some(layout_view_name(self.view_mode()).to_string());
        // Preserve 0.5 wheel zoom steps without float noise.
        let zoom = Some((self.zoom.clamp(0., ZOOM_MAX) * 2.).round() / 2.);
        remember_layout(&dir, group.clone(), view.clone(), zoom);
        self.pending_layout_save.0 = Some((dir, group, view, zoom));
        self._layout_save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let _ = this.update(cx, |this, cx| {
                this.flush_pending_layout_save(cx);
            });
        }));
    }

    pub fn git_branch(&self) -> Option<String> {
        self.git_branch.clone()
    }


    /// Entries of the folder as listed (unfiltered).
    #[allow(clippy::misnamed_getters)]
    pub fn entries(&self) -> &[Entry] {
        &self.listing.view
    }

    /// Entries currently visible in the pane (respecting hidden/system/filter,
    /// excluding the synthetic `".."` parent row).
    pub fn visible_entries(&self) -> Vec<&Entry> {
        self.listing
            .rows
            .iter()
            .filter_map(|&i| self.listing.view.get(i))
            .filter(|e| !is_parent_entry(e))
            .collect()
    }

    /// Number of selected items and their combined byte size.
    pub fn selection_totals(&self) -> (usize, u64) {
        (self.sel_stats.0, self.sel_stats.1)
    }

    /// Shows compare marks and selects what the other pane lacks or has older.
    pub fn set_marks(&mut self, marks: HashMap<String, Mark>, cx: &mut Context<Self>) {
        self.selected = marks
            .iter()
            .filter(|(_, m)| matches!(m, Mark::Only | Mark::Newer))
            .map(|(k, _)| k.clone())
            .collect();
        self.marks = marks;
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn mark_color(&self, e: &Entry, cx: &App) -> Option<Hsla> {
        let theme = cx.theme();
        Some(match self.marks.get(&e.key())? {
            Mark::Only => theme.success,
            Mark::Newer => theme.primary,
            Mark::Older => theme.muted_foreground,
            Mark::Differs => theme.warning,
        })
    }

    /// Size column text: files, folders once their size is computed, and for
    /// archive files the compressed ratio next to the unpacked size.
    fn size_label(&self, e: &Entry) -> String {
        if !e.is_dir {
            if e.size > 0
                && let Some(compressed) = e.compressed_size()
            {
                return fs::format_compressed_size(e.size, compressed);
            }
            return fs::format_list_size(e.size);
        }
        // The Recycle Bin knows the size of its folders.
        if e.size > 0 && e.full().is_some() {
            return fs::format_list_size(e.size);
        }
        match self.listing.dir_sizes.get(&e.key()) {
            Some(s) => fs::format_list_size(*s),
            None if self.sizes_busy => "…".into(),
            None => String::new(),
        }
    }

    /// Ignored by .gitignore: drawn faded and in italics, like in IDEs.
    fn git_ignored(&self, e: &Entry) -> bool {
        self.git.get(&e.name) == Some(&'!')
    }

    /// A small coloured git status letter after the name.
    fn git_badge(&self, e: &Entry, cx: &App) -> Option<AnyElement> {
        let c = *self.git.get(&e.name).filter(|c| **c != '!')?;
        let theme = cx.theme();
        let color = match c {
            'M' => theme.warning,
            'A' | '?' => theme.success,
            'D' | 'U' => theme.danger,
            _ => theme.info,
        };
        Some(
            div()
                .font_family(theme.mono_font_family.clone())
                .font_weight(FontWeight::MEDIUM)
                .text_size(crate::ui::s(LIST_SMALL))
                .text_color(color)
                .flex_shrink_0()
                .child(if c == '?' { "U".into() } else { c.to_string() })
                .into_any_element(),
        )
    }

    fn toggle_group(&mut self, title: &str, cx: &mut Context<Self>) {
        if !self.listing.collapsed.remove(title) {
            self.listing.collapsed.insert(title.to_string());
        }
        let path = self.path.clone();
        let folded = self.listing.collapsed.clone();
        if !self.collapsed_groups.contains_key(&path)
            && self.collapsed_groups.len() >= COLLAPSED_FOLDERS_MAX
            && let Some(oldest) = self.collapsed_groups.keys().next().cloned()
        {
            self.collapsed_groups.remove(&oldest);
        }
        self.collapsed_groups.insert(path, folded);
        let keep = self.cursor_entry().map(|e| e.key());
        self.after_rebuild(keep, None, true, false, false, cx);
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        fs::parent_of(&self.path).is_some()
    }

    /// "Элементов: 12  ·  выбрано: 3 (4.5 МБ)".
    fn refresh_sel_stats(&mut self) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        let mut first: Option<(String, bool, u64)> = None;
        for key in &self.selected {
            if let Some(&row) = self.listing.row_index.get(key)
                && let Some(e) = self.listing.entry(row)
                && !is_parent_entry(e)
            {
                count += 1;
                if !e.is_dir {
                    bytes = bytes.saturating_add(e.size);
                }
                if count == 1 {
                    first = Some((e.name.clone(), e.is_dir, e.size));
                } else {
                    first = None;
                }
            }
        }
        self.sel_rev = self.sel_rev.wrapping_add(1);
        self.sel_stats = (count, bytes, first);
        self.sel_paths_cache = None;
        if count >= 2 {
            self.last_dropped_selection = None;
        }
    }

    pub fn summary(&self, cx: &App) -> String {
        if let PageView::Disk(dv) = &self.page_view {
            return dv.read(cx).status_text();
        }
        if !matches!(self.page_view, PageView::List)
            || (self.loc.is_home() && self.search.is_none())
        {
            return String::new();
        }
        if let Some(err) = &self.error {
            return err.clone();
        }
        let l = &self.listing;
        if (self.loading && l.rows.is_empty()) || self.first_rows_pending() {
            return tr("Загрузка…").to_string();
        }
        let label = if self.search.is_some() { tr("Найдено") } else { tr("Элементов") };
        let shown = l.rows.len().saturating_sub(usize::from(l.has_parent_row()));
        let mut s = format!("{label}: {shown}");
        if shown != l.entries.len() {
            s.push_str(&trf(" из {}", &[&l.entries.len()]));
        }
        // A filter on: what it is and how to drop it, next to the numbers.
        if !l.filter.is_empty() && self.search.is_none() {
            s.push_str(&trf("  ·  фильтр «{}», Esc — сбросить", &[&l.filter]));
        } else if self.filter_spec().is_active() && self.search.is_none() {
            s.push_str(&format!("  ·  {}", tr("фильтр активен")));
        }
        match &self.sel_stats {
            (0, _, _) => {}
            (1, _, Some((name, is_dir, size))) => {
                s.push_str(&format!("  ·  {name}"));
                if !is_dir {
                    s.push_str(&format!("  ({})", fs::format_size(*size)));
                }
            }
            (count, bytes, _) => {
                s.push_str(&trf("  ·  выбрано: {} ({})", &[count, &fs::format_size(*bytes)]));
            }
        }
        s
    }

    // ---- navigation -------------------------------------------------------

    /// Opens `path` as a new history step.
    pub fn navigate(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_ghost_drop(cx);
        // Leaving the folder abandons any inline rename of a just-created item.
        self.inline_rename = None;
        self.clear_hover_card(cx);
        self.hovered_row = None;
        // smb://, sftp://...: mount first, then open the mounted folder.
        if matches!(
            crate::location::Location::parse(&path),
            crate::location::Location::Gvfs { browsed: false, .. }
        ) {
            self.connect(path, None, window, cx);
            self.focus(window, cx);
            return;
        }
        if path != self.path || self.search.is_some() {
            if path != self.path {
                self.back.push(self.path.clone());
                self.forward.clear();
            }
            self.clear_filter(window, cx);
            self.load(path, true, cx);
            self.ensure_git_view(window, cx);
        }
        self.focus(window, cx);
    }

    /// Mounts a GVfs location (asking for a login when the server wants
    /// one) and opens its folder.
    pub fn connect(
        &mut self,
        uri: PathBuf,
        login: Option<crate::gvfs::Login>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::gvfs::MountError;
        self.loading = true;
        cx.notify();
        // Held as the load task: opening something else meanwhile drops it.
        self._load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let target = uri.clone();
            let result = cx.background_spawn(async move { crate::gvfs::resolve(&target, login.as_ref()) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match result {
                    Ok(local) => this.navigate(local, window, cx),
                    Err(MountError::NeedsLogin) => {
                        crate::connect::ask_login(uri.clone(), cx.entity(), window, cx);
                    }
                    Err(e) => window.push_notification(crate::gvfs::describe(&e), cx),
                }
                cx.notify();
            });
        }));
    }

    /// Cut with Ctrl+X and not pasted yet.
    fn is_cut(&self, e: &Entry, cx: &App) -> bool {
        cx.try_global::<CutMarks>().is_some_and(|c| !c.0.is_empty() && c.0.contains(&self.entry_path(e)))
    }

    pub(crate) fn entry_path(&self, e: &Entry) -> PathBuf {
        if let Some(full) = e.full() {
            return full.clone();
        }
        if is_parent_entry(e) {
            return fs::parent_of(&self.path).unwrap_or_else(|| self.path.clone());
        }
        e.dir().unwrap_or(&self.path).join(&e.name)
    }

    /// Tab and pane title: the folder name, or the search query.
    /// Marks this pane as the side F5/F6 copy from (see `side_active`).
    pub fn set_side_active(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.side_active != on {
            self.side_active = on;
            cx.notify();
        }
    }

    pub fn title(&self) -> String {
        match &self.search {
            Some(q) => {
                let (prefixed, stripped) = crate::content_search::parse_query(q);
                let shown = if prefixed { stripped.as_str() } else { q.as_str() };
                trf("Поиск: {}", &[&shown])
            }
            None => fs::shown_name(&self.path),
        }
    }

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

    fn cancel_content_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    }

    /// Whether the active search looks inside file contents.
    fn content_search_active(&self) -> bool {
        match &self.search {
            Some(q) => {
                let (prefixed, _) = crate::content_search::parse_query(q);
                prefixed || self.search_content
            }
            None => self.search_content,
        }
    }

    /// Toggles "search inside files" for the active query, re-running it.
    fn toggle_content_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn run_search(&mut self, query: String, fresh: bool, cx: &mut Context<Self>) {
        self.loading = true;
        self.fresh = fresh;
        self.reveal = fresh;
        self.search_gen = self.search_gen.wrapping_add(1);
        self.cancel_content_search();
        let generation = self.search_gen;
        let (prefixed, stripped) = crate::content_search::parse_query(&query);
        // Check tag queries BEFORE `self.search_content` so `tag:` / `тег:`
        // works even when the content-search toggle was left enabled.
        let normalized = crate::tags::normalize_tag_prefixes(&query);
        if !prefixed
            && let Some(tag_query) = folderfox_core::tags::parse_tag_query(&normalized)
        {
            self.run_tag_search(tag_query, generation, cx);
            return;
        }
        if prefixed || self.search_content {
            let content_query = if prefixed { stripped } else { query };
            self.run_content_search(content_query, generation, fresh, cx);
            return;
        }
        self.search_snippets.clear();
        let reply = everything::search(query, self.path.clone(), crate::settings::General::get(cx).search_engine());
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let result = reply.await.unwrap_or_else(|_| Err(tr("поиск прерван").into()));
            let _ = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                let result = result.map_err(|e| std::io::Error::other(trf("Поиск: {}", &[&crate::i18n::say(&e)])));
                this.apply_listing(result.map(|e| (e, None)), cx);
            });
        }));
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    pub(crate) fn clear_content_search_flag(&mut self) {
        self.search_content = false;
    }

    /// Evaluates a `tag:` / `тег:` query from the search bar against `TagsGlobal`,
    /// scoped to the active local folder (or across all tagged paths from Home),
    /// filtering and resolving filesystem metadata + true on-disk casing off the UI thread.
    fn run_tag_search(
        &mut self,
        tag_query: folderfox_core::tags::TagQuery,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.search_snippets.clear();
        let is_home = self.loc.is_home();
        let scope_root = if is_home { None } else { fs::local_folder(&self.path) };
        // Non-local locations (Cloud/GVfs/Shell) must not leak all local tagged files.
        if !is_home && scope_root.is_none() {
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
                            let name_low = path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_lowercase())
                                .unwrap_or_default();
                            if !store.query_matches(&path, &tag_query, &|term| {
                                name_low.contains(&term.to_lowercase())
                            }) {
                                continue;
                            }
                            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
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
                            let mut entries = (*this.listing.entries).clone();
                            let mut added = false;
                            for (entry, line_no, snippet) in converted {
                                let key = this.entry_path(&entry);
                                if this.search_snippets.contains_key(&key) {
                                    continue;
                                }
                                this.search_snippets.insert(key, (line_no, snippet));
                                entries.push(entry);
                                added = true;
                            }
                            if added {
                                this.error = None;
                                this.listing.entries = Arc::new(entries);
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

    #[cfg(test)]
    pub(crate) fn test_refresh_count(&self) -> usize {
        self.refresh_count
    }

    /// The refresh button: the disk analyzer recounts, Git reloads status, lists reload.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.refresh_count = self.refresh_count.wrapping_add(1);
        }
        match &self.page_view {
            PageView::Disk(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.rescan(cx));
            }
            PageView::Git(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.refresh(cx));
            }
            _ => self.reload(cx),
        }
    }

    pub fn downloads_view(&self) -> Option<&Entity<crate::downloads_ui::DownloadsView>> {
        match &self.page_view {
            PageView::Downloads(v) => Some(v),
            _ => None,
        }
    }

    pub fn git_view(&self) -> Option<&Entity<crate::git_ui::GitModal>> {
        match &self.page_view {
            PageView::Git(v) => Some(v),
            _ => None,
        }
    }

    pub(crate) fn ensure_git_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let crate::location::Location::Git(target) = &self.loc else {
            if matches!(self.page_view, PageView::Git(_)) {
                self.page_view = PageView::List;
            }
            return;
        };
        let dir = target.clone().unwrap_or_default();
        self.page_view = PageView::Git(cx.new(|cx| crate::git_ui::GitModal::new_page(dir, window, cx)));
    }

    pub fn disk_view(&self) -> Option<&Entity<crate::disk_usage::DiskView>> {
        match &self.page_view {
            PageView::Disk(v) => Some(v),
            _ => None,
        }
    }

    /// Drops an active inline rename (e.g. folder changed or item vanished) and
    /// returns focus to the pane if the inline input was holding focus.
    fn drop_inline_rename(&mut self, cx: &mut Context<Self>) {
        let Some(rename) = self.inline_rename.take() else { return };
        let fh = self.focus_handle.clone();
        let input_fh = rename.input.focus_handle(cx);
        let win = rename.window;
        cx.defer(move |cx| {
            let _ = win.update(cx, |_, window, cx| {
                if input_fh.is_focused(window) || window.focused(cx).is_none() {
                    window.focus(&fh, cx);
                }
            });
        });
    }

    /// Re-reads the current folder, keeping the selection and the view.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.hovered_tag = None;
        if self.inline_rename.as_ref().is_some_and(|r| !crate::util::path_eq(&r.dir, &self.path)) {
            self.drop_inline_rename(cx);
        }
        // A file operation or watcher rescan invalidates pre-read listings.
        read_ahead_invalidate_with_children(&self.path);
        // Finished moves/renames re-key their tags before the listing refreshes.
        crate::tags::apply_pending(cx);
        // A new folder is still loading: read it once more afterwards, the
        // change may have come after its listing was taken.
        if self.loading && self.fresh {
            self.dirty_watch = true;
            return;
        }
        if self.pending_select.is_none() {
            self.pending_select = self.cursor_entry().map(|e| e.key());
        }
        self.last_row = self.cursor;
        match self.search.clone() {
            Some(query) => self.run_search(query, false, cx),
            None => self.load(self.path.clone(), false, cx),
        }
    }

    fn load(&mut self, path: PathBuf, fresh: bool, cx: &mut Context<Self>) {
        self.clear_ghost_drop(cx);
        self.hovered_tag = None;
        let folder_changed = !crate::util::path_eq(&self.path, &path);
        if folder_changed {
            self.load_gen = self.load_gen.wrapping_add(1);
            self.drop_inline_rename(cx);
            self.freeze_order = false;
            self.changing_now.clear();
            self._changing_task = None;
            self.read_ahead_target = None;
            self._read_ahead_task = None;
            self.last_dropped_selection = None;
            self.restorable_cache.set(None);
            if self.pending_spring_restore.as_ref().is_some_and(|r| r.load_gen != self.load_gen) {
                self.pending_spring_restore = None;
            }
        }
        let parsed_loc = crate::location::Location::parse(&path);
        let cached = if fresh && !parsed_loc.is_page() {
            read_ahead_take(&path)
        } else {
            None
        };
        // Opening a folder ends a search.
        self.search_gen = self.search_gen.wrapping_add(1);
        self.cancel_content_search();
        self.search_snippets.clear();
        self.search = None;
        self.path = path.clone();
        self.loc = parsed_loc.clone();
        self.listing.parent_row = self.wants_parent_row(cx);
        self.archive_drops_enabled = self.loc.is_on_disk();
        match &parsed_loc {
            crate::location::Location::Downloads => {
                self._disk_sub = None;
                if !matches!(self.page_view, PageView::Downloads(_)) {
                    let (pane, focus) = (cx.entity().downgrade(), self.focus_handle.clone());
                    self.page_view = PageView::Downloads(cx.new(|cx| {
                        crate::downloads_ui::DownloadsView::new(pane, focus, cx)
                    }));
                }
            }
            crate::location::Location::DiskUsage(_) => {
                if let PageView::Disk(view) = &self.page_view {
                    if fresh {
                        let view = view.clone();
                        view.update(cx, |v, cx| v.show(&path, cx));
                    }
                } else {
                    let (pane, focus) = (cx.entity().downgrade(), self.focus_handle.clone());
                    let dv = cx.new(|cx| crate::disk_usage::DiskView::new(pane, focus, &path, cx));
                    let sub = cx.observe(&dv, |_, _, cx| cx.emit(PaneEvent::Changed));
                    self.page_view = PageView::Disk(dv);
                    self._disk_sub = Some(sub);
                }
            }
            crate::location::Location::Git(_) => {
                self._disk_sub = None;
                if !matches!(self.page_view, PageView::Git(_)) {
                    self.page_view = PageView::List;
                }
            }
            _ => {
                self._disk_sub = None;
                self.page_view = PageView::List;
            }
        }
        self.fresh = fresh;
        self.reveal = fresh;
        self.loading = true;
        self.patch_gen = self.patch_gen.wrapping_add(1);
        self._patch_task = None;
        self.patch_busy = false;
        self.pending_watch_patch.clear();
        if fresh {
            // Counting the folders of the place just left is wasted work.
            self._sizes_job = None;
            self.sizes_busy = false;
            self.dirty_watch = false;
            self.pending_select = None;
            self.last_row = None;
            self.prop_cache.clear();
            self.prop_pending.clear();
            // Per-folder layout memory (cached in RAM, refreshed on mtime/size change).
            let layouts = cached_layouts();
            let feed = layouts.auto_group_downloads && crate::cloud_vfs::is_photo_feed(&path);
            let layout = layouts.get(&path).unwrap_or_else(|| folderfox_core::layouts::FolderLayout {
                group: feed.then(|| "date".into()),
                ..Default::default()
            });
            // A photo library opens with the newest first; the order used
            // before comes back in the next ordinary folder.
            if feed && self.sort_before_feed.is_none() {
                self.sort_before_feed = Some((self.listing.sort_col, self.listing.sort_desc));
                (self.listing.sort_col, self.listing.sort_desc) = (COL_MODIFIED, true);
                if self.listing.sort_secondary.is_some_and(|(c, _)| c == COL_MODIFIED) {
                    self.listing.sort_secondary = None;
                }
            } else if !feed && let Some((col, desc)) = self.sort_before_feed.take() {
                (self.listing.sort_col, self.listing.sort_desc) = (col, desc);
                if self.listing.sort_secondary.is_some_and(|(c, _)| c == col) {
                    self.listing.sort_secondary = None;
                }
            }
            self.listing.group = match layout.group.as_deref() {
                Some("date") => Group::Date,
                Some("kind") => Group::Kind,
                Some("size") => Group::Size,
                Some("letter") => Group::Letter,
                _ => Group::None,
            };
            self.listing.collapsed = self.collapsed_groups.get(&path).cloned().unwrap_or_default();
            // Drop the old folder's rows and any in-flight rebuild right away so
            // no stale search/folder rebuild can repopulate the new folder.
            self._rebuild_task = None;
            self.listing.clear();
            self.invalidate_lines();
            self.selected.clear();
            self.refresh_sel_stats();
            self.cursor = None;
            self.anchor = None;
            // Per-folder view and zoom saved by the user (or the session).
            let saved_view = layout.view.as_deref().and_then(parse_layout_view);
            let saved_zoom = layout.zoom.map(clamp_zoom);
            self.layout_view_saved = saved_view.is_some() || saved_zoom.is_some();
            self.restoring_layout = true;
            if self.layout_view_saved {
                if self.view_before_layout.is_none() {
                    let baseline = if self.auto_grid {
                        (ViewMode::Details, self.last_zoom[0])
                    } else {
                        (self.view_mode(), self.zoom)
                    };
                    self.view_before_layout = Some(baseline);
                }
                if let Some(mode) = saved_view {
                    self.set_view_mode(mode, cx);
                    if !matches!(mode, ViewMode::List | ViewMode::Columns | ViewMode::Timeline)
                        && let Some(z) = saved_zoom
                    {
                        self.set_zoom(z, cx);
                    }
                } else if let Some(z) = saved_zoom {
                    let mode = match level_at(z).kind {
                        ViewKind::Details => ViewMode::Details,
                        ViewKind::Tiles => ViewMode::Cards,
                        _ => ViewMode::Grid,
                    };
                    self.set_view_mode(mode, cx);
                    self.set_zoom(z, cx);
                }
            } else if let Some((mode, z)) = self.view_before_layout.take() {
                self.set_view_mode(mode, cx);
                if !matches!(mode, ViewMode::List | ViewMode::Columns | ViewMode::Timeline) {
                    self.set_zoom(z, cx);
                }
            }
            self.restoring_layout = false;
        }
        let had_cache = cached.is_some();
        if let Some(entries) = cached {
            self.loading = false;
            self.error = None;
            self.offline_banner = None;
            self.refresh_git(cx);
            self.listing.entries = entries;
            let select = self.pending_select.take();
            let last_row = self.last_row.take();
            // A big folder is sorted on a worker here too. If the quiet
            // refresh below comes first, its rebuild takes over this goal.
            self.after_rebuild(select, last_row, true, true, true, cx);
            self.compute_sizes(cx);
            self.shown += 1;
            self.adapt_timeline(cx);
            self.adapt_view(cx);
            cx.emit(PaneEvent::Listed);
            // The folder is open; the quiet refresh keeps cursor and selection.
            self.fresh = false;
            self.reveal = false;
        }
        let is_net = parsed_loc.caps().has(crate::location::LocationCaps::NETWORK)
            || (parsed_loc.is_on_disk() && fs::is_network(&path));
        self.sizes_local = !is_net;
        let bg_path = path.clone();
        let listing = cx.background_spawn(async move {
            let probed = crate::location::Location::probe(&bg_path);
            let res = match fs::list_dir(&bg_path) {
                Ok(entries) => {
                    if is_net {
                        crate::netcache::save(&bg_path, &entries);
                    }
                    Ok((entries, None))
                }
                Err(err) => {
                    if is_net && let Some(cached) = crate::netcache::load(&bg_path) {
                        let (entries, banner) = cached.into_listing();
                        Ok((entries, Some(banner)))
                    } else {
                        Err(err)
                    }
                }
            };
            (probed, res)
        });
        let load_path = path;
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let (probed, result) = listing.await;
            let _ = this.update(cx, |this, cx| {
                if crate::util::path_eq(&this.path, &load_path) {
                    this.loc = probed;
                    this.archive_drops_enabled = this.loc.is_on_disk();
                }
                if had_cache {
                    // Cached rows are on screen: refresh quietly, keeping the
                    // cursor and selection.
                    this.apply_quiet_listing(&load_path, result, cx);
                } else {
                    this.apply_listing(result, cx);
                }
            });
        }));
        self.watch(cx);
        self.watch_trash(cx);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn apply_listing(
        &mut self,
        result: std::io::Result<(Vec<Entry>, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        self.clear_hover_card(cx);
        self.hovered_row = None;
        if self.fresh {
            self.marks.clear();
            self.listing.dir_sizes.clear();
        }
        self.refresh_git(cx);
        let entries = match result {
            Ok((entries, None)) => {
                self.error = None;
                self.offline_banner = None;
                entries
            }
            Ok((entries, Some(banner))) => {
                self.error = None;
                self.offline_banner = Some(banner);
                entries
            }
            Err(e) => {
                // If the currently open local directory was deleted or moved away,
                // automatically step up to the nearest still-existing ancestor.
                if e.kind() == std::io::ErrorKind::NotFound
                    && !self.is_search()
                    && self.loc.is_on_disk()
                    && !fs::is_network(&self.path)
                    && !fs::archive::is_inside(&self.path)
                {
                    let gone = self.path.clone();
                    let gone_bg = gone.clone();
                    cx.spawn(async move |this, cx| {
                        let fallback = cx
                            .background_spawn(async move {
                                gone_bg.ancestors().skip(1).find(|p| p.is_dir()).map(Path::to_path_buf)
                            })
                            .await;
                        if let Some(parent) = fallback {
                            let _ = this.update(cx, |this, cx| {
                                if this.path == gone {
                                    this.path = parent.clone();
                                    this.load(parent, true, cx);
                                    cx.emit(PaneEvent::Changed);
                                }
                            });
                        }
                    })
                    .detach();
                }
                self.offline_banner = None;
                self.error = Some(trf("Не удалось открыть {}: {}", &[&self.path.display(), &crate::i18n::say(&e)]));
                Vec::new()
            }
        };
        if self.loc.is_trash() && self.error.is_none() {
            self.trash_sig = Some(crate::trash::signature_of_entries(&entries));
        }
        self.listing.entries = Arc::new(entries);
        let select = self.pending_select.take();
        let last_row = self.last_row.take();
        let (fresh, reveal) = (self.fresh, self.reveal);
        self.after_rebuild(select, last_row, fresh, reveal, fresh, cx);
        self.compute_sizes(cx);
        if fresh {
            self.shown += 1;
            self.adapt_timeline(cx);
            self.adapt_view(cx);
        }
        cx.emit(PaneEvent::Listed);
        if std::mem::take(&mut self.dirty_watch) {
            self.reload(cx);
        }
    }

    /// Applies a fresh read of a folder that was shown at once from the
    /// read-ahead cache: keep the cursor and selection instead of treating the
    /// listing as a newly opened folder.
    fn apply_quiet_listing(
        &mut self,
        path: &Path,
        result: std::io::Result<(Vec<Entry>, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        if !crate::util::path_eq(&self.path, path) || self.search.is_some() {
            return;
        }
        match result {
            Ok((entries, banner)) => {
                self.loading = false;
                self.error = None;
                self.offline_banner = banner;
                let keep = self.cursor_entry().map(|e| e.key());
                let last_row = self.cursor;
                if self.loc.is_trash() && self.error.is_none() {
                    self.trash_sig = Some(crate::trash::signature_of_entries(&entries));
                }
                self.listing.entries = Arc::new(entries);
                self.after_rebuild(keep, last_row, false, false, false, cx);
                self.compute_sizes(cx);
                cx.emit(PaneEvent::Listed);
            }
            Err(e) => {
                self.loading = false;
                self.apply_listing(Err(e), cx);
            }
        }
    }

    /// Rebuilds rows and restores selection and cursor after any change to
    /// the entries, the filter or the hidden-files flag.
    fn after_rebuild(
        &mut self,
        cursor_name: Option<String>,
        fallback_row: Option<usize>,
        select_first: bool,
        reveal: bool,
        fresh: bool,
        cx: &mut Context<Self>,
    ) {
        let goal = self.rebuild_goal(cursor_name, fallback_row, select_first, reveal, fresh);
        self.start_rebuild(goal, cx);
    }

    /// Collects what the next rebuild has to do, including what one still in
    /// flight had to; that one is dropped.
    fn rebuild_goal(
        &mut self,
        cursor_name: Option<String>,
        fallback_row: Option<usize>,
        select_first: bool,
        reveal: bool,
        fresh: bool,
    ) -> RebuildGoal {
        let seen = self.cursor_mark();
        let mut goal =
            RebuildGoal { cursor_name, fallback_row, select_first, reveal, fresh, seen, moved: false };
        if let Some(job) = self._rebuild_task.take() {
            goal.supersede(job.goal);
        }
        goal
    }

    /// The cursor as the user sees it now.
    fn cursor_mark(&self) -> CursorMark {
        // Not `cursor_entry`: a watcher patch empties `view` for a moment.
        let l = &self.listing;
        let entry = self.cursor.and_then(|r| l.rows.get(r)).and_then(|&i| l.view.get(i));
        CursorMark { key: entry.map(|e| e.key()), row: self.cursor, sel_rev: self.sel_rev }
    }

    fn start_rebuild(&mut self, mut goal: RebuildGoal, cx: &mut Context<Self>) {
        self.rebuild_rev = self.rebuild_rev.wrapping_add(1);
        self.rows_lag = false;
        let tags = self.tag_store_for_filter(cx);
        if self.listing.entries.len() < ASYNC_REBUILD_MIN {
            self._rebuild_task = None;
            goal.settle(self.cursor_mark());
            self.listing.rebuild_with(self.freeze_order, &self.path, tags);
            self.finish_rebuild(goal, cx);
            return;
        }
        // Big folder: sort on a worker; the rows on screen stay until then.
        let rev = self.rebuild_rev;
        let input = self.listing.input(self.freeze_order, &self.path, tags);
        let task = cx.spawn(async move |this, cx| {
            let out = cx.background_spawn(async move { compute_rows(input) }).await;
            let _ = this.update(cx, |this, cx| {
                // A newer rebuild was asked for: this result is stale.
                if this.rebuild_rev != rev {
                    return;
                }
                let Some(RebuildJob { mut goal, .. }) = this._rebuild_task.take() else { return };
                // The old rows stayed usable meanwhile: keep the cursor where
                // the user has moved it.
                goal.settle(this.cursor_mark());
                this.listing.apply(out);
                this.finish_rebuild(goal, cx);
                if this.rows_lag {
                    let keep = this.cursor_entry().map(|e| e.key());
                    this.after_rebuild(keep, None, false, false, false, cx);
                }
            });
        });
        self._rebuild_task = Some(RebuildJob { goal, waiting: false, _task: task });
    }

    /// Search hits were added. They come faster than a long list is sorted, so
    /// a sort in flight is let to finish: starting over with every batch would
    /// leave the rows on screen unchanged until the search ends.
    fn after_more_entries(&mut self, keep: Option<String>, cx: &mut Context<Self>) {
        if self._rebuild_task.as_ref().is_some_and(|job| !job.waiting) {
            self.rows_lag = true;
        } else {
            self.after_rebuild(keep, None, false, false, false, cx);
        }
    }

    /// Starts the rebuild after `delay`, unless another one comes first.
    fn rebuild_later(&mut self, goal: RebuildGoal, delay: Duration, cx: &mut Context<Self>) {
        self.rebuild_rev = self.rebuild_rev.wrapping_add(1);
        let rev = self.rebuild_rev;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.rebuild_rev == rev {
                    this.flush_filter(cx);
                }
            });
        });
        self._rebuild_task = Some(RebuildJob { goal, waiting: true, _task: task });
    }

    /// The folder's first rows are still being sorted: nothing to show yet,
    /// which does not mean that the folder is empty.
    fn first_rows_pending(&self) -> bool {
        self._rebuild_task.is_some() && self.listing.view.is_empty() && !self.listing.entries.is_empty()
    }

    /// Restores selection and cursor on freshly rebuilt rows.
    fn finish_rebuild(&mut self, goal: RebuildGoal, cx: &mut Context<Self>) {
        let RebuildGoal { cursor_name, fallback_row, select_first, reveal, fresh, moved, .. } = goal;
        self.rows_rev = self.rows_rev.wrapping_add(1);
        // Selection keys are names, or full paths for search results: the
        // index of the rows has them all already.
        let index = &self.listing.row_index;
        self.selected.retain(|key| index.contains_key(key) && key != PARENT_ROW_NAME);
        if self.inline_rename.as_ref().is_some_and(|r| {
            !crate::util::path_eq(&self.path, &r.dir) || (!self.loading && !index.contains_key(&r.key))
        }) {
            self.drop_inline_rename(cx);
        }

        let count = self.listing.rows.len();
        let found = cursor_name.and_then(|name| self.listing.row_of(&name));
        let kept = found.or_else(|| fallback_row.map(|r| r.min(count.saturating_sub(1))));
        let mut row = kept.or(select_first.then_some(0)).filter(|_| count > 0);
        // Never park the fresh cursor on the synthetic ".." row: the first
        // real item is what the user expects to work with after opening.
        if found.is_none()
            && let Some(r) = row
            && self.listing.entry(r).is_some_and(is_parent_entry)
        {
            row = (r + 1 < count).then_some(r + 1);
        }
        // Keep the user's selection as is (also an empty one) unless the cursor
        // entry is gone (deleted, filtered out) or a folder was just opened.
        // What the user selected while the rows were being sorted also stays.
        let picked = moved && !self.selected.is_empty();
        let reset = !picked && (found.is_none() || (fresh && self.selected.is_empty()));
        // A Shift range starts at the cursor's item, wherever its row is now.
        let anchored = self.anchor == self.cursor;
        self.cursor = row;
        if reset || anchored || self.anchor.is_none_or(|a| a >= count) {
            self.anchor = row;
        }
        if let Some(r) = row {
            if reset {
                self.selected.clear();
                // A folder just opened: the cursor waits on the first row
                // without selecting it.
                if kept.is_some()
                    && let Some(e) = self.listing.entry(r)
                    && !is_parent_entry(e)
                {
                    self.selected.insert(e.key());
                }
                self.cursor_shown = !self.selected.is_empty();
            }
            // Skip auto-reveal when spring-back is about to restore the saved
            // scroll offset so GPUI does not queue a competing `scroll_to_item`.
            let restoring_spring = self
                .pending_spring_restore
                .as_ref()
                .is_some_and(|sr| sr.load_gen == self.load_gen && crate::util::path_eq(&sr.dir, &self.path));
            // The first row of the listing is not the top of a timeline.
            if !restoring_spring && reveal && (self.cursor_shown || !self.in_timeline()) {
                self.reveal_row(r, cx);
            }
        }
        if self.pending_spring_restore.is_some() {
            self.apply_pending_spring_restore(cx);
        }
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }


    fn set_filter(&mut self, filter: String, cx: &mut Context<Self>) {
        let keep = self.cursor_entry().map(|e| e.key());
        self.listing.filter = filter;
        self.after_rebuild(keep, None, true, true, false, cx);
    }

    /// The filter field changed: small folders follow every key, big ones wait
    /// for a pause in typing.
    fn filter_typed(&mut self, filter: String, cx: &mut Context<Self>) {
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
    fn flush_filter(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self._rebuild_task.take_if(|job| job.waiting) {
            self.start_rebuild(job.goal, cx);
        }
    }

    /// The tag store to snapshot for a rebuild, only when tags are enabled (or
    /// exist) and the filter actually has `tag:` tokens.
    fn tag_store_for_filter(&self, cx: &App) -> Option<folderfox_core::tags::TagStore> {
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

    /// Sidebar tag click: sets the filter to `tag:<id>` (or clears it when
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
    fn render_empty_hint(&self, empty: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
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

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    // ---- selection --------------------------------------------------------

    fn cursor_entry(&self) -> Option<&Entry> {
        self.cursor.and_then(|r| self.listing.entry(r))
    }

    fn is_selected(&self, row: usize) -> bool {
        self.listing.entry(row).is_some_and(|e| self.selected.contains(e.key_ref().as_ref()))
    }

    /// Selected entries in display order. Costs the size of the selection,
    /// not of the folder: it runs on every frame (status bar, drag payload).
    pub(crate) fn selected_entries(&self) -> Vec<&Entry> {
        let l = &self.listing;
        let mut rows: Vec<usize> = self.selected.iter().filter_map(|k| l.row_index.get(k).copied()).collect();
        rows.sort_unstable();
        rows.into_iter().filter_map(|r| l.entry(r)).filter(|e| !is_parent_entry(e)).collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        // Never expose the synthetic ".." parent row as a file target: it is
        // not a real item and must not reach copy, move, delete or drag-out.
        self.selected_entries()
            .into_iter()
            .filter(|e| !is_parent_entry(e))
            .map(|e| self.entry_path(e))
            .collect()
    }

    /// A comparable local file: not a directory, a plain on-disk location
    /// (not Cloud, Trash, GVfs, Shell, Recent, downloads/pages or an archive entry).
    pub(crate) fn is_comparable_local_file(&self, path: &Path, is_dir: bool) -> bool {
        !is_dir
            && !matches!(self.loc, crate::location::Location::ArchiveEntry { .. })
            && crate::location::Location::parse(path).is_on_disk()
    }

    /// Up to `max` selected non-directory local paths (purely from cached
    /// listing entries, zero filesystem syscalls on the UI thread).
    pub fn selected_local_files(&self, max: usize) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in self.selected_entries() {
            let path = self.entry_path(e);
            if self.is_comparable_local_file(&path, e.is_dir) {
                out.push(path);
                if out.len() == max {
                    break;
                }
            }
        }
        out
    }

    /// Cached `Arc<[PathBuf]>` for per-frame drag handlers — avoids O(K log K)
    /// sorting and K heap allocations on every repaint when thousands of items are selected.
    pub(super) fn selected_paths_arc(&mut self) -> Arc<[PathBuf]> {
        if let Some(cached) = &self.sel_paths_cache {
            return cached.clone();
        }
        let arc: Arc<[PathBuf]> = Arc::from(self.selected_paths());
        self.sel_paths_cache = Some(arc.clone());
        arc
    }

    /// Remembers a multi-selection that is about to be collapsed so the inline
    /// pill can bring it back.
    fn remember_selection_before_collapse(&mut self) {
        let paths = self.selected_paths();
        if paths.len() >= 2 {
            let keys: HashSet<String> = paths.iter().map(|p| crate::util::path_key(p)).collect();
            self.last_dropped_selection = Some((self.path.clone(), paths, keys));
            self.restorable_cache.set(None);
        }
    }

    /// Number of currently visible items of the last dropped multi-selection.
    /// Cached by `rows_rev` so `render()` stays O(1) and in-place edits or
    /// filter changes always invalidate the cached count.
    pub fn restorable_selection_count(&self) -> usize {
        let Some((dir, _, keys)) = &self.last_dropped_selection else { return 0 };
        if !crate::util::path_eq(dir, &self.path) {
            return 0;
        }
        if let Some((rev, count)) = self.restorable_cache.get()
            && rev == self.rows_rev
        {
            return count;
        }
        let count = self
            .listing
            .rows
            .iter()
            .filter_map(|&idx| self.listing.view.get(idx))
            .filter(|e| !is_parent_entry(e) && keys.contains(&crate::util::path_key(&self.entry_path(e))))
            .count();
        self.restorable_cache.set(Some((self.rows_rev, count)));
        count
    }

    /// Re-selects every still-present item of the last dropped multi-selection.
    pub fn restore_dropped_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((dir, paths, _)) = self.last_dropped_selection.take() else { return false };
        self.restorable_cache.set(None);
        if !crate::util::path_eq(&dir, &self.path) {
            return false;
        }
        let restored = self.restore_paths_into_selection(&paths);
        if restored > 0 {
            cx.emit(PaneEvent::SelectionChanged);
            cx.notify();
            true
        } else {
            cx.notify();
            false
        }
    }

    /// Selects the listing entries matching `paths`, putting cursor/anchor on
    /// the first one. Runs in O(N + M) using a normalized `path_key` set.
    fn restore_paths_into_selection(&mut self, paths: &[PathBuf]) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let wanted: HashSet<String> = paths.iter().map(|p| crate::util::path_key(p)).collect();
        let rows: Vec<(usize, String)> = self
            .listing
            .view
            .iter()
            .filter(|e| !is_parent_entry(e))
            .filter(|e| wanted.contains(&crate::util::path_key(&self.entry_path(e))))
            .filter_map(|e| {
                let key = e.key();
                self.listing.row_index.get(&key).map(|&row| (row, key))
            })
            .collect();
        if rows.is_empty() {
            return 0;
        }
        let first = rows.iter().map(|(row, _)| *row).min().unwrap_or(0);
        self.selected = rows.into_iter().map(|(_, key)| key).collect();
        self.cursor = Some(first);
        self.anchor = Some(first);
        self.cursor_shown = true;
        self.refresh_sel_stats();
        self.selected.len()
    }

    fn apply_pending_spring_restore(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(restore) = self.pending_spring_restore.take() else { return false };
        if restore.load_gen != self.load_gen || !crate::util::path_eq(&restore.dir, &self.path) {
            return false;
        }
        let restored = self.restore_paths_into_selection(&restore.selected_paths);
        let handle = self.scroll.0.borrow().base_handle.clone();
        handle.set_offset(restore.scroll_offset);
        if restored > 0 {
            cx.emit(PaneEvent::SelectionChanged);
        }
        true
    }

    /// Moves the cursor to `row`. With `extend`, selects the range from the
    /// anchor (Shift); otherwise selects only that row.
    fn set_cursor(&mut self, row: usize, extend: bool, cx: &mut Context<Self>) {
        let count = self.listing.rows.len();
        if count == 0 {
            return;
        }
        self.cursor_shown = true;
        let row = row.min(count - 1);
        if extend {
            let anchor = *self.anchor.get_or_insert(self.cursor.unwrap_or(row));
            let (a, b) = if anchor <= row { (anchor, row) } else { (row, anchor) };
            let rows = if self.in_timeline() { self.timeline_between(a, b) } else { (a..=b).collect() };
            self.selected = rows
                .into_iter()
                .filter_map(|r| self.listing.entry(r))
                .filter(|e| !is_parent_entry(e))
                .map(|e| e.key())
                .collect();
        } else {
            self.remember_selection_before_collapse();
            self.anchor = Some(row);
            self.selected.clear();
            if let Some(e) = self.listing.entry(row)
                && !is_parent_entry(e)
            {
                self.selected.insert(e.key());
            }
        }
        self.cursor = Some(row);
        self.refresh_sel_stats();
        self.reveal_row(row, cx);
        self.schedule_read_ahead(Some(row), cx);
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    /// Scrolls just enough to show `row`.
    fn reveal_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.in_timeline() {
            self.timeline_reveal(row, cx);
            return;
        }
        self.ensure_grid_lines();
        let line = self.line_of(row);
        self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
    }

    /// List bounds and scroll offset (window coordinates).
    fn list_geometry(&self) -> (Bounds<Pixels>, Point<Pixels>) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        (handle.bounds(), handle.offset())
    }

    /// Where to click a Details row (window coordinates).
    #[cfg(test)]
    pub(crate) fn row_point(&self, row: usize) -> Point<Pixels> {
        let (b, off) = self.list_geometry();
        point(b.origin.x + off.x + px(50.), b.origin.y + off.y + px(self.row_height() * (row as f32 + 0.5)))
    }

    fn list_top_pad(&self) -> Pixels {
        if self.level().kind != ViewKind::Details || self.special.is_some() {
            crate::ui::s(4.)
        } else {
            px(0.)
        }
    }

    fn to_content(&self, pos: Point<Pixels>) -> Point<Pixels> {
        let (b, off) = self.list_geometry();
        point(pos.x - b.origin.x - off.x, pos.y - b.origin.y - off.y - self.list_top_pad())
    }

    fn arm_band(&mut self, pos: Point<Pixels>, ctrl: bool, shift: bool) {
        let at = self.to_content(pos);
        let base = self.selected.iter().cloned().collect();
        self.band = Some(Band { start: at, cur: at, base, ctrl, shift, live: false });
    }

    fn drag_band(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let (b, off) = self.list_geometry();
        // Near or past the top/bottom edge: scroll the list along.
        let edge = crate::ui::s(24.);
        let dy = if pos.y < b.origin.y + edge {
            pos.y - (b.origin.y + edge)
        } else if pos.y > b.origin.y + b.size.height - edge {
            pos.y - (b.origin.y + b.size.height - edge)
        } else {
            px(0.)
        };
        if dy != px(0.) {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let max = handle.max_offset().y;
            let y = (off.y - dy * 0.5).min(px(0.)).max(-max);
            handle.set_offset(point(off.x, y));
        }
        let cur = self.to_content(pos);
        let Some(band) = self.band.as_mut() else { return };
        band.cur = cur;
        if !band.live {
            let d = band.cur - band.start;
            if f32::from(d.x).abs() < 4. && f32::from(d.y).abs() < 4. {
                return;
            }
            band.live = true;
            self.pending_collapse = None;
            self.clear_hover_card(cx);
        }
        self.apply_band(cx);
    }

    /// Selects the rows the band touches.
    fn apply_band(&mut self, cx: &mut Context<Self>) {
        let Some(band) = self.band.clone() else { return };
        let (x0, x1) = (band.start.x.min(band.cur.x), band.start.x.max(band.cur.x));
        let (y0, y1) = (band.start.y.min(band.cur.y), band.start.y.max(band.cur.y));
        let level = self.level();
        let row_h = self.row_height();
        let first = (f32::from(y0) / row_h).floor().max(0.) as usize;
        let last = (f32::from(y1) / row_h).floor().max(0.) as usize;
        let mut rows: Vec<usize> = Vec::new();
        if self.in_timeline() {
            rows = self.timeline_band((f32::from(x0), f32::from(x1)), (f32::from(y0), f32::from(y1)));
        } else if level.kind == ViewKind::Details {
            for d in first..=last.min(self.listing.display.len().saturating_sub(1)) {
                if let Some(Disp::Item(row)) = self.listing.display.get(d).copied() {
                    rows.push(row);
                }
            }
        } else {
            let stride = level.cell_w + crate::ui::sf(4.);
            for l in first..=last.min(self.lines.len().saturating_sub(1)) {
                let Some(Line::Items(a, b)) = self.lines.get(l).copied() else { continue };
                for (j, disp) in (a..b).enumerate() {
                    let cx0 = px(crate::ui::sf(4.) + j as f32 * stride);
                    let cx1 = cx0 + px(level.cell_w);
                    if cx1 < x0 || cx0 > x1 {
                        continue;
                    }
                    if let Some(Disp::Item(row)) = self.listing.display.get(disp).copied() {
                        rows.push(row);
                    }
                }
            }
        }
        let in_band: Vec<String> = rows
            .iter()
            .filter_map(|&r| {
                let e = self.listing.entry(r)?;
                (!is_parent_entry(e)).then(|| e.key())
            })
            .collect();
        let sel = apply_band_selection(&band.base, &in_band, band.ctrl, band.shift);
        if sel != self.selected {
            self.selected = sel;
            self.refresh_sel_stats();
            cx.emit(PaneEvent::SelectionChanged);
        }
        if let Some(&r) = rows.last() {
            self.cursor = Some(r);
            self.cursor_shown = true;
        }
        cx.notify();
    }

    fn end_band(&mut self, cx: &mut Context<Self>) {
        if self.band.take().is_some_and(|b| b.live) {
            cx.notify();
        }
    }

    /// Vertical scrollbar over the right edge of the list (table and grid):
    /// always visible when the content does not fit, draggable, a click on the
    /// track jumps there. Colours come from the theme's scrollbar tokens.
    fn render_list_scrollbar(&self) -> AnyElement {
        if !LIST_SCROLLBAR.load(std::sync::atomic::Ordering::Relaxed) {
            return div().into_any_element();
        }
        self.render_list_scrollbar_inner().into_any_element()
    }

    fn render_list_scrollbar_inner(&self) -> impl IntoElement {
        use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
        let track = crate::ui::s(LIST_SCROLL_W);
        Scrollbar::vertical(&self.scroll).id("list-scrollbar").mode(ScrollbarMode::Always).styles(move |st| {
            st.track(|t| t.width(track))
                .track_hover(|t| t.width(track))
                .track_active(|t| t.width(track))
                .thumb(|t| t.width(crate::ui::s(6.)).inset(crate::ui::s(4.)).radius(crate::ui::s(3.)).min_length(crate::ui::s(32.)))
                .thumb_hover(|t| t.width(crate::ui::s(8.)).inset(crate::ui::s(3.)).radius(crate::ui::s(4.)).min_length(crate::ui::s(32.)))
                .thumb_active(|t| t.width(crate::ui::s(8.)).inset(crate::ui::s(3.)).radius(crate::ui::s(4.)).min_length(crate::ui::s(32.)))
        })
    }

    /// Starts middle-button autoscroll with the anchor at `pos`.
    fn start_autoscroll(&mut self, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !AUTOSCROLL.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.band = None;
        self.clear_hover_card(cx);
        self.autoscroll = Some(AutoScroll { anchor: pos, held: true, moved: false, last_tick: Instant::now() });
        self._autoscroll_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let alive = this.update_in(cx, |this, window, cx| this.autoscroll_tick(window, cx));
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn stop_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscroll.take().is_some() {
            self._autoscroll_task = None;
            cx.notify();
        }
    }

    /// The middle button went up: a drag-and-release ends autoscroll, a plain
    /// click leaves it running until the next click.
    fn autoscroll_middle_up(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.autoscroll.as_mut() else { return };
        if !a.held {
            return;
        }
        a.held = false;
        if a.moved {
            self.stop_autoscroll(cx);
        }
    }

    /// One frame of autoscroll; false when it ended.
    fn autoscroll_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut a) = self.autoscroll else { return false };
        if !window.is_window_active() {
            self.stop_autoscroll(cx);
            return false;
        }
        let now = Instant::now();
        let dt = now.duration_since(a.last_tick).as_secs_f32().min(0.1);
        a.last_tick = now;
        let dead = crate::ui::sf(AUTOSCROLL_DEAD);
        let dist = f32::from(window.mouse_position().y - a.anchor.y);
        if a.held && dist.abs() > dead {
            a.moved = true;
        }
        self.autoscroll = Some(a);
        let v = autoscroll_speed(dist, dead);
        if v != 0. {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let off = handle.offset();
            let max = handle.max_offset().y;
            let y = (off.y - px(v * dt)).min(px(0.)).max(-max);
            if y != off.y {
                handle.set_offset(point(off.x, y));
            }
        }
        // The marker's arrows follow the pointer, so repaint every frame.
        cx.notify();
        true
    }

    /// The anchor marker; also holds the window-level listeners that end
    /// autoscroll (any click, Escape, middle release after a drag).
    fn render_autoscroll(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let a = self.autoscroll?;
        let theme = cx.theme();
        let (fg, bg, accent) = (theme.muted_foreground, theme.background, theme.primary);
        let pane = cx.entity();
        let dead = crate::ui::sf(AUTOSCROLL_DEAD);
        // Deferred: painted over rows and the header, which covered it as a
        // plain child of the pane.
        Some(
            deferred(canvas(|_, _, _| (), move |_, _, window, _| {
                window.set_window_cursor_style(CursorStyle::ResizeUpDown);
                let (r, c) = (crate::ui::sf(11.), a.anchor);
                let ring = Bounds::from_corners(point(c.x - px(r), c.y - px(r)), point(c.x + px(r), c.y + px(r)));
                window.paint_quad(quad(ring, px(r), bg.opacity(0.9), px(1.5), fg, BorderStyle::Solid));
                let d = crate::ui::sf(2.);
                let dot = Bounds::from_corners(point(c.x - px(d), c.y - px(d)), point(c.x + px(d), c.y + px(d)));
                window.paint_quad(quad(dot, px(d), fg, px(0.), fg, BorderStyle::Solid));
                // Arrows: the one in the scroll direction is highlighted.
                let dist = f32::from(window.mouse_position().y - a.anchor.y);
                for up in [true, false] {
                    let active = if up { dist < -dead } else { dist > dead };
                    let sign = if up { -1. } else { 1. };
                    let (w, h, gap) = (crate::ui::sf(4.), crate::ui::sf(3.5), crate::ui::sf(5.));
                    let base = c.y + px(sign * gap);
                    let tip = c.y + px(sign * (gap + h));
                    let mut path = gpui_kit::PathBuilder::fill();
                    path.move_to(point(c.x - px(w), base));
                    path.line_to(point(c.x + px(w), base));
                    path.line_to(point(c.x, tip));
                    path.line_to(point(c.x - px(w), base));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, if active { accent } else { fg });
                    }
                }
                window.on_mouse_event({
                    let pane = pane.clone();
                    move |ev: &MouseDownEvent, phase, _, cx| {
                        if phase.capture() {
                            // The click only ends autoscroll; it does not reach the files.
                            pane.update(cx, |p, cx| p.stop_autoscroll(cx));
                            cx.stop_propagation();
                        }
                        let _ = ev;
                    }
                });
                window.on_mouse_event({
                    let pane = pane.clone();
                    move |ev: &MouseUpEvent, phase, _, cx| {
                        if phase.capture() && ev.button == MouseButton::Middle {
                            pane.update(cx, |p, cx| p.autoscroll_middle_up(cx));
                        }
                    }
                });
                window.on_key_event({
                    let pane = pane;
                    move |ev: &KeyDownEvent, phase, _, cx| {
                        if phase.capture() && ev.keystroke.key == "escape" {
                            pane.update(cx, |p, cx| p.stop_autoscroll(cx));
                            cx.stop_propagation();
                        }
                    }
                });
            })
            .absolute()
            .size_full())
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// The band rectangle over the list, clipped to it.
    fn render_band(&self, cx: &App) -> Option<AnyElement> {
        let band = self.band.as_ref().filter(|b| b.live)?;
        let (b, off) = self.list_geometry();
        let top_pad = self.list_top_pad();
        let to_win = |p: Point<Pixels>| point(p.x + b.origin.x + off.x, p.y + b.origin.y + off.y + top_pad);
        let (a, c) = (to_win(band.start), to_win(band.cur));
        let clamp_x = |x: Pixels| x.max(b.origin.x).min(b.origin.x + b.size.width);
        let clamp_y = |y: Pixels| y.max(b.origin.y).min(b.origin.y + b.size.height);
        let origin = point(clamp_x(a.x.min(c.x)), clamp_y(a.y.min(c.y)));
        let corner = point(clamp_x(a.x.max(c.x)), clamp_y(a.y.max(c.y)));
        let rect = Bounds::from_corners(origin, corner);
        let color = cx.theme().primary;
        Some(
            canvas(|_, _, _| (), move |_, _, window, _| {
                window.paint_quad(
                    quad(rect, crate::ui::s(2.), color.opacity(0.12), px(1.), color.opacity(0.7), BorderStyle::Solid),
                );
            })
            .absolute()
            .size_full()
            .into_any_element(),
        )
    }

    /// Mouse gestures (right button held + move). Registers window-level
    /// capture listeners so rows that stop propagation cannot hide the
    /// events, and paints the trail. Without a live gesture the events pass
    /// through untouched and the context menu opens on release as before.
    fn render_gesture(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !crate::gesture::enabled() {
            return None;
        }
        let this = cx.entity();
        Some(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    let e = this.clone();
                    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let hit = hitbox.is_hovered(window);
                        let (button, pos) = (ev.button, ev.position);
                        let swallow = e.update(cx, |pane, cx| pane.gesture_down(button, pos, hit, window, cx));
                        if swallow {
                            cx.stop_propagation();
                        }
                    });
                    let e = this.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let (pressed, pos) = (ev.pressed_button, ev.position);
                        if e.update(cx, |pane, cx| pane.gesture_move(pressed, pos, cx)) {
                            cx.stop_propagation();
                        }
                    });
                    let e = this.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || ev.button != MouseButton::Right {
                            return;
                        }
                        let (swallow, action) = e.update(cx, |pane, cx| pane.gesture_up(cx));
                        if let Some(action) = action {
                            window.dispatch_action(action, cx);
                        }
                        if swallow {
                            cx.stop_propagation();
                        }
                    });
                    let e = this;
                    window.on_key_event(move |ev: &KeyDownEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture
                            && ev.keystroke.key == "escape"
                            && e.update(cx, |pane, cx| pane.gesture_cancel(cx))
                        {
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        )
    }

    /// The gesture trail, painted after (over) everything else in the window:
    /// as a child of the pane it was covered by rows and the header. Opaque,
    /// with points closer than 2 px dropped, so overlapping segments of a
    /// translucent stroke no longer show as a double line.
    fn render_gesture_trail(&self, cx: &App) -> Option<AnyElement> {
        let g = self.gesture.as_ref().filter(|g| g.rec.is_live() && !g.cancelled)?;
        let min = crate::ui::sf(2.);
        let mut trail: Vec<Point<Pixels>> = Vec::with_capacity(g.trail.len());
        for p in &g.trail {
            if trail.last().is_none_or(|l: &Point<Pixels>| {
                f32::from(p.x - l.x).hypot(f32::from(p.y - l.y)) >= min
            }) {
                trail.push(*p);
            }
        }
        if trail.len() < 2 {
            return None;
        }
        let color = cx.theme().primary;
        Some(
            deferred(
                canvas(|_, _, _| (), move |_, _, window, _| {
                    let mut path = PathBuilder::stroke(crate::ui::s(2.5));
                    path.move_to(trail[0]);
                    for p in &trail[1..] {
                        path.line_to(*p);
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                })
                .absolute()
                .size_full(),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// Small label near the pointer with the recognised gesture.
    fn render_gesture_hint(&self, cx: &App) -> Option<AnyElement> {
        let g = self.gesture.as_ref().filter(|g| g.rec.is_live() && !g.cancelled)?;
        let strokes = g.rec.strokes();
        if strokes.is_empty() {
            return None;
        }
        let at = *g.trail.last()?;
        let text = match crate::gesture::lookup(strokes) {
            Some(def) => format!("{}  {}", crate::gesture::arrows(strokes), crate::gesture::label(def)),
            None => crate::gesture::arrows(strokes),
        };
        let theme = cx.theme();
        let card = div()
            .px_2()
            .py_1()
            .rounded_md()
            .text_xs()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .child(text);
        Some(
            deferred(
                anchored()
                    .position(point(at.x + crate::ui::s(16.), at.y + crate::ui::s(20.)))
                    .snap_to_window_with_margin(crate::ui::s(8.))
                    .anchor(Anchor::TopLeft)
                    .child(card),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// Right/left press. Returns true to swallow the event.
    fn gesture_down(
        &mut self,
        button: MouseButton,
        pos: Point<Pixels>,
        hit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match button {
            MouseButton::Right => {
                self.gesture = None;
                if hit && self.ctx_menu.is_none() && self.band.is_none() && self.resizing.is_none() {
                    self.gesture = Some(Gesture {
                        rec: crate::gesture::Recognizer::new(f32::from(pos.x), f32::from(pos.y), crate::ui::scale()),
                        trail: vec![pos],
                        cancelled: false,
                    });
                    self.focus(window, cx);
                }
                false
            }
            MouseButton::Left => match self.gesture.as_mut() {
                Some(g) if g.rec.is_live() => {
                    g.cancelled = true;
                    cx.notify();
                    true
                }
                Some(_) => {
                    self.gesture = None;
                    false
                }
                None => false,
            },
            _ => false,
        }
    }

    /// Pointer move; returns true while a live gesture owns the pointer.
    fn gesture_move(&mut self, pressed: Option<MouseButton>, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(g) = self.gesture.as_mut() else { return false };
        // The button was released outside the window: forget the gesture.
        if pressed.is_none() {
            self.gesture = None;
            cx.notify();
            return false;
        }
        let was_live = g.rec.is_live();
        g.rec.feed(f32::from(pos.x), f32::from(pos.y));
        if !g.rec.is_live() {
            return false;
        }
        let far_enough = g.trail.last().is_none_or(|l| {
            f32::from(l.x - pos.x).hypot(f32::from(l.y - pos.y)) >= crate::ui::sf(3.)
        });
        if far_enough && g.trail.len() < 1024 {
            g.trail.push(pos);
        }
        if !was_live {
            self.clear_hover_card(cx);
        }
        cx.notify();
        true
    }

    /// Right release. Returns (swallow the event, action to run).
    fn gesture_up(&mut self, cx: &mut Context<Self>) -> (bool, Option<Box<dyn Action>>) {
        let Some(g) = self.gesture.take() else { return (false, None) };
        if !g.rec.is_live() {
            return (false, None);
        }
        cx.notify();
        let action = if g.cancelled {
            None
        } else {
            crate::gesture::lookup(g.rec.strokes()).and_then(crate::gesture::make_action)
        };
        (true, action)
    }

    /// Escape during a live gesture: the release will do nothing.
    fn gesture_cancel(&mut self, cx: &mut Context<Self>) -> bool {
        match self.gesture.as_mut() {
            Some(g) if g.rec.is_live() && !g.cancelled => {
                g.cancelled = true;
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// Ctrl+click: toggles one row without touching the rest.
    fn toggle_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.listing.entry(row) else { return };
        if is_parent_entry(entry) {
            return;
        }
        let name = entry.key();
        if !self.selected.remove(&name) {
            self.selected.insert(name);
        }
        self.cursor = Some(row);
        self.cursor_shown = true;
        self.anchor = Some(row);
        self.refresh_sel_stats();
        self.schedule_read_ahead(Some(row), cx);
        cx.emit(PaneEvent::SelectionChanged);
        cx.notify();
    }

    fn move_cursor(&mut self, m: Move, extend: bool, cx: &mut Context<Self>) {
        let count = self.listing.rows.len();
        if count == 0 {
            return;
        }
        // The first key after opening a folder picks the hidden cursor row.
        if !self.cursor_shown && self.selected.is_empty() {
            self.set_cursor(self.cursor.unwrap_or(0), extend, cx);
            return;
        }
        if self.in_timeline() {
            self.set_cursor(self.timeline_target(m, self.cursor), extend, cx);
            return;
        }
        let level = self.level();
        // In grid views up/down move a line of cells, left/right one cell.
        let step = if level.kind == ViewKind::Details { 1 } else { self.cols.max(1) };
        let page = {
            let height = self.scroll.0.borrow().base_handle.bounds().size.height;
            let line_h = px(self.row_height());
            ((height / line_h) as usize).saturating_sub(1).max(1) * step
        };
        let target = match (m, self.cursor) {
            (Move::First, _) => 0,
            (Move::Last, _) => count - 1,
            (_, None) => 0,
            (Move::Prev, Some(c)) => c.saturating_sub(step),
            (Move::Next, Some(c)) => (c + step).min(count - 1),
            (Move::Left, Some(c)) if step > 1 => c.saturating_sub(1),
            (Move::Right, Some(c)) if step > 1 => c + 1,
            (Move::Left | Move::Right, Some(c)) => c,
            (Move::PageUp, Some(c)) => c.saturating_sub(page),
            (Move::PageDown, Some(c)) => c + page,
        };
        self.set_cursor(target, extend, cx);
    }

    // ---- actions ----------------------------------------------------------

    fn open_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.listing.entry(row).cloned() else { return };
        if is_parent_entry(&entry) {
            self.go_up(window, cx);
            return;
        }
        let target = self.entry_path(&entry);
        // A cloud file is downloaded to the cache, then opened.
        if crate::cloud_vfs::is_cloud(&target) {
            if entry.is_dir {
                self.navigate(target, window, cx);
            } else {
                self.fetch_cloud(target, false, window, cx);
            }
            return;
        }
        // Archives on disk open as folders; one inside another archive does not.
        if !entry.is_dir && fs::archive::is_archive_name(&entry.name_lower) {
            self.open_looked_up(target, |p| p.is_file().then(|| p.to_path_buf()), window, cx);
            return;
        }
        // A shortcut to a folder opens inside FolderFox, like in Explorer.
        if !entry.is_dir && entry.ext == "lnk" {
            self.open_looked_up(target, |p| ops::resolve_shortcut(p).filter(|t| t.is_dir()), window, cx);
            return;
        }
        if entry.is_dir {
            self.navigate(target, window, cx);
            return;
        }
        // File-chooser window: a file is the answer, not something to open.
        if crate::picker::try_activate(vec![target.clone()], window, cx) {
            return;
        }
        ops::open_reporting(target, window, cx);
    }

    /// Opens a `.lnk` or an archive: the folder `find` gives for it in this
    /// pane, anything else with the system. `find` runs off the window's
    /// thread: the file may lie on a share that no longer answers.
    fn open_looked_up(
        &mut self,
        link: PathBuf,
        find: fn(&Path) -> Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Clicked again while it is looked up: do not tie up another worker.
        if !self.links_opening.insert(link.clone()) {
            return;
        }
        let (from, search) = (self.path.clone(), self.search.clone());
        let lookup = cx.background_spawn({
            let link = link.clone();
            async move { find(&link) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let folder = lookup.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.links_opening.remove(&link);
                let still_here = crate::util::path_eq(&this.path, &from) && this.search == search;
                match shortcut_action(folder, still_here, crate::picker::active()) {
                    ShortcutAction::Enter(folder) => this.navigate(folder, window, cx),
                    ShortcutAction::Launch => {
                        // File-chooser window: the file is the answer.
                        if !crate::picker::try_activate(vec![link.clone()], window, cx) {
                            ops::open_reporting(link, window, cx);
                        }
                    }
                    ShortcutAction::Ignore => {}
                }
            });
        })
        .detach();
    }

    /// Downloads a cloud file into the cache (a job of the progress panel),
    /// then opens it, or shows it in Quick Look when `look`.
    fn fetch_cloud(&mut self, path: PathBuf, look: bool, window: &mut Window, cx: &mut Context<Self>) {
        let outcome = ops::cloud_fetch_job(path);
        cx.spawn_in(window, async move |_, cx| {
            let result = outcome.await;
            let _ = cx.update(|window, cx| match result {
                Ok(Ok(local)) if look => {
                    if let Ok(exe) = std::env::current_exe()
                        && let Ok(mut child) = std::process::Command::new(exe).arg("--look").arg(&local).spawn()
                    {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                }
                Ok(Ok(local)) => {
                    ops::open_reporting(local, window, cx);
                }
                Ok(Err(e)) if e == tr("отменено") => {}
                Ok(Err(e)) => window.push_notification(crate::i18n::say(&e), cx),
                Err(_) => {}
            });
        })
        .detach();
    }

    pub(crate) fn on_open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let selected: Vec<Entry> = self.selected_entries().into_iter().cloned().collect();
        if selected.len() <= 1 {
            // One item, or nothing selected: open the cursor row (if shown).
            if let Some(row) = self.cursor.filter(|_| self.cursor_shown || !selected.is_empty()) {
                self.open_row(row, window, cx);
            }
        } else {
            // Several: open the files with their apps, skip folders.
            let files: Vec<PathBuf> =
                selected.iter().filter(|e| !e.is_dir).map(|e| self.entry_path(e)).collect();
            if crate::picker::active() {
                if files.iter().any(|f| crate::cloud_vfs::is_cloud(f)) {
                    for f in files {
                        self.fetch_cloud(f, false, window, cx);
                    }
                    return;
                }
                if crate::picker::try_activate(files.clone(), window, cx) {
                    return;
                }
            }
            ops::open_all_reporting(files, window, cx);
        }
    }

    fn on_go_up(&mut self, _: &GoUp, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.go_up(window, cx);
    }

    fn on_go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        self.go_back(window, cx);
    }

    fn on_go_forward(&mut self, _: &GoForward, window: &mut Window, cx: &mut Context<Self>) {
        self.go_forward(window, cx);
    }

    fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.reload(cx);
    }

    fn on_toggle_hidden(&mut self, _: &ToggleHidden, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_hidden(cx);
    }

    fn on_toggle_freeze_order(&mut self, _: &ToggleFreezeOrder, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_freeze_order(cx);
    }

    /// Keeps the current row order on watcher patches (freeze) or returns to
    /// the active sort order.
    pub fn toggle_freeze_order(&mut self, cx: &mut Context<Self>) {
        self.set_freeze_order(!self.freeze_order, cx);
    }

    #[cfg(test)]
    pub fn is_order_frozen(&self) -> bool {
        self.freeze_order
    }

    fn set_freeze_order(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.freeze_order == on {
            return;
        }
        self.freeze_order = on;
        let keep = self.cursor_entry().map(|e| e.key());
        let fallback = self.cursor;
        if on {
            // Rewrite the entry order to the order currently on screen so the
            // frozen rebuild (which skips sorting) keeps every row in place.
            let mut rank: HashMap<String, usize> = HashMap::with_capacity(self.listing.rows.len());
            for (pos, &i) in self.listing.rows.iter().enumerate() {
                if let Some(e) = self.listing.view.get(i) {
                    rank.entry(e.key()).or_insert(pos);
                }
            }
            let mut entries = self.listing.entries.as_ref().clone();
            entries.sort_by_key(|e| rank.get(&e.key()).copied().unwrap_or(usize::MAX));
            self.listing.entries = Arc::new(entries);
        }
        self.after_rebuild(keep, fallback, false, false, false, cx);
        cx.emit(PaneEvent::Changed);
    }

    /// Records watcher-changed names for the "changing now" badge and keeps
    /// repainting until they expire.
    fn record_changing_now(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        if names.is_empty() {
            return;
        }
        let now = Instant::now();
        for name in names {
            note_changing_now(&mut self.changing_now, name, now);
        }
        self._changing_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let keep_going = this.update(cx, |this, cx| {
                    if prune_changing_now(&mut this.changing_now, Instant::now()) {
                        cx.notify();
                    }
                    !this.changing_now.is_empty()
                });
                if !keep_going.unwrap_or(false) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn active_changing_now(&self) -> Vec<String> {
        active_changing_names_at(&self.changing_now, Instant::now())
    }

    fn is_read_ahead_dir(&self, path: &Path) -> bool {
        let loc = crate::location::Location::parse(path);
        loc.is_on_disk() && !fs::is_network(path) && fs::archive::split(path).is_none()
    }

    /// Debounced background pre-read of the folder under the hover or cursor.
    fn schedule_read_ahead(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let target = row
            .and_then(|r| self.listing.entry(r))
            .filter(|e| e.is_dir && !e.link && !is_parent_entry(e) && !self.in_trash())
            .map(|e| self.entry_path(e))
            .filter(|p| self.is_read_ahead_dir(p));
        let target = target.filter(|_| self.is_read_ahead_dir(&self.path));
        if target == self.read_ahead_target {
            return;
        }
        self.read_ahead_target = target.clone();
        self._read_ahead_task = None;
        let Some(path) = target else { return };
        if read_ahead_peek(&path) {
            return;
        }
        self._read_ahead_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(READ_AHEAD_DELAY).await;
            let still = this
                .update(cx, |this, _| this.read_ahead_target.as_deref() == Some(path.as_path()))
                .unwrap_or(false);
            if !still {
                return;
            }
            let read_path = path.clone();
            let entries = cx.background_spawn(async move { fs::list_dir(&read_path).ok() }).await;
            if let Some(entries) = entries {
                let _ = this.update(cx, |this, _| {
                    if this.read_ahead_target.as_deref() == Some(path.as_path()) {
                        read_ahead_put(&path, entries);
                    }
                });
            }
        }));
    }

    fn cancel_read_ahead_for(&mut self, path: &Path) {
        if self.read_ahead_target.as_deref() == Some(path) {
            self.read_ahead_target = None;
            self._read_ahead_task = None;
        }
    }

    /// Flips the "hidden files" setting; every pane follows it (`sync_hidden`).
    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        let general = crate::settings::General::get(cx);
        let next = crate::settings::General { show_hidden: !general.show_hidden, ..general };
        crate::settings::set_general(next, cx);
    }

    /// Applies the "hidden files" setting when it changed.
    fn sync_hidden(&mut self, cx: &mut Context<Self>) {
        let general = crate::settings::General::get(cx);
        // Localized names come with the listing: read it again.
        if std::mem::replace(&mut self.localized, general.localized_names) != general.localized_names {
            self.reload(cx);
        }
        let (on, system) = (general.show_hidden, general.show_system);
        let parent_row = self.wants_parent_row(cx);
        if self.listing.show_hidden != on || self.listing.show_system != system || self.listing.parent_row != parent_row {
            let keep = self.cursor_entry().map(|e| e.key());
            self.listing.show_hidden = on;
            self.listing.show_system = system;
            self.listing.parent_row = parent_row;
            self.after_rebuild(keep, None, true, true, false, cx);
        }
    }

    fn on_select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Prev, false, cx);
    }
    fn on_select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Next, false, cx);
    }
    fn on_select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::First, false, cx);
    }
    fn on_select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Last, false, cx);
    }
    fn on_select_page_up(&mut self, _: &SelectPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageUp, false, cx);
    }
    fn on_select_page_down(&mut self, _: &SelectPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageDown, false, cx);
    }
    fn on_extend_prev(&mut self, _: &ExtendPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Prev, true, cx);
    }
    fn on_extend_next(&mut self, _: &ExtendNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Next, true, cx);
    }
    fn on_extend_first(&mut self, _: &ExtendFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::First, true, cx);
    }
    fn on_extend_last(&mut self, _: &ExtendLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Last, true, cx);
    }
    fn on_extend_page_up(&mut self, _: &ExtendPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageUp, true, cx);
    }
    fn on_extend_page_down(&mut self, _: &ExtendPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::PageDown, true, cx);
    }

    fn on_select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Left, false, cx);
    }
    fn on_select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Right, false, cx);
    }
    fn on_extend_left(&mut self, _: &ExtendLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Left, true, cx);
    }
    fn on_extend_right(&mut self, _: &ExtendRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(Move::Right, true, cx);
    }

    fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = self
            .listing
            .rows
            .iter()
            .filter_map(|&i| self.listing.view.get(i))
            .filter(|e| !is_parent_entry(e))
            .map(|e| e.key())
            .collect();
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn on_invert_selection(&mut self, _: &InvertSelection, _: &mut Window, cx: &mut Context<Self>) {
        let prev = std::mem::take(&mut self.selected);
        self.selected = self
            .listing
            .rows
            .iter()
            .filter_map(|&i| self.listing.view.get(i))
            .filter(|e| !is_parent_entry(e))
            .map(|e| e.key())
            .filter(|k| !prev.contains(k))
            .collect();
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn on_select_same_ext(&mut self, _: &SelectSameExt, _: &mut Window, cx: &mut Context<Self>) {
        let anchor = self
            .cursor
            .and_then(|r| self.listing.entry(r))
            .or_else(|| self.selected_entries().into_iter().next());
        let Some(anchor) = anchor else { return };
        if is_parent_entry(anchor) {
            return;
        }
        let want_dir = anchor.is_dir;
        let want_ext = anchor.ext.to_lowercase();
        self.selected = self
            .listing
            .rows
            .iter()
            .filter_map(|&i| self.listing.view.get(i))
            .filter(|e| !is_parent_entry(e))
            .filter(|e| {
                if want_dir {
                    e.is_dir
                } else {
                    !e.is_dir && e.ext.to_lowercase() == want_ext
                }
            })
            .map(|e| e.key())
            .collect();
        self.refresh_sel_stats();
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    fn on_copy_names(&mut self, _: &CopyNames, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = self.selected_entries().into_iter().map(|e| e.name.clone()).collect();
        if names.is_empty() {
            return;
        }
        let multi = names.len() > 1;
        cx.write_to_clipboard(ClipboardItem::new_string(names.join("\n")));
        window.push_notification(if multi { tr("Имена скопированы") } else { tr("Имя скопировано") }, cx);
    }

    fn on_clear_selection(&mut self, _: &ClearSelection, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_ghost_drop(cx);
        if self.inline_rename.is_some() {
            self.cancel_inline_rename(window, cx);
            return;
        }
        // Escape during a drag only cancels the drag.
        if cx.has_active_drag() {
            self.cancel_drag(window, cx);
            return;
        }
        // Escape first ends middle-button autoscroll.
        if self.autoscroll.is_some() {
            self.stop_autoscroll(cx);
            return;
        }
        // Nothing selected: Escape drops the folder's filter, so it can be
        // reset without the mouse (the status bar says so).
        if !self.typeahead.is_empty() {
            self.typeahead.clear();
            self.typeahead_miss = false;
            cx.notify();
            return;
        }
        // First Escape resets an active folder filter immediately (matching
        // the status-bar hint "Esc — сбросить"), even when a row is selected.
        if !self.listing.filter.is_empty() || self.listing.spec.is_active() {
            self.reset_filter(window, cx);
            return;
        }
        if !self.selected.is_empty() {
            self.remember_selection_before_collapse();
            self.selected.clear();
            self.refresh_sel_stats();
            cx.emit(PaneEvent::SelectionChanged);
            cx.notify();
            return;
        }
        if self.search.is_some() {
            self.leave_search(cx);
            cx.emit(PaneEvent::Changed);
            cx.notify();
            return;
        }
        // Let enclosing containers (e.g. File Chooser `--pick`) handle Escape.
        cx.propagate();
    }

    pub(crate) fn on_copy(&mut self, _: &CopyFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.to_clipboard(false, window, cx);
    }

    pub(crate) fn on_cut(&mut self, _: &CutFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.to_clipboard(true, window, cx);
    }

    #[allow(clippy::wrong_self_convention)]
    fn to_clipboard(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        // Items of the Recycle Bin have other names on disk: restore them instead.
        if paths.is_empty() || self.in_trash() {
            return;
        }
        // Explorer-style: cut files fade until pasted; a copy clears that.
        set_cut_marks(if cut { &paths } else { &[] }, cx);
        // Cloud items stay inside FolderFox; their addresses go to the system
        // clipboard as text, so a later copy elsewhere is noticed on paste.
        if paths.iter().any(|p| crate::cloud_vfs::is_cloud(p)) {
            crate::cloud_vfs::clip_set(&paths, cut);
            cx.write_to_clipboard(ClipboardItem::new_string(crate::cloud_vfs::clip_marker(&paths)));
            return;
        }
        crate::cloud_vfs::clip_clear();
        // The Linux clipboard tools can take seconds: keep them off the UI thread.
        #[cfg(not(windows))]
        cx.spawn_in(window, async move |_, cx| {
            let res = cx.background_spawn(async move { ops::clipboard_set(&paths, cut) }).await;
            if let Err(e) = res {
                let _ = cx.update(|window, cx| {
                    window.push_notification(trf("Буфер обмена: {}", &[&crate::i18n::say(&e)]), cx);
                });
            }
        })
        .detach();
        #[cfg(windows)]
        if let Err(e) = ops::clipboard_set(&paths, cut) {
            window.push_notification(trf("Буфер обмена: {}", &[&crate::i18n::say(&e)]), cx);
        }
    }

    /// Runs a file operation, reloads the listing when it ends and shows a
    /// notification: the error, or for deletes what was removed.
    ///
    /// Nothing happens for an empty selection.
    fn run_op(
        &mut self,
        op: FileOp,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let pane = cx.entity().downgrade();
        let (count, at) = (paths.len(), dest.clone());
        confirm_bulk(op, count, at.as_deref(), window, cx, move |window, cx| {
            let (paths, dest) = (paths.clone(), dest.clone());
            let _ = pane.update(cx, |pane, cx| pane.run_op_now(op, paths, dest, window, cx));
        });
    }

    fn run_op_now(
        &mut self,
        op: FileOp,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dest) = &dest {
            read_ahead_invalidate_with_children(dest);
        }
        for p in &paths {
            if let Some(parent) = p.parent() {
                read_ahead_invalidate(parent);
            }
        }
        let label = {
            let first = paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if paths.len() > 1 { format!("{first} (+{})", paths.len() - 1) } else { first }
        };
        let held = paths.clone();
        let win_id = window.window_handle().window_id().as_u64();
        let outcome = ops::run_for_window(win_id, op, paths, dest);
        cx.spawn_in(window, async move |this, cx| {
            let result = match outcome.await {
                Ok(Err(e)) if op != FileOp::Copy => Ok(Err(with_holders(e, held, cx).await)),
                other => other,
            };
            let _ = cx.update(|window, cx| {
                // Reload explicitly: the watcher may be late or absent.
                let _ = this.update(cx, |pane, cx| pane.reload(cx));
                match result {
                    Ok(Err(e)) => window.push_notification(crate::i18n::say(&e), cx),
                    Ok(Ok(())) => match op {
                        FileOp::Recycle => window.push_notification(trf("Удалено в корзину: {}", &[&label]), cx),
                        FileOp::DeletePermanently => window.push_notification(trf("Удалено: {}", &[&label]), cx),
                        _ => {}
                    },
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    pub(crate) fn on_paste(&mut self, _: &PasteFiles, window: &mut Window, cx: &mut Context<Self>) {
        let dest = self.path.clone();
        if !self.caps().has(crate::location::LocationCaps::PASTE) {
            return;
        }
        let into_archive = fs::archive::split(&dest);
        if into_archive.as_ref().is_some_and(|(arc, _)| !fs::archive::writable(arc)) {
            window.push_notification(tr("в архив этого формата добавлять нельзя: только zip и tar"), cx);
            return;
        }
        // Only files can be added to an archive, not a copied picture or text.
        let files_only = into_archive.is_some();
        // Cloud items copied in FolderFox: valid while the system clipboard
        // still holds their marker text.
        if crate::cloud_vfs::clip_active() {
            let text = cx.read_from_clipboard().and_then(|c| c.text());
            if let Some((paths, cut)) = crate::cloud_vfs::clip_take_if(text.as_deref()) {
                self.paste_paths(paths, cut, dest, window, cx);
                return;
            }
        }
        #[cfg(not(windows))]
        cx.spawn_in(window, async move |this, cx| {
            let dest_for_content = dest.clone();
            let got = cx.background_spawn(async move { ops::clipboard_get() }).await;
            if let Some((paths, cut)) = got {
                let _ = this.update_in(cx, |pane, window, cx| {
                    pane.paste_paths(paths, cut, dest, window, cx);
                });
            } else if !files_only {
                let res = cx
                    .background_spawn(async move { ops::paste_virtual_or_content(&dest_for_content) })
                    .await;
                let _ = this.update_in(cx, |pane, window, cx| pane.content_pasted(res, window, cx));
            }
        })
        .detach();
        #[cfg(windows)]
        if let Some((paths, cut)) = ops::clipboard_get() {
            self.paste_paths(paths, cut, dest, window, cx);
        } else if !files_only {
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_spawn(async move { ops::paste_virtual_or_content(&dest) })
                    .await;
                let _ = this.update_in(cx, |pane, window, cx| pane.content_pasted(res, window, cx));
            })
            .detach();
        }
    }

    /// Tells what came of pasting text, a picture or files of another program.
    fn content_pasted(
        &mut self,
        result: Result<(Vec<PathBuf>, Vec<String>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (written, failed) = result.unwrap_or_else(|e| (Vec::new(), vec![e]));
        if !written.is_empty() {
            self.reload(cx);
            window.push_notification(trf("Вставлено из буфера: {}", &[&written.len()]), cx);
        }
        if let Some(first) = failed.first() {
            let more = if failed.len() > 1 { format!(" (+{})", failed.len() - 1) } else { String::new() };
            let text = trf("Не удалось вставить: {}", &[&crate::i18n::say(first)]);
            window.push_notification(format!("{text}{more}"), cx);
        }
    }

    fn on_quick_look(&mut self, _: &QuickLook, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_hover_card(cx);
        if self.selected.len() == 2 {
            let sel_files = self.selected_local_files(3);
            if sel_files.len() == 2 {
                crate::file_compare_ui::open(sel_files[0].clone(), sel_files[1].clone(), window, cx);
                return;
            }
        }
        // Prefer the active keyboard cursor; fall back to hovered row when no cursor is set.
        let target = self.cursor_item().or_else(|| {
            self.hovered_row
                .and_then(|r| self.listing.entry(r))
                .filter(|e| !is_parent_entry(e))
                .map(|e| (self.entry_path(e), e.clone()))
        });
        let Some((path, entry)) = target else {
            return;
        };
        if crate::cloud_vfs::is_cloud(&path) {
            if !entry.is_dir {
                self.fetch_cloud(path, true, window, cx);
            }
            return;
        }
        look_at(&path, window, cx);
    }

    fn on_add_to_shelf(&mut self, _: &AddToShelf, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty()
            && let Some((p, _)) = self.cursor_item()
        {
            paths.push(p);
        }
        if !paths.is_empty() {
            let added = crate::shelf::add_items(paths, cx);
            window.push_notification(trf("Добавлено на Полку: {}", &[&added]), cx);
        }
    }

    pub(crate) fn on_open_tag_picker(&mut self, _: &OpenTagPicker, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty()
            && let Some((p, _)) = self.cursor_item()
        {
            paths.push(p);
        }
        crate::tags::open_picker(paths, window, cx);
    }

    fn rotate_selected(&mut self, cw: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty()
            && let Some((p, _)) = self.cursor_item()
        {
            paths.push(p);
        }
        if paths.is_empty() {
            return;
        }
        // A job of the progress panel (per-image progress, cancel); the work runs on its own thread.
        let dest = paths[0].parent().map(Path::to_path_buf).unwrap_or_default();
        let ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ok_job = ok.clone();
        let rx = ops::run_task_job(ops::JobKind::Rotate, ops::FileOp::Move, dest, move |job| {
            use std::sync::atomic::Ordering::Relaxed;
            job.total_files.store(paths.len() as u64, Relaxed);
            let mut last_err = None;
            for p in paths {
                if !job.proceed() {
                    break;
                }
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) =
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                match crate::rotate::rotate_90(&p, cw) {
                    Ok(()) => {
                        ok_job.fetch_add(1, Relaxed);
                    }
                    Err(e) => last_err = Some(e),
                }
                job.done_files.fetch_add(1, Relaxed);
            }
            match last_err {
                Some(e) if ok_job.load(Relaxed) == 0 => Err(e),
                _ => Ok(()),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let ok = ok.load(std::sync::atomic::Ordering::Relaxed);
            let err = match res {
                Ok(Err(e)) => Some(e),
                _ => None,
            };
            let _ = this.update_in(cx, |pane, window, cx| {
                if ok > 0 {
                    pane.reload(cx);
                    window.push_notification(trf("Повёрнуто изображений: {}", &[&ok]), cx);
                } else if let Some(e) = err {
                    window.push_notification(crate::i18n::say(&e), cx);
                }
            });
        })
        .detach();
    }

    /// Converts `files` per a menu `offer`.
    pub fn convert_files(&mut self, files: Vec<PathBuf>, offer: crate::convert::Offer, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = crate::settings::General::get(cx).convert;
        let plan = crate::convert::Plan::of_offer(&offer, &cfg);
        self.convert_with(files, plan, None, window, cx);
    }

    /// Converts `files` per `plan` as a progress-panel job; results land in
    /// `out_dir` (None = next to each source) under a free name.
    pub fn convert_with(
        &mut self,
        files: Vec<PathBuf>,
        plan: crate::convert::Plan,
        out_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        let cfg = crate::settings::General::get(cx).convert;
        let ffmpeg = crate::convert::ffmpeg_path(&cfg);
        if matches!(plan, crate::convert::Plan::Ffmpeg(_)) && ffmpeg.is_none() {
            window.push_notification(tr("ffmpeg не найден — укажите путь в Настройках → Конвертация"), cx);
            return;
        }
        let dest = out_dir.clone().or_else(|| files[0].parent().map(Path::to_path_buf)).unwrap_or_default();
        // (converted, failed, first error); a cancelled file is neither.
        let tally = Arc::new(std::sync::Mutex::new((0usize, 0usize, None::<String>)));
        let tally_job = tally.clone();
        let rx = ops::run_task_job(ops::JobKind::Convert, ops::FileOp::Copy, dest, move |job| {
            use std::sync::atomic::Ordering::Relaxed;
            job.total_files.store(files.len() as u64, Relaxed);
            for src in files {
                if !job.proceed() {
                    break;
                }
                let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                *job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
                let dst = match &out_dir {
                    Some(dir) => crate::convert::free_target_in(dir, &src, plan.ext()),
                    None => crate::convert::free_target(&src, plan.ext()),
                };
                crate::file_progress::set_active(&src, -1.0);
                crate::file_progress::set_active(&dst, -1.0);
                let src_for_pct = src.clone();
                let dst_for_pct = dst.clone();
                let res = match (&plan, &ffmpeg) {
                    (crate::convert::Plan::Ffmpeg(recipe), Some(ff)) => {
                        crate::convert::run_ffmpeg(ff, &src, &dst, recipe, &job.cancel, |pct| {
                            let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
                            crate::file_progress::set_active(&src_for_pct, frac);
                            crate::file_progress::set_active(&dst_for_pct, frac);
                            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = format!("{name} · {pct}%");
                        })
                    }
                    (crate::convert::Plan::Ffmpeg(_), None) => Err(tr("ffmpeg не найден").to_string()),
                    (crate::convert::Plan::Craft { .. }, _) => crate::convert_craft::convert(&src, &dst, &job.cancel),
                    (crate::convert::Plan::Photo(o), _) => crate::convert_craft::convert_photo(&src, &dst, o, ffmpeg.as_deref(), &job.cancel),
                };
                let mut t = tally_job.lock().unwrap_or_else(|e| e.into_inner());
                match res {
                    Ok(()) => {
                        crate::file_progress::clear(&src);
                        crate::file_progress::mark_done(&dst);
                        t.0 += 1;
                    }
                    Err(_) if job.cancel.load(Relaxed) => {
                        crate::file_progress::clear(&src);
                        crate::file_progress::clear(&dst);
                    }
                    Err(e) => {
                        crate::file_progress::clear(&src);
                        crate::file_progress::clear(&dst);
                        t.1 += 1;
                        t.2.get_or_insert(format!("{name}: {e}"));
                    }
                }
                drop(t);
                crate::file_progress::prune_expired();
                job.done_files.fetch_add(1, Relaxed);
            }
            let t = tally_job.lock().unwrap_or_else(|e| e.into_inner());
            match &t.2 {
                Some(e) if t.0 == 0 => Err(e.clone()),
                _ => Ok(()),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let _ = rx.await;
            let (ok, failed, first) = tally.lock().map(|t| t.clone()).unwrap_or_default();
            let _ = this.update_in(cx, |pane, window, cx| {
                if ok > 0 {
                    pane.reload(cx);
                    window.push_notification(trf("Сконвертировано файлов: {}", &[&ok]), cx);
                }
                if failed > 0 {
                    let why = first.unwrap_or_default();
                    window.push_notification(trf("Не удалось сконвертировать: {} — {}", &[&failed, &why]), cx);
                }
            });
        })
        .detach();
    }

    fn on_rotate_cw(&mut self, _: &RotateImageCw, window: &mut Window, cx: &mut Context<Self>) {
        self.rotate_selected(true, window, cx);
    }

    fn on_rotate_ccw(&mut self, _: &RotateImageCcw, window: &mut Window, cx: &mut Context<Self>) {
        self.rotate_selected(false, window, cx);
    }

    fn paste_paths(&mut self, paths: Vec<PathBuf>, cut: bool, dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let op = if cut { FileOp::Move } else { FileOp::Copy };
        let dest_loc = if crate::util::path_eq(&self.path, &dest) {
            self.loc.clone()
        } else {
            crate::location::Location::parse(&dest)
        };
        if let Err(refusal) = crate::location::transfer_plan(
            Some(op),
            &paths,
            &dest,
            &dest_loc,
            crate::location::TransferMods::default(),
            false,
        ) {
            // Keep cut marks and clipboard intact when pasting into an invalid target.
            if !matches!(refusal, crate::location::TransferRefusal::EmptySources) {
                window.push_notification(refusal.message(&dest_loc), cx);
            }
            return;
        }
        set_cut_marks(&[], cx);
        if cut {
            // The cut is consumed: a later copy by another app must not become a move.
            ops::clipboard_forget();
        }
        self.run_op(op, paths, Some(dest), window, cx);
    }


    pub fn selection_count(&self) -> usize {
        self.sel_stats.0
    }

    pub fn is_empty(&self) -> bool {
        self.listing.entries.is_empty()
    }

    pub fn in_trash(&self) -> bool {
        self.loc.is_trash() && self.search.is_none()
    }

    /// Whether the synthetic ".." row belongs in this pane: enabled in
    /// settings, not while showing search results, Home or the Recycle Bin,
    /// and only where there is a parent folder.
    fn wants_parent_row(&self, cx: &App) -> bool {
        crate::settings::General::get(cx).show_parent_row
            && self.search.is_none()
            && !self.loc.is_home()
            && !self.loc.is_trash()
            && fs::parent_of(&self.path).is_some()
    }


    /// "Свойства": the selection, or the open folder when nothing is selected.
    pub(crate) fn on_show_properties(&mut self, _: &ShowProperties, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty() {
            paths.push(self.path.clone());
        }
        if !paths.iter().all(|p| on_disk(p)) {
            window.push_notification(tr("Свойства есть только у файлов на диске"), cx);
            return;
        }
        crate::props::open(paths, window, cx);
    }


    /// Shows the context menu for the selection, or for the folder background.
    /// Uses FolderFox's own fast menu by default (with all built-in tools, editors,
    /// and a "Windows system menu..." item); Shift+right-click or disabling
    /// `own_context_menu` in Settings invokes the Explorer shell menu with
    /// automatic fallback to FolderFox's menu on virtual/archive paths.
    fn show_context_menu(
        &mut self,
        background: bool,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let use_own = !cfg!(windows) || self.in_trash() || (crate::settings::General::get(cx).own_context_menu && !extended);
        if use_own {
            let at = window.mouse_position();
            self.show_own_menu(background, at, window, cx);
            return;
        }
        self.show_system_menu_inner(background, extended, window.mouse_position(), window, cx);
    }

    pub(crate) fn show_system_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_system_menu_inner(background, false, window.mouse_position(), window, cx);
    }

    fn show_system_menu_inner(
        &mut self,
        background: bool,
        extended: bool,
        fallback_at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected: Vec<PathBuf> = if background { Vec::new() } else { self.selected_paths() };
        // The shell menu needs items of one folder: take the first item's
        // folder (search results can span many).
        let dir = match selected.first().and_then(|p| fs::parent_of(p)) {
            Some(dir) => dir,
            None if self.search.is_some() => {
                self.show_own_menu(background, fallback_at, window, cx);
                return;
            }
            None => self.path.clone(),
        };
        let items: Vec<PathBuf> =
            selected.into_iter().filter(|p| fs::parent_of(p).as_ref() == Some(&dir)).collect();
        let reply = shellmenu::show(shellmenu::Request { dir, items, extended });
        cx.spawn_in(window, async move |this, cx| match reply.await {
            Ok(shellmenu::Outcome::Rename) => {
                let _ = this.update_in(cx, |this, window, cx| this.on_rename(&Rename, window, cx));
            }
            Ok(shellmenu::Outcome::Failed) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.show_own_menu(background, fallback_at, window, cx);
                });
            }
            _ => {}
        })
        .detach();
    }

    fn on_context_menu(&mut self, _: &ContextMenu, window: &mut Window, cx: &mut Context<Self>) {
        let background = self.selected.is_empty();
        if !cfg!(windows) || self.in_trash() || crate::settings::General::get(cx).own_context_menu {
            let at = self.cursor_menu_pos();
            self.show_own_menu(background, at, window, cx);
            return;
        }
        self.show_system_menu_inner(background, false, self.cursor_menu_pos(), window, cx);
    }

    /// Where the keyboard-opened menu goes: just under the cursor row.
    fn cursor_menu_pos(&self) -> Point<Pixels> {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (b, off) = (handle.bounds(), handle.offset());
        let level = self.level();
        let cursor = self.cursor.filter(|_| !self.selected.is_empty());
        let spot = cursor.filter(|_| self.in_timeline()).and_then(|row| self.timeline_spot(row));
        let (x, y) = match cursor {
            _ if spot.is_some() => spot.unwrap_or_default(),
            Some(row) => {
                let line = self.line_of(row) as f32;
                let col = if level.kind == ViewKind::Details { 0. } else { (self.listing.disp_of(row) % self.cols.max(1)) as f32 };
                (col * level.cell_w + crate::ui::sf(40.), (line + 1.) * self.row_height())
            }
            None => (40., 40.),
        };
        let y = (f32::from(off.y) + y).clamp(0., f32::from(b.size.height).max(1.));
        point(b.origin.x + px(x), b.origin.y + px(y))
    }

    /// Prepares the menu of the file under the pointer once it rests there.
    fn warm_menu(&mut self, row: usize, cx: &mut Context<Self>) {
        let g = crate::settings::General::get(cx);
        self._menu_task = None;
        if !g.menu_ahead || !g.own_context_menu || !g.ui.feat_open_with || self.in_trash() {
            return;
        }
        let Some(path) = self.listing.entry(row).filter(|e| !e.is_dir).map(|e| self.entry_path(e)) else { return };
        // Types of files on other machines are not worth a request.
        if !on_disk(&path) {
            return;
        }
        let timer = cx.background_executor().timer(std::time::Duration::from_millis(150));
        self._menu_task = Some(cx.background_spawn(async move {
            timer.await;
            apps::warm(&path);
        }));
    }

    /// Opens the own context menu at `at` (selection menu, or the background
    /// one). MIME lookup and link probing run off the UI thread first.
    fn show_own_menu(&mut self, background: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let selection = if background { Vec::new() } else { self.selected_paths() };
        if self.in_trash() {
            self.open_own_menu(menu::Spec { selection, trash: true, ..Default::default() }, at, window, cx);
            return;
        }
        let dir = self.path.clone();
        let show_hidden = self.listing.show_hidden;
        let in_search = self.search.is_some();
        let general = crate::settings::General::get(cx);
        let (open_with, in_git) = (general.ui.feat_open_with, general.ui.feat_git);
        // An archive file itself is a plain file here; only items inside one are not.
        let plain = |p: &PathBuf| on_disk(p);
        cx.spawn_in(window, async move |this, cx| {
            let work = cx.background_executor().spawn(async move {
                let dir_loc = crate::location::Location::parse(&dir);
                let ok = !selection.is_empty() && !dir_loc.is_home() && selection.iter().all(plain);
                if selection.iter().any(|p| crate::convert::wants_ffmpeg(&crate::convert::ext_of(p))) {
                    // Remembered for "Convert to", which is built on the UI thread.
                    crate::convert::ffmpeg_path(&general.convert);
                }
                // Metadata goes here, so rebuilding the filtered menu stays pure.
                let selection_dirs = selection.iter().filter(|p| p.is_dir()).count();
                let first_is_link = selection.first().is_some_and(|p| menu::is_link(p));
                let first_is_file = selection.first().is_some_and(|p| p.is_file());
                let (mut app_list, mut all_apps, mut links) = (Vec::new(), Vec::new(), Vec::new());
                if ok {
                    // One list of apps, only when the files share an extension.
                    let ext = |p: &PathBuf| p.extension().map(|e| e.to_ascii_lowercase());
                    if selection.iter().all(|p| ext(p) == ext(&selection[0])) && selection_dirs == 0
                        && open_with {
                            app_list = apps::apps_for(&selection[0]);
                            all_apps = apps::all_apps();
                        }
                    if on_disk(&dir) && fs::archive::split(&dir).is_none() {
                        links = ops::link_kinds(&selection, &dir);
                    }
                }
                let archives = ok && selection.iter().all(|p| is_archive_file(p));
                #[cfg(windows)]
                let editors: Vec<(String, PathBuf)> = if ok {
                    folderfox_win::win_extras::detect_editors()
                        .into_iter()
                        .map(|e| (e.name, e.program))
                        .collect()
                } else {
                    Vec::new()
                };
                #[cfg(not(windows))]
                let editors = Vec::new();
                // An editor registered for the type is in the list already.
                #[cfg(windows)]
                let editors: Vec<(String, PathBuf)> = editors
                    .into_iter()
                    .filter(|(_, p)| !app_list.iter().any(|a| crate::util::path_eq(Path::new(&a.id), p)))
                    .collect();
                let app_icons = app_list.iter().filter_map(|a| Some((a.icon.clone(), apps::app_icon(a)?))).collect();
                // Background menu in a folder on disk: files can be created here.
                let new_files = selection.is_empty() && on_disk(&dir) && !dir_loc.is_home();
                let templates = if new_files { crate::new_file::templates() } else { Vec::new() };
                let git = ok
                    && in_git
                    && selection.len() == 1
                    && first_is_file
                    && selection.first().is_some_and(|p| crate::gitcmd::repo_root(p).is_some());
                let here = on_disk(&dir).then_some(dir).filter(|_| !dir_loc.is_home());
                #[cfg(windows)]
                let cloud_sync = ok
                    && !selection.is_empty()
                    && {
                        let roots = folderfox_win::syncroots::discover_cfapi_roots_cached();
                        selection
                            .iter()
                            .any(|p| folderfox_win::syncroots::is_path_in_sync_roots(p, &roots))
                    };
                #[cfg(not(windows))]
                let cloud_sync = false;
                menu::Spec {
                    here,
                    selection,
                    apps: app_list,
                    all_apps,
                    app_icons,
                    editors,
                    links,
                    show_hidden,
                    pack: ok,
                    archives,
                    new_files,
                    templates,
                    in_search,
                    trash: false,
                    git,
                    selection_dirs,
                    first_is_link,
                    first_is_file,
                    cloud_sync,
                }
            });
            let spec = work.await;
            let _ = this.update_in(cx, |this, window, cx| this.open_own_menu(spec, at, window, cx));
        })
        .detach();
    }

    /// Builds the menu's [`crate::commands::CommandCtx`] directly from `&self`.
    ///
    /// The menu opens inside `FilePane::update`, so going through
    /// `WeakEntity::read_with` on the already borrowed pane would panic.
    pub(crate) fn menu_command_ctx(&self, spec: &menu::Spec, cx: &App) -> crate::commands::CommandCtx {
        let loc = self.loc.clone();
        let searching = spec.in_search || self.is_search();
        let caps = crate::location::ViewCtx { loc: &loc, searching }.caps();
        let selection_count = spec.selection.len();
        let pane_local_files = self.selected_local_files(3).len();
        let virtual_items = matches!(&loc, crate::location::Location::ArchiveEntry { .. })
            || (!loc.is_on_disk() && !searching);
        let selected_local_file_count = if virtual_items {
            pane_local_files
        } else {
            let counted = spec
                .selection
                .iter()
                .filter(|p| self.is_comparable_local_file(p.as_path(), false))
                .count()
                .saturating_sub(spec.selection_dirs);
            pane_local_files.max(counted).min(selection_count)
        };
        let in_trash = self.in_trash() || spec.trash || (loc.is_trash() && !searching);
        crate::commands::CommandCtx {
            loc,
            caps,
            searching,
            selection_count,
            selected_local_file_count,
            has_local_file: selected_local_file_count > 0 || (spec.pack && spec.first_is_file),
            has_other_pane: false,
            other_loc: None,
            transfer_other_loc: None,
            other_caps: None,
            other_has_local_file: false,
            in_trash,
            ui: crate::settings::General::get(cx).ui,
            downloads_offered: crate::downloads_ui::offered(cx),
            split_count: 1,
        }
    }

    fn open_own_menu(&mut self, spec: menu::Spec, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.ctx_menu = None;
        let ctx = self.menu_command_ctx(&spec, cx);
        let menu = menu::build(spec.clone(), ctx, cx.weak_entity(), self.focus_handle.clone(), window, cx);
        let sub = cx.subscribe_in(&menu, window, |this, m, _: &DismissEvent, window, cx| {
            this.ctx_menu = None;
            if !window.has_active_dialog(cx)
                && (window.focused(cx).is_none() || m.focus_handle(cx).contains_focused(window, cx))
            {
                this.focus(window, cx);
            }
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.ctx_menu = Some(OpenMenu { menu, spec, filter: String::new(), pos: at, _sub: sub });
        cx.notify();
    }

    fn update_ctx_menu_filter(&mut self, next_filter: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((spec, pos)) = self.ctx_menu.as_ref().map(|m| (m.spec.clone(), m.pos)) else { return };
        let ctx = self.menu_command_ctx(&spec, cx);
        let menu = menu::build_filtered(
            spec.clone(),
            &next_filter,
            ctx,
            cx.weak_entity(),
            self.focus_handle.clone(),
            window,
            cx,
        );
        let sub = cx.subscribe_in(&menu, window, |this, m, _: &DismissEvent, window, cx| {
            this.ctx_menu = None;
            if !window.has_active_dialog(cx)
                && (window.focused(cx).is_none() || m.focus_handle(cx).contains_focused(window, cx))
            {
                this.focus(window, cx);
            }
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.ctx_menu = Some(OpenMenu { menu, spec, filter: next_filter, pos, _sub: sub });
        cx.notify();
    }

    fn arm_spring_folder(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.spring_target.as_ref() == Some(&dir) {
            return;
        }
        self.spring_target = Some(dir.clone());
        self.spring_hover_at = Some(Instant::now());
        self._spring_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.spring_target.as_ref() != Some(&dir) {
                    return;
                }
                // Also after a drag that ended elsewhere: a target left behind
                // would keep this folder from opening in the next drag.
                this.clear_spring();
                if cx.has_active_drag() {
                    if this.spring_back.is_none() {
                        let scroll_offset = this.list_geometry().1;
                        let selected_paths = this.selected_paths();
                        this.spring_back = Some(SpringBackState {
                            origin_dir: this.path.clone(),
                            scroll_offset,
                            selected_paths,
                        });
                    }
                    this.navigate(dir, window, cx);
                }
            });
        }));
    }

    fn clear_spring(&mut self) {
        self.spring_target = None;
        self.spring_hover_at = None;
        self._spring_task = None;
    }

    /// Progress (0..=1) of the 600 ms dwell before `path` spring-opens.
    fn spring_progress_for(&self, path: &Path) -> Option<f32> {
        if !self.spring_target.as_ref().is_some_and(|t| crate::util::path_eq(t, path)) {
            return None;
        }
        let started = self.spring_hover_at?;
        Some((started.elapsed().as_secs_f32() / 0.6).clamp(0.0, 1.0))
    }

    /// Ends the drag without a drop; the selection stays as it was. If the
    /// drag spring-opened a folder, returns to where it started and restores
    /// its scroll offset and selection.
    fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_active_drag(window);
        clear_drag_hint(cx);
        self.clear_spring();
        self.clear_ghost_drop(cx);
        // The button is still down: its release must not count as a click.
        self.pending_collapse = None;
        if let Some(back) = self.spring_back.take() {
            let needs_load = !crate::util::path_eq(&back.origin_dir, &self.path);
            let target_gen = if needs_load {
                self.load_gen.wrapping_add(1)
            } else {
                self.load_gen
            };
            self.pending_spring_restore = Some(SpringRestore {
                dir: back.origin_dir.clone(),
                load_gen: target_gen,
                selected_paths: back.selected_paths,
                scroll_offset: back.scroll_offset,
            });
            if needs_load {
                self.load(back.origin_dir, true, cx);
                self.ensure_git_view(window, cx);
            } else {
                self.apply_pending_spring_restore(cx);
            }
        }
        cx.notify();
    }

    /// "Open with" a desktop application.
    pub(crate) fn open_with(&mut self, app: apps::DesktopApp, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = apps::launch(&app, &files) {
            window.push_notification(trf("Не удалось открыть {}: {}", &[&app.name, &crate::i18n::say(&e)]), cx);
        }
    }

    /// Windows native "Open with..." dialog for a single file.
    pub(crate) fn open_with_system(&mut self, path: PathBuf, _window: &mut Window, _cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            if let Ok(mut child) = std::process::Command::new("rundll32.exe")
                .arg("shell32.dll,OpenAs_RunDLL")
                .arg(&path)
                .spawn()
            {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
        #[cfg(not(windows))]
        let _ = path;
    }

    /// "Open file location": the folder of a shortcut's or link's target (or
    /// of a search hit), with the item selected.
    pub(crate) fn open_location(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let found = cx.background_spawn(async move { ops::location_of(&path) }).await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Some((dir, name)) if dir.is_dir() => {
                    this.navigate(dir, window, cx);
                    this.pending_select = Some(name);
                    this.reveal = true;
                    this.focus(window, cx);
                }
                _ => window.push_notification(tr("Объект, на который указывает ярлык, не найден"), cx),
            });
        })
        .detach();
    }

    /// Runs a shell verb (run as administrator, pin to Start) off the UI thread.
    pub(crate) fn shell_verb(&mut self, path: PathBuf, verb: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |_, cx| {
            let res = cx.background_spawn(async move { ops::shell_verb(&path, verb) }).await;
            if let Err(e) = res {
                let _ = cx.update(|window, cx| window.push_notification(trf("Ошибка: {}", &[&crate::i18n::say(&e)]), cx));
            }
        })
        .detach();
    }

    /// Copies the paths as text, one per line, using the user's configured format.
    pub(crate) fn copy_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let g = crate::settings::General::get(cx);
        let text = paths.iter().map(|p| g.format_copy_path(p)).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(tr("Путь скопирован"), cx);
    }

    /// Creates links to `sources` in the current folder.
    pub(crate) fn make_links(&mut self, kind: ops::LinkKind, sources: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let done = ops::make_links(kind, sources, self.path.clone());
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Err(e)) = done.await {
                let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
            }
        })
        .detach();
    }

    /// Explorer-style type-ahead: typing letters jumps to a matching name,
    /// and repeating the same single letter cycles through matching items.
    fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.inline_rename.is_some() {
            return;
        }
        let ks = &ev.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let Some(ch) = ks.key_char.as_deref() else { return };
        if ch.chars().count() != 1 || ch.chars().any(char::is_control) {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.typeahead_at) > Duration::from_millis(900) {
            self.typeahead.clear();
        }
        if ch == " " && self.typeahead.is_empty() {
            return;
        }
        self.typeahead_at = now;
        let low = ch.to_lowercase();
        // "a", "a", "a": the third press still cycles through names on "a".
        let same_char_repeat = !self.typeahead.is_empty() && low.chars().count() == 1 && self.typeahead.chars().all(|c| low.starts_with(c));
        self.typeahead.push_str(&low);

        let l = &self.listing;
        let count = l.rows.len();
        if count == 0 {
            cx.stop_propagation();
            return;
        }
        let prefix = self.typeahead.as_str();
        let matches = |row: usize, text: &str| l.entry(row).is_some_and(|e| e.starts_with(text) && !is_parent_entry(e));
        let hit = (0..count).find(|&r| matches(r, prefix)).or_else(|| {
            if same_char_repeat {
                let start = self.cursor.map(|c| (c + 1) % count).unwrap_or(0);
                (0..count)
                    .map(|off| (start + off) % count)
                    .find(|&r| matches(r, &low))
            } else {
                None
            }
        });
        self.typeahead_miss = hit.is_none();
        if let Some(r) = hit {
            self.set_cursor(r, false, cx);
        }
        // The badge shows what was typed until the prefix expires.
        self._typeahead_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(950)).await;
            let _ = this.update(cx, |this, cx| {
                this.typeahead.clear();
                cx.notify();
            });
        }));
        cx.notify();
        cx.stop_propagation();
    }

    /// Shows or updates the Ghost Drop Preview when Alt-dragging files over
    /// the pane. Pure apart from spawning the off-thread byte-size estimate.
    fn update_ghost_drop(&mut self, sources: Arc<[PathBuf]>, active: bool, cx: &mut Context<Self>) {
        if !active || !self.loc.caps().has(crate::location::LocationCaps::PASTE) {
            self.clear_ghost_drop(cx);
            return;
        }
        if let Some(cur) = &self.ghost_drop
            && crate::util::path_eq(&cur.dest_dir, &self.path)
            && (Arc::ptr_eq(&cur.sources, &sources) || cur.sources.as_ref() == sources.as_ref())
        {
            return;
        }
        let Some(preview) = compute_ghost_drop(&sources, &self.path, &self.listing.entries, 5) else {
            self.clear_ghost_drop(cx);
            return;
        };
        let accepted = preview.accepted_sources.clone();
        let estimate_bytes = !accepted.is_empty()
            && accepted.len() <= 200
            && accepted
                .iter()
                .all(|p| crate::location::Location::parse(p).is_on_disk());
        self._ghost_drop_task = None;
        self.ghost_drop = Some(preview);
        cx.notify();
        if !estimate_bytes {
            return;
        }
        let dest = self.path.clone();
        let task_sources = sources;
        self._ghost_drop_task = Some(cx.spawn(async move |this, cx| {
            let total = cx
                .background_spawn(async move {
                    let mut sum = 0u64;
                    for p in &accepted {
                        if fs::archive::is_inside(p) {
                            return None;
                        }
                        let meta = std::fs::symlink_metadata(p).ok()?;
                        if !meta.is_file() {
                            // Directories / special entries have unknown recursive size: hide total rather than showing 0 B.
                            return None;
                        }
                        sum = sum.saturating_add(meta.len());
                    }
                    Some(sum)
                })
                .await;
            let Some(total) = total else { return };
            let _ = this.update(cx, |this, cx| {
                if let Some(cur) = &mut this.ghost_drop
                    && crate::util::path_eq(&cur.dest_dir, &dest)
                    && cur.sources.as_ref() == task_sources.as_ref()
                    && cur.total_bytes.is_none()
                {
                    cur.total_bytes = Some(total);
                    cx.notify();
                }
            });
        }));
    }

    /// Hides the Ghost Drop Preview and cancels its byte-size estimate.
    pub(crate) fn clear_ghost_drop(&mut self, cx: &mut Context<Self>) {
        self._ghost_drop_task = None;
        if self.ghost_drop.take().is_some() {
            cx.notify();
        }
    }

    /// Live OS Alt key state on Windows (for external OLE drops where GPUI's
    /// cached `window.modifiers()` may lag behind the real keyboard state).
    fn os_alt_key_down() -> bool {
        dnd::os_alt_key_down()
    }

    /// Whether a drop right now is a read-only Alt preview drop (never writes).
    /// Checks live OS Alt state on Windows as well because GPUI's cached
    /// `window.modifiers()` can be stale during external OLE drops.
    fn is_alt_preview_drop(&self, window: &Window) -> bool {
        self.ghost_drop.is_some() || window.modifiers().alt || Self::os_alt_key_down()
    }

    /// Translucent non-interactive preview of what an Alt-drop would do.
    fn render_ghost_drop(&self, cx: &App) -> Option<AnyElement> {
        if !cx.has_active_drag() {
            return None;
        }
        let preview = self.ghost_drop.as_ref()?;
        let theme = cx.theme();
        let (fg, muted, primary, warning, border, bg) = (
            theme.foreground,
            theme.muted_foreground,
            theme.primary,
            theme.warning,
            theme.border,
            theme.popover,
        );
        let mut header = h_flex()
            .items_center()
            .gap_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .child(div().text_color(primary).child(trf("+{} файлов", &[&preview.incoming_count])));
        if preview.conflict_count > 0 {
            header =
                header.child(div().text_color(warning).child(trf("· {} конфл.", &[&preview.conflict_count])));
        }
        if let Some(bytes) = preview.total_bytes {
            header = header.child(div().text_color(muted).child(format!("· {}", fs::format_list_size(bytes))));
        }
        header = header.child(div().text_color(muted).child(tr("Alt — примерка (без записи)")));
        let rows = preview.entries.iter().map(|entry| {
            let (color, badge) = if entry.conflict {
                (warning, tr("заменит?"))
            } else {
                (primary, tr("новый"))
            };
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_dashed()
                .border_color(color.opacity(0.5))
                .bg(color.opacity(0.08))
                .opacity(0.75)
                .child(div().min_w_0().truncate().text_color(fg).child(entry.name.clone()))
                .child(div().flex_shrink_0().text_color(color).child(badge))
        });
        Some(
            v_flex()
                .absolute()
                .left_2()
                .right_2()
                .bottom_2()
                .p_2()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(bg.opacity(0.88))
                .shadow_md()
                .text_xs()
                .child(header)
                .children(rows)
                .when(preview.overflow > 0, |d| {
                    d.child(div().text_color(muted).child(trf("+ ещё {}", &[&preview.overflow])))
                })
                .into_any_element(),
        )
    }

    /// Bottom-right badge with the type-ahead prefix being typed.
    fn render_typeahead(&self, cx: &App) -> Option<AnyElement> {
        if self.typeahead.is_empty() {
            return None;
        }
        let theme = cx.theme();
        Some(
            div()
                .absolute()
                .bottom_2()
                .right_3()
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_md()
                .text_sm()
                .text_color(if self.typeahead_miss { theme.danger } else { theme.foreground })
                .child(self.typeahead.clone())
                .into_any_element(),
        )
    }

    /// Compact strip under the pane header: content-search toggle, clickable
    /// freeze-order pill and subtle "changing now" indicator. None when all
    /// are inactive.
    fn render_pane_badges(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let changing = self.active_changing_now();
        if !self.freeze_order && changing.is_empty() && self.search.is_none() {
            return None;
        }
        let theme = cx.theme();
        let (primary, warning, muted, border, hover) = (
            theme.primary,
            theme.warning,
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
            theme.list_hover,
        );
        let mut row = h_flex()
            .id("pane-badges")
            .flex_shrink_0()
            .px_3()
            .py_0p5()
            .gap_1p5()
            .items_center()
            .text_xs();
        if self.search.is_some() {
            let content = self.content_search_active();
            row = row.child(
                div()
                    .id("content-search-toggle")
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if content { primary.opacity(0.4) } else { border })
                    .when(content, |d| d.bg(primary.opacity(0.14)).text_color(primary))
                    .when(!content, |d| d.text_color(muted).hover(move |s| s.bg(hover)))
                    .child(Icon::new(Lucide::FileText).size_3())
                    .child(tr("В тексте"))
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr(
                            "Искать внутри файлов (можно начать запрос с text:)",
                        ))
                        .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_content_search(window, cx))),
            );
        }
        if self.freeze_order {
            row = row.child(
                div()
                    .id("freeze-order-pill")
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(primary.opacity(0.14))
                    .text_color(primary)
                    .child(tr("Порядок закреплён"))
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr("Порядок строк закреплён — нажмите, чтобы снять"))
                            .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_freeze_order(cx))),
            );
        }
        if !changing.is_empty() {
            let count = changing.len();
            let names = changing.join("\n");
            row = row.child(
                div()
                    .id("changing-now-badge")
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .bg(warning.opacity(0.16))
                    .text_color(warning)
                    .child(trf("Меняются: {}", &[&count]))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(SharedString::from(names.clone()))
                            .build(window, cx)
                    }),
            );
        }
        Some(row.into_any_element())
    }

    /// Compact bottom pill bringing back the multi-selection last cleared by
    /// Esc, an empty-space click or a single-row click.
    fn render_restore_selection_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.restorable_selection_count();
        if count < 2 {
            return None;
        }
        let theme = cx.theme();
        let (fg, muted, border, hover, primary) = (
            theme.foreground,
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
            theme.list_hover,
            theme.primary,
        );
        let label = format!("{} {} · {}", tr("Вернуть"), tr("Выделение").to_lowercase(), count);
        Some(
            h_flex()
                .id("restore-selection-pill")
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.popover)
                .border_t_1()
                .border_color(border)
                .text_xs()
                .child(
                    h_flex()
                        .id("restore-selection-btn")
                        .gap_1()
                        .items_center()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(primary.opacity(0.14))
                        .text_color(primary)
                        .hover(move |s| s.bg(primary.opacity(0.22)))
                        .child(Icon::new(Lucide::Undo2).size_3())
                        .child(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.restore_dropped_selection(cx);
                        })),
                )
                .child(
                    div()
                        .id("restore-selection-dismiss")
                        .cursor_pointer()
                        .p(px(2.))
                        .rounded_sm()
                        .text_color(muted)
                        .hover(move |s| s.text_color(fg).bg(hover))
                        .child(Icon::new(IconName::Close).size_3())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.last_dropped_selection = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    // ---- rendering --------------------------------------------------------

    pub fn sort_state(&self) -> (usize, bool) {
        self.sort_before_feed.unwrap_or((self.listing.sort_col, self.listing.sort_desc))
    }

    pub fn set_sort_state(&mut self, col: usize, desc: bool, cx: &mut Context<Self>) {
        if self.sort_before_feed.is_some() {
            if col <= COL_CLOUD_STATUS {
                self.sort_before_feed = Some((col, desc));
            }
            return;
        }
        if col <= COL_CLOUD_STATUS && (self.listing.sort_col != col || self.listing.sort_desc != desc) {
            self.listing.sort_col = col;
            self.listing.sort_desc = desc;
            if self.listing.sort_secondary.is_some_and(|(c, _)| c == col) {
                self.listing.sort_secondary = None;
            }
            self.freeze_order = false;
            let keep = self.cursor_entry().map(|e| e.key());
            self.after_rebuild(keep, None, false, true, false, cx);
        }
    }

    /// The order on screen (a photo library has its own).
    pub fn shown_sort(&self) -> (usize, bool) {
        (self.listing.sort_col, self.listing.sort_desc)
    }

    pub fn sort_as(&mut self, col: usize, desc: bool, cx: &mut Context<Self>) {
        (self.listing.sort_col, self.listing.sort_desc) = (col, desc);
        if self.listing.sort_secondary.is_some_and(|(c, _)| c == col) {
            self.listing.sort_secondary = None;
        }
        self.freeze_order = false;
        let keep = self.cursor_entry().map(|e| e.key());
        self.after_rebuild(keep, None, false, true, false, cx);
    }

    #[cfg(test)]
    fn sort_by(&mut self, col: usize, cx: &mut Context<Self>) {
        self.sort_by_with_shift(col, false, cx);
    }

    fn sort_by_with_shift(&mut self, col: usize, shift: bool, cx: &mut Context<Self>) {
        apply_header_sort(
            &mut self.listing.sort_col,
            &mut self.listing.sort_desc,
            &mut self.listing.sort_secondary,
            col,
            shift,
        );
        self.freeze_order = false;
        let keep = self.cursor_entry().map(|e| e.key());
        self.after_rebuild(keep, None, false, true, false, cx);
    }

    /// FolderFox Canvas-First folder header: 20px folder title, subtle item count,
    /// and quiet inline view/create controls (no Explorer double toolbar).
    fn render_canvas_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted, border) = (
            theme.foreground,
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
        );
        let title = self.title();
        let total = self.listing.rows.len().saturating_sub(usize::from(self.listing.has_parent_row()));
        let hidden_on = crate::settings::General::get(cx).show_hidden;
        let is_grid = self.level().kind != ViewKind::Details;
        let is_search = self.search.is_some();
        let count_text = if self.loading {
            tr("Загрузка…").to_string()
        } else if is_search {
            trf("Найдено: {}", &[&total])
        } else {
            trf("{} шт.", &[&total])
        };

        h_flex()
            .id("pane-canvas-header")
            .w_full()
            .px_3()
            .pt_2p5()
            .pb_1p5()
            .gap_3()
            .items_center()
            .when(is_grid, |d| d.border_b_1().border_color(border))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2p5()
                    .items_baseline()
                    .child(
                        div()
                            .text_size(crate::ui::s(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(count_text),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .when(!is_search, |d| {
                        d.child(
                            Button::new("canvas-new-folder")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::FolderPlus)
                                .named_tooltip(tr("Новая папка (Ctrl+Shift+N)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_new_folder(&NewFolder, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("canvas-hidden")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::EyeOff)
                            .selected(hidden_on)
                            .named_tooltip(tr("Показывать скрытые файлы (Ctrl+H)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_hidden(cx);
                            })),
                    )
                    .child(div().w(px(1.)).h(crate::ui::s(14.)).mx_0p5().bg(border))
                    .child(
                        Button::new("canvas-view-list")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::List)
                            .selected(!is_grid)
                            .named_tooltip(tr("Таблица"))
                            .on_click(cx.listener(|this, _, _, cx| this.show_table(cx))),
                    )
                    .child(
                        Button::new("canvas-view-grid")
                            .ghost()
                            .xsmall()
                            .icon(Lucide::LayoutGrid)
                            .selected(is_grid)
                            .named_tooltip(tr("Плитка"))
                            .on_click(cx.listener(|this, _, _, cx| this.show_grid(cx))),
                    ),
            )
    }

    /// Which columns stand next to the name (by column index). In a narrow
    /// pane whole columns go, optional ones first, then Type, then date, then
    /// size, so the name keeps its least width and is never cut to a few letters.
    fn shown_cols(&self, cx: &App) -> [bool; 6] {
        let cols = self.columns(cx);
        let mut shown = [true; 6];
        shown[COL_LINK_TARGET] = cols.show_link_target;
        shown[COL_CLOUD_STATUS] = cols.show_cloud_status;
        let avail = self.list_w.get();
        if avail <= 0. {
            return shown;
        }
        for drop in [COL_CLOUD_STATUS, COL_LINK_TARGET, COL_TYPE, COL_MODIFIED, COL_SIZE] {
            if avail >= crate::ui::sf(cols.width(COL_NAME) + self.other_columns_w(&cols, shown, cx)) {
                break;
            }
            shown[drop] = false;
        }
        shown
    }

    fn columns(&self, cx: &App) -> crate::columns::Columns {
        let mut cols = self.col_live.clone().unwrap_or_else(|| {
            cx.try_global::<crate::settings::General>().map(|g| g.columns.clone()).unwrap_or_default()
        });
        cols.type_min = if self.search.is_some() || self.in_trash() { 260. } else { 0. };
        cols.date_width = self.date_width;
        cols
    }

    /// Everything in a row but the name column, in design px.
    fn other_columns_w(&self, cols: &crate::columns::Columns, shown: [bool; 6], cx: &App) -> f32 {
        let props: f32 = crate::prop_chooser::active_columns(cx).iter().map(|c| c.width).sum();
        let own: f32 = cols.order_all().iter().filter(|c| shown[**c]).map(|c| cols.width(*c)).sum();
        own + props + 14. + LIST_SCROLL_W
    }

    /// Fixed width of the name column in design px; None = it fills the row.
    fn name_col_w(&self, cols: &crate::columns::Columns, shown: [bool; 6], cx: &App) -> Option<f32> {
        let avail = self.list_w.get() / crate::ui::scale();
        cols.name_width(avail, self.other_columns_w(cols, shown, cx), self.listing.longest)
    }

    /// Keeps the columns as dragged, for every pane and the next start.
    fn end_resize(&mut self, cx: &mut Context<Self>) {
        self.end_scrub(cx);
        if self.resizing.take().is_some()
            && let Some(cols) = self.col_live.take()
        {
            change_columns(move |c| *c = cols, cx);
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (
            theme.muted_foreground,
            crate::design::resolve::ResolvedDesign::get(cx).border_color(theme.border),
        );
        let (sort_col, desc) = (self.listing.sort_col, self.listing.sort_desc);
        let sort_secondary = self.listing.sort_secondary;
        let shown = self.shown_cols(cx);
        let cols = self.columns(cx);
        let name_w = self.name_col_w(&cols, shown, cx);
        let list_w = self.list_w.get() / crate::ui::scale();
        // Where a drag of the name's edge starts from.
        let name_now = name_w.unwrap_or((list_w - self.other_columns_w(&cols, shown, cx)).max(cols.width(COL_NAME)));
        let drop_bg = theme.drag_border;
        let order: Vec<usize> = std::iter::once(COL_NAME).chain(cols.order_all()).filter(|c| shown[*c]).collect();
        let prop_cols = crate::prop_chooser::active_columns(cx);
        let last_own = order.last().copied();
        let has_props = !prop_cols.is_empty();
        let pane_entity = cx.entity();
        let show_link_target = cols.show_link_target;
        let show_cloud_status = cols.show_cloud_status;
        let columns_menu = Button::new("columns-menu")
            .ghost()
            .xsmall()
            .icon(Lucide::Columns3)
            .named_tooltip(tr("Колонки"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let pane_entity_link = pane_entity.clone();
                let pane_entity_cloud = pane_entity.clone();
                menu.item(
                    PopupMenuItem::new(tr(COLUMNS[COL_LINK_TARGET]))
                        .checked(show_link_target)
                        .on_click(move |_, _, cx| {
                            let _ = pane_entity_link.update(cx, |_, cx| {
                                change_columns(|c| c.show_link_target = !c.show_link_target, cx);
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr(COLUMNS[COL_CLOUD_STATUS]))
                        .checked(show_cloud_status)
                        .on_click(move |_, _, cx| {
                            let _ = pane_entity_cloud.update(cx, |_, cx| {
                                change_columns(|c| c.show_cloud_status = !c.show_cloud_status, cx);
                                cx.notify();
                            });
                        }),
                )
            });
        h_flex()
            .relative()
            .h(crate::ui::s(28.))
            .flex_shrink_0()
            // Mirror the uniform list's left padding and the row's own
            // padding/border below, so column edges line up with the rows.
            .pl_1()
            .pr(crate::ui::s(LIST_SCROLL_W))
            .border_b_1()
            .border_color(border)
            .text_size(crate::ui::s(LIST_SMALL))
            .text_color(muted)
            .child(
                h_flex()
                    .h_full()
                    .when(name_w.is_some(), |d| d.flex_shrink_0())
                    .when(name_w.is_none(), |d| d.flex_1())
                    .px_1()
                    .border_1()
                    .border_color(transparent_black())
                    .children(order.into_iter().map(|c| {
                let width = if c == COL_NAME { name_now } else { cols.width(c) };
                h_flex()
                    .id(("th", c))
                    .relative()
                    .h_full()
                    .when(c == COL_NAME && name_w.is_none(), |d| {
                        d.flex_1().min_w(crate::ui::s(cols.width(c))).overflow_hidden()
                    })
                    .when(c != COL_NAME || name_w.is_some(), |d| d.w(crate::ui::s(width)).flex_shrink_0().overflow_hidden())
                    .px_2()
                    .gap_1()
                    .cursor_pointer()
                    .when(c == COL_SIZE, |d| d.justify_end())
                    .child(match c {
                        COL_TYPE if self.search.is_some() => tr("Папка"),
                        COL_TYPE if self.in_trash() => tr("Откуда"),
                        COL_MODIFIED if self.in_trash() => tr("Удалён"),
                        _ => tr(COLUMNS[c]),
                    })
                    .when(c == sort_col, |d| {
                        d.child(
                            Icon::new(if desc { IconName::ChevronDown } else { IconName::ChevronUp })
                                .size_3(),
                        )
                    })
                    .when(c != sort_col && sort_secondary.is_some_and(|(sc, _)| sc == c), |d| {
                        let sec_desc = sort_secondary.is_some_and(|(_, d)| d);
                        d.child(
                            h_flex()
                                .items_center()
                                .gap_0p5()
                                .child(
                                    Icon::new(if sec_desc { IconName::ChevronDown } else { IconName::ChevronUp })
                                        .size(crate::ui::s(9.))
                                        .text_color(muted.opacity(0.65)),
                                )
                                .child(
                                    div()
                                        .text_size(crate::ui::s(8.))
                                        .text_color(muted.opacity(0.75))
                                        .child("2"),
                                ),
                        )
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        this.sort_by_with_shift(c, ev.modifiers().shift, cx)
                    }))
                    // A header dropped on another one takes its place.
                    .when(c != COL_NAME, |d| {
                        d.on_drag(DraggedColumn(c), |col, _, _, cx| {
                            let preview = DragPreview::new(
                                tr(COLUMNS[col.0]),
                                false,
                                DragVisual::Icon(Lucide::Columns3),
                                cx,
                            );
                            cx.new(move |_| preview)
                        })
                    })
                    .drag_over::<DraggedColumn>(move |s, _, _, _| s.bg(drop_bg))
                    .on_drop(cx.listener(move |_, col: &DraggedColumn, _, cx| {
                        let col = col.0;
                        change_columns(move |cols| cols.move_to(col, c), cx);
                    }))
                    .child(
                        // Drag the right edge to resize the column.
                        div()
                            .id(("resize", c))
                            .absolute()
                            .top_0()
                            .right_0()
                            .h_full()
                            .w(crate::ui::s(6.))
                            .when(has_props || Some(c) != last_own, |d| d.border_r_1().border_color(border))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    if ev.click_count == 2 {
                                        (this.resizing, this.col_live) = (None, None);
                                        change_columns(move |cols| cols.reset_width(c), cx);
                                        return;
                                    }
                                    this.resizing = Some((c, ev.position.x, px(width)));
                                }),
                            ),
                    )
            }))
            .children(prop_cols.into_iter().enumerate().map(|(pi, col)| {
                h_flex()
                    .id(("th-prop", pi))
                    .w(crate::ui::s(col.width))
                    .h_full()
                    .flex_shrink_0()
                    .px_2()
                    .truncate()
                    .child(crate::i18n::label(&col.label).to_string())
            }))
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right(crate::ui::s(1.))
                    .h_full()
                    .flex()
                    .items_center()
                    .child(columns_menu),
            )
    }

    /// Mouse selection, drag source and drop target behaviour shared by
    /// table rows and grid cells.
    #[allow(clippy::too_many_arguments)]
    /// What dragging entry `e` carries: the whole selection when it is selected.
    fn dragged_for(&self, e: &Entry, selected: bool, selection: &Arc<[PathBuf]>) -> DraggedFiles {
        // Taking something out of the Recycle Bin is "Restore". The synthetic
        // ".." parent row is never dragged out as a real folder.
        if self.in_trash() || is_parent_entry(e) {
            return DraggedFiles { paths: Arc::from([]) };
        }
        DraggedFiles {
            paths: if selected { Arc::clone(selection) } else { Arc::from([self.entry_path(e)]) },
        }
    }

    fn item_handlers(
        &self,
        el: Stateful<Div>,
        row: usize,
        e: &Entry,
        selected: bool,
        selection: &Arc<[PathBuf]>,
        drop_bg: Hsla,
        drag: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let path = self.entry_path(e);
        let dragged = self.dragged_for(e, selected, selection);
        let drag_visual = DragVisual::from_entry(&self.path, e, path.clone(), dragged.paths.len());
        let in_archive = matches!(self.loc, crate::location::Location::ArchiveEntry { .. });
        // Nothing is put into a folder that lies in the Recycle Bin.
        let is_dir = e.is_dir && !self.in_trash() && !is_parent_entry(e);
        // Writable archive files (zip, 7z, tar) accept dropped files too.
        let accepts_archive_drop = self.archive_drops_enabled
            && !e.is_dir
            && !self.in_trash()
            && fs::archive::writable_name(&e.name_lower);
        let accepts_drop = is_dir || accepts_archive_drop;
        let hover_path = path.clone();
        let (drop_dir, ext_dir, hint_dir, spring_dir1, spring_dir2) =
            (path.clone(), path.clone(), path.clone(), path.clone(), path);
        el.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.clear_hover_card(cx);
                this.focus(window, cx);
                this.pending_collapse = None;
                if ev.click_count == 2 {
                    this.open_row(row, window, cx);
                } else if ev.modifiers.control {
                    this.toggle_row(row, cx);
                } else if !ev.modifiers.shift && this.is_selected(row) && this.selected.len() > 1 {
                    // Keep the selection for a possible drag.
                    this.cursor = Some(row);
                    this.pending_collapse = Some(row);
                    cx.notify();
                } else {
                    this.set_cursor(row, ev.modifiers.shift, cx);
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                if this.pending_collapse.take() == Some(row) {
                    this.set_cursor(row, false, cx);
                }
            }),
        )
        .when(drag, |d| drag_source(d, dragged, drag_visual, in_archive))
        // Folders and writable archives accept drops; folders also spring-open
        // after hovering a drag for ~600 ms.
        .when(accepts_drop, |d| {
            d.drag_over::<DraggedFiles>(move |style, _, _, _| {
                style.bg(drop_bg.opacity(0.18)).border_1().border_color(drop_bg)
            })
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(drop_bg.opacity(0.18)).border_1().border_color(drop_bg)
                })
                // Runs after the listener of the pane's background, which has
                // set the hint of the pane's folder or dropped the old one.
                .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                    if ev.bounds.contains(&ev.event.position) {
                        this.clear_ghost_drop(cx);
                        let mods = window.modifiers();
                        let paths = ev.drag(cx).paths.clone();
                        show_drag_hint(&paths, &hint_dir, Some(cx.entity_id()), mods.shift, mods.control, cx);
                    }
                }))
                .when(is_dir, |d| {
                    d.on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                        if ev.bounds.contains(&ev.event.position) {
                            this.clear_ghost_drop(cx);
                            if !ev.drag(cx).paths.iter().any(|p| crate::util::path_eq(p, &spring_dir1)) {
                                this.arm_spring_folder(spring_dir1.clone(), window, cx);
                            }
                        } else if this.spring_target.as_ref() == Some(&spring_dir1) {
                            this.clear_spring();
                        }
                    }))
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                        if ev.bounds.contains(&ev.event.position) {
                            this.clear_ghost_drop(cx);
                            this.arm_spring_folder(spring_dir2.clone(), window, cx);
                        } else if this.spring_target.as_ref() == Some(&spring_dir2) {
                            this.clear_spring();
                        }
                    }))
                })
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    cx.stop_propagation();
                    let preview_only = this.is_alt_preview_drop(window);
                    this.pending_collapse = None;
                    this.clear_spring();
                    this.spring_back = None;
                    this.clear_ghost_drop(cx);
                    clear_drag_hint(cx);
                    if preview_only {
                        return;
                    }
                    drop_files(d.paths.to_vec(), drop_dir.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    let preview_only = this.is_alt_preview_drop(window);
                    this.pending_collapse = None;
                    this.clear_spring();
                    this.spring_back = None;
                    this.clear_ghost_drop(cx);
                    if preview_only {
                        return;
                    }
                    drop_files(d.paths().to_vec(), ext_dir.clone(), window, cx);
                }))
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.clear_hover_card(cx);
                this.focus(window, cx);
                if !this.is_selected(row) {
                    this.set_cursor(row, false, cx);
                }
            }),
        )
        // Explorer opens the menu on release.
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseUpEvent, window, cx| {
                cx.stop_propagation();
                this.clear_hover_card(cx);
                this.show_context_menu(false, ev.modifiers.shift, window, cx);
            }),
        )
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.hovered_row = Some(row);
                this.schedule_read_ahead(Some(row), cx);
                this.warm_menu(row, cx);
            } else {
                if this.hovered_row == Some(row) {
                    this.hovered_row = None;
                }
                this.cancel_read_ahead_for(&hover_path);
                if this.hover_card.as_ref().is_some_and(|h| h.row == row) {
                    this.clear_hover_card(cx);
                }
            }
        }))
        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
            if this.band.is_some() || this.timeline.scrubbing {
                return;
            }
            if this.resizing.is_none() {
                cx.stop_propagation();
            }
            this.hovered_row = Some(row);
            this.schedule_hover_card(row, ev.position, cx);
        }))
    }

    fn clear_hover_card(&mut self, cx: &mut Context<Self>) {
        self._hover_task = None;
        if let Some(h) = self.hover_card.take()
            && h.visible
        {
            cx.notify();
        }
    }

    fn schedule_hover_card(&mut self, row: usize, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if !crate::settings::General::get(cx).ui.hover_cards
            || self.ctx_menu.is_some()
            || self.resizing.is_some()
            || cx.has_active_drag()
        {
            self.clear_hover_card(cx);
            return;
        }
        if let Some(h) = &mut self.hover_card
            && h.row == row
        {
            if !h.visible {
                h.pos = pos;
            }
            return;
        }
        let Some(entry) = self.listing.entry(row).cloned() else {
            self.clear_hover_card(cx);
            return;
        };
        if is_parent_entry(&entry) {
            self.clear_hover_card(cx);
            return;
        }
        let path = self.entry_path(&entry);
        let was_visible = self.hover_card.as_ref().is_some_and(|h| h.visible);
        self.hover_card = Some(HoverCard {
            row,
            path: path.clone(),
            entry,
            pos,
            created: None,
            folder_size: None,
            visible: false,
        });
        if was_visible {
            cx.notify();
        }
        let dir_check = path;
        self._hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(450)).await;
            let (created, folder_size) = cx
                .background_spawn(async move {
                    let created = std::fs::metadata(&dir_check).and_then(|m| m.created()).ok();
                    let folder_size = crate::preview::cached_stats(&dir_check).and_then(|s| {
                        let g = s.lock().unwrap_or_else(|e| e.into_inner());
                        g.done.then_some(g.bytes)
                    });
                    (created, folder_size)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(h) = &mut this.hover_card
                    && h.row == row
                    && this.ctx_menu.is_none()
                {
                    h.created = created;
                    h.folder_size = folder_size;
                    h.visible = true;
                    cx.notify();
                }
            });
        }));
    }

    fn render_hover_card(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let h = self.hover_card.as_ref().filter(|h| h.visible)?;
        if self.ctx_menu.is_some() {
            return None;
        }
        let theme = cx.theme();
        let (bg, border, fg, muted) = (theme.popover, theme.border, theme.foreground, theme.muted_foreground);
        let dot_color: Hsla = if let Some(c) = crate::tags::tags_of(&h.path, cx)
            .first()
            .and_then(|tag| crate::themes::parse(&tag.color))
        {
            c
        } else if h.entry.is_dir {
            theme.warning
        } else {
            muted
        };
        let location = h
            .path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let size_val = if h.entry.is_dir {
            h.folder_size
                .or_else(|| self.listing.dir_sizes.get(&h.entry.name).copied())
                .map(fs::format_size)
        } else {
            Some(fs::format_size(h.entry.size))
        };
        let mod_val = h.entry.modified.map(format_relative_time);
        let cre_val = h.created.map(format_relative_time);

        let kv = |k: &'static str, v: String| {
            h_flex()
                .gap_3()
                .items_start()
                .text_xs()
                .child(div().w(crate::ui::s(108.)).flex_shrink_0().whitespace_nowrap().text_color(muted).child(tr(k)))
                .child(div().flex_1().min_w_0().truncate().text_color(fg).child(v))
        };

        let card = v_flex()
            .id("hover-info-card")
            .min_w(crate::ui::s(280.))
            .max_w(crate::ui::s(380.))
            .p_3()
            .gap_2()
            .rounded_lg()
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().size(crate::ui::s(8.)).rounded_full().flex_shrink_0().bg(dot_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(h.entry.name.clone()),
                    ),
            )
            .child(div().h(px(1.)).w_full().bg(border))
            .child(
                v_flex()
                    .gap_1()
                    .child(kv("Тип", h.entry.type_label()))
                    .when_some(size_val, |d, s| d.child(kv("Размер", s)))
                    .when_some(mod_val, |d, m| d.child(kv("Изменено", m)))
                    .when_some(cre_val, |d, c| d.child(kv("Создано", c)))
                    .child(kv("Расположение", location)),
            );

        Some(
            deferred(
                anchored()
                    .position(point(h.pos.x + crate::ui::s(14.), h.pos.y + crate::ui::s(18.)))
                    .snap_to_window_with_margin(crate::ui::s(12.))
                    .anchor(Anchor::TopLeft)
                    .child(card),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    fn render_group_header(&self, line: usize, g: usize, height: Pixels, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (muted, primary) = (theme.muted_foreground, theme.primary);
        let info = self.listing.groups.get(g)?;
        let title = info.title.clone();
        Some(
            h_flex()
                .id(("group", line))
                .h(height)
                .items_end()
                .pb_1()
                .px_2()
                .gap_2()
                .text_size(crate::ui::s(LIST_SMALL))
                .text_color(primary)
                .cursor_pointer()
                .child(
                    Icon::new(if info.collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).size_3(),
                )
                .child(info.title.clone())
                .child(div().text_color(muted).child(format!("{}", info.count)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle_group(&title, cx);
                    }),
                )
                .into_any_element(),
        )
    }

    /// The image shown for an entry in tile and icon views: a thumbnail when
    /// there is one, else a large icon.
    /// The thumbnail of `e`, if it has one and it is loaded (else it is asked for).
    fn thumb(&self, e: &Entry, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let path = self.entry_path(e);
        let kind = fs::Category::of(e);
        let image = !e.is_dir && kind == fs::Category::Image;
        let video = !e.is_dir && kind == fs::Category::Video;
        // Cloud items: only images get a (downloaded) thumbnail, and videos
        // where the service makes one; folders and other files keep their
        // icons, no shell request for a cloud address.
        let want = if crate::cloud_vfs::is_cloud(&path) {
            image || (video && crate::cloud_vfs::has_previews(&path))
        } else {
            cfg!(windows)
                || image
                || (!e.is_dir && crate::preview::has_worker_thumbnail(&path))
                || (video && self.in_timeline())
        };
        if !want {
            return None;
        }
        let cache = crate::preview::ThumbCache::global(cx);
        cache.update(cx, |c, cx| c.get(path, e.modified, cx))
    }

    fn big_visual(&self, e: &Entry, size: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let thumb = self.thumb(e, cx);
        let theme = cx.theme();
        let color = if e.is_dir { theme.primary } else { theme.muted_foreground };
        match thumb {
            Some(image) => img(image).max_w(size).max_h(size).object_fit(ObjectFit::Contain).into_any_element(),
            None => {
                let key = icons::key_for(e.dir().unwrap_or(&self.path), e);
                match icons::pack_icon(key, size * 0.8, cx) {
                    Some(icon) => icon,
                    None => Icon::new(if e.is_dir { IconName::Folder } else { IconName::File })
                        .size(size * 0.7)
                        .text_color(color)
                        .into_any_element(),
                }
            }
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let _part = crate::perf::part("rows");
        let measured = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
        if (measured - self.list_w.get()).abs() > 0.5 {
            cx.notify();
        }
        let focused = self.focus_handle.is_focused(window);
        let theme = cx.theme();
        let (muted, primary) = (theme.muted_foreground, theme.primary);
        let (active, active_border, hover) =
            (theme.list_active, theme.list_active_border, theme.list_hover);
        // The other side of two panes keeps its selection in a neutral surface
        // without the accent edge: only one side reads as the F5/F6 source.
        let side_active = self.side_active;
        let (active, active_border) =
            if side_active { (active, active_border) } else { (theme.secondary.opacity(0.75), theme.border) };
        let (active_fg, active_muted) = crate::glass::selection_ink(theme.background, active, theme.foreground, muted);
        let drop_bg = theme.drag_border;
        let k = crate::ui::scale();
        let design = crate::design::resolve::ResolvedDesign::get(cx);
        let selection_style = design.selection_style;
        let level = self.level();
        let cols = self.columns(cx);
        let shown = self.shown_cols(cx);
        // Next to the columns of the parent folders only the names fit.
        let only_names = self.special == Some(ViewMode::Columns);
        let name_w = if only_names { None } else { self.name_col_w(&cols, shown, cx) };
        let order = if only_names { Vec::new() } else { cols.order_all().to_vec() };
        let selection = self.selected_paths_arc();
        let general_cfg = cx.try_global::<crate::settings::General>().cloned();
        let show_targets = general_cfg.as_ref().is_some_and(|g| g.show_link_targets);
        let zebra_rows = general_cfg.as_ref().is_some_and(|g| g.ui.zebra_rows);
        let grid_hide_labels = general_cfg.as_ref().is_some_and(|g| g.ui.grid_hide_labels);
        let zebra_bg = theme.foreground.opacity(0.035);

        if level.kind != ViewKind::Details {
            let cell_w = px(level.cell_w);
            let cell_h = if level.kind == ViewKind::List { px(self.row_height()) } else { px(level.cell_h) };
            let visual = px(level.visual);
            let hide_labels = grid_hide_labels && level.kind == ViewKind::Icons;
            let lines = self.lines.clone();
            return range
                .filter_map(|line| match lines.get(line)? {
                    Line::Header(g) => self.render_group_header(line, *g, cell_h, cx),
                    Line::Items(a, b) => {
                        let mut row_el = h_flex().id(("line", line)).h(cell_h).gap_1();
                        for disp in *a..*b {
                            let Some(Disp::Item(row)) = self.listing.display.get(disp).copied() else { continue };
                            let Some(e) = self.listing.entry(row).cloned() else { continue };
                            let selected = self.selected.contains(e.key_ref().as_ref());
                            let muted = if selected { active_muted } else { muted };
                            let is_cursor = focused && self.cursor_shown && self.cursor == Some(row);
                            let mark = self.mark_color(&e, cx);
                            let badge = self.git_badge(&e, cx);
                            let lock = lock_badge(&e, muted);
                            let ignored = self.git_ignored(&e);
                            let cut = self.is_cut(&e, cx);
                            let size_text = self.size_label(&e);
                            let pic = self.big_visual(&e, visual, cx);
                            let entry_full = self.entry_path(&e);
                            let spring_frac = if e.is_dir { self.spring_progress_for(&entry_full) } else { None };
                            let tag_dots = crate::tags::tags_of(&entry_full, cx);
                            let dimmed = self
                                .hovered_tag
                                .as_ref()
                                .is_some_and(|id| !tag_dots.iter().any(|t| t.id == *id));
                            let inline_state = self.inline_rename.as_ref().filter(|r| r.key == e.name).map(|r| r.input.clone());
                            let zebra_here = zebra_rows && level.kind == ViewKind::List && line % 2 == 1;
                            let base = div()
                                .id(("cell", row))
                                .role(Role::ListItem)
                                .aria_label(e.name.clone())
                                .aria_selected(selected)
                                .when(is_cursor, |d| d.aria_active_descendant())
                                .w(cell_w)
                                .h(cell_h)
                                .flex_shrink_0()
                                .p_1()
                                .rounded_md()
                                .border_1()
                                .border_color(if is_cursor { active_border } else { transparent_black() })
                                .when(!selected && zebra_here, |d| d.bg(zebra_bg))
                                .when_some(mark, |d, c| d.bg(c.opacity(0.16)))
                                .when(selected, |d| match selection_style {
                                    crate::design::style::SelectionStyle::Fill => {
                                        d.bg(active).text_color(active_fg)
                                    }
                                    crate::design::style::SelectionStyle::Outline => d
                                        .bg(active.opacity(0.45))
                                        .text_color(active_fg)
                                        .border_1()
                                        .border_color(primary)
                                        .rounded(px(design.radius.min(8.))),
                                    crate::design::style::SelectionStyle::LeftBar => d
                                        .bg(active.opacity(0.55))
                                        .text_color(active_fg)
                                        .border_t_0()
                                        .border_r_0()
                                        .border_b_0()
                                        .border_l_2()
                                        .border_color(primary),
                                    crate::design::style::SelectionStyle::Pill => {
                                        let pill = if matches!(level.kind, ViewKind::Tiles | ViewKind::Icons) {
                                            d.rounded(px(design.radius.max(8.)))
                                        } else {
                                            d.rounded_full()
                                        };
                                        pill.bg(active).text_color(active_fg)
                                    }
                                })
                                .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                                .when(e.hidden, |d| d.opacity(0.55))
                                .when(ignored, |d| d.opacity(0.5))
                                .when(cut, |d| d.opacity(0.45))
                                .when(dimmed, |d| d.opacity(0.32))
                                .relative()
                                .overflow_hidden()
                                .when_some(spring_frac, |d, frac| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .left_0()
                                            .h(px(2.))
                                            .w(relative(frac))
                                            .rounded_full()
                                            .bg(primary),
                                    )
                                });
                            let base = if hide_labels {
                                let tip: SharedString = e.name.clone().into();
                                base.tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                                })
                            } else {
                                base
                            };
                            let cell = if level.kind == ViewKind::List {
                                base.flex().flex_row().items_center().gap_2().px_2().py_0()
                                    .child(div().size(visual).flex_shrink_0().flex().items_center().justify_center().child(pic))
                                    .child(match inline_state.clone() {
                                        Some(state) => self.inline_input_el(&state, cx),
                                        None => name_el(&e, false, true, cx).into_any_element(),
                                    })
                                    .children(lock)
                                    .children(badge)
                            } else if level.kind == ViewKind::Tiles {
                                base.flex().flex_row().items_center().gap_2().child(
                                    div().size(visual).flex_shrink_0().flex().items_center().justify_center().child(pic),
                                )
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .child(name_el(&e, show_targets, true, cx).text_size(crate::ui::s(LIST_TEXT * 0.875)))
                                                .children(lock)
                                                .children(badge),
                                        )
                                        .child(div().text_size(crate::ui::s(LIST_SMALL)).text_color(muted).truncate().child(e.type_label()))
                                        .child(div().text_size(crate::ui::s(LIST_SMALL)).text_color(muted).child(size_text)),
                                )
                            } else if hide_labels {
                                base.flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .child(div().size(visual).flex_shrink_0().flex().items_end().justify_center().child(pic))
                            } else {
                                let show_ext = general_cfg.as_ref().is_none_or(|g| g.show_extensions);
                                let cut_middle = general_cfg.as_ref().is_none_or(|g| g.cut_names_in_middle);
                                let label_str = {
                                    let shown = e.shown(show_ext);
                                    let full = if e.link { format!("↪ {shown}") } else { shown.to_owned() };
                                    let budget = ((level.cell_w / crate::ui::scale() / 6.5) * 2.0).max(16.0) as usize;
                                    let chars: Vec<char> = full.chars().collect();
                                    if chars.len() > budget {
                                        if cut_middle {
                                            let tail = (budget / 3).max(5);
                                            let head = budget.saturating_sub(tail + 1);
                                            let a: String = chars[..head].iter().collect();
                                            let b: String = chars[chars.len() - tail..].iter().collect();
                                            format!("{a}…{b}")
                                        } else {
                                            let a: String = chars[..budget.saturating_sub(1)].iter().collect();
                                            format!("{a}…")
                                        }
                                    } else {
                                        full
                                    }
                                };
                                base.flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_1()
                                    .child(div().size(visual).flex_shrink_0().flex().items_end().justify_center().child(pic))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .justify_center()
                                            .items_start()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .h(crate::ui::s(30.))
                                                    .overflow_hidden()
                                                    .text_size(crate::ui::s(LIST_SMALL))
                                                    .line_height(crate::ui::s(15.))
                                                    .text_center()
                                                    .when(e.broken, |d| d.text_color(cx.theme().danger))
                                                    .child(label_str),
                                            )
                                            .children(lock),
                                    )
                            };
                            row_el = row_el.child(self.item_handlers(cell, row, &e, selected, &selection, drop_bg, true, cx));
                        }
                        Some(row_el.into_any_element())
                    }
                })
                .collect();
        }

        let row_h = px(self.row_height());
        let full_row = Self::details_row_fills_width(name_w);
        let prop_cols = if only_names { Vec::new() } else { crate::prop_chooser::active_columns(cx) };
        if !prop_cols.is_empty() {
            let canonicals: Vec<String> = prop_cols.iter().map(|c| c.canonical.clone()).collect();
            let plugin_prefs = general_cfg.as_ref().map(|g| g.plugins.clone()).unwrap_or_default();
            let cache_key = (canonicals.clone(), plugin_prefs.clone(), crate::plugins::list_generation());
            if self.prop_cache_key != cache_key {
                self.prop_cache.clear();
                self.prop_pending.clear();
                self.prop_cache_key = cache_key.clone();
            }
            let mut to_fetch: Vec<PathBuf> = Vec::new();
            for d in range.clone() {
                if let Some(Disp::Item(row)) = self.listing.display.get(d).copied()
                    && let Some(e) = self.listing.entry(row)
                    && !e.is_dir
                {
                    let fp = self.entry_path(e);
                    if !self.prop_cache.contains_key(&fp) && self.prop_pending.insert(fp.clone()) {
                        to_fetch.push(fp);
                    }
                }
            }
            if !to_fetch.is_empty() {
                let has_plugin_cols = canonicals.iter().any(|c| c.starts_with("plugin:"));
                let has_builtin_cols = canonicals.iter().any(|c| !c.starts_with("plugin:"));
                cx.spawn(async move |this, cx| {
                    let fetched: Vec<(PathBuf, Vec<folderfox_core::propcols::PropValue>)> = cx
                        .background_spawn(async move {
                            let plugin_vals = if has_plugin_cols {
                                crate::plugins::request_columns(&to_fetch, &canonicals, &plugin_prefs)
                            } else {
                                HashMap::new()
                            };
                            to_fetch
                                .into_iter()
                                .map(|p| {
                                    let mut vals = if has_builtin_cols {
                                        #[cfg(windows)]
                                        {
                                            folderfox_win::propcols::read_file_properties(&p, &canonicals)
                                        }
                                        #[cfg(not(windows))]
                                        {
                                            crate::portable_props::read_portable_properties(&p, &canonicals)
                                        }
                                    } else {
                                        vec![folderfox_core::propcols::PropValue::Empty; canonicals.len()]
                                    };
                                    if let Some(pairs) = plugin_vals.get(&p) {
                                        for (idx, canon) in canonicals.iter().enumerate() {
                                            if let Some((_, v)) = pairs.iter().find(|(k, _)| k == canon)
                                                && idx < vals.len()
                                            {
                                                vals[idx] = folderfox_core::propcols::PropValue::Text(v.clone());
                                            }
                                        }
                                    }
                                    (p, vals)
                                })
                                .collect()
                        })
                        .await;
                    let _ = this.update(cx, |pane, cx| {
                        if pane.prop_cache_key != cache_key {
                            return;
                        }
                        const MAX_PROP_CACHE: usize = 6_000;
                        if pane.prop_cache.len().saturating_add(fetched.len()) > MAX_PROP_CACHE {
                            pane.prop_cache.clear();
                        }
                        for (p, vals) in fetched {
                            pane.prop_pending.remove(&p);
                            pane.prop_cache.insert(p, vals);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        let hover_cards = general_cfg.as_ref().is_none_or(|g| g.ui.hover_cards);
        let show_ext = general_cfg.as_ref().is_none_or(|g| g.show_extensions);
        let middle_cut = general_cfg.as_ref().is_none_or(|g| g.cut_names_in_middle);
        let name_budget_chars = if middle_cut {
            let col_px = name_w.unwrap_or_else(|| cols.width(COL_NAME)) * k;
            ((col_px - crate::ui::sf(44.)).max(96.) / crate::ui::sf(7.4)).clamp(18., 96.) as usize
        } else {
            0
        };
        let visible_names: Vec<String> = if middle_cut {
            range
                .clone()
                .filter_map(|d| match self.listing.display.get(d).copied()? {
                    Disp::Item(r) => self.listing.entry(r).map(|e| e.shown(show_ext).to_string()),
                    Disp::Header(_) => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let visible_refs: Vec<&str> = visible_names.iter().map(|s| s.as_str()).collect();

        range
            .filter_map(|d| {
                let row = match *self.listing.display.get(d)? {
                    Disp::Item(row) => row,
                    Disp::Header(g) => return self.render_group_header(d, g, row_h, cx),
                };
                let e = self.listing.entry(row)?.clone();
                let entry_full = self.entry_path(&e);
                let spring_frac = if e.is_dir { self.spring_progress_for(&entry_full) } else { None };
                let snippet = self.search_snippets.get(&entry_full).cloned();
                let tag_dots = crate::tags::tags_of(&entry_full, cx);
                let dimmed = self
                    .hovered_tag
                    .as_ref()
                    .is_some_and(|id| !tag_dots.iter().any(|t| t.id == *id));
                let inline_state = self.inline_rename.as_ref().filter(|r| r.key == e.name).map(|r| r.input.clone());
                let prop_vals = self.prop_cache.get(&entry_full).cloned();
                let selected = self.selected.contains(e.key_ref().as_ref());
                let muted = if selected { active_muted } else { muted };
                let is_cursor = focused && self.cursor_shown && self.cursor == Some(row);
                let mark = self.mark_color(&e, cx);
                let badge = self.git_badge(&e, cx);
                let lock = lock_badge(&e, muted);
                let ignored = self.git_ignored(&e);
                let cut = self.is_cut(&e, cx);
                let size_text = self.size_label(&e);
                let icon = if level.visual > crate::ui::sf(18.) {
                    self.big_visual(&e, px(level.visual), cx)
                } else {
                    icons::icon_sized(
                        icons::key_for(e.dir().unwrap_or(&self.path), &e),
                        if e.is_dir { IconName::Folder } else { IconName::File },
                        if e.is_dir { primary } else { muted },
                        crate::ui::s(LIST_ICON),
                        cx,
                    )
                };
                let cell = |c: usize| div().w(px(cols.width(c) * k)).flex_shrink_0().px_2().truncate();
                // When HoverCard is enabled, it already renders the full wrapped name;
                // only attach the single-line tooltip when HoverCard is turned off.
                let long_name = (!hover_cards && e.name.chars().count() > 32).then(|| SharedString::from(e.name.clone()));
                let shown_label = e.shown(show_ext);
                let disambig = if middle_cut {
                    disambiguate_middle_name(shown_label.as_ref(), &visible_refs, name_budget_chars)
                } else {
                    None
                };
                let mono = cx.theme().mono_font_family.clone();
                let zebra_here = zebra_rows && d % 2 == 1;
                let multi_line = snippet.is_some();
                let el = h_flex()
                    .id(("row", row))
                    // For screen readers: an item named by the file, its
                    // selection, and the cursor row as the focused one.
                    .role(Role::ListItem)
                    .aria_label(e.name.clone())
                    .aria_selected(selected)
                    .when(is_cursor, |d| d.aria_active_descendant())
                    .when_some(long_name, |d, name| {
                        d.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx))
                    })
                    .when(full_row, |d| d.w_full())
                    .when(!full_row, |d| d.flex_shrink_0())
                    .h(row_h)
                    .relative()
                    .px_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(if is_cursor && side_active {
                        active_border.opacity(0.85)
                    } else if selected {
                        active_border.opacity(if side_active { 0.45 } else { 0.25 })
                    } else {
                        transparent_black()
                    })
                    .when(!selected && zebra_here, |d| d.bg(zebra_bg))
                    .when_some(mark, |d, c| d.bg(c.opacity(0.16)))
                    .when(selected, |d| match selection_style {
                        crate::design::style::SelectionStyle::Fill => d.bg(active).text_color(active_fg),
                        crate::design::style::SelectionStyle::Outline => d
                            .bg(active.opacity(0.45))
                            .text_color(active_fg)
                            .border_1()
                            .border_color(primary)
                            .rounded(px(design.radius.min(8.))),
                        crate::design::style::SelectionStyle::LeftBar => d
                            .bg(active.opacity(0.55))
                            .text_color(active_fg)
                            .border_t_0()
                            .border_r_0()
                            .border_b_0()
                            .border_l_2()
                            .border_color(primary),
                        crate::design::style::SelectionStyle::Pill => {
                            let pill = if multi_line {
                                d.rounded(px(design.radius.max(8.)))
                            } else {
                                d.rounded_full()
                            };
                            pill.bg(active).text_color(active_fg).mx_1()
                        }
                    })
                    .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                    .when(e.hidden, |d| d.opacity(0.55))
                    .when(ignored, |d| d.opacity(0.5))
                    .when(cut, |d| d.opacity(0.45))
                    .when(dimmed, |d| d.opacity(0.32))
                    .child(
                        h_flex()
                            .map(|d| match name_w {
                                Some(w) => d.w(px(w * k)).flex_shrink_0(),
                                None => d.flex_1().min_w(px(cols.width(COL_NAME) * k)),
                            })
                            .px_2()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .id(("name", row))
                                    .min_w_0()
                                    .gap_2()
                                    .overflow_hidden()
                                    .when(snippet.is_some() || inline_state.is_some(), |d| d.flex_1().items_center())
                                    .child(icon)
                                    .child(match inline_state.clone() {
                                        Some(state) => self.inline_input_el(&state, cx),
                                        None => {
                                            let name =
                                                name_el_with(&e, disambig.as_deref(), show_targets, true, cx);
                                            match snippet {
                                                Some((line_no, text)) => v_flex()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .overflow_hidden()
                                                    .child(name)
                                                    .child(
                                                        div()
                                                            .text_size(crate::ui::s(11.))
                                                            .line_height(crate::ui::s(13.))
                                                            .text_color(muted)
                                                            .truncate()
                                                            .child(format!("L{line_no}: {text}")),
                                                    )
                                                    .into_any_element(),
                                                None => name.into_any_element(),
                                            }
                                        }
                                    })
                                    .children(lock),
                            )
                            .children(tag_dots.into_iter().enumerate().map(|(ti, t)| {
                                let rgb = u32::from_str_radix(&t.color, 16).unwrap_or(0x3b82f6);
                                let hover_id = t.id.clone();
                                let click_id = t.id.clone();
                                div()
                                    .id(("tag-dot", row.wrapping_mul(64).wrapping_add(ti)))
                                    .w(crate::ui::s(8.))
                                    .h(crate::ui::s(8.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(gpui_kit::rgb(rgb))
                                    .cursor_pointer()
                                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                        if *hovered {
                                            this.hovered_tag = Some(hover_id.clone());
                                        } else if this.hovered_tag.as_deref() == Some(hover_id.as_str()) {
                                            this.hovered_tag = None;
                                        }
                                        cx.notify();
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_: &mut Self, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.hovered_tag = None;
                                        this.toggle_tag_filter(&click_id, window, cx);
                                    }))
                            }))
                            .children(
                                crate::file_progress::has_any()
                                    .then(|| crate::file_progress::state_of(&entry_full))
                                    .flatten()
                                    .map(|st| crate::file_progress::badge_element(st, cx.theme())),
                            )
                            .children(badge),
                    )
                    .children(order.iter().copied().filter(|c| shown[*c]).map(|c| {
                        let text: SharedString = match c {
                            COL_MODIFIED => fs::format_time(e.modified).into(),
                            COL_TYPE => match e.dir() {
                                // Search results show where they are.
                                Some(dir) => dir.to_string_lossy().into_owned().into(),
                                None => e.type_label().into(),
                            },
                            COL_LINK_TARGET => e
                                .target()
                                .filter(|_| e.link)
                                .map(|t| t.display().to_string())
                                .unwrap_or_default()
                                .into(),
                            COL_CLOUD_STATUS => fs::cloud_sync_label(e.sync_state).into(),
                            _ => size_text.clone().into(),
                        };
                        cell(c)
                            .when(c == COL_SIZE, |d| d.text_right())
                            .when(c == COL_SIZE || c == COL_MODIFIED, |d| d.font_family(mono.clone()))
                            .text_color(muted)
                            .child(text)
                    }))
                    .children(prop_cols.iter().enumerate().map(|(pi, col)| {
                        let text = prop_vals
                            .as_ref()
                            .and_then(|v| v.get(pi))
                            .map(|v| v.display().to_string())
                            .unwrap_or_default();
                        div().w(crate::ui::s(col.width)).flex_shrink_0().px_2().truncate().text_color(muted).child(text)
                    }))
                    .when_some(spring_frac, |d, frac| {
                        d.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .h(px(2.))
                                .w(relative(frac))
                                .rounded_full()
                                .bg(primary),
                        )
                    });
                let row_el = self.item_handlers(el, row, &e, selected, &selection, drop_bg, true, cx);
                Some(h_flex().w_full().h(row_h).child(row_el).into_any_element())
            })
            .collect()
    }

    /// Whether a Details row stretches across the pane (name column fills
    /// the space) instead of shrinking to its visible fixed-width columns.
    fn details_row_fills_width(name_w: Option<f32>) -> bool {
        name_w.is_none()
    }

    /// Invalidates the cached grid line layout immediately (e.g. when clearing rows on navigation).
    fn invalidate_lines(&mut self) {
        self.rows_rev = self.rows_rev.wrapping_add(1);
        self.lines = Arc::from([]);
        self.lines_key = (u64::MAX, 0, 0);
        self.row_line.clear();
    }

    /// Splits the display into grid lines of `cols` cells; headers get a line
    /// of their own. Cached by `(rows_rev, display.len(), cols)` so repaints never rebuild O(N).
    fn build_lines(&mut self, cols: usize) {
        let cols = cols.max(1);
        let key = (self.rows_rev, self.listing.display.len(), cols);
        if self.lines_key == key {
            return;
        }
        self.cols = cols;
        self.lines_key = key;
        let display = &self.listing.display;
        let mut lines = Vec::with_capacity(display.len() / cols + 1);
        self.row_line.clear();
        self.row_line.reserve(self.listing.rows.len());
        let mut i = 0;
        while i < display.len() {
            match display[i] {
                Disp::Header(g) => {
                    lines.push(Line::Header(g));
                    i += 1;
                }
                Disp::Item(_) => {
                    let start = i;
                    while i < display.len() && i - start < self.cols && matches!(display[i], Disp::Item(_)) {
                        self.row_line.push(lines.len());
                        i += 1;
                    }
                    lines.push(Line::Items(start, i));
                }
            }
        }
        self.lines = Arc::from(lines);
    }

    /// The line to scroll to for a row, in the current view.
    fn line_of(&self, row: usize) -> usize {
        if self.level().kind == ViewKind::Details {
            self.listing.disp_of(row)
        } else {
            self.row_line.get(row).copied().unwrap_or(0)
        }
    }

    fn ensure_grid_lines(&mut self) {
        let level = self.level();
        if level.kind == ViewKind::Details || self.in_timeline() {
            return;
        }
        let width = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
        let width = if width > 0. { width } else { 800. };
        let cell = level.cell_w + crate::ui::sf(4.);
        self.build_lines(((width - crate::ui::sf(8. + LIST_SCROLL_W)) / cell).floor().max(1.) as usize);
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// The current view level in real pixels (UI scale applied).
    fn level(&self) -> Level {
        match self.special {
            Some(ViewMode::List) => LIST_LEVEL.scaled(),
            // Not a table; its own sizes are in `timeline.rs`.
            Some(ViewMode::Timeline) => level_at(DEFAULT_GRID_ZOOM).scaled(),
            _ => level_at(self.zoom).scaled(),
        }
    }

    /// Row height for Details and compact List rows in window px. Both
    /// rendering and hit-testing / marquee / scroll math read this same helper
    /// so pointer targets never drift; rows scale with the resolved density
    /// and keep a legible minimum (22 unscaled px). Content-search hits reserve
    /// a second line for the matched line snippet.
    fn row_height(&self) -> f32 {
        let level = self.level();
        if !matches!(level.kind, ViewKind::Details | ViewKind::List) {
            return level.cell_h;
        }
        let base = if level.kind == ViewKind::Details
            && !self.search_snippets.is_empty()
            && self.special != Some(ViewMode::Columns)
        {
            level.cell_h.max(crate::ui::sf(44.))
        } else {
            level.cell_h
        };
        (base * self.row_height_scale).max(crate::ui::sf(22.))
    }

    /// The columns left of the list in the Columns view.
    pub fn parent_columns(&self) -> Option<Entity<crate::parent_columns::ParentColumns>> {
        self.parents.clone().filter(|_| self.search.is_none() && self.special == Some(ViewMode::Columns))
    }

    pub fn view_mode(&self) -> ViewMode {
        self.special.unwrap_or(match level_at(self.zoom).kind {
            ViewKind::Details | ViewKind::List => ViewMode::Details,
            ViewKind::Tiles => ViewMode::Cards,
            ViewKind::Icons => ViewMode::Grid,
        })
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.auto_grid = false;
        self.timeline_chosen(mode);
        let kind = |z: f32| level_at(z).kind;
        let zoom = match mode {
            ViewMode::List | ViewMode::Timeline => self.zoom,
            ViewMode::Details | ViewMode::Columns if kind(self.zoom) == ViewKind::Details => self.zoom,
            ViewMode::Details | ViewMode::Columns => self.last_zoom[0],
            ViewMode::Cards if kind(self.zoom) == ViewKind::Tiles => self.zoom,
            ViewMode::Cards if kind(self.last_zoom[1]) == ViewKind::Tiles => self.last_zoom[1],
            ViewMode::Cards => CARDS_ZOOM,
            ViewMode::Grid if kind(self.zoom) == ViewKind::Icons => self.zoom,
            ViewMode::Grid if kind(self.last_zoom[1]) == ViewKind::Icons => self.last_zoom[1],
            ViewMode::Grid => DEFAULT_GRID_ZOOM,
        };
        self.special = None;
        self.set_zoom(zoom, cx);
        self.special = matches!(mode, ViewMode::List | ViewMode::Columns | ViewMode::Timeline).then_some(mode);
        self.parents = (mode == ViewMode::Columns).then(|| {
            let (pane, path) = (cx.entity(), self.path.clone());
            cx.new(|cx| crate::parent_columns::ParentColumns::new(&pane, path, cx))
        });
        self.ensure_grid_lines();
        self.queue_layout_save(cx);
        cx.emit(PaneEvent::Changed);
        cx.notify();
    }

    /// The "adaptive view" setting: a folder of mostly pictures and videos
    /// opens as a grid, the next ordinary one as a table again.
    fn adapt_view(&mut self, cx: &mut Context<Self>) {
        if !crate::settings::General::get(cx).adaptive_view || self.special.is_some() || self.layout_view_saved {
            return;
        }
        let files = self.listing.entries.iter().filter(|e| !e.is_dir && !e.hidden).count();
        let media = self
            .listing
            .entries
            .iter()
            .filter(|e| !e.hidden && matches!(fs::Category::of(e), fs::Category::Image | fs::Category::Video))
            .count();
        let want = files >= 4 && media * 10 >= files * 7;
        let was_restoring = self.restoring_layout;
        self.restoring_layout = true;
        if want && !self.is_grid() {
            self.show_grid(cx);
            self.auto_grid = true;
        } else if !want && std::mem::take(&mut self.auto_grid) {
            self.show_table(cx);
        }
        self.restoring_layout = was_restoring;
    }

    pub fn is_grid(&self) -> bool {
        self.level().kind != ViewKind::Details
    }

    /// The "Table" button: back to the table at the size it last had (100%
    /// the first time), never the smallest level.
    pub fn show_table(&mut self, cx: &mut Context<Self>) {
        if self.is_grid() {
            self.set_zoom(self.last_zoom[0], cx);
        }
    }

    /// The "Tiles" button: icons at the size they last had.
    pub fn show_grid(&mut self, cx: &mut Context<Self>) {
        if !self.is_grid() {
            self.set_zoom(self.last_zoom[1], cx);
        }
    }

    /// Restores a tab's saved view, zoom and sort from `session.json` without
    /// overwriting the folder's own entry in `layouts.json`.
    pub fn restore_session_view(
        &mut self,
        zoom: Option<f32>,
        view: Option<ViewMode>,
        timeline: Option<&str>,
        sort: Option<(usize, bool)>,
        cx: &mut Context<Self>,
    ) {
        let was_restoring = self.restoring_layout;
        self.restoring_layout = true;
        if let Some(z) = zoom {
            self.set_zoom(z, cx);
        }
        if view == Some(ViewMode::Timeline) {
            self.restore_timeline(timeline.unwrap_or_default(), cx);
        } else if let Some(v) = view {
            self.set_view_mode(v, cx);
        }
        if let Some((col, desc)) = sort {
            self.set_sort_state(col, desc, cx);
        }
        self.restoring_layout = was_restoring;
    }

    pub fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = clamp_zoom(zoom);
        // The wheel leaves the list; the columns keep any table size.
        let left = matches!(self.special, Some(ViewMode::List | ViewMode::Timeline))
            || (self.special.is_some() && level_at(zoom).kind != ViewKind::Details);
        if left {
            self.special = None;
            self.parents = None;
        }
        if zoom != self.zoom || left {
            if left || level_at(zoom).kind != level_at(self.zoom).kind {
                self.shown += 1;
            }
            self.zoom = zoom;
            self.last_zoom[usize::from(self.is_grid())] = zoom;
            self.ensure_grid_lines();
            if let Some(r) = self.cursor {
                self.reveal_row(r, cx);
            }
            self.queue_layout_save(cx);
            cx.emit(PaneEvent::Changed);
            cx.notify();
        }
    }
}

impl Render for FilePane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("pane render");
        let _part = crate::perf::part("pane");
        if !cx.has_active_drag() {
            if self.spring_target.is_some() {
                self.clear_spring();
            }
            self.spring_back = None;
            if self.ghost_drop.take().is_some() {
                self._ghost_drop_task = None;
            }
        }
        self.row_height_scale = crate::design::resolve::ResolvedDesign::get(cx).row_height_scale;
        self.list_w.set(f32::from(self.scroll.0.borrow().base_handle.bounds().size.width));
        if crate::perf::spin() == Some("pane") && self.focus_handle.is_focused(window) {
            window.request_animation_frame();
        }
        if self.spring_target.is_some() {
            window.request_animation_frame();
        }
        let restore_pill = self.render_restore_selection_pill(cx);
        let ghost_drop = self.render_ghost_drop(cx);
        // Evicted thumbnails are freed directly across all windows via `App::drop_image`.
        let level = self.level();
        let grid = level.kind != ViewKind::Details;
        if grid && !self.in_timeline() {
            let width = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width);
            let width = if width > 0. { width } else { 800. };
            let cell = level.cell_w + crate::ui::sf(4.);
            self.build_lines(((width - crate::ui::sf(8. + LIST_SCROLL_W)) / cell).floor().max(1.) as usize);
        }
        // The list stays rendered on an error, so the pane keeps keyboard
        // focus and Backspace / Alt+Left still work.
        let error = self.error.clone().map(|err| {
            let hints = cx.try_global::<crate::settings::General>().is_none_or(|g| g.empty_hints);
            v_flex()
                .px_4()
                .py_2()
                .gap_2()
                .child(div().text_sm().text_color(cx.theme().danger).child(err))
                .when(hints, |d| {
                    d.child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("error-retry").xsmall().outline().label(tr("Повторить")).on_click(
                                cx.listener(|this, _, window, cx| this.on_refresh(&Refresh, window, cx)),
                            ))
                            .child(Button::new("error-back").xsmall().ghost().label(tr("Назад")).on_click(
                                cx.listener(|this, _, window, cx| this.go_back(window, cx)),
                            )),
                    )
                })
        });
        // No row to show (the folder may still have items, filtered away).
        let empty_hint = self.render_empty_hint(self.listing.rows.is_empty(), cx);
        let offline = self.offline_banner.clone().map(|msg| {
            let theme = cx.theme();
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.warning.opacity(0.14))
                .border_b_1()
                .border_color(theme.warning.opacity(0.35))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .min_w_0()
                        .child(Icon::new(IconName::Info).size_3p5().text_color(theme.warning))
                        .child(div().text_xs().text_color(theme.foreground).truncate().child(msg)),
                )
                .child(
                    Button::new("offline-retry")
                        .xsmall()
                        .outline()
                        .label(tr("Повторить"))
                        .on_click(cx.listener(|this, _, window, cx| this.on_refresh(&Refresh, window, cx))),
                )
        });
        let count = if grid { self.lines.len() } else { self.listing.display.len() };
        let menu_layer = self.ctx_menu.as_ref().map(|m| {
            let win = window.bounds().size;
            deferred(
                anchored().child(
                    div()
                        .w(win.width)
                        .h(win.height)
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.modifiers.control || ev.keystroke.modifiers.alt || ev.keystroke.modifiers.platform {
                                return;
                            }
                            let cur = this.ctx_menu.as_ref().map(|m| m.filter.clone()).unwrap_or_default();
                            if ev.keystroke.key == "backspace" && !cur.is_empty() {
                                let mut next = cur;
                                next.pop();
                                this.update_ctx_menu_filter(next, window, cx);
                                cx.stop_propagation();
                            } else if ev.keystroke.key == "escape" && !cur.is_empty() {
                                this.update_ctx_menu_filter(String::new(), window, cx);
                                cx.stop_propagation();
                            } else if let Some(ch) = &ev.keystroke.key_char
                                && !ch.is_empty()
                                && ch.chars().all(|c| !c.is_control())
                                && ch != " "
                            {
                                let next = format!("{cur}{ch}");
                                this.update_ctx_menu_filter(next, window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(
                            anchored()
                                .position(m.pos)
                                .snap_to_window_with_margin(crate::ui::s(8.))
                                .anchor(Anchor::TopLeft)
                                .child(crate::motion::pop(("ctx-menu-in", m.menu.entity_id()), div().child(m.menu.clone()))),
                        ),
                ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
        });

        let timeline = self.in_timeline().then(|| self.render_timeline(window, cx));
        let dense = if self.special == Some(ViewMode::List) { LIST_LEVEL } else { level_at(self.zoom) }.cell_h;
        let text_size = LIST_TEXT.min(dense * 0.78);
        if !grid {
            // A monospaced timestamp plus the cell's two px_2 insets and rounding.
            let sample: SharedString = match tr("%d.%m.%Y %H:%M") {
                "%d.%m.%Y %H:%M" => "88.88.8888 88:88".into(),
                "%Y-%m-%d %H:%M" => "8888-88-88 88:88".into(),
                _ => fs::format_time(Some(std::time::UNIX_EPOCH)).replace(['\n', '\r'], " ").into(),
            };
            self.date_width = crate::ui::text_width(window, sample, &cx.theme().mono_font_family, text_size, FontWeight::NORMAL) + 18.;
        }
        let list = uniform_list("rows", count, cx.processor(Self::render_rows))
            // The two densest levels are lower than a line of normal text.
            .text_size(crate::ui::s(text_size))
            .track_scroll(&self.scroll)
            .size_full()
            // Without a header nothing parts the first row from the bar.
            .when(grid || self.special.is_some(), |l| l.pt_1())
            .pl_1()
            // Room for the scrollbar, so the last column stays readable.
            .pr(crate::ui::s(LIST_SCROLL_W));

        let drop_bg = cx.theme().drag_border;
        let loc_caps = self.loc.caps();
        let pane_accepts_drop = loc_caps.has(crate::location::LocationCaps::PASTE)
            || loc_caps.has(crate::location::LocationCaps::DROP_RECYCLES);
        v_flex()
            .id("file-pane")
            .role(Role::List)
            .aria_label(tr("Список файлов"))
            .size_full()
            // Column headers wider than a narrow pane must not spill over
            // the neighbour pane or the preview.
            .overflow_hidden()
            .border_1()
            .border_color(transparent_black())
            .when(pane_accepts_drop, |d| {
                d.drag_over::<DraggedFiles>(move |style, _, _, _| {
                    style.bg(drop_bg.opacity(0.08)).border_1().border_color(drop_bg.opacity(0.75))
                })
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(drop_bg.opacity(0.08)).border_1().border_color(drop_bg.opacity(0.75))
                })
            })
            .track_focus(&self.focus_handle)
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::on_open))
            .on_action(cx.listener(Self::on_go_up))
            .on_action(cx.listener(Self::on_go_back))
            .on_action(cx.listener(Self::on_go_forward))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_toggle_hidden))
            .on_action(cx.listener(Self::on_toggle_freeze_order))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(|this, _: &OpenInNewWindow, _, cx| {
                // Selected folders, or the current one when none is selected.
                let mut dirs: Vec<PathBuf> =
                    this.selected_entries().into_iter().filter(|e| e.is_dir).map(|e| this.entry_path(e)).collect();
                if dirs.is_empty() {
                    dirs.push(this.path.clone());
                }
                crate::workspace::open_window(dirs, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyPath, window, cx| {
                let paths = this.selected_paths();
                if !paths.is_empty() {
                    this.copy_paths(paths, window, cx);
                }
            }))
            .on_action(cx.listener(Self::on_copy_names))
            .on_action(cx.listener(Self::on_invert_selection))
            .on_action(cx.listener(Self::on_select_same_ext))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_delete_permanently))
            .on_action(cx.listener(Self::on_rename))
            .on_action(cx.listener(Self::on_new_folder))
            .on_action(cx.listener(Self::on_duplicate_files))
            .on_action(cx.listener(Self::on_move_to_new_folder))
            .on_action(cx.listener(Self::on_create_archive))
            .on_action(cx.listener(Self::on_extract_here))
            .on_action(cx.listener(Self::on_extract_to_folder))
            .on_action(cx.listener(|this, _: &QuickConvert, window, cx| {
                let files = this.selected_local_files(64);
                if !files.is_empty() {
                    crate::convert_radial_ui::open(files, cx.weak_entity(), window, cx);
                }
            }))
            .on_action(cx.listener(Self::on_show_properties))
            .on_action(cx.listener(Self::on_select_prev))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_first))
            .on_action(cx.listener(Self::on_select_last))
            .on_action(cx.listener(Self::on_select_page_up))
            .on_action(cx.listener(Self::on_select_page_down))
            .on_action(cx.listener(Self::on_extend_prev))
            .on_action(cx.listener(Self::on_extend_next))
            .on_action(cx.listener(Self::on_extend_first))
            .on_action(cx.listener(Self::on_extend_last))
            .on_action(cx.listener(Self::on_extend_page_up))
            .on_action(cx.listener(Self::on_extend_page_down))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_select_left))
            .on_action(cx.listener(Self::on_batch_rename))
            .on_action(cx.listener(Self::on_select_right))
            .on_action(cx.listener(Self::on_extend_left))
            .on_action(cx.listener(Self::on_extend_right))
            .on_action(cx.listener(Self::on_clear_selection))
            .on_action(cx.listener(Self::on_context_menu))
            .on_action(cx.listener(Self::on_quick_look))
            .on_action(cx.listener(Self::on_add_to_shelf))
            .on_action(cx.listener(Self::on_open_tag_picker))
            .on_action(cx.listener(Self::on_rotate_cw))
            .on_action(cx.listener(Self::on_rotate_ccw))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.hovered_row = None;
                    this.hovered_tag = None;
                    this.clear_hover_card(cx);
                    this.clear_ghost_drop(cx);
                }
            }))
            // Column resizing follows the mouse anywhere over the pane; moving
            // over empty pane space (not a row) also dismisses any hover card.
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.timeline.scrubbing {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.scrub_to(ev.position, cx);
                    } else {
                        this.end_scrub(cx);
                    }
                    return;
                }
                // The button may have been released outside the window.
                if this.resizing.is_some() && ev.pressed_button != Some(MouseButton::Left) {
                    this.end_resize(cx);
                }
                if this.band.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.drag_band(ev.position, cx);
                    } else {
                        this.end_band(cx);
                    }
                    return;
                }
                if let Some((col, start_x, start_w)) = this.resizing {
                    let w = start_w + (ev.position.x - start_x) / crate::ui::scale();
                    let mut cols = this.columns(cx);
                    cols.resize(col, f32::from(w));
                    this.col_live = Some(cols);
                    cx.notify();
                } else {
                    this.hovered_row = None;
                    this.clear_hover_card(cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_resize(cx)))
            // Mouse side buttons: back / forward in the pane under the cursor.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.go_back(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.go_forward(window, cx);
                }),
            )
            // Drops anywhere else in the pane go into its folder.
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                let pane = cx.entity_id();
                if ev.bounds.contains(&ev.event.position) {
                    let mods = window.modifiers();
                    let paths = ev.drag(cx).paths.clone();
                    if mods.alt {
                        this.update_ghost_drop(paths.clone(), true, cx);
                    } else {
                        this.clear_ghost_drop(cx);
                    }
                    show_drag_hint(&paths, &this.path, Some(pane), mods.shift, mods.control, cx);
                } else {
                    this.clear_ghost_drop(cx);
                    leave_pane_drag_hint(pane, cx);
                }
            }))
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                let alt = window.modifiers().alt || Self::os_alt_key_down();
                if ev.bounds.contains(&ev.event.position) && alt {
                    let paths: Arc<[PathBuf]> = Arc::from(ev.drag(cx).paths());
                    this.update_ghost_drop(paths, true, cx);
                } else {
                    this.clear_ghost_drop(cx);
                }
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                if !ev.modifiers.alt {
                    this.clear_ghost_drop(cx);
                }
            }))
            .on_drop(cx.listener(|this, d: &DraggedFiles, window, cx| {
                let preview_only = this.is_alt_preview_drop(window);
                this.pending_collapse = None;
                this.clear_spring();
                this.spring_back = None;
                this.clear_ghost_drop(cx);
                clear_drag_hint(cx);
                if preview_only {
                    return;
                }
                drop_files(d.paths.to_vec(), this.path.clone(), window, cx);
            }))
            .on_drop(cx.listener(|this, d: &ExternalPaths, window, cx| {
                let preview_only = this.is_alt_preview_drop(window);
                this.clear_spring();
                this.spring_back = None;
                this.clear_ghost_drop(cx);
                clear_drag_hint(cx);
                if preview_only {
                    return;
                }
                drop_files(d.paths().to_vec(), this.path.clone(), window, cx);
            }))
            // Windows: a drag that leaves the window becomes a native OLE drag,
            // so files can be dropped into Explorer and other apps. Elsewhere
            // GPUI hands it to the platform itself (`external_payload`).
            .when(cfg!(windows), |d| d.on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DraggedFiles>, window, cx| {
                this.clear_hover_card(cx);
                // Asked from the system (cheap: two calls per move): GPUI's
                // position against the viewport size started OLE drags in the
                // middle of the window on scaled displays.
                if ev.event.pressed_button != Some(MouseButton::Left)
                    || !cx.has_active_drag()
                    || !dragout::cursor_outside_window()
                {
                    return;
                }
                this.clear_spring();
                this.spring_back = None;
                this.clear_ghost_drop(cx);
                let (pos, size) = (ev.event.position, window.viewport_size());
                let paths = ev.drag(cx).paths.to_vec();
                let archive = !paths.is_empty() && paths.iter().all(|p| fs::archive::is_inside(p));
                let stage = if archive { archive_drag_stage().lock().unwrap_or_else(|e| e.into_inner()).take() } else { None };
                crate::debug_log!("drag left the window at {pos:?} (window {size:?}): OLE drag of {paths:?}");
                cx.stop_active_drag(window);
                this.pending_collapse = None;
                // GPUI holds the mouse capture until its own button-up, which
                // never comes once OLE runs the drag.
                dragout::release_capture();
                if dragout::elevated() {
                    window.push_notification(
                        tr("FolderFox запущен от администратора: Windows не даёт перетаскивать из него в обычные программы"),
                        cx,
                    );
                }
                // Outside the event handler: OLE runs its own modal loop.
                // Archive entries are staged to temporary files in the
                // background; wait for that off the UI thread first.
                cx.spawn(async move |_, cx| {
                    let staged = if archive {
                        match stage {
                            Some(stage) => cx.background_spawn(async move { stage.wait() }).await,
                            None => cx
                                .background_spawn(async move { crate::dragout::stage_archive_entries(&paths) })
                                .await,
                        }
                    } else {
                        Some(paths)
                    };
                    if let Some(paths) = staged {
                        dragout::start(paths);
                    }
                })
                .detach();
            })))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.end_resize(cx);
                this.end_band(cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_band(cx)))
            .children(self.render_band(cx))
            .children(self.render_gesture(cx))
            .children(self.render_gesture_trail(cx))
            .children(self.render_gesture_hint(cx))
            .children(self.render_autoscroll(cx))
            .children(self.render_typeahead(cx))
            .when(!crate::settings::General::get(cx).ui.command_bar, |d| d.child(self.render_canvas_header(cx)))
            .when(!grid && self.special != Some(ViewMode::Columns), |d| d.child(self.render_header(cx)))
            .children(self.render_pane_badges(cx))
            // Ctrl+wheel changes the view size, as in Explorer.
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                this.clear_hover_card(cx);
                if this.hovered_tag.take().is_some() {
                    cx.notify();
                }
                if !ev.modifiers.control {
                    return;
                }
                // A mouse notch is one line; touchpads send small pixel deltas.
                let notches = match ev.delta {
                    ScrollDelta::Lines(l) => l.y.clamp(-1., 1.),
                    ScrollDelta::Pixels(p) => (f32::from(p.y) / WHEEL_NOTCH_PX).clamp(-2., 2.),
                    #[allow(unreachable_patterns)]
                    _ => 0.,
                };
                // Accumulate tiny deltas; a direction change drops the rest.
                if notches * this.wheel_acc < 0. {
                    this.wheel_acc = 0.;
                }
                this.wheel_acc += notches;
                if this.wheel_acc.abs() >= 0.2 {
                    let acc = std::mem::take(&mut this.wheel_acc);
                    if this.in_timeline() {
                        this.timeline_zoom(acc, cx);
                    } else {
                        this.set_zoom(zoom_after_wheel(this.zoom, acc), cx);
                    }
                }
                cx.stop_propagation();
            }))
            .children(error)
            .children(offline)
            .children(menu_layer)
            .children(self.render_hover_card(cx))
            .child(crate::motion::fade(
                ("rows-in", self.shown),
                match timeline {
                    Some(view) => div().relative().flex_1().min_h_0().child(view),
                    None => div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.smooth.layer(&self.scroll.0.borrow().base_handle))
                        .child(empty_area(list, cx))
                        .children(empty_hint)
                        .child(self.render_list_scrollbar())
                        .children(ghost_drop),
                },
            ))
            .when_some(restore_pill, |d, pill| d.child(pill))
    }
}

/// Mouse behaviour of the space between and below the items, the same for the
/// list and the timeline.
fn empty_area<E: InteractiveElement>(el: E, cx: &mut Context<FilePane>) -> E {
    el
        // A click on the empty area below the rows clears the
        // selection and may start a band.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus(window, cx);
                let ctrl = ev.modifiers.control || ev.modifiers.secondary(cx);
                let shift = ev.modifiers.shift;
                this.arm_band(ev.position, ctrl, shift);
                if ctrl || shift {
                    return;
                }
                this.remember_selection_before_collapse();
                this.selected.clear();
                this.refresh_sel_stats();
                cx.emit(PaneEvent::SelectionChanged);
                cx.notify();
            }),
        )
        // Middle button anywhere in the list (empty area or a row):
        // autoscroll. Rows have no middle handler, so it lands here.
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus(window, cx);
                this.start_autoscroll(ev.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_up(
            MouseButton::Middle,
            cx.listener(|this, _: &MouseUpEvent, _, cx| this.autoscroll_middle_up(cx)),
        )
        .on_mouse_up_out(
            MouseButton::Middle,
            cx.listener(|this, _: &MouseUpEvent, _, cx| this.autoscroll_middle_up(cx)),
        )
        // Right click on the empty area: the folder's own menu.
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                this.focus(window, cx);
                this.remember_selection_before_collapse();
                this.selected.clear();
                this.refresh_sel_stats();
                cx.notify();
                this.show_context_menu(true, ev.modifiers.shift, window, cx);
            }),
        )
}

/// Width reserved at the right of the list for the scrollbar (design px).
const LIST_SCROLL_W: f32 = 14.;
/// Autoscroll: mouse distance from the anchor (design px) that does not scroll.
const AUTOSCROLL_DEAD: f32 = 10.;

/// Middle-button autoscroll state (like browsers and Explorer).
#[derive(Clone, Copy)]
struct AutoScroll {
    /// Where the middle button went down, in window coordinates.
    anchor: Point<Pixels>,
    /// The middle button is still down: moving away and releasing ends it.
    held: bool,
    /// The pointer left the dead zone while held (release then ends it).
    moved: bool,
    last_tick: Instant,
}

/// Scroll speed in pixels per second for a pointer `dist` pixels (signed,
/// positive = below the anchor) from the anchor, both in real pixels: zero
/// inside the dead zone, then growing smoothly (linear plus a quadratic term).
fn autoscroll_speed(dist: f32, dead: f32) -> f32 {
    let excess = (dist.abs() - dead).max(0.);
    if excess == 0. {
        return 0.;
    }
    let v = (excess * 6. + excess * excess * 0.05).min(5000.);
    v.copysign(dist)
}

/// Rubber-band selection state. Points are in list content coordinates
/// (scroll offset removed), so the band survives scrolling.
/// A right-button press that may turn into a mouse gesture.
struct Gesture {
    rec: crate::gesture::Recognizer,
    /// Pointer path in window coordinates (thinned), for the trail.
    trail: Vec<Point<Pixels>>,
    /// Cancelled by Escape or the left button: the release does nothing.
    cancelled: bool,
}

#[derive(Clone)]
struct Band {
    start: Point<Pixels>,
    cur: Point<Pixels>,
    /// Selection before the press: additive with Shift, XOR-flipped with Ctrl.
    base: HashSet<String>,
    /// Ctrl held at the press: items in the band toggle membership in `base`.
    ctrl: bool,
    /// Shift held at the press: items in the band are added to `base`.
    shift: bool,
    live: bool,
}

/// Selection the band leaves behind: plain replaces the selection, Shift adds
/// to `base`, Ctrl toggles every item in the band relative to `base`.
fn apply_band_selection(base: &HashSet<String>, in_band: &[String], ctrl: bool, shift: bool) -> HashSet<String> {
    if ctrl {
        let mut sel = base.clone();
        for key in in_band {
            if !sel.remove(key) {
                sel.insert(key.clone());
            }
        }
        sel
    } else if shift {
        let mut sel = base.clone();
        sel.extend(in_band.iter().cloned());
        sel
    } else {
        in_band.iter().cloned().collect()
    }
}



/// Simulates symmetric middle truncation (`head…tail`) at `budget` Unicode chars.
fn symmetric_middle_preview(s: &str, budget: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= budget || budget < 6 {
        return s.to_string();
    }
    let keep = budget - 1;
    let head = keep / 2;
    let tail = keep - head;
    let mut out = String::with_capacity(s.len());
    for &c in &chars[..head] {
        out.push(c);
    }
    out.push('…');
    for &c in &chars[chars.len() - tail..] {
        out.push(c);
    }
    out
}

/// When two visible long filenames share the same symmetric middle-truncated
/// form (e.g. they differ right in the middle, like dates), returns a compact
/// Unicode-safe label that preserves the differing segment + extension.
fn disambiguate_middle_name(name: &str, visible: &[&str], budget: usize) -> Option<String> {
    if budget < 12 {
        return None;
    }
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= budget {
        return None;
    }
    let my_preview = symmetric_middle_preview(name, budget);
    let mut first_diff: Option<usize> = None;
    for &other in visible {
        if other == name {
            continue;
        }
        if symmetric_middle_preview(other, budget) != my_preview {
            continue;
        }
        let diff_at = chars
            .iter()
            .zip(other.chars())
            .position(|(a, b)| *a != b)
            .unwrap_or_else(|| chars.len().min(other.chars().count()));
        first_diff = Some(match first_diff {
            Some(prev) => prev.min(diff_at),
            None => diff_at,
        });
    }
    let diff_at = first_diff?;

    // Preserve extension/tail (up to 6 chars, e.g. ".txt" or ".docx") plus a short
    // leading prefix and a window centered on `diff_at`.
    let ext_len = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.chars().count() + 1)
        .filter(|&n| n >= 2 && n <= 7 && n < chars.len() / 2)
        .unwrap_or(4.min(chars.len() / 4));
    let head_len = (budget / 4).clamp(4, 12);
    let mid_budget = budget.saturating_sub(head_len + ext_len + 2).max(4);
    let mid_start = diff_at.saturating_sub(mid_budget / 3).max(head_len);
    let mid_end = (mid_start + mid_budget).min(chars.len().saturating_sub(ext_len));
    if mid_end <= mid_start {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for &c in &chars[..head_len] {
        out.push(c);
    }
    out.push('…');
    for &c in &chars[mid_start..mid_end] {
        out.push(c);
    }
    out.push('…');
    for &c in &chars[chars.len() - ext_len..] {
        out.push(c);
    }
    Some(out)
}

/// Small muted lock badge shown next to entries inside encrypted archives.
fn lock_badge(e: &Entry, color: Hsla) -> Option<AnyElement> {
    e.encrypted.then(|| {
        Icon::new(Lucide::Lock)
            .size_3()
            .flex_shrink_0()
            .text_color(color)
            .into_any_element()
    })
}

/// The name of an entry; symlinks get an arrow, optionally " → target", and
/// broken ones the error colour.
fn name_el(e: &Entry, show_target: bool, truncate_name: bool, cx: &App) -> Div {
    name_el_with(e, None, show_target, truncate_name, cx)
}

fn name_el_with(e: &Entry, display_override: Option<&str>, show_target: bool, truncate_name: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let (muted, danger) = (theme.muted_foreground, theme.danger);
    let general = cx.try_global::<crate::settings::General>();
    let shown = e.shown(general.is_none_or(|g| g.show_extensions));
    let label_text = display_override.unwrap_or(shown.as_ref());
    let middle = display_override.is_none() && general.is_none_or(|g| g.cut_names_in_middle);
    // min_w_0 lets the name shrink inside the flex row, so it ends in an
    // ellipsis instead of being clipped on both sides when centred. In the
    // middle, two files that differ at the end stay told apart.
    let name = div()
        .when(truncate_name && middle, |d| d.min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis_middle())
        .when(truncate_name && !middle, |d| d.min_w_0().truncate())
        .child(label_text.to_string());
    if !e.link {
        return h_flex().min_w_0().overflow_hidden().child(name);
    }
    let name = name.when(e.broken, |d| d.text_color(danger));
    let target = e.target().filter(|_| show_target).map(|t| format!(" \u{2192} {}", t.display()));
    h_flex()
        .min_w_0()
        .overflow_hidden()
        .child(div().flex_shrink_0().text_color(if e.broken { danger } else { muted }).child("\u{21AA} "))
        .child(name)
        .when_some(target, |d, t| {
            d.child(div().min_w_0().truncate().text_color(if e.broken { danger } else { muted }).child(t))
        })
}


include!("pane_watch.rs");
include!("pane_dialogs.rs");

#[cfg(test)]
#[path = "pane_tests.rs"]
mod tests;

#[cfg(test)]
mod selection_restore_tests {
    use super::*;
    use core::prelude::v1::test;

    #[gpui_kit::test]
    fn dropped_multi_selection_restores_and_clears_on_navigate(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let base = std::env::temp_dir().join(format!(
            "folderfox-restore-sel-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        for name in ["one.txt", "two.txt", "three.txt"] {
            std::fs::write(dir_a.join(name), "x").unwrap();
        }
        std::fs::write(dir_b.join("other.txt"), "x").unwrap();
        let opened = dir_a.clone();
        let win = cx.add_window(|window, cx| FilePane::new(opened, window, cx));
        cx.run_until_parked();

        let _ = win.update(cx, |pane, window, cx| {
            let rows: Vec<usize> = pane
                .listing
                .rows
                .iter()
                .copied()
                .filter(|&r| pane.listing.entry(r).is_some_and(|e| !is_parent_entry(e)))
                .collect();
            assert!(rows.len() >= 2, "test folder must list at least two entries");
            pane.selected = rows
                .iter()
                .take(2)
                .filter_map(|&r| pane.listing.entry(r).map(|e| e.key()))
                .collect();
            pane.refresh_sel_stats();
            assert_eq!(pane.selected.len(), 2);

            // Escape clears a multi-selection and remembers it.
            pane.on_clear_selection(&ClearSelection, window, cx);
            assert!(pane.selected.is_empty());
            assert_eq!(pane.restorable_selection_count(), 2);
            assert!(pane.restore_dropped_selection(cx));
            assert_eq!(pane.selected.len(), 2);
            assert_eq!(pane.restorable_selection_count(), 0);

            // Clicking a single row collapses a multi-selection and remembers it.
            pane.selected = rows
                .iter()
                .take(2)
                .filter_map(|&r| pane.listing.entry(r).map(|e| e.key()))
                .collect();
            pane.refresh_sel_stats();
            pane.set_cursor(rows[0], false, cx);
            assert_eq!(pane.restorable_selection_count(), 2);
            assert!(pane.restore_dropped_selection(cx));
            assert_eq!(pane.selected.len(), 2);

            // Navigating to another folder drops the remembered selection.
            pane.set_cursor(rows[0], false, cx);
            assert_eq!(pane.restorable_selection_count(), 2);
            pane.navigate(dir_b.clone(), window, cx);
        });
        cx.run_until_parked();
        let _ = win.update(cx, |pane, _, _| {
            assert_eq!(pane.restorable_selection_count(), 0);
            assert!(pane.last_dropped_selection.is_none());
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn suspend_watches_waits_for_starting_watcher_and_wakes_on_drop() {
        let base = std::env::temp_dir().join(format!(
            "folderfox-watch-starting-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let rewatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::channel::<()>(1);
        let (held, guard) = HeldWatcher::begin_starting(base.clone(), rewatch.clone(), wake_tx)
            .expect("not suspended yet");

        let suspender_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let suspender_done_t = suspender_done.clone();
        let target = base.clone();
        let handle = std::thread::spawn(move || {
            let susp = suspend_watches_under(&[target]);
            suspender_done_t.store(true, std::sync::atomic::Ordering::Release);
            susp
        });

        // Wait until `suspend_watches_under` transitions our slot from `Starting` to `Suspending`.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let is_suspending = matches!(
                *held.slot.0.lock().unwrap_or_else(|e| e.into_inner()),
                WatcherState::Suspending
            );
            if is_suspending {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "suspend did not mark slot Suspending");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !suspender_done.load(std::sync::atomic::Ordering::Acquire),
            "suspend_watches_under must block until starting watcher finishes unwatch"
        );

        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        use notify::Watcher as _;
        watcher.watch(&base, notify::RecursiveMode::NonRecursive).unwrap();
        let outcome = held.finish_starting(watcher, &base, guard);
        let held = match outcome {
            WatchSetupOutcome::Suspended(h) => h,
            _ => panic!("expected Suspended outcome after concurrent suspend_watches_under"),
        };
        assert!(!held.is_alive());

        let susp = handle.join().unwrap();
        assert!(suspender_done.load(std::sync::atomic::Ordering::Acquire));
        assert!(is_path_suspended(&base));
        assert!(!rewatch.load(std::sync::atomic::Ordering::Acquire));

        drop(susp);
        assert!(!is_path_suspended(&base));
        assert!(rewatch.load(std::sync::atomic::Ordering::Acquire));
        assert!(wake_rx.try_recv().is_ok());

        drop(held);
        let _ = std::fs::remove_dir_all(&base);
    }
}
