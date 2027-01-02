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

#[path = "pane_zoom.rs"]
mod zoom;
#[path = "pane_search.rs"]
mod search;
#[path = "pane_reload.rs"]
mod reload;
#[path = "pane_input.rs"]
mod input;
#[path = "pane_select.rs"]
mod select;
#[path = "pane_actions.rs"]
mod actions;
#[path = "pane_context.rs"]
mod context;
#[path = "pane_overlays.rs"]
mod overlays;
#[path = "pane_columns.rs"]
mod columns;
#[path = "pane_rows.rs"]
mod rows;
#[path = "pane_render.rs"]
mod render;
pub use zoom::{
    DEFAULT_ZOOM, ViewMode, ZOOM_MAX, clamp_zoom, configure_list_features, snap_zoom, zoom_after_wheel, zoom_from_old,
    zoom_px, zoom_to_old,
};
use zoom::*;
pub(crate) use zoom::selection_indicator;
use input::*;
#[cfg(any(target_os = "macos", test))]
use rows::*;
use render::*;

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
            .title(crate::ui::dialog_title(title))
            .child(body.clone())
            .on_ok(confirm)
            .on_cancel(|_, _, _| true)
            .footer(
                crate::ui::Commands::default()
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
    /// The last interaction with the list was from the keyboard. The indicator
    /// selection style outlines the cursor row only then.
    keyboard_focus: bool,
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
    pub(crate) search: Option<String>,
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
    /// Per-render cached result of `self.loc.caps()`, avoiding repeated
    /// `cloud_vfs::accounts()` cloning during drag-move and layout passes.
    loc_caps_cache: Option<(crate::location::Location, crate::location::LocationCaps)>,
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
    /// Active sort on a dynamic property column: `(canonical_name, desc)`.
    prop_sort: Option<(String, bool)>,
    _name_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

fn apply_frozen_order(entries: &mut [Entry], view: &[Entry], rows: &[usize]) {
    // The displayed snapshot can lag behind watcher updates. Match by identity,
    // keeping the first visible rank and the original order of all ties.
    let mut rank = HashMap::with_capacity(rows.len());
    for (pos, &i) in rows.iter().enumerate() {
        if let Some(entry) = view.get(i) {
            rank.entry(entry.key_ref()).or_insert(pos);
        }
    }
    entries.sort_by_cached_key(|entry| rank.get(entry.key_ref().as_ref()).copied().unwrap_or(usize::MAX));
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
                let folder_sort = crate::settings::General::get(cx).folder_sort;
                if this.listing.folder_sort != folder_sort {
                    this.listing.folder_sort = folder_sort;
                    let keep = this.cursor_entry().map(|e| e.key());
                    this.after_rebuild(keep, None, false, false, false, cx);
                }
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
                folder_sort: crate::settings::General::get(cx).folder_sort,
                dir_count: 0,
                file_count: 0,
                sorted: None,
            },
            selected: HashSet::new(),
            sel_stats: (0, 0, None),
            side_active: true,
            list_w: std::cell::Cell::new(0.),
            row_height_scale: crate::design::resolve::ResolvedDesign::get(cx).row_height_scale,
            date_width: 0.,
            cursor: None,
            cursor_shown: false,
            keyboard_focus: false,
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
            prop_sort: None,
            rebuild_rev: 0,
            rows_rev: 0,
            timeline: Default::default(),
            loc: crate::location::Location::parse(&path),
            loc_caps_cache: None,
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
        let base = self.cached_loc_caps();
        if self.search.is_some() {
            (base | crate::location::LocationCaps::ROWS)
                .without(crate::location::LocationCaps::PASTE)
                .without(crate::location::LocationCaps::MKDIR)
        } else {
            base
        }
    }

    fn cached_loc_caps(&self) -> crate::location::LocationCaps {
        match &self.loc_caps_cache {
            Some((loc, caps)) if loc == &self.loc => *caps,
            _ => self.loc.caps(),
        }
    }

    fn refresh_loc_caps(&mut self) -> crate::location::LocationCaps {
        let caps = self.loc.caps();
        self.loc_caps_cache = Some((self.loc.clone(), caps));
        caps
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
        if self.listing.group != Group::None {
            self.prop_sort = None;
        }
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

    /// A small coloured git status letter after the name (or subtle `✓` for clean tracked files).
    fn git_badge(&self, e: &Entry, cx: &App) -> Option<AnyElement> {
        let in_repo = self.git_branch.is_some() && self.search.is_none();
        let status = self.git.get(&e.name).copied();
        let badge = git_badge_symbol(in_repo, e.is_dir, is_parent_entry(e), status)?;
        let theme = cx.theme();
        let color = match badge {
            '✓' => theme.success.opacity(0.65),
            'M' => theme.warning,
            'A' | 'U' if status == Some('U') => theme.danger,
            'A' | 'U' => theme.success,
            'D' => theme.danger,
            _ => theme.info,
        };
        Some(
            div()
                .font_family(theme.mono_font_family.clone())
                .font_weight(FontWeight::MEDIUM)
                .text_size(crate::ui::s(LIST_SMALL))
                .text_color(color)
                .flex_shrink_0()
                .child(badge.to_string())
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
        if l.dir_count > 0 && l.file_count > 0 {
            s.push_str(&format!(" ({})", trf("{} папок, {} файлов", &[&l.dir_count, &l.file_count])));
        }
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

    // ---- selection --------------------------------------------------------

    // ---- actions ----------------------------------------------------------

    // ---- rendering --------------------------------------------------------
}

include!("pane_watch.rs");
include!("pane_dialogs.rs");

/// Computes the badge character for a pane entry given its Git status.
/// Returns `Some('✓')` for clean tracked files inside a repository, and `None`
/// for ignored entries, directories without status, parent rows, or non-repos.
fn git_badge_symbol(in_repo: bool, is_dir: bool, is_parent: bool, status: Option<char>) -> Option<char> {
    if is_parent {
        return None;
    }
    match status {
        Some('!') => None,
        Some('?') => Some('U'),
        Some(c) => Some(c),
        None if in_repo && !is_dir => Some('✓'),
        None => None,
    }
}

#[cfg(test)]
mod git_badge_tests {
    use super::git_badge_symbol;

    #[test]
    fn maps_git_status_and_clean_files() {
        assert_eq!(git_badge_symbol(true, false, false, None), Some('✓'));
        assert_eq!(git_badge_symbol(false, false, false, None), None);
        assert_eq!(git_badge_symbol(true, true, false, None), None);
        assert_eq!(git_badge_symbol(true, false, true, None), None);
        assert_eq!(git_badge_symbol(true, false, false, Some('!')), None);
        assert_eq!(git_badge_symbol(true, false, false, Some('?')), Some('U'));
        assert_eq!(git_badge_symbol(true, false, false, Some('M')), Some('M'));
        assert_eq!(git_badge_symbol(true, true, false, Some('M')), Some('M'));
    }
}

#[cfg(test)]
#[path = "pane_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pane_edit_tests.rs"]
mod edit_tests;

#[cfg(test)]
#[path = "pane_selection_tests.rs"]
mod selection_restore_tests;

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "pane_bench.rs"]
mod bench;
